//! `ohm up`: builds each of the chip's resources and makes it live in the
//! chip's lab, booting the lab unless it is running, and runs its checks;
//! then watches each resource's inputs and updates what changed, and runs
//! again the checks that come after it, until the user quits. The lab runs
//! on until `ohm down`.
//!
//! The resources, in the order they go live:
//!
//! - `hw`, the chip's server, from its packages' RTL, Rust and registers:
//!   it boots the lab, or is swapped in for each of the lab's devices, in
//!   place of the last build.
//! - `guest`, the files of `guest/`, put in the guest's `/opt/ohm/bin`.
//! - `device-plugin`, ohm's device plugin, as `[device-plugin]` configures
//!   it, installed or upgraded.
//! - `driver`, the module of `driver/`, loaded in place of the last build.
//! - `image.NAME`, each image, built and pushed to ohm's registry; the pods
//!   that ran its last build start again, and pull it. A change to only the
//!   files its `live` syncs is copied into its running containers instead.
//! - `chart`, the Helm chart, installed or upgraded.
//!
//! Then the checks: `sim`, the Rust tests, again when `hw` or `tests/`
//! changes; and each `[check.NAME]`, again when a resource it comes after,
//! or one before that, goes live again.
//!
//! A swap of `hw` or `driver` takes the devices from under the pods that
//! hold them, as `[device-plugin]` names them: ohm marks the devices
//! unhealthy, cordons the node and deletes those pods, swaps, and once the
//! node offers the devices again lets their controllers start them again.
//! A build that fails leaves the last good one live, and its errors in
//! `target/lab/log/<resource>.log`.

use crate::agent::Agent;
use crate::base::Base;
use crate::check::{self, Outcome};
use crate::device_plugin;
use crate::driver::Driver;
use crate::forward::{self, Forward};
use crate::image;
use crate::kube;
use crate::lab::Lab;
use crate::project::{self, Project};
use crate::terminal;
use crate::ui;
use crate::watch::{Files, changes, tree};
use anyhow::{Context, Result, bail};
use ohm_build::{Chart, CheckTable, DevicePluginTable, Fetch, Image, Kit, Trigger};
use ohm_toolchain::{Component, GUEST_TARGET};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// How often the inputs are looked at.
const POLL: Duration = Duration::from_millis(200);

/// How long a chart's pods have to be ready.
const INSTALL: u32 = 180;

/// The guest's directory of the chip's guest files, in each command's
/// `PATH`.
const BIN: &str = "/opt/ohm/bin";

/// Where each guest has the directories `[guest]` adds.
const DATA: &str = "/opt/ohm/chip";

/// What a resource is.
enum Kind {
    Hw,
    Guest,
    DevicePlugin(DevicePluginTable),
    Driver(Driver),
    Image(String, Image),
    Chart(Chart),
    /// The Rust tests.
    Sim,
    Check(CheckTable),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Pending,
    Updating,
    Ready,
    Error,
    Skipped,
}

struct Resource {
    name: String,
    kind: Kind,
    trigger: Trigger,
    /// For a check, the last resource it comes after; for a resource,
    /// itself.
    after: usize,
    /// Its inputs, as last built.
    seen: Files,
    state: State,
    /// What its last update did, or why it failed.
    note: String,
}

impl Resource {
    fn new(name: &str, kind: Kind, trigger: Trigger, after: usize) -> Self {
        Self {
            name: name.to_owned(),
            kind,
            trigger,
            after,
            seen: Files::new(),
            state: State::Pending,
            note: String::new(),
        }
    }

    const fn is_check(&self) -> bool {
        self.layer().is_some()
    }

    /// For a check, its layer: the Rust tests, then the lab's checks, then
    /// the host's.
    const fn layer(&self) -> Option<u8> {
        match &self.kind {
            Kind::Sim => Some(0),
            Kind::Check(check) if check.host => Some(2),
            Kind::Check(_) => Some(1),
            Kind::Hw
            | Kind::Guest
            | Kind::DevicePlugin(_)
            | Kind::Driver(_)
            | Kind::Image(..)
            | Kind::Chart(_) => None,
        }
    }
}

/// What failed that check `i` needs: a resource it comes after, or a check
/// of an earlier layer.
fn skip(list: &[Resource], i: usize) -> Option<String> {
    let layer = list[i].layer()?;
    list.iter()
        .enumerate()
        .find(|&(j, r)| {
            r.state == State::Error && r.layer().map_or_else(|| j <= list[i].after, |l| l < layer)
        })
        .map(|(_, r)| r.name.clone())
}

/// `ohm up`.
pub(crate) fn run(kit: &Kit, project: &Project, server_args: &[OsString]) -> Result<()> {
    let lab = Lab::of(&project.chip);
    let (mut up, mut list) = Up::open(kit, project, lab, server_args, true)?;
    let keys = up.view.start()?;
    up.live(&mut list)?;
    up.watch(&mut list, &keys)
}

/// `ohm test`, on a chip with checks: makes each of the chip's resources
/// live in `lab`, booting it unless it is running, the server `bin` if
/// given, and runs each check, the Rust tests with `args`. Says whether all
/// went well.
pub(crate) fn once(
    kit: &Kit,
    project: &Project,
    lab: Lab,
    server_args: &[OsString],
    bin: Option<PathBuf>,
    args: &[String],
) -> Result<bool> {
    let (mut up, mut list) = Up::open(kit, project, lab, server_args, true)?;
    up.stream = true;
    up.bin = bin;
    args.clone_into(&mut up.test_args);
    up.live(&mut list)?;
    Ok(summary(project, &list))
}

/// `ohm ci`: `once`, in a lab of its own, which it powers off after.
pub(crate) fn ci(
    kit: &Kit,
    project: &Project,
    server_args: &[OsString],
    bin: Option<PathBuf>,
) -> Result<bool> {
    let lab = Lab::new(project.chip.out().join("ci/lab"), &project.chip);
    // A lab of its own: none of the last run's.
    lab.down()?;
    if lab.dir.exists() {
        fs::remove_dir_all(&lab.dir)?;
    }
    let passed = once(kit, project, lab.clone(), server_args, bin, &[]);
    ui::status("Stopping", "the lab");
    lab.down()?;
    // Its logs stay; its disks, gigabytes, go.
    for disk in ["disk.raw", "images.ext4"] {
        drop(fs::remove_file(lab.path(disk)));
    }
    passed
}

/// Prints a line for each resource and check of `list`, and says whether
/// all went well.
fn summary(project: &Project, list: &[Resource]) -> bool {
    eprintln!();
    for r in list {
        let (mark, color) = match r.state {
            State::Ready => ("ok", 32),
            State::Error => ("FAIL", 31),
            State::Skipped | State::Pending | State::Updating => ("skipped", 2),
        };
        ui::row(mark, color, &r.name, &r.note);
        if r.state == State::Error && r.is_check() {
            let dir = check::dir(project, &r.name);
            let dir = dir.strip_prefix(&project.chip.dir).unwrap_or(&dir);
            ui::row(
                "",
                0,
                "",
                &format!("the lab as it failed: {}", dir.display()),
            );
        }
    }
    list.iter().all(|r| r.state != State::Error)
}

pub(crate) struct Up<'a> {
    kit: &'a Kit,
    project: &'a Project,
    pub(crate) lab: Lab,
    pub(crate) agent: Agent,
    base: Base,
    /// The programs of the guest's `/run/ohm`: `ohm-guest`, and omega-vmm's
    /// `guest-agent` and `e2e-guest`.
    programs: Vec<PathBuf>,
    registry: String,
    server_args: Vec<OsString>,
    /// When the guest booted, once it is known.
    boot: Option<String>,
    /// Whether the device plugin runs in the lab, and can be told of swaps.
    plugin_live: bool,
    view: View,
    /// Whether checks' output goes to stderr as well as to their logs.
    stream: bool,
    /// Arguments for the Rust tests' harness.
    test_args: Vec<String>,
    /// The server to use instead of building one.
    bin: Option<PathBuf>,
    /// Held while `ohm up`, `ohm test` or `ohm ci` works on the lab.
    _lock: fs::File,
}

impl<'a> Up<'a> {
    /// Prepares to make the chip's resources live in `lab`, and, with
    /// `checks`, to run its checks: installs and starts what the lab needs.
    fn open(
        kit: &'a Kit,
        project: &'a Project,
        lab: Lab,
        server_args: &[OsString],
        checks: bool,
    ) -> Result<(Self, Vec<Resource>)> {
        let chip = &project.chip;
        let components = [
            Component::Cad,
            Component::Rdl,
            Component::Vm,
            Component::Ubuntu,
        ];
        project::install(kit, &components)?;
        ui::status("Building", "ohm-guest");
        project::build_kit(kit, &["ohm-guest"], Some(GUEST_TARGET))?;
        fs::create_dir_all(lab.path("live"))?;
        fs::create_dir_all(lab.path("log"))?;
        let lock = fs::File::create(lab.path("up.lock"))?;
        // SAFETY: flock takes no pointers; the lock goes with the file.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } < 0 {
            bail!("ohm is already working on {}", lab.dir.display());
        }
        ui::status("Starting", "the registry");
        let registry = image::registry(kit)?;
        image::disk(&lab.path("images.ext4"))?;
        let base = crate::base::ensure(kit, chip)?;
        lab.check_disks(&base, chip.resources.lab.setup.is_some());
        let list = resources(kit, project, checks)?;
        let omega_vmm = kit.toolchain.omega_vmm()?;
        let released = |target: &Path| target.join(GUEST_TARGET).join("release");
        let up = Self {
            kit,
            project,
            agent: lab.agent(),
            lab,
            base,
            programs: vec![
                released(&project.target).join("ohm-guest"),
                released(&omega_vmm.join("target")).join("guest-agent"),
                released(&omega_vmm.join("target")).join("e2e-guest"),
            ],
            registry,
            server_args: server_args.to_owned(),
            boot: None,
            plugin_live: false,
            view: View::new(&chip.name),
            stream: false,
            test_args: Vec::new(),
            bin: None,
            _lock: lock,
        };
        Ok((up, list))
    }

    /// Makes each resource of `list` live, then runs each check.
    fn live(&mut self, list: &mut [Resource]) -> Result<()> {
        let start = Instant::now();
        if self.lab.is_running() {
            self.lab.check_devices()?;
            self.boot = Some(kube::boot(&self.agent)?);
        }
        let resources = list.iter().take_while(|r| !r.is_check()).count();
        for i in 0..resources {
            list[i].seen = self.inputs(&list[i].kind)?;
            self.update(list, i, None)?;
        }
        if let Some(boot) = &self.boot {
            kube::wait_ready(&self.agent, boot)?;
            kube::sweep(&self.agent)?;
            let forwards = (self.project.chip.resources.lab.forward.iter())
                .map(|f| f.parse())
                .collect::<Result<Vec<Forward>>>()?;
            forward::start(&self.agent, &forwards)?;
            // Without taps, the lab's supervisor has a host of its own.
            if self.project.chip.manifest.ethernet && cfg!(target_os = "linux") {
                forward::echo()?;
            }
            self.view.event(&format!("ready in {}", ui::since(start)));
        }
        for i in resources..list.len() {
            list[i].seen = self.inputs(&list[i].kind)?;
            self.update(list, i, None)?;
        }
        self.view.draw(list);
        Ok(())
    }

    /// Updates what changes, and runs again the checks after it, until
    /// the user quits. Checks run on threads of their own, so that an edit
    /// goes live while they run; one asked for while it runs runs again
    /// after.
    fn watch(&mut self, list: &mut [Resource], keys: &Receiver<Key>) -> Result<()> {
        self.view.event("watching");
        self.view.draw(list);
        let (kit, project) = (self.kit, self.project);
        let (done, finished) = mpsc::channel();
        let mut running = vec![false; list.len()];
        let mut again = vec![false; list.len()];
        std::thread::scope(|scope| -> Result<()> {
            loop {
                let mut wanted: Vec<Option<Vec<PathBuf>>> = vec![None; list.len()];
                match keys.recv_timeout(POLL) {
                    Ok(Key::Quit) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Ok(Key::Update(i)) if i < list.len() => wanted[i] = Some(Vec::new()),
                    Ok(Key::Update(_)) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                if !self.lab.is_running() {
                    bail!("the lab stopped");
                }
                let mut run: Vec<usize> = Vec::new();
                for (i, result, start) in finished.try_iter() {
                    running[i] = false;
                    // What it ran against changed under it: it runs again,
                    // and this run's outcome is no one's.
                    if std::mem::take(&mut again[i]) {
                        run.push(i);
                    } else {
                        self.finish(list, i, result, start)?;
                    }
                }
                if wanted.iter().all(Option::is_none) {
                    for (i, resource) in list.iter().enumerate() {
                        let now = self.inputs(&resource.kind)?;
                        let files = changes(&resource.seen, &now);
                        if !files.is_empty() && resource.trigger == Trigger::Auto {
                            wanted[i] = Some(files);
                        }
                    }
                    if wanted.iter().any(Option::is_some) {
                        // Let an editor finish writing.
                        std::thread::sleep(POLL);
                    }
                }
                let mut went_live = Vec::new();
                for (i, files) in wanted.iter().enumerate() {
                    let Some(files) = files else { continue };
                    list[i].seen = self.inputs(&list[i].kind)?;
                    if list[i].is_check() {
                        run.push(i);
                        continue;
                    }
                    let changed = (!files.is_empty()).then_some(files.as_slice());
                    if self.update(list, i, changed)? {
                        went_live.push(i);
                    }
                }
                for (i, check) in list.iter().enumerate() {
                    if check.is_check() && went_live.iter().any(|&j| j <= check.after) {
                        run.push(i);
                    }
                }
                run.sort_unstable();
                run.dedup();
                for i in run {
                    if running[i] {
                        again[i] = true;
                    } else if self.begin(list, i, None) {
                        running[i] = true;
                        let job = Job::of(&list[i], self);
                        let done = done.clone();
                        scope.spawn(move || {
                            let start = Instant::now();
                            drop(done.send((i, job.run(kit, project), start)));
                        });
                    }
                }
            }
            Ok(())
        })?;
        self.view.stop();
        ui::status(
            "Running",
            &format!("{}'s lab, until ohm down", self.project.name()),
        );
        Ok(())
    }

    /// Updates resource `i`, whose inputs `changed`, or all of them, or
    /// runs check `i`. Returns whether something new went live.
    fn update(
        &mut self,
        list: &mut [Resource],
        i: usize,
        changed: Option<&[PathBuf]>,
    ) -> Result<bool> {
        if !self.begin(list, i, changed) {
            return Ok(false);
        }
        let start = Instant::now();
        let result = match &list[i].kind {
            Kind::Hw => self.hw(),
            Kind::Guest => self.guest(),
            Kind::DevicePlugin(table) => self.device_plugin(table),
            Kind::Driver(driver) => self.driver(driver),
            Kind::Image(name, image) => self.image(name, image, changed),
            Kind::Chart(chart) => self.chart(chart),
            Kind::Sim | Kind::Check(_) => {
                let mut job = Job::of(&list[i], self);
                job.stream = self.stream;
                job.run(self.kit, self.project)
            }
        };
        self.finish(list, i, result, start)
    }

    /// Shows that resource `i` is updating, as its inputs `changed`; or
    /// that check `i` is running, or is skipped, which this says.
    fn begin(&mut self, list: &mut [Resource], i: usize, changed: Option<&[PathBuf]>) -> bool {
        if let Some(why) = skip(list, i) {
            list[i].state = State::Skipped;
            list[i].note = format!("skipped: {why} failed");
            self.view.draw(list);
            return false;
        }
        list[i].state = State::Updating;
        list[i].note = match changed {
            Some([file, ..]) => format!("updating: {} changed", self.relative(file)),
            _ if list[i].is_check() => "running".to_owned(),
            _ => "updating".to_owned(),
        };
        self.view
            .event(&format!("{}: {}", list[i].name, list[i].note));
        self.view.draw(list);
        true
    }

    /// Shows how the update of resource `i`, begun at `start`, went.
    /// Returns whether something new went live.
    fn finish(
        &mut self,
        list: &mut [Resource],
        i: usize,
        result: Result<Went>,
        start: Instant,
    ) -> Result<bool> {
        let log = self.lab.path(&format!("log/{}.log", list[i].name));
        let resource = &mut list[i];
        let went_live = match result {
            Ok(Went { note, live, passed }) => {
                resource.state = if passed { State::Ready } else { State::Error };
                resource.note = format!("{note} in {}", ui::since(start));
                if !passed {
                    write!(resource.note, " (ohm logs {})", resource.name)?;
                }
                drop(fs::remove_file(&log));
                live
            }
            Err(e) => {
                resource.state = State::Error;
                let why = format!("{e:#}");
                fs::write(&log, &why)?;
                let first = why.lines().next().unwrap_or_default();
                resource.note = format!("{first} (ohm logs {})", resource.name);
                false
            }
        };
        self.view
            .event(&format!("{}: {}", resource.name, resource.note));
        self.view.draw(list);
        // Nothing goes on without a lab.
        if list[i].state == State::Error && !self.lab.is_running() {
            bail!("{}", fs::read_to_string(&log).unwrap_or_default());
        }
        Ok(went_live)
    }

    /// `path`, from the chip's directory if it is in it.
    fn relative(&self, path: &Path) -> String {
        let dir = &self.project.chip.dir;
        path.strip_prefix(dir).unwrap_or(path).display().to_string()
    }

    /// The files whose change updates a resource of `kind`.
    fn inputs(&self, kind: &Kind) -> Result<Files> {
        let chip = &self.project.chip;
        let mut files = Files::new();
        match kind {
            Kind::Hw => {
                let design = chip.packages(self.kit, Fetch::offline())?;
                for package in design.packages() {
                    hw_inputs(&package.dir, &mut files)?;
                }
            }
            Kind::Guest => {
                let data = chip.guest_data()?.into_iter().map(|(file, _)| file);
                for file in chip.guest_files()?.into_iter().chain(data) {
                    tree(&file, &mut files)?;
                }
            }
            Kind::DevicePlugin(_) => tree(&device_plugin::source(self.kit), &mut files)?,
            Kind::Driver(driver) => files = driver.inputs()?,
            Kind::Image(_, image) => {
                let inputs = image
                    .inputs
                    .clone()
                    .unwrap_or_else(|| vec![image.context.clone()]);
                for input in inputs.iter().chain([&image.dockerfile]) {
                    tree(&chip.dir.join(input), &mut files)?;
                }
            }
            Kind::Chart(chart) => tree(&chip.dir.join(&chart.dir), &mut files)?,
            Kind::Sim => {
                files = self.inputs(&Kind::Hw)?;
                tree(&chip.dir.join("tests"), &mut files)?;
            }
            // It runs again after what it comes after.
            Kind::Check(_) => {}
        }
        Ok(files)
    }

    /// Builds the server, and boots the lab with it, or swaps it in.
    fn hw(&mut self) -> Result<Went> {
        let program = if let Some(bin) = &self.bin {
            bin.canonicalize()
                .with_context(|| bin.display().to_string())?
        } else {
            let release = ["build", "--release", "--quiet"];
            ohm_cache::run(&mut self.project.cargo(self.kit, &release))?;
            self.project.server_path()
        };
        let meta = fs::metadata(&program)?;
        let built = format!(
            "{} {:?}",
            meta.len(),
            meta.modified()?.duration_since(UNIX_EPOCH)?
        );
        let live = self.lab.path("live/hw");
        if !self.lab.is_running() {
            self.view.event("booting the lab");
            // What the guest had loaded went with it.
            drop(fs::remove_file(self.lab.path("live/driver")));
            let (project, base) = (self.project, &self.base);
            (self.lab).boot(
                project,
                base,
                &self.programs,
                &program,
                &self.registry,
                &self.server_args,
            )?;
            fs::write(&live, &built)?;
            let boot = kube::boot(&self.agent)?;
            kube::wait_up(&self.agent, &boot)?;
            self.boot = Some(boot);
            return Ok(Went::live("booted the lab".to_owned()));
        }
        if fs::read_to_string(&live).is_ok_and(|l| l == built) {
            return Ok(Went::same("unchanged"));
        }
        let restarted = self.ripple(|up| {
            up.lab.swap()?;
            up.wait_bound()
        })?;
        fs::write(&live, &built)?;
        Ok(Went::live(format!("swapped in{}", restarts(restarted))))
    }

    /// Puts the files of `guest/`, and those `[guest]` adds, in the guest.
    fn guest(&self) -> Result<Went> {
        let files = self.project.chip.guest_files()?;
        let data = self.project.chip.guest_data()?;
        for (file, name) in &data {
            let bytes = fs::read(file)?;
            for guest in self.lab.guests() {
                (guest.agent()).put(&format!("{DATA}/{name}"), 0o644, &bytes)?;
            }
        }
        for file in &files {
            let name = file.file_name().context("a guest file's name")?;
            let path = format!("{BIN}/{}", name.to_string_lossy());
            let bytes = fs::read(file)?;
            for guest in self.lab.guests() {
                guest.agent().put(&path, 0o755, &bytes)?;
            }
        }
        Ok(Went::live(format!(
            "put {} files",
            files.len() + data.len()
        )))
    }

    /// Builds the driver, and loads it in place of the last.
    fn driver(&self, driver: &Driver) -> Result<Went> {
        let module = fs::read(driver.build(self.kit)?)?;
        let live = self.lab.path("live/driver");
        if fs::read(&live).is_ok_and(|l| l == module) {
            return Ok(Went::same("unchanged"));
        }
        let restarted = self.ripple(|up| {
            for guest in up.lab.guests() {
                guest.agent().load(&driver.name, &module)?;
            }
            up.wait_bound()
        })?;
        fs::write(&live, &module)?;
        Ok(Went::live(format!("loaded{}", restarts(restarted))))
    }

    /// Copies `changed` into the image's running containers, if its live
    /// update takes them; else builds and pushes it, and starts again the
    /// pods that ran its last build.
    fn image(&mut self, name: &str, image: &Image, changed: Option<&[PathBuf]>) -> Result<Went> {
        let dir = &self.project.chip.dir;
        let repository = format!("{}/{name}", ohm_toolchain::REGISTRY);
        let synced = (image.live.as_ref())
            .zip(changed)
            .and_then(|(live, changed)| {
                let files = changed
                    .iter()
                    .map(|f| Some((live.target(dir, f)?, f.clone())))
                    .collect::<Option<Vec<_>>>()?;
                files
                    .iter()
                    .all(|(_, f)| f.is_file())
                    .then_some((live, files))
            });
        let mut note = String::new();
        if let Some((live, files)) = synced {
            let n = kube::sync(&self.agent, &repository, &files, live.run.as_deref())?;
            note = format!("synced into {n} containers, ");
            self.view.event(&format!("image.{name}: {note}building it"));
        }
        let built = Instant::now();
        let id = image::build(
            &self.registry,
            name,
            &dir.join(&image.dockerfile),
            &dir.join(&image.context),
        )?;
        let live = self.lab.path(&format!("live/image.{name}"));
        if fs::read_to_string(&live).is_ok_and(|l| l == id) {
            return Ok(Went {
                note: format!("{note}unchanged"),
                live: !note.is_empty(),
                passed: true,
            });
        }
        fs::write(&live, &id)?;
        if !note.is_empty() {
            // Its running containers have what it has.
            return Ok(Went::live(format!("{note}pushed")));
        }
        let note = format!("built in {}, pushed", ui::since(built));
        let pushed = kube::now(&self.agent)?;
        let renewed = kube::renew(&self.agent, &repository, &pushed)?;
        if renewed > 0 {
            kube::wait_ready(&self.agent, self.boot.as_deref().unwrap_or_default())?;
        }
        Ok(Went::live(format!("{note}{}", restarts(renewed))))
    }

    /// Packages the chart, and installs or upgrades it.
    fn chart(&self, chart: &Chart) -> Result<Went> {
        let chip = &self.project.chip;
        let tgz = image::package(
            self.kit,
            &chip.name,
            &chip.dir.join(&chart.dir),
            &self.lab.dir,
        )?;
        let path = format!("/var/lib/ohm/{}.tgz", chip.name);
        self.agent.put(&path, 0o644, &fs::read(&tgz)?)?;
        let release = &chip.name;
        self.agent.run(&format!(
            "helm upgrade --install {release} {path} --wait --timeout {INSTALL}s > /dev/null || \
             {{ kubectl get pods --all-namespaces --output wide; \
             kubectl get events --all-namespaces --field-selector type=Warning; \
             for pod in $(kubectl get pods --output name); do \
             kubectl logs $pod --all-containers --prefix --tail 20; done; false; }}"
        ))?;
        Ok(Went::live("installed".to_owned()))
    }

    /// Runs `swap`, which takes the chip's devices from under their pods:
    /// first cordons the node and deletes the pods that hold one, then lets
    /// their controllers start them again, and waits until they are ready.
    /// Returns how many pods started again.
    fn ripple(&self, swap: impl FnOnce(&Self) -> Result<()>) -> Result<usize> {
        let Some(plugin) = &self.project.chip.resources.device_plugin else {
            swap(self)?;
            return Ok(0);
        };
        // Until the plugin is live, as on a lab's first update, nothing
        // holds a device, and nothing is to be told.
        let live = self.plugin_live;
        let holders = kube::holders(&self.agent, &plugin.resource)?;
        if live {
            device_plugin::set_healthy(&self.agent, false)?;
        }
        if !holders.is_empty() {
            kube::cordon(&self.agent, true)?;
            kube::delete(&self.agent, &holders)?;
        }
        let swapped = swap(self).and_then(|()| {
            if live {
                let n = device_plugin::set_healthy(&self.agent, true)?;
                device_plugin::wait_shown(&self.agent, &plugin.resource, n)?;
            }
            Ok(())
        });
        if !holders.is_empty() {
            kube::cordon(&self.agent, false)?;
        }
        swapped?;
        kube::wait_ready(&self.agent, self.boot.as_deref().unwrap_or_default())?;
        Ok(holders.len())
    }

    /// Builds the device plugin, and installs or upgrades its DaemonSet.
    fn device_plugin(&mut self, table: &DevicePluginTable) -> Result<Went> {
        let id = device_plugin::build(self.kit, &self.registry)?;
        let manifest = device_plugin::manifest(table, &id);
        let live = self.lab.path("live/device-plugin");
        if fs::read_to_string(&live).is_ok_and(|l| l == manifest) {
            self.plugin_live = true;
            return Ok(Went::same("unchanged"));
        }
        device_plugin::install(&self.agent, &manifest)?;
        fs::write(&live, &manifest)?;
        self.plugin_live = true;
        Ok(Went::live("installed"))
    }

    /// Waits until each guest has the chip's function in each device's slot,
    /// bound to its driver if it has one.
    fn wait_bound(&self) -> Result<()> {
        let bound = if self.project.chip.resources.driver.is_some() {
            " && [ -e $d/driver ]"
        } else {
            ""
        };
        for guest in self.lab.guests() {
            for slot in self.lab.devices.slots() {
                guest
                    .agent()
                    .run(&format!(
                        "for _ in $(seq 100); do \
                         d=/sys/bus/pci/devices/$(cat /sys/bus/pci/slots/{slot}/address).0; \
                         [ -e $d ]{bound} && exit 0; sleep 0.1; done; exit 1"
                    ))
                    .with_context(|| {
                        format!("slot {slot}'s chip did not come back to {}", guest.name)
                    })?;
            }
        }
        Ok(())
    }
}

/// A check to run, with what it needs of the lab, on a thread of its own.
struct Job {
    name: String,
    /// The `[check.NAME]` table; none for the Rust tests.
    table: Option<CheckTable>,
    lab: Lab,
    agent: Agent,
    test_args: Vec<String>,
    /// Whether its output goes to stderr as well as to its log.
    stream: bool,
}

impl Job {
    fn of(check: &Resource, up: &Up<'_>) -> Self {
        Self {
            name: check.name.clone(),
            table: match &check.kind {
                Kind::Check(table) => Some(table.clone()),
                Kind::Hw
                | Kind::Guest
                | Kind::DevicePlugin(_)
                | Kind::Driver(_)
                | Kind::Image(..)
                | Kind::Chart(_)
                | Kind::Sim => None,
            },
            lab: up.lab.clone(),
            agent: up.agent.clone(),
            test_args: up.test_args.clone(),
            stream: false,
        }
    }

    fn run(&self, kit: &Kit, project: &Project) -> Result<Went> {
        let mut out: Box<dyn Write> = if self.stream {
            Box::new(io::stderr())
        } else {
            Box::new(io::sink())
        };
        let outcome = match &self.table {
            None => check::sim(kit, project, &self.test_args, &mut out)?,
            Some(table) => {
                check::lab(project, &self.lab, &self.agent, &self.name, table, &mut out)?
            }
        };
        Ok(outcome.into())
    }
}

/// What an update did.
struct Went {
    note: String,
    /// Whether something new went live.
    live: bool,
    /// For a check, whether it passed.
    passed: bool,
}

impl Went {
    fn live(note: impl Into<String>) -> Self {
        Self {
            note: note.into(),
            live: true,
            passed: true,
        }
    }

    fn same(note: &str) -> Self {
        Self {
            note: note.to_owned(),
            live: false,
            passed: true,
        }
    }
}

impl From<Outcome> for Went {
    fn from(outcome: Outcome) -> Self {
        Self {
            note: outcome.note,
            live: false,
            passed: outcome.passed,
        }
    }
}

/// The chip's resources, in the order they go live, and with `checks`, its
/// checks after them, layer by layer.
fn resources(kit: &Kit, project: &Project, checks: bool) -> Result<Vec<Resource>> {
    let chip = &project.chip;
    let resources = &chip.resources;
    let mut list = vec![Resource::new("hw", Kind::Hw, resources.hw.trigger, 0)];
    let add = |list: &mut Vec<Resource>, name: &str, kind, trigger| {
        let i = list.len();
        list.push(Resource::new(name, kind, trigger, i));
    };
    if !(chip.guest_files()?.is_empty() && chip.guest_data()?.is_empty()) {
        add(&mut list, "guest", Kind::Guest, Trigger::Auto);
    }
    if let Some(table) = &resources.device_plugin {
        let kind = Kind::DevicePlugin(table.clone());
        add(&mut list, "device-plugin", kind, table.trigger);
    }
    if let (Some(table), Some(driver)) = (
        &resources.driver,
        Driver::of(project, &kit.toolchain.omega_vmm()?)?,
    ) {
        add(&mut list, "driver", Kind::Driver(driver), table.trigger);
    }
    for (name, image) in &resources.images {
        let kind = Kind::Image(name.clone(), image.clone());
        add(&mut list, &format!("image.{name}"), kind, image.trigger);
    }
    if let Some(chart) = &resources.chart {
        add(
            &mut list,
            "chart",
            Kind::Chart(chart.clone()),
            chart.trigger,
        );
    }
    if !checks {
        return Ok(list);
    }
    let end = list.len() - 1;
    list.push(Resource::new(check::SIM, Kind::Sim, Trigger::Auto, 0));
    let mut tables: Vec<_> = resources.checks.iter().collect();
    tables.sort_by_key(|(_, c)| c.host);
    for (name, table) in tables {
        let after = match &table.after {
            None => end,
            Some(names) => names
                .iter()
                .map(|n| {
                    (list.iter().take(end + 1).position(|r| &r.name == n)).with_context(|| {
                        format!(
                            "check {name} comes after {n}, which {} does not have",
                            chip.name
                        )
                    })
                })
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .max()
                .unwrap_or(end),
        };
        let kind = Kind::Check(table.clone());
        list.push(Resource::new(
            &format!("check.{name}"),
            kind,
            Trigger::Auto,
            after,
        ));
    }
    Ok(list)
}

/// The files of the package in `dir` its server is built from: `ohm.toml`,
/// its register files, `rtl/`, `src/` and `model/`.
fn hw_inputs(dir: &Path, files: &mut Files) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let logic = ["rtl", "src", "model"].contains(&&*name);
        if logic || name == ohm_package::MANIFEST || name.ends_with(".rdl") {
            tree(&path, files)?;
        }
    }
    Ok(())
}

fn restarts(n: usize) -> String {
    match n {
        0 => String::new(),
        1 => ", 1 pod started again".to_owned(),
        n => format!(", {n} pods started again"),
    }
}

/// What a key asks of `ohm up`.
enum Key {
    /// Update resource N now, from 0.
    Update(usize),
    Quit,
}

/// The status view: on a terminal, a row per resource, redrawn as they
/// change, and the latest events; else a line per event.
struct View {
    title: String,
    raw: Option<terminal::Raw>,
    events: Vec<String>,
    /// With no terminal, no keys come; this keeps their channel open.
    keys: Option<mpsc::Sender<Key>>,
}

impl View {
    fn new(chip: &str) -> Self {
        Self {
            title: format!("{chip}'s lab"),
            raw: None,
            events: Vec::new(),
            keys: None,
        }
    }

    /// Takes the terminal, if there is one, and reads its keys.
    fn start(&mut self) -> Result<Receiver<Key>> {
        let (send, keys) = mpsc::channel();
        if io::stdout().is_terminal() && io::stdin().is_terminal() {
            self.raw = Some(terminal::Raw::new().context("the terminal")?);
            std::thread::spawn(move || {
                let mut byte = [0];
                while io::stdin().read(&mut byte).is_ok_and(|n| n == 1) {
                    let key = match byte[0] {
                        b'q' | 3 | 4 => Key::Quit,
                        d @ b'1'..=b'9' => Key::Update(usize::from(d - b'1')),
                        _ => continue,
                    };
                    if send.send(key).is_err() {
                        return;
                    }
                }
            });
        } else {
            self.keys = Some(send);
        }
        Ok(keys)
    }

    fn stop(&mut self) {
        if self.raw.take().is_some() {
            println!();
        }
    }

    fn event(&mut self, event: &str) {
        let stamp = clock();
        if self.raw.is_none() {
            eprintln!("{stamp} {event}");
        }
        self.events.push(format!("{stamp} {event}"));
        let excess = self.events.len().saturating_sub(12);
        self.events.drain(..excess);
    }

    fn draw(&self, list: &[Resource]) {
        if self.raw.is_none() {
            return;
        }
        let mut lines = vec![
            format!("\x1b[H\x1b[2J\x1b[1m{}\x1b[0m", self.title),
            String::new(),
        ];
        for (i, r) in list.iter().enumerate() {
            let (mark, color) = match r.state {
                State::Pending => ("·", 2),
                State::Updating => ("◌", 33),
                State::Ready => ("●", 32),
                State::Error => ("✖", 31),
                State::Skipped => ("-", 2),
            };
            let manual = if r.trigger == Trigger::Manual {
                " (manual)"
            } else {
                ""
            };
            lines.push(format!(
                " {} \x1b[{color}m{mark}\x1b[0m {:<16} {}{manual}",
                i + 1,
                r.name,
                r.note
            ));
        }
        lines.push(String::new());
        lines.extend(self.events.iter().map(|e| format!("\x1b[2m{e}\x1b[0m")));
        lines.push(String::new());
        lines.push(
            "1–9 updates a resource now · q quits; the lab runs on until ohm down".to_owned(),
        );
        let screen = lines.join("\r\n");
        let mut out = io::stdout();
        drop(out.write_all(screen.as_bytes()).and_then(|()| out.flush()));
    }
}

/// The time of day, `HH:MM:SS`, in UTC.
fn clock() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600 % 24,
        secs / 60 % 60,
        secs % 60
    )
}
