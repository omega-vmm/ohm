//! What ohm does in a lab's guests, by omega-vmm's `guest-agent`, which
//! `ohm-guest agent` starts in each.

use crate::lab::quote;
use anyhow::{Context, Result, bail, ensure};
use guest_client::{Client, ClientError, Start, Status};
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::thread;
use std::time::Duration;

/// How long the agent has for what takes no time.
const TIMEOUT: Duration = Duration::from_secs(30);

/// How long it has to say that it is there.
const HELLO: Duration = Duration::from_secs(2);

/// The agent of the guest whose vsock is at `vsock`.
#[derive(Clone, Debug)]
pub(crate) struct Agent(Client);

impl Agent {
    pub(crate) fn new(vsock: &Path) -> Self {
        let mut client = Client::new(vsock);
        client.set_timeout(Some(TIMEOUT));
        Self(client)
    }

    fn with_timeout(&self, timeout: Option<Duration>) -> Client {
        let mut client = self.0.clone();
        client.set_timeout(timeout);
        client
    }

    /// A connection to TCP address `addr`, as the guest reaches it.
    pub(crate) fn forward(&self, addr: &str) -> Result<UnixStream> {
        Ok(self.0.forward(addr)?)
    }

    /// Whether the agent answers.
    pub(crate) fn answers(&self) -> bool {
        self.with_timeout(Some(HELLO)).boot_id().is_ok()
    }

    /// Loads `module`, the kernel module `name`, in place of the one loaded,
    /// unless that one is the same.
    pub(crate) fn load(&self, name: &str, module: &[u8]) -> Result<()> {
        let (path, name) = (format!("/tmp/{name}.ko"), quote(name));
        let (new, old) = (quote(&format!("{path}.new")), quote(&path));
        self.put(&format!("{path}.new"), 0o644, module)?;
        self.run(&format!(
            "set -e
            if [ -e /sys/module/{name} ]; then
                if cmp -s {new} {old}; then exit 0; fi
                rmmod {name}
            fi
            mv {new} {old}
            insmod {old}"
        ))?;
        Ok(())
    }

    /// Powers off hot-plug slot `slot`, as `/sys/bus/pci/slots` names it, once
    /// the drivers have let go of its devices, which can still answer: a
    /// driver may not let go of a device that is gone, as virtio's waits on it.
    pub(crate) fn power_off(&self, slot: &str) -> Result<()> {
        self.run(&format!("echo 0 > /sys/bus/pci/slots/{slot}/power"))?;
        Ok(())
    }

    /// Writes `bytes` to `path` in the guest, with permissions `mode`, and
    /// makes the directories it needs.
    pub(crate) fn put(&self, path: &str, mode: u32, bytes: &[u8]) -> Result<()> {
        let path = Path::new(path);
        if let Some(dir) = path.parent() {
            self.run(&format!("mkdir -p {}", quote(&dir.to_string_lossy())))?;
        }
        (self.with_timeout(None).write(path, Some(mode), bytes))
            .with_context(|| format!("putting {}", path.display()))
    }

    /// Runs the shell command `command` in the guest, as root, `input` its
    /// input if given, else none, and its output and errors to `output`.
    /// Returns its exit status, 128 and the signal's number if a signal
    /// killed it. It ends with this process, if not before.
    pub(crate) fn exec(
        &self,
        command: &str,
        input: Option<Box<dyn Read + Send>>,
        output: &mut dyn Write,
    ) -> Result<i32> {
        // Both in one, for the order it wrote them in.
        let command = format!("exec 2>&1\n{command}");
        let process = (self.0.start(Start {
            command: ["/bin/sh", "-c", &command].map(str::to_owned).into(),
            stdin: input.is_some(),
            attached: true,
            ..Start::default()
        }))
        .map_err(explain)?;
        let client = self.with_timeout(None);
        if let Some(mut input) = input {
            let mut to = client.input(process)?;
            thread::spawn(move || {
                // The command may end before its input does.
                drop(io::copy(&mut input, &mut to));
                drop(to.close());
            });
        }
        let mut output = Flushed(output);
        match client.follow(process, [0, 0], &mut output, &mut io::sink())? {
            Status::Exited(status) => Ok(status),
            Status::Killed(signal) => Ok(128 + signal),
            Status::Running => bail!("the agent left the command running"),
        }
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

/// Why no command could start.
fn explain(e: ClientError) -> anyhow::Error {
    let lost = matches!(e, ClientError::Lost(_));
    let e = anyhow::Error::from(e);
    if lost {
        e.context("the lab does not answer: if another ohm started it, `ohm down` stops it")
    } else {
        e
    }
}

/// Holds nothing back, as of a line without its end.
struct Flushed<'a>(&'a mut dyn Write);

impl Write for Flushed<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write_all(buf)?;
        self.0.flush()?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
