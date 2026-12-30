//! What a test runs on the host: chips' servers, and omega-vmm with a guest
//! that the test asks through `guest-agent`.

use anyhow::{Context, Result, bail, ensure};
use guest_client::{Client, ClientError, Start, Status};
use ohm_toolchain::Toolchain;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// For the guest to boot, to answer, or to power off.
const PATIENCE: Duration = Duration::from_mins(2);
/// For an agent to answer that may not be up.
const HELLO: Duration = Duration::from_secs(1);
/// Between looks at what cannot be waited for.
const TICK: Duration = Duration::from_millis(100);

/// `iommu.strict=1`, as omega-vmm's own guests have it.
const CMDLINE: &str = "console=ttyS0 panic=-1 iommu.strict=1 run=guest-agent";

/// A test's servers and files: logs in a directory of its own, sockets in a
/// temporary one.
pub(crate) struct Rig {
    omega_vmm: PathBuf,
    /// Where the logs go.
    out: PathBuf,
    /// Thrown away with the rig.
    tmp: PathBuf,
    /// By name.
    servers: Vec<(String, Kill)>,
}

impl Rig {
    /// One of the `toolchain`'s omega-vmm, logging to `out`.
    pub(crate) fn new(toolchain: &Toolchain, out: &Path) -> Result<Self> {
        fs::create_dir_all(out)?;
        let name = out.file_name().context("a log directory")?;
        let name = format!("ohm-{}.{}", name.display(), std::process::id());
        let tmp = std::env::temp_dir().join(name);
        fs::create_dir_all(&tmp)?;
        Ok(Self {
            omega_vmm: toolchain.omega_vmm()?,
            out: out.to_owned(),
            tmp,
            servers: Vec::new(),
        })
    }

    /// The address of a link on a Unix socket, `name`.
    pub(crate) fn link(&self, name: &str) -> String {
        format!("unix:{}", self.tmp.join(name).display())
    }

    /// Starts `program`, a chip's server, with its link at `link`, logging
    /// to NAME.log.
    pub(crate) fn serve(
        &mut self,
        name: &str,
        program: &Path,
        link: &str,
        args: &[&str],
    ) -> Result<()> {
        let log = File::create(self.out.join(format!("{name}.log")))?;
        let child = Command::new(program)
            .args(["--pcie-link", link])
            .args(args)
            .stdin(Stdio::null())
            .stderr(log)
            .spawn()
            .with_context(|| program.display().to_string())?;
        self.servers.push((name.to_owned(), Kill(child)));
        Ok(())
    }

    /// Kills server `name`.
    pub(crate) fn kill(&mut self, name: &str) {
        self.servers.retain(|(n, _)| n != name);
    }

    /// Boots omega-vmm's guest image, with `overlay` over it, and
    /// omega-vmm's `args`, separated by spaces. Its console goes to
    /// console.log.
    pub(crate) fn boot(&self, overlay: &Path, args: &str) -> Result<Guest> {
        let build = self.omega_vmm.join("build");
        let (vsock, api) = (self.tmp.join("vsock"), self.tmp.join("api"));
        let console = self.out.join("console.log");
        let mut vmm = Command::new(self.omega_vmm.join("target/release/omega-vmm"));
        vmm.arg("--kernel")
            .arg(build.join("vmlinuz"))
            .arg("--initramfs")
            .arg(build.join("guest.cpio"))
            .arg("--initramfs")
            .arg(overlay)
            .args(["--cmdline", CMDLINE, "--no-reboot", "--vsock"])
            .arg(format!("cid=3,socket={}", vsock.display()))
            .arg("--api-socket")
            .arg(&api)
            .args(args.split_whitespace())
            .stdin(Stdio::null())
            .stdout(File::create(&console)?);
        let mut vmm = Kill(vmm.spawn().context("omega-vmm")?);

        let mut agent = Client::new(&vsock);
        agent.set_patience(Some(HELLO));
        let deadline = Instant::now() + PATIENCE;
        while agent.boot_id().is_err() {
            if let Some(status) = vmm.0.try_wait()? {
                bail!("omega-vmm: {status}: see {}", console.display());
            }
            ensure!(
                Instant::now() < deadline,
                "the guest did not come up: see {}",
                console.display()
            );
            thread::sleep(TICK);
        }
        agent.set_patience(Some(PATIENCE));
        Ok(Guest {
            vmm,
            agent,
            api,
            remote: self.omega_vmm.join("target/release/omega-remote"),
        })
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.servers.clear();
        drop(fs::remove_dir_all(&self.tmp));
        eprintln!("logs: {}", self.out.display());
    }
}

/// A guest that is up, and the VMM that runs it.
pub(crate) struct Guest {
    vmm: Kill,
    agent: Client,
    api: PathBuf,
    /// `omega-remote`.
    remote: PathBuf,
}

impl Guest {
    /// The text of the file `path`, without surrounding blanks.
    pub(crate) fn read(&self, path: &str) -> Result<String> {
        let text = self.agent.read(path.as_ref())?;
        Ok(String::from_utf8_lossy(&text).trim().to_owned())
    }

    pub(crate) fn write(&self, path: &str, text: &str) -> Result<()> {
        Ok(self.agent.write(path.as_ref(), None, text.as_bytes())?)
    }

    /// The names in directory `path`, sorted; none if it is not there.
    pub(crate) fn names(&self, path: &str) -> Result<Vec<String>> {
        match self.agent.list(path.as_ref()) {
            Err(ClientError::Refused(_)) => Ok(Vec::new()),
            names => Ok(names?),
        }
    }

    /// The name of what the link `path` is to.
    pub(crate) fn link(&self, path: &str) -> Result<String> {
        let target = self.agent.resolve(path.as_ref())?;
        let name = target.file_name().context("a link to a name")?;
        Ok(name.to_string_lossy().into_owned())
    }

    /// Runs `command`, its words separated by spaces, its output this
    /// process's.
    pub(crate) fn run(&self, command: &str) -> Result<()> {
        let process = self.agent.start(Start {
            command: command.split_whitespace().map(str::to_owned).collect(),
            attached: true,
            ..Start::default()
        })?;
        let (mut out, mut err) = (io::stdout(), io::stderr());
        let status = self.agent.follow(process, [0, 0], &mut out, &mut err)?;
        ensure!(status == Status::Exited(0), "{command}: {status:?}");
        Ok(())
    }

    /// Runs `omega-remote` with `args`, separated by spaces, on its VMM.
    pub(crate) fn remote(&self, args: &str) -> Result<()> {
        let mut remote = Command::new(&self.remote);
        remote.arg("--api-socket").arg(&self.api);
        let status = remote.args(args.split_whitespace()).status()?;
        ensure!(status.success(), "omega-remote {args}: {status}");
        Ok(())
    }

    /// Powers the guest off, and waits for its VMM to exit.
    pub(crate) fn power_off(mut self) -> Result<()> {
        let off = self.agent.start(Start {
            command: ["poweroff", "-f"].map(str::to_owned).into(),
            ..Start::default()
        });
        // The guest may be gone before it could answer.
        if let Err(e @ ClientError::Refused(_)) = off {
            return Err(e.into());
        }
        let deadline = Instant::now() + PATIENCE;
        while Instant::now() < deadline {
            if let Some(status) = self.vmm.0.try_wait()? {
                ensure!(status.success(), "omega-vmm: {status}");
                return Ok(());
            }
            thread::sleep(TICK);
        }
        bail!("the guest did not power off")
    }
}

/// A child process, killed when dropped.
struct Kill(Child);

impl Drop for Kill {
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}
