//! A lab: long-lived guests on Ubuntu, booted from the base disk, one on
//! each of the chip's links, with the chip's server on the link of each
//! one's root port rp0. Link 0's guest, `host`, has Kubernetes; the others
//! have not. `ohm up` boots it and keeps the chip live in it; it runs until
//! `ohm down`.
//!
//! `[lab] devices` has it have several of the chip: a server for each, and in
//! each guest a port for each, `Devices`.
//!
//! A lab's state is in the chip's `target/lab/`, and each other link's
//! guest's in a directory of it named for the link: a guest's disk, a copy
//! of the base, and the host's disk of containerd's images, which last from
//! boot to boot until `ohm lab reset`; what is live in it, in `live/`; its
//! sockets, and the logs of the consoles, the servers and the supervisor.
//! The supervisor is ohm itself, `ohm lab serve`, in a session of its own:
//! it starts the servers, a VMM for each guest and the bridge to the
//! registry; swaps the servers for a new build when `ohm up` asks, on its
//! control socket; and once the guests power off, stops the servers and
//! leaves.

use crate::agent::Agent;
use crate::base::{self, Base};
use crate::peer;
use crate::project::Project;
use crate::ui;
use anyhow::{Context, Result, anyhow, bail, ensure};
use ohm_build::{Chip, Kit};
use std::ffi::OsString;
use std::fmt;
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

/// How long a booting lab's agents have to answer.
const BOOT: Duration = Duration::from_mins(3);

/// How long a lab has to power off before it is killed.
const POWEROFF: Duration = Duration::from_mins(1);

/// How long a server has for its links to listen.
const LISTEN: Duration = Duration::from_secs(10);

/// Of the kernel's command line, where there is a switch. Behind an IOMMU,
/// Linux has a switch send what its devices send each other up to the root
/// complex, by ACS, and then refuses them peer-to-peer DMA. With that off at
/// omega-vmm's downstream ports, which this names, the switch routes it
/// itself. The devices may then be one IOMMU group.
const PEER_TO_PEER: &str = "pci=disable_acs_redir=pci:1234:0e03";

/// The server's options that name what only one can have: the first device's.
const FIRST_ONLY: [&str; 3] = ["--tap", "--net-socket", "--trace"];

/// The socket, in a lab's directory, of the host on the chip's Ethernet,
/// where there are no taps. A server's end is `UPLINK.PID`.
const UPLINK: &str = "uplink.sock";

/// The file, in a lab's directory, that says which `Devices` it booted with.
const DEVICES: &str = "devices";

/// The file beside a guest's disk that says which base it is a copy of.
const DISK_OF: &str = "disk.base";

/// The name of link 0's guest.
pub(crate) const HOST: &str = "host";

/// The chip's lab.
#[derive(Clone)]
pub(crate) struct Lab {
    pub(crate) dir: PathBuf,
    /// The chip's links but link 0, whose guests the lab has too.
    links: Vec<String>,
    pub(crate) devices: Devices,
}

/// The chip's devices in a lab, and where each guest has them: device N on
/// root port rpN, or on port sw0.N of a switch on rp0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Devices {
    count: u8,
    switch: bool,
}

impl Devices {
    fn of(chip: &Chip) -> Self {
        let lab = &chip.resources.lab;
        Self {
            count: lab.devices.unwrap_or(1),
            switch: lab.switch,
        }
    }

    /// The root ports they take, the guest's first.
    const fn root_ports(self) -> u8 {
        if self.switch { 1 } else { self.count }
    }

    /// The VMM's name of device `n`'s port.
    fn port(self, n: u8) -> String {
        if self.switch {
            format!("sw0.{n}")
        } else {
            format!("rp{n}")
        }
    }

    /// The guest's name of each one's hot-plug slot: omega-vmm numbers slots
    /// from 1, in order, a root port's before those of the switch on it. The
    /// lab's disks, which may be functions of the chip's IDs, are in the
    /// slots after them.
    pub(crate) fn slots(self) -> impl Iterator<Item = String> {
        let first = if self.switch { 2 } else { 1 };
        (first..first + self.count).map(|slot| slot.to_string())
    }

    /// The VMM's arguments for their ports, each with the server at the
    /// socket `link` gives for it.
    fn vmm_args(self, link: impl Fn(u8) -> PathBuf) -> Vec<String> {
        let mut args = Vec::new();
        for n in 0..self.root_ports() {
            args.extend(["--root-port".to_owned(), format!("id=rp{n},iommu=on")]);
        }
        if self.switch {
            let switch = format!("id=sw0,bus=rp0,ports={}", self.count);
            args.extend(["--switch".to_owned(), switch]);
        }
        for n in 0..self.count {
            let addr = format!("addr=unix:{},bus={}", link(n).display(), self.port(n));
            args.extend(["--pcie-link".to_owned(), addr]);
        }
        args
    }

    /// The arguments of device `n`'s server: `args`, and if there are others,
    /// which one it is.
    fn server_args(self, n: u8, args: &[OsString]) -> Vec<OsString> {
        if self.count == 1 {
            return args.to_owned();
        }
        let mut given = Vec::new();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let text = arg.to_string_lossy();
            let name = text.split('=').next().unwrap_or_default();
            if n > 0 && FIRST_ONLY.contains(&name) {
                // Its value is the next, unless it has an =.
                if name == text {
                    args.next();
                }
            } else {
                given.push(arg.clone());
            }
        }
        given.push(format!("+device={n}").into());
        given
    }
}

impl fmt::Display for Devices {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = if self.count == 1 { "" } else { "s" };
        let on = if self.switch {
            "behind a switch"
        } else {
            "on root ports"
        };
        write!(f, "{} device{s} {on}", self.count)
    }
}

/// One of a lab's guests: link 0's, `host`, in the lab's directory, or
/// another link's, in the directory named for it.
pub(crate) struct Guest {
    pub(crate) name: String,
    dir: PathBuf,
}

impl Guest {
    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    pub(crate) fn agent(&self) -> Agent {
        Agent::new(&self.path("vsock"))
    }

    fn is_host(&self) -> bool {
        self.name == HOST
    }
}

impl Lab {
    /// The chip's lab, for `ohm up`.
    pub(crate) fn of(chip: &Chip) -> Self {
        Self::new(chip.out().join("lab"), chip)
    }

    /// A lab of `chip`'s in `dir`.
    pub(crate) fn new(dir: PathBuf, chip: &Chip) -> Self {
        let links = chip.manifest.link.keys().cloned().collect();
        Self {
            dir,
            links,
            devices: Devices::of(chip),
        }
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// The lab's guests, link 0's first.
    pub(crate) fn guests(&self) -> Vec<Guest> {
        let host = Guest {
            name: HOST.to_owned(),
            dir: self.dir.clone(),
        };
        let others = (self.links.iter()).map(|link| Guest {
            name: link.clone(),
            dir: self.dir.join(link),
        });
        std::iter::once(host).chain(others).collect()
    }

    /// The guest named `name`.
    pub(crate) fn guest(&self, name: &str) -> Result<Guest> {
        (self.guests().into_iter().find(|g| g.name == name))
            .with_context(|| format!("no guest {name}: the lab has {HOST} and one on each link"))
    }

    /// The log of each device's server.
    pub(crate) fn server_logs(&self) -> Vec<PathBuf> {
        (0..self.devices.count)
            .map(|n| self.server_log(n))
            .collect()
    }

    fn server_log(&self, n: u8) -> PathBuf {
        match n {
            0 => self.path("server.log"),
            n => self.path(&format!("server-{n}.log")),
        }
    }

    /// Fails if the running lab booted with other devices than `[lab]` now
    /// says.
    pub(crate) fn check_devices(&self) -> Result<()> {
        // A lab of an ohm that did not note them has one.
        let now = self.devices.to_string();
        let booted = fs::read_to_string(self.path(DEVICES));
        let booted = booted.unwrap_or_else(|_| {
            let one = Devices {
                count: 1,
                switch: false,
            };
            one.to_string()
        });
        ensure!(
            booted == now,
            "the lab has {booted}, and [lab] says {now}: `ohm down`, and it boots with those"
        );
        Ok(())
    }

    /// Link 0's guest's agent.
    pub(crate) fn agent(&self) -> Agent {
        Agent::new(&self.path("vsock"))
    }

    /// Powers the lab off, if it is running, and kills it if it does not
    /// stop.
    pub(crate) fn down(&self) -> Result<()> {
        let Some(pid) = self.supervisor() else {
            return Ok(());
        };
        for guest in self.guests() {
            // The agent goes with the guest, before it can answer.
            drop(
                guest
                    .agent()
                    .exec("systemctl poweroff", None, &mut io::sink()),
            );
        }
        let deadline = Instant::now() + POWEROFF;
        while self.supervisor().is_some() {
            if Instant::now() > deadline {
                // SAFETY: kill takes no pointers; the supervisor leads its
                // session's process group, which holds the VMMs and the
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

    /// The running lab's guest `name`'s agent.
    pub(crate) fn running(&self, name: &str) -> Result<Agent> {
        ensure!(self.is_running(), "no lab is running: `ohm up` starts one");
        Ok(self.guest(name)?.agent())
    }

    /// The last lines of the lab's logs, for an error.
    fn tail(&self) -> String {
        let mut tail = Vec::new();
        let consoles = self.guests().into_iter().map(|g| g.path("console.log"));
        let logs = std::iter::once(self.path("lab.log")).chain(self.server_logs());
        for path in logs.chain(consoles) {
            let text = fs::read_to_string(&path).unwrap_or_default();
            let lines: Vec<_> = text.lines().collect();
            if !lines.is_empty() {
                let name = path.strip_prefix(&self.dir).unwrap_or(&path);
                tail.push(format!("{}:", name.display()));
                let last = &lines[lines.len().saturating_sub(15)..];
                tail.extend(last.iter().map(|l| (*l).to_owned()));
            }
        }
        tail.join("\n")
    }

    /// Says so if a guest has a disk of another base than `base`, as when
    /// `[lab] setup` has changed: it keeps it, as its user's files are on
    /// it. One of an ohm that did not note it has none of `setup`'s.
    pub(crate) fn check_disks(&self, base: &Base, setup: bool) {
        let stale = self.guests().iter().any(|guest| {
            guest.path("disk.raw").exists()
                && fs::read_to_string(guest.path(DISK_OF)).map_or(setup, |of| of != base.key)
        });
        if stale {
            let what = "the lab's disk as it was set up before: `ohm lab reset` makes a new one";
            ui::status("Keeping", what);
        }
    }

    /// Boots the lab: starts its supervisor, `ohm lab serve`, in a session
    /// of its own, each guest on a new disk of `base`'s unless it has one,
    /// with `programs` in the guests' `/run/ohm` and `program`, with
    /// `args`, each device's server; and waits until each guest's agent
    /// answers.
    pub(crate) fn boot(
        &self,
        project: &Project,
        base: &Base,
        programs: &[PathBuf],
        program: &Path,
        registry: &str,
        args: &[OsString],
    ) -> Result<()> {
        for guest in self.guests() {
            let disk = guest.path("disk.raw");
            if !disk.exists() {
                fs::create_dir_all(&guest.dir)?;
                base::copy_disk(&base.disk, &disk)?;
                fs::write(guest.path(DISK_OF), &base.key)?;
            }
        }
        let ohm = self.path("ohm");
        drop(fs::remove_dir_all(&ohm));
        fs::create_dir_all(&ohm)?;
        for path in programs {
            let name = path.file_name().context("a program's name")?;
            fs::copy(path, ohm.join(name)).with_context(|| path.display().to_string())?;
        }
        base::iso9660(&ohm, "OHM", &self.path("ohm.iso"))?;
        fs::write(self.path(DEVICES), self.devices.to_string())?;
        let mut supervisor = Command::new(std::env::current_exe()?);
        supervisor
            .arg("-C")
            .arg(&project.chip.dir)
            .args((project.chip.config.iter()).flat_map(|c| ["--config", c]))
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
        let deadline = Instant::now() + BOOT;
        for guest in self.guests() {
            let agent = guest.agent();
            while !agent.answers() {
                if !self.is_running() || Instant::now() > deadline {
                    bail!("the lab's {} did not come up:\n{}", guest.name, self.tail());
                }
                thread::sleep(Duration::from_millis(200));
            }
        }
        Ok(())
    }

    /// Asks the supervisor to swap each device's server for a new start of
    /// its program, as built since.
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

/// The socket of the link to `guest` of device `n`'s server of `generation`.
fn link(guest: &Guest, n: u8, generation: u32) -> PathBuf {
    guest.path(&format!("link{n}-{generation}.sock"))
}

/// The servers of a lab's devices, and how to start others.
struct Servers {
    lab: Lab,
    program: PathBuf,
    args: Vec<OsString>,
    /// By device.
    running: Vec<Kill>,
    /// How many times they were swapped.
    generation: u32,
}

impl Servers {
    /// Starts `program`, with `args`, for each of `lab`'s devices.
    fn start(lab: &Lab, program: &Path, args: Vec<OsString>) -> Result<Self> {
        let mut servers = Self {
            lab: lab.clone(),
            program: program.to_owned(),
            args,
            running: Vec::new(),
            generation: 0,
        };
        servers.running = servers.spawn(0)?;
        Ok(servers)
    }

    /// Starts a server for each device, of `generation`.
    fn spawn(&self, generation: u32) -> Result<Vec<Kill>> {
        (0..self.lab.devices.count)
            .map(|n| {
                self.spawn_one(n, generation)
                    .with_context(|| format!("device {n}'s server"))
            })
            .collect()
    }

    /// Starts device `n`'s server, its link to each guest in the guest's
    /// directory, its log after the last one's unless `generation` is the first, and
    /// waits until its links listen.
    fn spawn_one(&self, n: u8, generation: u32) -> Result<Kill> {
        let links: Vec<_> = (self.lab.guests().iter())
            .map(|g| link(g, n, generation))
            .collect();
        // The last one may still write to it.
        let log = (fs::File::options().create(true).append(true)).open(self.lab.server_log(n))?;
        if generation == 0 {
            log.set_len(0)?;
        }
        let mut server = Command::new(&self.program);
        for link in &links {
            drop(fs::remove_file(link));
            server
                .arg("--pcie-link")
                .arg(format!("unix:{}", link.display()));
        }
        let args = self.lab.devices.server_args(n, &self.args);
        let mut server = Kill(
            (server.args(args).stdin(Stdio::null()).stderr(log))
                .spawn()
                .with_context(|| self.program.display().to_string())?,
        );
        let deadline = Instant::now() + LISTEN;
        while !links.iter().all(|l| l.exists()) {
            ensure!(
                server.0.try_wait()?.is_none() && Instant::now() < deadline,
                "its links did not listen"
            );
            thread::sleep(Duration::from_millis(10));
        }
        Ok(server)
    }

    /// The socket of each device's link to each guest.
    fn links(&self) -> Vec<PathBuf> {
        (self.lab.guests().iter())
            .flat_map(|g| (0..self.lab.devices.count).map(|n| link(g, n, self.generation)))
            .collect()
    }

    /// Swaps each device's server for a new start of the program, plugged
    /// into the same port of each guest's VMM once the guest has let go of
    /// the old ones: all of them, so that no guest has two builds at once.
    fn swap(&mut self, omega_vmm: &Path) -> Result<()> {
        let old_links = self.links();
        let generation = self.generation + 1;
        let servers = self.spawn(generation)?;
        let old = std::mem::replace(&mut self.running, servers);
        self.generation = generation;
        let devices = self.lab.devices;
        for guest in self.lab.guests() {
            let api = guest.path("api.sock");
            for (n, slot) in (0..).zip(devices.slots()) {
                // A slot that is off empties at once. Without the agent, the
                // guest hears of it by the slot's button, and takes 5 s.
                drop(guest.agent().power_off(&slot));
                // It is empty already if the old server died; if it is not
                // now, `plug` says so.
                drop(remote(omega_vmm, &api, &["unplug", &devices.port(n)]));
            }
            for n in 0..devices.count {
                let addr = format!("addr=unix:{}", link(&guest, n, generation).display());
                let plug = ["plug", &devices.port(n), "--pcie-link", &addr];
                remote(omega_vmm, &api, &plug)?;
            }
        }
        drop(old);
        for link in old_links {
            drop(fs::remove_file(link));
        }
        Ok(())
    }
}

/// `ohm lab serve`: the lab's supervisor. Starts `program`, the chip's
/// server, for each device, and a VMM for each guest, joins link 0's guest's
/// connections to the registry at `registry`, swaps the servers when asked,
/// and once the guests power off, stops them.
pub(crate) fn serve(
    kit: &Kit,
    project: &Project,
    lab: &Lab,
    program: &Path,
    registry: &str,
    args: &[OsString],
) -> Result<()> {
    let base = base::ensure(kit, &project.chip)?;
    let omega_vmm = kit.toolchain.omega_vmm()?;
    let guests = lab.guests();
    let control = lab.path("control.sock");
    drop(fs::remove_file(&control));
    for guest in &guests {
        for socket in ["vsock", "api.sock"] {
            drop(fs::remove_file(guest.path(socket)));
        }
    }
    let host = &guests[0];
    join_registry(&host.path("vsock"), registry)?;
    let mut vmms = Vec::new();
    let mut args = args.to_owned();
    if project.chip.manifest.ethernet && !args.iter().any(|a| a == "--tap" || a == "--net-socket") {
        let uplink = lab.path(UPLINK);
        peer::serve(&uplink)?;
        args.splice(0..0, ["--net-socket".into(), uplink.into()]);
    }
    let servers = Servers::start(lab, program, args)?;
    // The disks' ports, after the devices'.
    let [disk, programs, images] = [0, 1, 2].map(|n| format!("rp{}", lab.devices.root_ports() + n));
    for guest in &guests {
        let mut cmdline = base::CMDLINE.to_owned();
        if lab.devices.switch {
            cmdline = format!("{cmdline} {PEER_TO_PEER}");
        }
        let mut vmm = Command::new(omega_vmm.join("target/release/omega-vmm"));
        vmm.arg("--kernel")
            .arg(&base.kernel)
            .arg("--initramfs")
            .arg(&base.initrd)
            .args(["--iommu", project.iommu()])
            .args(lab.devices.vmm_args(|n| link(guest, n, 0)))
            .args(["--root-port", &format!("id={disk}")])
            .args(["--root-port", &format!("id={programs}"), "--disk"])
            .arg(format!(
                "path={},bus={disk}",
                guest.path("disk.raw").display()
            ))
            .arg("--disk")
            .arg(format!(
                "path={},readonly=on,bus={programs}",
                lab.path("ohm.iso").display()
            ))
            .arg("--api-socket")
            .arg(guest.path("api.sock"))
            .arg("--vsock")
            .arg(format!("cid=3,socket={}", guest.path("vsock").display()))
            .stdin(Stdio::null())
            .stdout(fs::File::create(guest.path("console.log"))?);
        if guest.is_host() {
            vmm.args(["--cmdline", &cmdline, "--cpus", "4", "--memory", "4G"])
                .args(["--root-port", &format!("id={images}"), "--disk"])
                .arg(format!(
                    "path={},bus={images}",
                    lab.path("images.ext4").display()
                ));
        } else {
            // Kubernetes is the host's alone.
            cmdline += " systemd.mask=k3s.service systemd.mask=ohm-registry.service";
            vmm.args(["--cmdline", &cmdline, "--cpus", "2", "--memory", "2G"]);
        }
        vmms.push(Kill(vmm.spawn().context("omega-vmm")?));
    }
    let servers = Arc::new(Mutex::new(servers));
    let listener = UnixListener::bind(&control).context("the control socket")?;
    let swaps = Arc::clone(&servers);
    thread::spawn(move || answer(&listener, &swaps, &omega_vmm));
    let mut statuses = Vec::new();
    for mut vmm in vmms {
        statuses.push(vmm.0.wait()?);
    }
    let mut servers = servers.lock().unwrap();
    // One whose VMM did not start would wait for it for ever.
    servers.running.clear();
    let links = servers.links();
    drop(servers);
    let mut registry = host.path("vsock").into_os_string();
    registry.push(format!("_{}", ohm_toolchain::REGISTRY_PORT));
    let mut leftovers = vec![control, registry.into(), lab.path("pid")];
    for guest in &guests {
        leftovers.extend([guest.path("vsock"), guest.path("api.sock")]);
    }
    for entry in fs::read_dir(&lab.dir)?.flatten() {
        if entry.file_name().to_string_lossy().starts_with(UPLINK) {
            leftovers.push(entry.path());
        }
    }
    for path in links.into_iter().chain(leftovers) {
        drop(fs::remove_file(path));
    }
    for (guest, status) in guests.iter().zip(statuses) {
        ensure!(status.success(), "{}'s omega-vmm: {status}", guest.name);
    }
    Ok(())
}

/// Answers each request on the control socket, `listener`: `swap`, which
/// swaps `servers`.
fn answer(listener: &UnixListener, servers: &Mutex<Servers>, omega_vmm: &Path) {
    for mut stream in listener.incoming().flatten() {
        let mut request = String::new();
        drop(BufReader::new(&stream).read_line(&mut request));
        let reply = match request.trim_end() {
            "swap" => (servers.lock().unwrap()).swap(omega_vmm),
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

/// `ohm exec`: runs `command` in the running lab's guest `guest`, as root,
/// its input this process's unless that is a terminal.
pub(crate) fn exec(chip: &Chip, guest: &str, command: &str) -> Result<ExitCode> {
    let agent = Lab::of(chip).running(guest)?;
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
    exec(chip, HOST, &format!("kubectl {}", words.join(" ")))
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
            HOST,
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

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: Devices = Devices {
        count: 1,
        switch: false,
    };

    fn vmm_args(devices: Devices) -> String {
        let link = |n| PathBuf::from(format!("/l{n}"));
        devices.vmm_args(link).join(" ")
    }

    #[test]
    fn a_device_is_on_a_root_port() {
        assert_eq!(
            vmm_args(ONE),
            "--root-port id=rp0,iommu=on --pcie-link addr=unix:/l0,bus=rp0"
        );
        assert_eq!(ONE.slots().collect::<Vec<_>>(), ["1"]);
        let two = Devices { count: 2, ..ONE };
        assert_eq!(
            vmm_args(two),
            "--root-port id=rp0,iommu=on --root-port id=rp1,iommu=on \
             --pcie-link addr=unix:/l0,bus=rp0 --pcie-link addr=unix:/l1,bus=rp1"
        );
        assert_eq!(two.slots().collect::<Vec<_>>(), ["1", "2"]);
        assert_eq!(two.root_ports(), 2);
    }

    #[test]
    fn devices_share_a_switch() {
        let two = Devices {
            count: 2,
            switch: true,
        };
        assert_eq!(
            vmm_args(two),
            "--root-port id=rp0,iommu=on --switch id=sw0,bus=rp0,ports=2 \
             --pcie-link addr=unix:/l0,bus=sw0.0 --pcie-link addr=unix:/l1,bus=sw0.1"
        );
        assert_eq!(two.slots().collect::<Vec<_>>(), ["2", "3"]);
        assert_eq!(two.root_ports(), 1);
    }

    #[test]
    fn a_server_is_told_which_device_it_is() {
        let args = ["--tap", "t", "--trace=x", "+a=1"].map(OsString::from);
        assert_eq!(ONE.server_args(0, &args), args);
        let two = Devices { count: 2, ..ONE };
        assert_eq!(
            two.server_args(0, &args),
            ["--tap", "t", "--trace=x", "+a=1", "+device=0"]
        );
        assert_eq!(two.server_args(1, &args), ["+a=1", "+device=1"]);
    }
}
