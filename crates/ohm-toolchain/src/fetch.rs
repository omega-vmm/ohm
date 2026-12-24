//! Fetching a file over HTTP, again if its server or the network fails.

use crate::hex;
use sha2::Digest as _;
use std::fs::File;
use std::io::{self, BufWriter, Read as _, Write as _};
use std::path::Path;
use std::thread;
use std::time::Duration;
use ureq::Agent;

/// The wait before each try after the first.
pub(crate) const BACKOFF: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

/// What was fetched.
#[derive(Debug)]
pub(crate) struct Fetched {
    /// Its SHA-256, in hex.
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum FetchError {
    #[error(transparent)]
    Http(#[from] ureq::Error),
    /// The connection failed partway through the file.
    #[error(transparent)]
    Body(io::Error),
    /// The file could not be written.
    #[error(transparent)]
    Write(io::Error),
}

impl FetchError {
    /// Whether another try may succeed.
    const fn is_transient(&self) -> bool {
        match self {
            Self::Http(ureq::Error::StatusCode(code)) => matches!(code, 408 | 429 | 500..),
            Self::Http(e) => matches!(
                e,
                ureq::Error::Io(_)
                    | ureq::Error::Timeout(_)
                    | ureq::Error::HostNotFound
                    | ureq::Error::ConnectionFailed
            ),
            Self::Body(_) => true,
            Self::Write(_) => false,
        }
    }
}

/// Fetches `url` to `path`, trying again after each of `backoff`.
pub(crate) fn fetch(url: &str, path: &Path, backoff: &[Duration]) -> Result<Fetched, FetchError> {
    let agent = Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_mins(1)))
        .timeout_recv_body(Some(Duration::from_mins(30)))
        .build()
        .new_agent();
    for wait in backoff {
        match fetch_once(&agent, url, path) {
            Err(e) if e.is_transient() => thread::sleep(*wait),
            done => return done,
        }
    }
    fetch_once(&agent, url, path)
}

fn fetch_once(agent: &Agent, url: &str, path: &Path) -> Result<Fetched, FetchError> {
    let mut body = agent.get(url).call()?.into_body().into_reader();
    let mut out = BufWriter::new(File::create(path).map_err(FetchError::Write)?);
    let mut hasher = sha2::Sha256::new();
    let mut buf = vec![0; 1 << 16];
    let mut size = 0;
    loop {
        let n = body.read(&mut buf).map_err(FetchError::Body)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n]).map_err(FetchError::Write)?;
        size += n as u64;
    }
    out.flush().map_err(FetchError::Write)?;
    Ok(Fetched {
        sha256: hex(&hasher.finalize()),
        size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead as _, BufReader};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nohm";
    const CUT: &str = "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\no";
    const UNAVAILABLE: &str =
        "HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const NOT_FOUND: &str =
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

    /// A server that gives each connection the next of `responses`.
    fn serve(responses: &'static [&str]) -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let request = BufReader::new(stream.try_clone().unwrap());
                for line in request.lines() {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                stream.write_all(response.as_bytes()).unwrap();
            }
        });
        (url, server)
    }

    fn fetch_from(name: &str, responses: &'static [&str]) -> Result<Vec<u8>, FetchError> {
        let path = std::env::temp_dir().join(format!("ohm-fetch-{name}-{}", std::process::id()));
        let (url, server) = serve(responses);
        let fetched = fetch(&url, &path, &[Duration::ZERO; 2]);
        server.join().unwrap();
        let bytes = std::fs::read(&path).unwrap_or_default();
        drop(std::fs::remove_file(&path));
        let fetched = fetched?;
        assert_eq!(fetched.size, bytes.len() as u64);
        assert_eq!(fetched.sha256, hex(&sha2::Sha256::digest(&bytes)));
        Ok(bytes)
    }

    #[test]
    fn tries_again_when_the_server_or_connection_fails() {
        let bytes = fetch_from("again", &[UNAVAILABLE, CUT, OK]).unwrap();
        assert_eq!(bytes, b"ohm");
    }

    #[test]
    fn gives_up_after_the_last_wait() {
        let e = fetch_from("gives-up", &[UNAVAILABLE; 3]).unwrap_err();
        assert!(matches!(e, FetchError::Http(ureq::Error::StatusCode(503))));
    }

    #[test]
    fn does_not_ask_again_for_what_is_not_there() {
        let e = fetch_from("missing", &[NOT_FOUND]).unwrap_err();
        assert!(matches!(e, FetchError::Http(ureq::Error::StatusCode(404))));
    }
}
