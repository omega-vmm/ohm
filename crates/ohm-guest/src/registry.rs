//! `ohm-guest registry`: the host's registry, at the guest's port `PORT`.
//! Each connection to it is one over vsock to the host's port `PORT`,
//! which the host joins to its registry.

use anyhow::{Context, Result};
use std::fs::File;
use std::io;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::thread;

/// The guest's port, and the host's vsock port, of the registry:
/// `ohm_toolchain::REGISTRY_PORT`.
const PORT: u16 = 5000;

pub(crate) fn run() -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", PORT)).context("listening")?;
    for stream in listener.incoming() {
        let stream = stream.context("accepting")?;
        let host = connect().context("connecting to the host")?;
        thread::spawn(move || join(&stream, &host));
    }
    Ok(())
}

/// Copies each way between `tcp` and `vsock` until either way ends.
pub(crate) fn join(tcp: &TcpStream, vsock: &File) {
    thread::scope(|s| {
        s.spawn(|| {
            drop(io::copy(&mut &*tcp, &mut &*vsock));
            close(tcp, vsock);
        });
        drop(io::copy(&mut &*vsock, &mut &*tcp));
        close(tcp, vsock);
    });
}

fn close(tcp: &TcpStream, vsock: &File) {
    drop(tcp.shutdown(Shutdown::Both));
    // SAFETY: shutdown takes no pointers.
    unsafe { libc::shutdown(vsock.as_raw_fd(), libc::SHUT_RDWR) };
}

/// A connection to the host's vsock port `PORT`.
fn connect() -> io::Result<File> {
    // SAFETY: socket takes no pointers and returns a new descriptor or -1.
    let fd = unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the descriptor is new and ours.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: sockaddr_vm is plain data, valid zeroed.
    let mut addr: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
    addr.svm_family = libc::AF_VSOCK as libc::sa_family_t;
    addr.svm_cid = libc::VMADDR_CID_HOST;
    addr.svm_port = PORT.into();
    let len = size_of::<libc::sockaddr_vm>() as libc::socklen_t;
    // SAFETY: connect reads the address, len bytes.
    if unsafe { libc::connect(fd.as_raw_fd(), (&raw const addr).cast(), len) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(File::from(fd))
}
