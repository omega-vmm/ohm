//! `ohm dev`: a guest with the chip plugged in, which is plugged in again,
//! rebuilt, each time its sources change.
//!
//! The chip's server listens on a socket a link, and each guest's VMM
//! connects to it on root port rp0. A change to the chip's packages
//! rebuilds the server in the background; if it builds, the new server is
//! plugged into each guest's slot in place of the old, through omega-vmm's
//! API, as if the card were swapped: the guest sees the link retrain, and
//! its driver lets go of the old device and binds to the new. A build that
//! fails leaves the last one in.
//!
//! The chip's driver, if it names one, is watched too, and rebuilt when it
//! or the chip changes. Each new build of its module goes to each guest
//! over vsock, to `chip-guest dev`, which loads it in place of the last.
//! Before a swap, that agent also removes the old device while it can
//! still answer, for drivers, as virtio's, that wait on a device gone.
//!
//! The terminal is the first guest's console, but for Ctrl-A and a key,
//! which ask ohm to rebuild now, run the chip's tests or quit.

use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant, SystemTime};

use crate::console::{self, Key};
use crate::{Ctx, Kit, Server, make, status};
use chip_build::Fetch;

/// How often the sources are looked at.
const POLL: Duration = Duration::from_millis(250);

/// The guest's vsock port of `chip-guest dev`.
const AGENT: u32 = 5000;

pub(crate) fn run(
    kit: &Kit,
    ctx: &Ctx,
    options: &Server,
    trace: bool,
    args: &[String],
) -> Result<()> {
    make(kit, &["fetch-cad", "venv", "vmm", "guest"])?;
    let program = ctx.server(kit)?;
    let mut server_args: Vec<OsString> = ctx.tap(options).into_iter().map(Into::into).collect();
    if trace {
        server_args.extend(["--trace".into(), ctx.out.join("trace.vcd").into()]);
    }
    server_args.extend(args.iter().map(Into::into));
    let links: Vec<String> = ctx.links().into_iter().map(str::to_owned).collect();
    let pid = std::process::id();
    let socket = |l: &String, what: &str| {
        std::env::temp_dir().join(format!("{}-{l}-{pid}-{what}.sock", ctx.chip.name))
    };
    let apis: Vec<PathBuf> = links.iter().map(|l| socket(l, "api")).collect();
    let vsocks: Vec<PathBuf> = links.iter().map(|l| socket(l, "vsock")).collect();
    let driver = (ctx.chip.manifest.driver.as_ref())
        .map(|d| Driver::new(&ctx.chip.dir.join(d), kit))
        .transpose()?;

    let first = Served::start(ctx, &program, &links, 0, &server_args)?;
    let mut guests = Vec::new();
    let ends = first.sockets.iter().zip(&apis).zip(&vsocks);
    for (link, ((socket, api), vsock)) in links.iter().zip(ends).skip(1) {
        let console = ctx.out.join(format!("{link}-console.log"));
        let mut vm = vmm(kit, ctx, socket, api, vsock);
        vm.arg("--serial")
            .arg(format!("file={}", console.display()))
            .stdin(Stdio::null());
        guests.push(Process::spawn(&mut vm).context("omega-vmm")?);
        eprintln!("{link}'s guest: console in {}", console.display());
    }
    let mut vm = vmm(kit, ctx, &first.sockets[0], &apis[0], &vsocks[0]);
    vm.stdin(Stdio::piped()).stdout(Stdio::piped());
    let raw = console::Raw::new().context("the terminal")?;
    let mut guest = Process::spawn(&mut vm).context("omega-vmm")?;
    let (key, keys) = mpsc::channel();
    console::input(guest.0.stdin.take().context("the guest's stdin")?, key);
    console::output(guest.0.stdout.take().context("the guest's stdout")?);
    say(console::HELP);
    let served = Mutex::new(Some(first));
    let stop = AtomicBool::new(false);
    let quit = AtomicBool::new(false);
    let watcher = Watcher {
        kit: kit.clone(),
        ctx,
        program,
        links,
        apis: apis.clone(),
        vsocks: vsocks.clone(),
        driver,
        args: server_args,
        served: &served,
        stop: &stop,
        quit: &quit,
        keys,
        guest: guest.0.id(),
    };
    let vm = std::thread::scope(|scope| {
        let watching = scope.spawn(move || watcher.run());
        let vm = guest.0.wait();
        stop.store(true, Ordering::Relaxed);
        if let Err(e) = watching.join().unwrap_or_else(|_| Ok(())) {
            eprintln!("ohm: {e:#}");
        }
        vm
    });
    drop(raw);
    drop(guests);
    drop(served);
    for socket in apis.iter().chain(&vsocks) {
        drop(std::fs::remove_file(socket));
    }
    if trace {
        eprintln!("waveform: {}", ctx.out.join("trace.vcd").display());
    }
    ensure!(
        vm?.success() || quit.load(Ordering::Relaxed),
        "omega-vmm failed"
    );
    Ok(())
}

/// omega-vmm with its guest image, the chips' over it, its API on `api`,
/// its vsock on `vsock`, and the chip's link on `socket`, in root port rp0.
fn vmm(kit: &Kit, ctx: &Ctx, socket: &Path, api: &Path, vsock: &Path) -> Command {
    let omega = kit.omega_vmm();
    let build = omega.join("build");
    let mut vm = Command::new(omega.join("target/release/omega-vmm"));
    vm.arg("--kernel")
        .arg(build.join("vmlinuz"))
        .arg("--initramfs")
        .arg(build.join("guest.cpio"))
        .arg("--initramfs")
        .arg(kit.root.join("build/chips.cpio"))
        .arg("--api-socket")
        .arg(api)
        .arg("--vsock")
        .arg(format!("cid=3,socket={}", vsock.display()))
        .args([
            "--iommu",
            ctx.iommu(),
            "--root-port",
            "id=rp0,iommu=on",
            "--pcie-link",
        ])
        .arg(format!("addr=unix:{},bus=rp0", socket.display()));
    vm
}

/// A process `ohm dev` started, killed when dropped or when the thread
/// that started it ends, as when ohm does.
struct Process(Child);

impl Process {
    fn spawn(command: &mut Command) -> std::io::Result<Self> {
        let die_with_ohm = || {
            // SAFETY: prctl takes no pointers, and is async-signal-safe.
            if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) } < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        };
        // SAFETY: what runs after the fork, `die_with_ohm`, only calls prctl.
        let child = unsafe { command.pre_exec(die_with_ohm) }.spawn()?;
        Ok(Self(child))
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

/// The chip's server, and the socket of each of its links, removed when
/// it is dropped.
struct Served {
    _process: Process,
    sockets: Vec<PathBuf>,
}

impl Drop for Served {
    fn drop(&mut self) {
        for socket in &self.sockets {
            drop(std::fs::remove_file(socket));
        }
    }
}

impl Served {
    /// Starts `program`, the `generation`th server of the chip, with a
    /// link at a socket each of `links`, logging to `server.log` after
    /// those before it.
    fn start(
        ctx: &Ctx,
        program: &Path,
        links: &[String],
        generation: u32,
        args: &[OsString],
    ) -> Result<Self> {
        let pid = std::process::id();
        let sockets: Vec<_> = (links.iter())
            .map(|l| {
                let name = format!("{}-{l}-{pid}-{generation}.sock", ctx.chip.name);
                std::env::temp_dir().join(name)
            })
            .collect();
        let log = ctx.out.join("server.log");
        let mut server = Command::new(program);
        for socket in &sockets {
            server
                .arg("--pcie-link")
                .arg(format!("unix:{}", socket.display()));
        }
        server.args(args).stdin(Stdio::null()).stderr(
            std::fs::File::options()
                .create(true)
                .append(generation > 0)
                .truncate(generation == 0)
                .write(true)
                .open(&log)?,
        );
        let mut process =
            Process::spawn(&mut server).with_context(|| program.display().to_string())?;
        if generation == 0 {
            eprintln!("{} logging to {}", ctx.chip.name, log.display());
        }
        // Its links listen before the VMMs connect.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !sockets.iter().all(|s| s.exists()) {
            if process.0.try_wait()?.is_some() || Instant::now() > deadline {
                let text = std::fs::read_to_string(&log).unwrap_or_default();
                let why = text.lines().last().unwrap_or("its links did not listen");
                anyhow::bail!("{}: {why}", ctx.chip.name);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(Self {
            _process: process,
            sockets,
        })
    }
}

/// Watches the chip's packages and driver, and plugs in each build of the
/// chip and loads each of the driver.
struct Watcher<'a> {
    kit: Kit,
    ctx: &'a Ctx,
    program: PathBuf,
    links: Vec<String>,
    apis: Vec<PathBuf>,
    vsocks: Vec<PathBuf>,
    driver: Option<Driver>,
    args: Vec<OsString>,
    served: &'a Mutex<Option<Served>>,
    stop: &'a AtomicBool,
    /// The user quit: the guest was killed.
    quit: &'a AtomicBool,
    /// What the user asks of ohm on the console.
    keys: Receiver<Key>,
    /// The process of the guest on the console.
    guest: u32,
}

impl Watcher<'_> {
    fn run(&self) -> Result<()> {
        let mut seen = self.snapshot()?;
        let mut loaded = (self.driver.as_ref()).and_then(|d| std::fs::read(d.module()).ok());
        let mut generation = 0;
        while !self.stop.load(Ordering::Relaxed) {
            let key = self.keys.recv_timeout(POLL).ok();
            match key {
                Some(Key::Quit) => {
                    say("quitting");
                    self.quit.store(true, Ordering::Relaxed);
                    // SAFETY: kill takes no pointers; the guest is a child
                    // not yet waited for, so its pid is still its.
                    unsafe { libc::kill(self.guest.cast_signed(), libc::SIGKILL) };
                    break;
                }
                Some(Key::Test) => {
                    self.test();
                    continue;
                }
                Some(Key::Rebuild) | None => {}
            }
            let forced = key == Some(Key::Rebuild);
            let now = self.snapshot()?;
            let changed = changes(&seen, &now);
            match changed.first() {
                None if !forced => continue,
                None => say("↻ rebuilding"),
                Some(first) => {
                    // Let an editor finish writing.
                    std::thread::sleep(POLL);
                    let name = (first.strip_prefix(&self.ctx.chip.dir))
                        .or_else(|_| first.strip_prefix(&self.kit.root))
                        .unwrap_or(first);
                    say(&format!("↻ {} changed: rebuilding", name.display()));
                }
            }
            seen = self.snapshot()?;
            let start = Instant::now();
            let mut done = Vec::new();
            let driver = self.driver.as_ref();
            if forced
                || changed
                    .iter()
                    .any(|p| driver.is_none_or(|d| !p.starts_with(&d.dir)))
            {
                match self.build() {
                    Err(e) => say(&format!("✖ {e:#}\nthe last build of the chip stays in")),
                    Ok(()) if self.stop.load(Ordering::Relaxed) => break,
                    Ok(()) => {
                        generation += 1;
                        match self.replug(generation) {
                            Ok(()) => done.push("plugged in the chip".to_owned()),
                            Err(e) => say(&format!("✖ plugging the chip in: {e:#}")),
                        }
                    }
                }
            }
            if let Some(driver) = driver {
                match driver.build() {
                    Err(e) => say(&format!(
                        "✖ {e:#}\nthe last build of {} stays loaded",
                        driver.name
                    )),
                    Ok(module) if !forced && loaded.as_ref() == Some(&module) => {}
                    Ok(_) if self.stop.load(Ordering::Relaxed) => break,
                    Ok(module) => match self.load(driver, &module) {
                        Ok(()) => {
                            done.push(format!("loaded {}", driver.name));
                            loaded = Some(module);
                        }
                        Err(e) => say(&format!("✖ loading {}: {e:#}", driver.name)),
                    },
                }
            }
            if !done.is_empty() {
                let secs = start.elapsed().as_secs_f32();
                say(&format!("✔ rebuilt in {secs:.1} s: {}", done.join(", ")));
            }
        }
        Ok(())
    }

    /// Runs the chip's tests, and shows how they went: all they said, if
    /// they failed.
    fn test(&self) {
        say("▶ testing");
        let start = Instant::now();
        let out = (self.ctx.cargo(&self.kit, &["test", "--quiet"]))
            .stdin(Stdio::null())
            .output();
        let secs = start.elapsed().as_secs_f32();
        match out {
            Ok(out) if out.status.success() => say(&format!("✔ tests passed in {secs:.1} s")),
            Ok(out) => say(&format!(
                "{}{}✖ tests failed",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )),
            Err(e) => say(&format!("✖ cargo test: {e}")),
        }
    }

    /// Builds the server, its output shown only if it fails.
    fn build(&self) -> Result<()> {
        let out = (self
            .ctx
            .cargo(&self.kit, &["build", "--release", "--quiet"]))
        .stdin(Stdio::null())
        .output()?;
        ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr).trim_end()
        );
        Ok(())
    }

    /// Starts the new server, and plugs it into each guest's slot in
    /// place of the old, which then stops: until it does, the new waits
    /// for what the old holds, as its tap.
    fn replug(&self, generation: u32) -> Result<()> {
        let new = Served::start(self.ctx, &self.program, &self.links, generation, &self.args)?;
        let guests = self.apis.iter().zip(&self.vsocks).zip(&new.sockets);
        for ((api, vsock), socket) in guests {
            // Without the agent, a driver that lets go of a device gone
            // still lets go.
            drop(ask(vsock, b"unplug\n"));
            let link = format!("addr=unix:{}", socket.display());
            remote(&self.kit, api, &["plug", "rp0", "--pcie-link", &link])?;
        }
        drop(self.served.lock().unwrap().replace(new));
        Ok(())
    }

    /// Loads `module`, a build of `driver`, in each guest.
    fn load(&self, driver: &Driver, module: &[u8]) -> Result<()> {
        for (link, vsock) in self.links.iter().zip(&self.vsocks) {
            let mut request = format!("load {} {}\n", driver.name, module.len()).into_bytes();
            request.extend(module);
            ask(vsock, &request).with_context(|| format!("{link}'s guest"))?;
        }
        Ok(())
    }

    /// The sources of the chip's packages and of its driver, each with
    /// when it last changed and its size.
    fn snapshot(&self) -> Result<Files> {
        let design = self.ctx.chip.packages(&self.kit, Fetch::offline())?;
        let driver = self.driver.as_ref().map(|d| d.dir.as_path());
        let mut files = BTreeMap::new();
        for package in design.packages() {
            walk(&package.dir, driver, &mut files, &|_| true)?;
        }
        if let Some(dir) = driver {
            walk(dir, None, &mut files, &|name| {
                let ext = Path::new(name).extension().and_then(|e| e.to_str());
                let written = name.ends_with(".mod.c");
                (matches!(ext, Some("c" | "h")) && !written)
                    || matches!(name, "Kbuild" | "Makefile")
            })?;
        }
        Ok(files)
    }
}

/// Files, each with when it last changed and its size.
type Files = BTreeMap<PathBuf, (SystemTime, u64)>;

/// The files under `dir` that `wanted` takes, but those under `skip`, of
/// its tests, of what ohm writes and of hidden directories.
fn walk(
    dir: &Path,
    skip: Option<&Path>,
    files: &mut Files,
    wanted: &dyn Fn(&str) -> bool,
) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let meta = entry.metadata()?;
        if name.starts_with('.') {
            continue;
        }
        if meta.is_dir() {
            if !matches!(&*name, "tests" | "target" | "gen") && skip != Some(path.as_path()) {
                walk(&path, skip, files, wanted)?;
            }
        } else if wanted(&name) {
            files.insert(path, (meta.modified()?, meta.len()));
        }
    }
    Ok(())
}

/// The files added, removed or changed between `old` and `new`.
fn changes(old: &Files, new: &Files) -> Vec<PathBuf> {
    let changed = new
        .iter()
        .filter(|(p, v)| old.get(*p) != Some(v))
        .map(|(p, _)| p);
    let removed = old.keys().filter(|p| !new.contains_key(*p));
    changed.chain(removed).cloned().collect()
}

/// The chip's driver: a directory of a kernel module named as it is.
struct Driver {
    dir: PathBuf,
    name: String,
    /// The checkout of the guest kernel it builds against.
    omega_vmm: PathBuf,
}

impl Driver {
    fn new(dir: &Path, kit: &Kit) -> Result<Self> {
        let dir = (dir.canonicalize()).with_context(|| format!("driver {}", dir.display()))?;
        let name = (dir.file_name().and_then(|n| n.to_str()))
            .context("a driver's directory is named as its module")?
            .to_owned();
        Ok(Self {
            dir,
            name,
            omega_vmm: kit.omega_vmm(),
        })
    }

    fn module(&self) -> PathBuf {
        self.dir.join(format!("{}.ko", self.name))
    }

    /// Builds the module, its output shown only if it fails.
    fn build(&self) -> Result<Vec<u8>> {
        let out = (Command::new("make").arg("-C").arg(&self.dir))
            .env("OMEGA_VMM", &self.omega_vmm)
            .stdin(Stdio::null())
            .output()?;
        ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr).trim_end()
        );
        Ok(std::fs::read(self.module())?)
    }
}

/// Asks `chip-guest dev`, in the guest whose vsock is at `vsock`, for
/// `request`.
fn ask(vsock: &Path, request: &[u8]) -> Result<()> {
    let mut stream = UnixStream::connect(vsock)?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    writeln!(stream, "CONNECT {AGENT}")?;
    reader.read_line(&mut line)?;
    ensure!(line.starts_with("OK "), "chip-guest dev is not listening");
    stream.write_all(request)?;
    line.clear();
    reader.read_line(&mut line)?;
    match line.trim_end() {
        "ok" => Ok(()),
        "" => anyhow::bail!("chip-guest dev did not answer"),
        why => anyhow::bail!("{why}"),
    }
}

/// Runs `omega-remote` on the VMM whose API is at `api`.
fn remote(kit: &Kit, api: &Path, args: &[&str]) -> Result<()> {
    let program = kit.root.join("../omega-vmm/target/release/omega-remote");
    status(
        Command::new(program)
            .arg("--api-socket")
            .arg(api)
            .args(args)
            .stdin(Stdio::null()),
    )
}

/// Tells the user `message`, between the lines of a guest's console,
/// whose terminal is raw.
pub(crate) fn say(message: &str) {
    eprint!(
        "\r\n\x1b[1;35mohm\x1b[0m {}\r\n",
        message.replace('\n', "\r\n")
    );
}
