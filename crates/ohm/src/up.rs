//! `ohm up`: builds each of the chip's resources and makes it live in the
//! chip's lab, booting the lab unless it is running; then watches each
//! resource's inputs and updates what changed, until the user quits. The
//! lab runs on until `ohm down`.
//!
//! The resources, in the order they go live:
//!
//! - `hw`, the chip's server, from its packages' RTL, Rust and registers:
//!   it boots the lab, or is swapped into rp0 in place of the last build.
//! - `guest`, the files of `guest/`, put in the guest's `/opt/ohm/bin`.
//! - `driver`, the module of `driver/`, loaded in place of the last build.
//! - `image.NAME`, each image, built and pushed to ohm's registry; the pods
//!   that ran its last build start again, and pull it. A change to only the
//!   files its `live` syncs is copied into its running containers instead.
//! - `chart`, the Helm chart, installed or upgraded.
//!
//! A swap of `hw` or `driver` takes the devices from under the pods that
//! hold them, as `[chip] resource` names them: ohm cordons the node,
//! deletes those pods, swaps, and lets their controllers start them again.
//! A build that fails leaves the last good one live, and its errors in
//! `target/lab/log/<resource>.log`.

use crate::console;
use crate::driver::Driver;
use crate::image;
use crate::kube;
use crate::lab::Lab;
use crate::project::{self, Project};
use crate::ui;
use crate::watch::{Files, changes, tree};
use anyhow::{Context, Result, bail};
use ohm_build::{Chart, Fetch, Image, Kit, Trigger};
use ohm_toolchain::Component;
use std::ffi::OsString;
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

const MUSL: &str = "x86_64-unknown-linux-musl";

/// What a resource is.
enum Kind {
    Hw,
    Guest,
    Driver(Driver),
    Image(String, Image),
    Chart(Chart),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Pending,
    Updating,
    Ready,
    Error,
}

struct Resource {
    name: String,
    kind: Kind,
    trigger: Trigger,
    /// Its inputs, as last built.
    seen: Files,
    state: State,
    /// What its last update did, or why it failed.
    note: String,
}

pub(crate) fn run(kit: &Kit, project: &Project, server_args: &[OsString]) -> Result<()> {
    let chip = &project.chip;
    if !chip.manifest.link.is_empty() {
        bail!(
            "a lab holds one chip on one link, and {} has more",
            chip.name
        );
    }
    project::install(
        kit,
        &[
            Component::Cad,
            Component::Rdl,
            Component::Vm,
            Component::Ubuntu,
        ],
    )?;
    ui::status("Building", "ohm-guest");
    project::build_kit(kit, &["ohm-guest"], Some(MUSL))?;
    let lab = Lab::of(chip);
    fs::create_dir_all(lab.path("live"))?;
    let lock = fs::File::create(lab.path("up.lock"))?;
    // SAFETY: flock takes no pointers; the lock goes with the file.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } < 0 {
        bail!("ohm up is already running for {}'s lab", chip.name);
    }
    fs::create_dir_all(lab.path("log"))?;
    ui::status("Starting", "the registry");
    let registry = image::registry(kit)?;
    image::disk(&lab.path("images.ext4"))?;
    let base = crate::base::ensure(kit)?;
    let resources = &chip.resources;
    let mut list = vec![resource("hw", Kind::Hw, resources.hw.trigger)];
    if !chip.guest_files()?.is_empty() {
        list.push(resource("guest", Kind::Guest, Trigger::Auto));
    }
    if let (Some(table), Some(driver)) = (
        &resources.driver,
        Driver::of(project, &kit.toolchain.omega_vmm()?)?,
    ) {
        list.push(resource("driver", Kind::Driver(driver), table.trigger));
    }
    for (name, image) in &resources.images {
        let kind = Kind::Image(name.clone(), image.clone());
        list.push(resource(&format!("image.{name}"), kind, image.trigger));
    }
    if let Some(chart) = &resources.chart {
        list.push(resource("chart", Kind::Chart(chart.clone()), chart.trigger));
    }
    let mut up = Up {
        kit,
        project,
        agent: lab.agent(),
        lab,
        base,
        ohm_guest: (project.target).join(MUSL).join("release/ohm-guest"),
        registry,
        server_args: server_args.to_owned(),
        boot: None,
        view: View::new(&chip.name),
    };
    up.run(&mut list)
}

fn resource(name: &str, kind: Kind, trigger: Trigger) -> Resource {
    Resource {
        name: name.to_owned(),
        kind,
        trigger,
        seen: Files::new(),
        state: State::Pending,
        note: String::new(),
    }
}

struct Up<'a> {
    kit: &'a Kit,
    project: &'a Project,
    lab: Lab,
    agent: crate::agent::Agent,
    base: crate::base::Base,
    ohm_guest: PathBuf,
    registry: String,
    server_args: Vec<OsString>,
    /// When the guest booted, once it is known.
    boot: Option<String>,
    view: View,
}

impl Up<'_> {
    fn run(&mut self, list: &mut [Resource]) -> Result<()> {
        let start = Instant::now();
        let keys = self.view.start()?;
        if self.lab.is_running() {
            self.boot = Some(kube::boot(&self.agent)?);
        }
        for i in 0..list.len() {
            list[i].seen = self.inputs(&list[i].kind)?;
            self.update(list, i, None)?;
        }
        if let Some(boot) = &self.boot {
            kube::wait_ready(&self.agent, boot)?;
            kube::sweep(&self.agent)?;
            self.view.event(&format!("ready in {}", ui::since(start)));
        }
        self.view.event("watching");
        self.view.draw(list);
        loop {
            match keys.recv_timeout(POLL) {
                Ok(Key::Quit) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Ok(Key::Update(i)) if i < list.len() => {
                    list[i].seen = self.inputs(&list[i].kind)?;
                    self.update(list, i, None)?;
                    continue;
                }
                Ok(Key::Update(_)) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if !self.lab.is_running() {
                bail!("the lab stopped");
            }
            let mut changed: Vec<Option<Vec<PathBuf>>> = Vec::new();
            for resource in list.iter() {
                let now = self.inputs(&resource.kind)?;
                let files = changes(&resource.seen, &now);
                let wanted = !files.is_empty() && resource.trigger == Trigger::Auto;
                changed.push(wanted.then_some(files));
            }
            if changed.iter().all(Option::is_none) {
                continue;
            }
            // Let an editor finish writing.
            std::thread::sleep(POLL);
            for (i, files) in changed.into_iter().enumerate() {
                if let Some(files) = files {
                    list[i].seen = self.inputs(&list[i].kind)?;
                    self.update(list, i, Some(&files))?;
                }
            }
        }
        self.view.stop();
        ui::status(
            "Running",
            &format!("{}'s lab, until ohm down", self.project.name()),
        );
        Ok(())
    }

    /// Updates resource `i`, whose inputs `changed`, or all of them.
    fn update(
        &mut self,
        list: &mut [Resource],
        i: usize,
        changed: Option<&[PathBuf]>,
    ) -> Result<()> {
        let start = Instant::now();
        list[i].state = State::Updating;
        list[i].note = match changed {
            Some([file, ..]) => format!("updating: {} changed", self.relative(file)),
            _ => "updating".to_owned(),
        };
        self.view
            .event(&format!("{}: {}", list[i].name, list[i].note));
        self.view.draw(list);
        let result = match &list[i].kind {
            Kind::Hw => self.hw(),
            Kind::Guest => self.guest(),
            Kind::Driver(driver) => self.driver(driver),
            Kind::Image(name, image) => self.image(name, image, changed),
            Kind::Chart(chart) => self.chart(chart),
        };
        let log = self.lab.path(&format!("log/{}.log", list[i].name));
        let resource = &mut list[i];
        match result {
            Ok(note) => {
                resource.state = State::Ready;
                resource.note = format!("{note} in {}", ui::since(start));
                drop(fs::remove_file(&log));
            }
            Err(e) => {
                resource.state = State::Error;
                let why = format!("{e:#}");
                fs::write(&log, &why)?;
                let first = why.lines().next().unwrap_or_default();
                resource.note = format!("{first} (ohm logs {})", resource.name);
            }
        }
        self.view
            .event(&format!("{}: {}", resource.name, resource.note));
        self.view.draw(list);
        // Nothing goes on without a lab.
        if list[i].state == State::Error && !self.lab.is_running() {
            bail!("{}", fs::read_to_string(&log).unwrap_or_default());
        }
        Ok(())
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
                for file in chip.guest_files()? {
                    tree(&file, &mut files)?;
                }
            }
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
        }
        Ok(files)
    }

    /// Builds the server, and boots the lab with it, or swaps it in.
    fn hw(&mut self) -> Result<String> {
        let kit = self.kit;
        ohm_cache::run(&mut self.project.cargo(kit, &["build", "--release", "--quiet"]))?;
        let program = self
            .project
            .target
            .join("release")
            .join(self.project.name());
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
                &self.ohm_guest,
                &program,
                &self.registry,
                &self.server_args,
            )?;
            fs::write(&live, &built)?;
            let boot = kube::boot(&self.agent)?;
            kube::wait_up(&self.agent, &boot)?;
            self.boot = Some(boot);
            return Ok("booted the lab".to_owned());
        }
        if fs::read_to_string(&live).is_ok_and(|l| l == built) {
            return Ok("unchanged".to_owned());
        }
        let restarted = self.ripple(|up| {
            up.lab.swap()?;
            up.wait_bound()
        })?;
        fs::write(&live, &built)?;
        Ok(format!("swapped in{}", restarts(restarted)))
    }

    /// Puts the files of `guest/` in the guest.
    fn guest(&self) -> Result<String> {
        let files = self.project.chip.guest_files()?;
        for file in &files {
            let name = file.file_name().context("a guest file's name")?;
            let path = format!("{BIN}/{}", name.to_string_lossy());
            self.agent.put(&path, 0o755, &fs::read(file)?)?;
        }
        Ok(format!("put {} files", files.len()))
    }

    /// Builds the driver, and loads it in place of the last.
    fn driver(&self, driver: &Driver) -> Result<String> {
        let module = fs::read(driver.build(self.kit)?)?;
        let live = self.lab.path("live/driver");
        if fs::read(&live).is_ok_and(|l| l == module) {
            return Ok("unchanged".to_owned());
        }
        let restarted = self.ripple(|up| {
            up.agent.load(&driver.name, &module)?;
            up.wait_bound()
        })?;
        fs::write(&live, &module)?;
        Ok(format!("loaded{}", restarts(restarted)))
    }

    /// Copies `changed` into the image's running containers, if its live
    /// update takes them; else builds and pushes it, and starts again the
    /// pods that ran its last build.
    fn image(&mut self, name: &str, image: &Image, changed: Option<&[PathBuf]>) -> Result<String> {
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
            return Ok(format!("{note}unchanged"));
        }
        fs::write(&live, &id)?;
        if !note.is_empty() {
            // Its running containers have what it has.
            return Ok(format!("{note}pushed"));
        }
        let note = format!("built in {}, pushed", ui::since(built));
        let pushed = kube::now(&self.agent)?;
        let renewed = kube::renew(&self.agent, &repository, &pushed)?;
        if renewed > 0 {
            kube::wait_ready(&self.agent, self.boot.as_deref().unwrap_or_default())?;
        }
        Ok(format!("{note}{}", restarts(renewed)))
    }

    /// Packages the chart, and installs or upgrades it.
    fn chart(&self, chart: &Chart) -> Result<String> {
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
        Ok("installed".to_owned())
    }

    /// Runs `swap`, which takes the chip's devices from under their pods:
    /// first cordons the node and deletes the pods that hold one, then lets
    /// their controllers start them again, and waits until they are ready.
    /// Returns how many pods started again.
    fn ripple(&self, swap: impl FnOnce(&Self) -> Result<()>) -> Result<usize> {
        let holders = match &self.project.chip.manifest.resource {
            Some(resource) => kube::holders(&self.agent, resource)?,
            None => Vec::new(),
        };
        if !holders.is_empty() {
            kube::cordon(&self.agent, true)?;
            kube::delete(&self.agent, &holders)?;
        }
        let swapped = swap(self);
        if !holders.is_empty() {
            kube::cordon(&self.agent, false)?;
        }
        swapped?;
        kube::wait_ready(&self.agent, self.boot.as_deref().unwrap_or_default())?;
        // Pods its device plugin turned away, until it saw the device back.
        kube::sweep(&self.agent)?;
        Ok(holders.len())
    }

    /// Waits until the guest has the chip's function, bound to its driver
    /// if it has one.
    fn wait_bound(&self) -> Result<()> {
        let pcie = &self.project.chip.manifest.pcie;
        let bound = if self.project.chip.resources.driver.is_some() {
            " && [ -e $d/driver ]"
        } else {
            ""
        };
        self.agent
            .run(&format!(
                "for _ in $(seq 100); do for d in /sys/bus/pci/devices/*; do \
                 [ $(cat $d/vendor) = {:#06x} ] && [ $(cat $d/device) = {:#06x} ]{bound} && exit 0; \
                 done; sleep 0.1; done; exit 1",
                pcie.vendor_id, pcie.device_id
            ))
            .context("the chip did not come back")?;
        Ok(())
    }
}

/// The files of the package in `dir` its server is built from: `ohm.toml`,
/// its register files, `rtl/` and `src/`.
fn hw_inputs(dir: &Path, files: &mut Files) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name == ohm_package::MANIFEST || name.ends_with(".rdl") || name == "rtl" || name == "src"
        {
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
    raw: Option<console::Raw>,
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
            self.raw = Some(console::Raw::new().context("the terminal")?);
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
