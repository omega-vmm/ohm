//! What a chip's Ethernet port connects to: a tap, on Linux, or a Unix
//! datagram socket, a frame a datagram, as gvproxy serves with
//! `-listen-vfkit`. Either is a file whose reads and writes are frames.

use std::fmt;
use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;

/// The first datagram, by which gvproxy knows where to send; no frame, being
/// too short.
const HELLO: &[u8] = b"VFKT";

/// Room for frames on their way: macOS's own is of two.
const BUFFER: usize = 1 << 20;

#[derive(Clone, Debug)]
pub enum Uplink {
    /// The tap of this name.
    Tap(String),
    /// The socket at this path. This end's is beside it, `PATH.PID`.
    Socket(PathBuf),
}

impl fmt::Display for Uplink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tap(name) => write!(f, "tap {name}"),
            Self::Socket(path) => write!(f, "socket {}", path.display()),
        }
    }
}

impl Uplink {
    /// Connects to it. A tap that another program holds is `ResourceBusy`.
    pub(crate) fn open(&self) -> io::Result<File> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Tap(name) => tap::open(name),
            #[cfg(not(target_os = "linux"))]
            Self::Tap(_) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "only Linux has taps: use --net-socket",
            )),
            Self::Socket(path) => {
                let mut own = path.clone().into_os_string();
                own.push(format!(".{}", std::process::id()));
                drop(std::fs::remove_file(&own));
                let socket = UnixDatagram::bind(&own)?;
                let options = socket2::SockRef::from(&socket);
                options.set_send_buffer_size(BUFFER)?;
                options.set_recv_buffer_size(BUFFER)?;
                socket.connect(path)?;
                socket.send(HELLO)?;
                Ok(File::from(OwnedFd::from(socket)))
            }
        }
    }
}
