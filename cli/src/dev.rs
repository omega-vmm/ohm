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

use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use crate::{Ctx, Kit, Server, make, status};
use chip_build::Fetch;

/// How often the sources are looked at.
const POLL: Duration = Duration::from_millis(250);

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
    let apis: Vec<PathBuf> = (links.iter())
        .map(|l| std::env::temp_dir().join(format!("{}-{l}-{pid}-api.sock", ctx.chip.name)))
        .collect();

    let first = Served::start(ctx, &program, &links, 0, &server_args)?;
    let mut guests = Vec::new();
    for ((link, socket), api) in links.iter().zip(&first.sockets).zip(&apis).skip(1) {
        let console = ctx.out.join(format!("{link}-console.log"));
        let mut vm = vmm(kit, ctx, socket, api);
        vm.arg("--serial")
            .arg(format!("file={}", console.display()))
            .stdin(Stdio::null());
        guests.push(vm.spawn().context("omega-vmm")?);
        eprintln!("{link}'s guest: console in {}", console.display());
    }
    let mut guest = vmm(kit, ctx, &first.sockets[0], &apis[0]);
    let served = Mutex::new(Some(first));
    let stop = AtomicBool::new(false);
    let watcher = Watcher {
        kit: kit.clone(),
        ctx,
        program,
        links,
        apis: apis.clone(),
        args: server_args,
        served: &served,
        stop: &stop,
    };
    let vm = std::thread::scope(|scope| {
        let watching = scope.spawn(|| watcher.run());
        let vm = guest.status();
        stop.store(true, Ordering::Relaxed);
        if let Err(e) = watching.join().unwrap_or_else(|_| Ok(())) {
            eprintln!("ohm: {e:#}");
        }
        vm
    });
    for guest in &mut guests {
        drop(guest.kill());
        drop(guest.wait());
    }
    let last = served.lock().unwrap().take();
    if let Some(last) = last {
        last.stop();
    }
    for api in &apis {
        drop(std::fs::remove_file(api));
    }
    if trace {
        eprintln!("waveform: {}", ctx.out.join("trace.vcd").display());
    }
    ensure!(vm?.success(), "omega-vmm failed");
    Ok(())
}

/// omega-vmm with its guest image, the chips' over it, its API on `api`,
/// and the chip's link on `socket`, in root port rp0.
fn vmm(kit: &Kit, ctx: &Ctx, socket: &Path, api: &Path) -> Command {
    let omega = kit.root.join("../omega-vmm");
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

/// The chip's server, and the socket of each of its links.
struct Served {
    child: Child,
    sockets: Vec<PathBuf>,
}

impl Served {
    /// Starts `program`, the `generation`th server of the chip, with a
    /// link at a socket each of `links`, logging to `server.log`.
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
        let child = server
            .args(args)
            .stdin(Stdio::null())
            .stderr(std::fs::File::create(&log)?)
            .spawn()
            .with_context(|| program.display().to_string())?;
        if generation == 0 {
            eprintln!("{} logging to {}", ctx.chip.name, log.display());
        }
        // Its links listen before the VMMs connect.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !sockets.iter().all(|s| s.exists()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(Self { child, sockets })
    }

    fn stop(mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
        for socket in &self.sockets {
            drop(std::fs::remove_file(socket));
        }
    }
}

/// Watches the chip's packages, and plugs in each build of them.
struct Watcher<'a> {
    kit: Kit,
    ctx: &'a Ctx,
    program: PathBuf,
    links: Vec<String>,
    apis: Vec<PathBuf>,
    args: Vec<OsString>,
    served: &'a Mutex<Option<Served>>,
    stop: &'a AtomicBool,
}

impl Watcher<'_> {
    fn run(&self) -> Result<()> {
        let mut seen = self.snapshot()?;
        let mut generation = 0;
        while !self.stop.load(Ordering::Relaxed) {
            std::thread::sleep(POLL);
            let now = self.snapshot()?;
            let Some(changed) = first_change(&seen, &now) else {
                continue;
            };
            // Let an editor finish writing.
            std::thread::sleep(POLL);
            seen = self.snapshot()?;
            let name = changed
                .strip_prefix(&self.ctx.chip.dir)
                .unwrap_or(&changed)
                .display()
                .to_string();
            say(&format!("↻ {name} changed: rebuilding"));
            let start = Instant::now();
            if let Err(e) = self.build() {
                say(&format!("✖ {e:#}\nthe last build stays plugged in"));
                continue;
            }
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            generation += 1;
            match self.replug(generation) {
                Ok(()) => say(&format!(
                    "✔ rebuilt in {:.1} s and plugged in",
                    start.elapsed().as_secs_f32()
                )),
                Err(e) => say(&format!("✖ plugging it in again: {e:#}")),
            }
        }
        Ok(())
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
    /// place of the old, which then stops.
    fn replug(&self, generation: u32) -> Result<()> {
        let new = Served::start(self.ctx, &self.program, &self.links, generation, &self.args)?;
        for (api, socket) in self.apis.iter().zip(&new.sockets) {
            let link = format!("addr=unix:{}", socket.display());
            remote(&self.kit, api, &["plug", "rp0", "--pcie-link", &link])?;
        }
        let old = self.served.lock().unwrap().replace(new);
        if let Some(old) = old {
            old.stop();
        }
        Ok(())
    }

    /// The files of the chip's packages that its server is built from,
    /// each with when it last changed and its size.
    fn snapshot(&self) -> Result<BTreeMap<PathBuf, (SystemTime, u64)>> {
        let design = self.ctx.chip.packages(&self.kit, Fetch::offline())?;
        let mut files = BTreeMap::new();
        for package in design.packages() {
            walk(&package.dir, &mut files)?;
        }
        Ok(files)
    }
}

/// The files under `dir`, but those of its tests, of what ohm writes and
/// of hidden directories.
fn walk(dir: &Path, files: &mut BTreeMap<PathBuf, (SystemTime, u64)>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let meta = entry.metadata()?;
        if meta.is_dir() {
            if !name.starts_with('.') && !matches!(&*name, "tests" | "target") {
                walk(&path, files)?;
            }
        } else if !name.starts_with('.') {
            files.insert(path, (meta.modified()?, meta.len()));
        }
    }
    Ok(())
}

/// The first file added, removed or changed between `old` and `new`.
fn first_change(
    old: &BTreeMap<PathBuf, (SystemTime, u64)>,
    new: &BTreeMap<PathBuf, (SystemTime, u64)>,
) -> Option<PathBuf> {
    let changed = new.iter().find(|(p, v)| old.get(*p) != Some(v));
    let removed = || old.keys().find(|p| !new.contains_key(*p));
    changed.map(|(p, _)| p).or_else(removed).cloned()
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
fn say(message: &str) {
    eprint!(
        "\r\n\x1b[1;35mohm\x1b[0m {}\r\n",
        message.replace('\n', "\r\n")
    );
}
