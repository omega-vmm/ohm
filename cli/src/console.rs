//! The guest's console in `ohm dev`: the terminal, raw, joined to the
//! guest's serial port, but for Ctrl-A and the key after it, which are
//! ohm's, as QEMU's console has them.

use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::process::{ChildStdin, ChildStdout};
use std::sync::mpsc::Sender;

/// Ctrl-A.
const ESCAPE: u8 = 0x01;

/// What a key after Ctrl-A asks of ohm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Key {
    /// Rebuild the chip and its driver, and plug them in, now.
    Rebuild,
    /// Run the chip's tests.
    Test,
    /// Power the guest off.
    Quit,
}

/// What the keys are.
pub(crate) const HELP: &str = "Ctrl-A then r: rebuild and plug in now, t: run the chip's tests, \
                               q: quit, h: this; Ctrl-A twice sends one to the guest";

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

/// Copies the guest's output to stdout, on a thread of its own.
pub(crate) fn output(mut from: ChildStdout) {
    std::thread::spawn(move || {
        let mut out = io::stdout();
        let mut buf = [0; 4096];
        while let Ok(n @ 1..) = from.read(&mut buf) {
            if out.write_all(&buf[..n]).and_then(|()| out.flush()).is_err() {
                return;
            }
        }
    });
}

/// Copies stdin to the guest, on a thread of its own, but for Ctrl-A and
/// the key after it, which it sends to `keys`, or answers.
pub(crate) fn input(mut to: ChildStdin, keys: Sender<Key>) {
    std::thread::spawn(move || {
        let mut stdin = io::stdin();
        let mut escaped = false;
        let mut buf = [0; 1024];
        while let Ok(n @ 1..) = stdin.read(&mut buf) {
            let mut out = Vec::with_capacity(n);
            for &byte in &buf[..n] {
                if !escaped {
                    escaped = byte == ESCAPE;
                    if !escaped {
                        out.push(byte);
                    }
                    continue;
                }
                escaped = false;
                let key = match byte {
                    b'r' => Key::Rebuild,
                    b't' => Key::Test,
                    b'q' | b'x' => Key::Quit,
                    ESCAPE => {
                        out.push(ESCAPE);
                        continue;
                    }
                    _ => {
                        crate::dev::say(HELP);
                        continue;
                    }
                };
                if keys.send(key).is_err() {
                    return;
                }
            }
            if !out.is_empty() && to.write_all(&out).and_then(|()| to.flush()).is_err() {
                return;
            }
        }
    });
}
