//! A lab: a long-lived guest on Ubuntu with Kubernetes, booted from the
//! base disk, with the chip's server on the link of its root port rp0. `ohm
//! up` boots it and keeps the chip live in it; it runs until `ohm down`.
//!
//! A lab's state is in the chip's `target/lab/`: its disk, a copy of the
//! base, and containerd's disk of images, which last from boot to boot until
//! `ohm lab reset`; what is live in it, in `live/`; its sockets, and the
//! logs of its console, its server and its supervisor. The supervisor is
//! ohm itself, `ohm lab serve`, in a session of its own: it starts the
//! server, omega-vmm and the bridge to the registry; swaps the server for a
//! new build when `ohm up` asks, on its control socket; and once the guest
//! powers off, stops the server and leaves.

use crate::agent::Agent;
use crate::base::{self, Base};
use crate::project::Project;
use crate::ui;
use anyhow::{Context, Result, anyhow, bail, ensure};
use ohm_build::{Chip, Kit};
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, BufReader, IsTerminal, Read, Seek, SeekFrom, Write};
use std::net::{Shutdown, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// How long a booting lab's agent has to answer.
const BOOT: Duration = Duration::from_mins(3);

/// How long a lab has to power off before it is killed.
const POWEROFF: Duration = Duration::from_mins(1);

/// How long a server has for its link to listen.
const LISTEN: Duration = Duration::from_secs(10);

/// The guest's name of rp0's hot-plug slot, where the chip is: omega-vmm
/// numbers its root ports' slots from 1, in order. The lab's disks, which
/// may be functions of the chip's IDs, are in the slots after it.
pub(crate) const SLOT: &str = "1";

/// The chip's lab, in `target/lab/`.
#[derive(Clone)]
pub(crate) struct Lab {
    pub(crate) dir: PathBuf,
}

impl Lab {
    /// The chip's lab, for `ohm up`.
    pub(crate) fn of(chip: &Chip) -> Self {
        Self::at(chip.out().join("lab"))
    }

    /// The lab in `dir`.
    pub(crate) const fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    pub(crate) fn agent(&self) -> Agent {
        Agent::new(&self.path("vsock"))
    }

    /// Powers the lab off, if it is running, and kills it if it does not
    /// stop.
    pub(crate) fn down(&self) -> Result<()> {
        let Some(pid) = self.supervisor() else {
            return Ok(());
        };
        // The agent goes with the guest, before it can answer.
        drop(
            self.agent()
                .exec("systemctl poweroff", None, &mut io::sink()),
        );
        let deadline = Instant::now() + POWEROFF;
        while self.supervisor().is_some() {
            if Instant::now() > deadline {
                // SAFETY: kill takes no pointers; the supervisor leads its
                // session's process group, which holds omega-vmm and the
                // server.
                unsafe { libc::kill(-pid, libc::SIGKILL) };
                drop(fs::remove_file(self.path("pid")));
                bail!("the lab did not power off: it was killed");
            }
            thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    /// The supervisor's process, if it is running.
    fn supervisor(&self) -> Option<libc::pid_t> {
        let pid = fs::read_to_string(self.path("pid"))
            .ok()?
            .trim()
            .parse()
            .ok()?;
        // SAFETY: kill with no signal only checks that the process is there.
        (unsafe { libc::kill(pid, 0) } == 0).then_some(pid)
    }

    /// Whether the lab is running.
    pub(crate) fn is_running(&self) -> bool {
        self.supervisor().is_some()
    }

    /// The running lab's agent.
    pub(crate) fn running(&self) -> Result<Agent> {
        ensure!(self.is_running(), "no lab is running: `ohm up` starts one");
        Ok(self.agent())
    }

    /// The last lines of the lab's logs, for an error.
    fn tail(&self) -> String {
        let mut tail = Vec::new();
        for name in ["lab.log", "server.log", "console.log"] {
            let text = fs::read_to_string(self.path(name)).unwrap_or_default();
            let lines: Vec<_> = text.lines().collect();
            if !lines.is_empty() {
                tail.push(format!("{name}:"));
                let last = &lines[lines.len().saturating_sub(15)..];
                tail.extend(last.iter().map(|l| (*l).to_owned()));
            }
        }
        tail.join("\n")
    }

    /// Boots the lab: starts its supervisor, `ohm lab serve`, in a session
    /// of its own, on a new disk of `base`'s unless it has one, with
    /// `programs` in the guest's `/run/ohm` and `program`, with `args`, the
    /// chip's server; and waits until the guest's agent answers.
    pub(crate) fn boot(
        &self,
        project: &Project,
        base: &Base,
        programs: &[PathBuf],
        program: &Path,
        registry: &str,
        args: &[OsString],
    ) -> Result<()> {
        let disk = self.path("disk.raw");
        if !disk.exists() {
            base::copy_disk(&base.disk, &disk)?;
        }
        let ohm = self.path("ohm");
        drop(fs::remove_dir_all(&ohm));
        fs::create_dir_all(&ohm)?;
        for path in programs {
            let name = path.file_name().context("a program's name")?;
            fs::copy(path, ohm.join(name)).with_context(|| path.display().to_string())?;
        }
        base::iso9660(&ohm, "OHM", &self.path("ohm.iso"))?;
        let mut supervisor = Command::new(std::env::current_exe()?);
        supervisor
            .arg("-C")
            .arg(&project.chip.dir)
            .args(["lab", "serve", "--lab"])
            .arg(&self.dir)
            .args(["--registry", registry, "--server"])
            .arg(program)
            .arg("--")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(self.path("lab.log"))?);
        let new_session = || {
            // SAFETY: setsid takes no pointers, and is async-signal-safe.
            if unsafe { libc::setsid() } < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        };
        // SAFETY: what runs after the fork, `new_session`, only calls setsid.
        unsafe { supervisor.pre_exec(new_session) };
        let supervisor = supervisor.spawn().context("ohm lab serve")?;
        fs::write(self.path("pid"), supervisor.id().to_string())?;
        let agent = self.agent();
        let deadline = Instant::now() + BOOT;
        while !agent.answers() {
            if !self.is_running() || Instant::now() > deadline {
                bail!("the lab did not come up:\n{}", self.tail());
            }
            thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }

    /// Asks the supervisor to swap the chip's server for a new start of its
    /// program, as built since.
    pub(crate) fn swap(&self) -> Result<()> {
        let mut control =
            UnixStream::connect(self.path("control.sock")).context("the lab's supervisor")?;
        control.write_all(b"swap\n")?;
        let mut reply = String::new();
        BufReader::new(control).read_line(&mut reply)?;
        match reply.trim_end() {
            "ok" => Ok(()),
            "" => bail!("the lab's supervisor did not answer"),
            why => bail!("{why}"),
        }
    }
}

/// The chip's server in a lab, and how to start another.
struct Slot {
    program: PathBuf,
    args: Vec<OsString>,
    log: PathBuf,
    server: Kill,
    link: PathBuf,
    generation: u32,
}

impl Slot {
    /// Starts the server, its link at `link`, its log after `log`'s, unless
    /// `generation` is the first, and waits until its link listens.
    fn start(
        program: &Path,
        args: &[OsString],
        log: &Path,
        link: &Path,
        generation: u32,
    ) -> Result<Kill> {
        drop(fs::remove_file(link));
        let log = (fs::File::options().create(true).write(true))
            .append(generation > 0)
            .truncate(generation == 0)
            .open(log)?;
        let mut server = Kill(
            Command::new(program)
                .arg("--pcie-link")
                .arg(format!("unix:{}", link.display()))
                .args(args)
                .stdin(Stdio::null())
                .stderr(log)
                .spawn()
                .with_context(|| program.display().to_string())?,
        );
        let deadline = Instant::now() + LISTEN;
        while !link.exists() {
            ensure!(
                server.0.try_wait()?.is_none() && Instant::now() < deadline,
                "the server's link did not listen"
            );
            thread::sleep(Duration::from_millis(10));
        }
        Ok(server)
    }

    /// Swaps the server for a new start of its program, plugged into root
    /// port rp0 of the VMM whose API is at `api`, once the guest's agent,
    /// at `vsock`, has removed the chip's devices in the old.
    fn swap(&mut self, omega_vmm: &Path, api: &Path, vsock: &Path) -> Result<()> {
        let generation = self.generation + 1;
        let link = self.link.with_file_name(format!("link-{generation}.sock"));
        let server = Self::start(&self.program, &self.args, &self.log, &link, generation)?;
        // Without the agent, a driver that lets go of a device gone still
        // lets go.
        drop(Agent::new(vsock).unplug(Some(SLOT)));
        let addr = format!("addr=unix:{}", link.display());
        remote(omega_vmm, api, &["plug", "rp0", "--pcie-link", &addr])?;
        drop(fs::remove_file(&self.link));
        self.server = server;
        self.link = link;
        self.generation = generation;
        Ok(())
    }
}

/// `ohm lab serve`: the lab's supervisor. Starts `program`, the chip's
/// server, and omega-vmm, joins the guest's connections to the registry
/// at `registry`, swaps the server when asked, and once the guest powers
/// off, stops the server.
pub(crate) fn serve(
    kit: &Kit,
    project: &Project,
    lab: &Lab,
    program: &Path,
    registry: &str,
    args: &[OsString],
) -> Result<()> {
    let base = base::ensure(kit)?;
    let omega_vmm = kit.toolchain.omega_vmm()?;
    let vsock = lab.path("vsock");
    let api = lab.path("api.sock");
    let control = lab.path("control.sock");
    for socket in [&vsock, &api, &control] {
        drop(fs::remove_file(socket));
    }
    let link = lab.path("link-0.sock");
    let log = lab.path("server.log");
    let slot = Arc::new(Mutex::new(Slot {
        server: Slot::start(program, args, &log, &link, 0)?,
        program: program.to_owned(),
        args: args.to_owned(),
        log,
        link: link.clone(),
        generation: 0,
    }));
    join_registry(&vsock, registry)?;
    let listener = UnixListener::bind(&control).context("the control socket")?;
    let swaps = (
        Arc::clone(&slot),
        omega_vmm.clone(),
        api.clone(),
        vsock.clone(),
    );
    thread::spawn(move || answer(&listener, &swaps.0, &swaps.1, &swaps.2, &swaps.3));
    let status = Command::new(omega_vmm.join("target/release/omega-vmm"))
        .arg("--kernel")
        .arg(&base.kernel)
        .arg("--initramfs")
        .arg(&base.initrd)
        .args(["--cmdline", base::CMDLINE, "--cpus", "4", "--memory", "4G"])
        .args(["--iommu", project.iommu(), "--root-port", "id=rp0,iommu=on"])
        .arg("--pcie-link")
        .arg(format!("addr=unix:{},bus=rp0", link.display()))
        .args(["--root-port", "id=rp1", "--root-port", "id=rp2"])
        .args(["--root-port", "id=rp3", "--disk"])
        .arg(format!("path={},bus=rp1", lab.path("disk.raw").display()))
        .arg("--disk")
        .arg(format!(
            "path={},readonly=on,bus=rp2",
            lab.path("ohm.iso").display()
        ))
        .arg("--disk")
        .arg(format!(
            "path={},bus=rp3",
            lab.path("images.ext4").display()
        ))
        .arg("--api-socket")
        .arg(&api)
        .arg("--vsock")
        .arg(format!("cid=3,socket={}", vsock.display()))
        .stdin(Stdio::null())
        .stdout(fs::File::create(lab.path("console.log"))?)
        .status()
        .context("omega-vmm")?;
    let link = {
        let slot = slot.lock().unwrap();
        slot.link.clone()
    };
    drop(slot);
    let mut registry = vsock.as_os_str().to_owned();
    registry.push(format!("_{}", ohm_toolchain::REGISTRY_PORT));
    for path in [link, vsock, api, control, registry.into(), lab.path("pid")] {
        drop(fs::remove_file(path));
    }
    ensure!(status.success(), "omega-vmm: {status}");
    Ok(())
}

/// Answers each request on the control socket, `listener`: `swap`, which
/// swaps `slot`'s server in the VMM whose API is at `api`.
fn answer(listener: &UnixListener, slot: &Mutex<Slot>, omega_vmm: &Path, api: &Path, vsock: &Path) {
    for mut stream in listener.incoming().flatten() {
        let mut request = String::new();
        drop(BufReader::new(&stream).read_line(&mut request));
        let reply = match request.trim_end() {
            "swap" => (slot.lock().unwrap()).swap(omega_vmm, api, vsock),
            other => Err(anyhow!("no request {other:?}")),
        };
        let reply = reply.map_or_else(|e| format!("{e:#}"), |()| "ok".to_owned());
        drop(writeln!(stream, "{}", reply.replace('\n', "; ")));
    }
}

/// Runs `omega-remote`, of `omega_vmm`, on the VMM whose API is at `api`.
pub(crate) fn remote(omega_vmm: &Path, api: &Path, args: &[&str]) -> Result<()> {
    let program = omega_vmm.join("target/release/omega-remote");
    ohm_cache::run(
        Command::new(program)
            .arg("--api-socket")
            .arg(api)
            .args(args)
            .stdin(Stdio::null()),
    )?;
    Ok(())
}

/// A child process, killed when dropped.
struct Kill(Child);

impl Drop for Kill {
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

/// Joins each connection the guest makes to its vsock's port
/// `REGISTRY_PORT`, which omega-vmm makes to `<vsock>_<port>`, to the
/// registry at `addr`, as `ohm-guest registry` asks.
fn join_registry(vsock: &Path, addr: &str) -> Result<()> {
    let mut path = vsock.as_os_str().to_owned();
    path.push(format!("_{}", ohm_toolchain::REGISTRY_PORT));
    drop(fs::remove_file(&path));
    let listener = UnixListener::bind(&path).context("the registry's vsock port")?;
    let addr = addr.to_owned();
    thread::spawn(move || {
        for guest in listener.incoming().flatten() {
            let Ok(registry) = TcpStream::connect(&addr) else {
                continue;
            };
            thread::spawn(move || {
                // Once either way ends, so does the other.
                let close = || {
                    drop(guest.shutdown(Shutdown::Both));
                    drop(registry.shutdown(Shutdown::Both));
                };
                thread::scope(|s| {
                    s.spawn(|| {
                        drop(io::copy(&mut &guest, &mut &registry));
                        close();
                    });
                    drop(io::copy(&mut &registry, &mut &guest));
                    close();
                });
            });
        }
    });
    Ok(())
}

/// `ohm down`: powers the lab off, and kills it if it does not.
pub(crate) fn down(chip: &Chip) -> Result<()> {
    let lab = Lab::of(chip);
    if lab.supervisor().is_none() {
        ui::status("Stopped", "no lab was running");
        return Ok(());
    }
    ui::status("Stopping", &format!("{}'s lab", chip.name));
    lab.down()
}

/// `ohm lab reset`: stops the lab, and throws away its disks.
pub(crate) fn reset(chip: &Chip) -> Result<()> {
    down(chip)?;
    let lab = Lab::of(chip);
    if lab.dir.exists() {
        fs::remove_dir_all(&lab.dir)?;
    }
    Ok(())
}

/// `ohm exec`: runs `command` in the running lab, as root, its input this
/// process's unless that is a terminal.
pub(crate) fn exec(chip: &Chip, command: &str) -> Result<ExitCode> {
    let agent = Lab::of(chip).running()?;
    let input: Option<Box<dyn Read + Send>> = if io::stdin().is_terminal() {
        None
    } else {
        Some(Box::new(io::stdin()))
    };
    let status = agent.exec(command, input, &mut io::stdout())?;
    Ok(ExitCode::from(u8::try_from(status).unwrap_or(1)))
}

/// `ohm kubectl`: kubectl in the running lab, with `args`.
pub(crate) fn kubectl(chip: &Chip, args: &[String]) -> Result<ExitCode> {
    let words: Vec<String> = args.iter().map(|a| quote(a)).collect();
    exec(chip, &format!("kubectl {}", words.join(" ")))
}

/// `ohm logs`: why resource `pod` failed, if it is a resource that did,
/// else the logs of `pod`, or with none named the lab's console; as they
/// are written, if `follow`.
pub(crate) fn logs(chip: &Chip, pod: Option<&str>, follow: bool) -> Result<ExitCode> {
    let lab = Lab::of(chip);
    // A resource's errors, or a check's output.
    let named = pod.and_then(|p| {
        [
            lab.path(&format!("log/{p}.log")),
            chip.out().join("test").join(p).join("output.log"),
        ]
        .into_iter()
        .find(|l| l.is_file())
    });
    if let Some(log) = named {
        io::copy(&mut fs::File::open(log)?, &mut io::stdout())?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(pod) = pod {
        let follow = if follow { " --follow" } else { "" };
        return exec(
            chip,
            &format!(
                "kubectl logs {} --all-containers --prefix{follow}",
                quote(pod)
            ),
        );
    }
    let path = lab.path("console.log");
    let mut console = fs::File::open(&path).with_context(|| path.display().to_string())?;
    let mut out = io::stdout();
    io::copy(&mut console, &mut out)?;
    while follow && lab.supervisor().is_some() {
        thread::sleep(Duration::from_millis(200));
        let at = console.stream_position()?;
        if fs::metadata(&path)?.len() < at {
            console.seek(SeekFrom::Start(0))?;
        }
        io::copy(&mut console, &mut out)?;
        out.flush()?;
    }
    Ok(ExitCode::SUCCESS)
}

/// `word`, quoted for the shell unless it needs no quotes.
pub(crate) fn quote(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./=:,@%+".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}
