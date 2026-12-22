//! The host's side of `ohm-guest agent`, ohm's agent in a guest, reached
//! through omega-vmm's vsock at a Unix socket: each request is a connection
//! of its own, as the agent's module describes.

use anyhow::{Context, Result, bail, ensure};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

/// The guest's vsock port of the agent.
const PORT: u32 = 5000;

/// The agent of the guest whose vsock is at `vsock`.
#[derive(Clone, Debug)]
pub(crate) struct Agent {
    vsock: PathBuf,
}

impl Agent {
    pub(crate) fn new(vsock: &Path) -> Self {
        Self {
            vsock: vsock.to_owned(),
        }
    }

    /// A connection to the agent, or an error if it is not listening.
    fn connect(&self) -> Result<UnixStream> {
        let mut stream = UnixStream::connect(&self.vsock)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        writeln!(stream, "CONNECT {PORT}")?;
        let mut line = Vec::new();
        let mut byte = [0];
        while byte[0] != b'\n' {
            ensure!(stream.read(&mut byte)? == 1, "the agent is not listening");
            line.push(byte[0]);
        }
        ensure!(line.starts_with(b"OK "), "the agent is not listening");
        stream.set_read_timeout(None)?;
        Ok(stream)
    }

    /// Whether the agent answers.
    pub(crate) fn answers(&self) -> bool {
        self.connect().is_ok()
    }

    /// Asks the agent for `request`, then its `body`, and waits for its
    /// `ok`.
    fn ask(&self, request: &str, body: &[u8]) -> Result<()> {
        let mut stream = self.connect()?;
        stream.write_all(request.as_bytes())?;
        stream.write_all(body)?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line)?;
        match line.trim_end() {
            "ok" => Ok(()),
            "" => bail!("the agent did not answer {}", request.trim_end()),
            why => bail!("{why}"),
        }
    }

    /// Loads `module`, the kernel module `name`, in place of the one loaded.
    pub(crate) fn load(&self, name: &str, module: &[u8]) -> Result<()> {
        self.ask(&format!("load {name} {}\n", module.len()), module)
    }

    /// Removes the devices of each hot-plug slot, or of each that holds a
    /// function of `ids`, vendor and device, before their cards are swapped.
    pub(crate) fn unplug(&self, ids: Option<(u16, u16)>) -> Result<()> {
        match ids {
            Some((vendor, device)) => self.ask(&format!("unplug {vendor:04x}:{device:04x}\n"), &[]),
            None => self.ask("unplug\n", &[]),
        }
    }

    /// Writes `bytes` to `path` in the guest, with permissions `mode`.
    pub(crate) fn put(&self, path: &str, mode: u32, bytes: &[u8]) -> Result<()> {
        self.ask(&format!("put {mode:o} {} {path}\n", bytes.len()), bytes)
            .with_context(|| format!("putting {path}"))
    }

    /// Runs the shell command `command` in the guest, `input` its input if
    /// given, else none, and its output and errors to `output`. Returns its
    /// exit status.
    pub(crate) fn exec(
        &self,
        command: &str,
        input: Option<Box<dyn Read + Send>>,
        output: &mut dyn Write,
    ) -> Result<i32> {
        let mut stream = self.connect()?;
        write!(stream, "exec {}\n{command}", command.len())?;
        match input {
            Some(mut input) => {
                let mut to = stream.try_clone()?;
                thread::spawn(move || {
                    drop(std::io::copy(&mut input, &mut to));
                    drop(to.shutdown(Shutdown::Write));
                });
            }
            None => stream.shutdown(Shutdown::Write)?,
        }
        let mut stream = BufReader::new(stream);
        let mut buf = Vec::new();
        loop {
            let mut len = [0; 4];
            stream
                .read_exact(&mut len)
                .context("the agent ended the command's output")?;
            let len = u32::from_be_bytes(len) as usize;
            if len == 0 {
                break;
            }
            buf.resize(len, 0);
            stream.read_exact(&mut buf)?;
            output.write_all(&buf)?;
            output.flush()?;
        }
        let mut status = [0; 4];
        stream.read_exact(&mut status)?;
        Ok(i32::from_be_bytes(status))
    }

    /// Runs `command` in the guest, and fails, with its output, if it does.
    pub(crate) fn run(&self, command: &str) -> Result<String> {
        let mut output = Vec::new();
        let status = self.exec(command, None, &mut output)?;
        let output = String::from_utf8_lossy(&output).into_owned();
        ensure!(
            status == 0,
            "{command} exited {status}: {}",
            output.trim_end()
        );
        Ok(output)
    }
}
