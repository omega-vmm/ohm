//! The terminal, raw, for `ohm up`'s status view and its keys.

use std::io;
use std::os::fd::AsRawFd;

/// The terminal, raw until this is dropped, if stdin is one.
pub(crate) struct Raw(Option<libc::termios>);

impl Raw {
    pub(crate) fn new() -> io::Result<Self> {
        let fd = io::stdin().as_raw_fd();
        // SAFETY: isatty takes no pointers.
        if unsafe { libc::isatty(fd) } == 0 {
            return Ok(Self(None));
        }
        let mut saved = std::mem::MaybeUninit::uninit();
        // SAFETY: tcgetattr fills the termios it is given.
        if unsafe { libc::tcgetattr(fd, saved.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: tcgetattr succeeded, so it filled it.
        let saved = unsafe { saved.assume_init() };
        let mut raw = saved;
        // SAFETY: cfmakeraw changes only the termios it is given.
        unsafe { libc::cfmakeraw(&raw mut raw) };
        // SAFETY: tcsetattr reads the termios it is given.
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw const raw) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(Some(saved)))
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        if let Some(saved) = &self.0 {
            // SAFETY: tcsetattr reads the termios it is given.
            unsafe { libc::tcsetattr(io::stdin().as_raw_fd(), libc::TCSANOW, saved) };
        }
    }
}
