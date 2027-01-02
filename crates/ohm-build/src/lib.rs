//! Builds a chip from its directory: an ohm package, whose `ohm.toml` has a
//! `[chip]` table, `regs.rdl` and the RTL in `rtl/`, its top module named
//! after the chip.
//!
//! The build script of a chip's crate calls `build`, which generates its
//! register block and packages, Verilates it, and writes `chip.rs` for its
//! `lib.rs` to include: its `regs` and `IDENTITY`, those of each other link in
//! a module named after it, `LINKS`, the core's model, and `Top`, the chip on
//! the AXI bridge in Rust. The standard IP and the simulator come from the kit
//! this crate is part of, and the tools from its toolchain, so a chip may live
//! anywhere.
//!
//! A chip written in Rust has `src/lib.rs` and no `rtl/`: its device is the
//! type its `lib.rs` names after the chip in `CamelCase`, which implements
//! `ohm_sim::bridge::Device`, and `Top` is it on the bridge. Nothing of it
//! is Verilated.
//!
//! A chip may also have a model, in `model/lib.rs`, before its RTL or beside
//! it: a type of the same name that implements `ohm_sim::model::Model`.
//! `build_model` builds the chip from that, at transaction level.

mod core;
mod grade;
mod manifest;
mod rdl;
mod resources;
mod rust;
mod sv;

pub use grade::{Goal, Grade, Metric, SYNTH_METRICS, TIMING_METRICS, runs};
pub use manifest::{Config, Link, Manifest, Msix, Param, Pcie, Sriov, Timing};
pub use ohm_package::{Design, Fetch, LOCK, Lock};
pub use ohm_verilator::{Sources, Tool, Toolchain};
pub use resources::{
    Chart, Check as CheckTable, DevicePlugin as DevicePluginTable, Driver as DriverTable,
    Guest as GuestTable, Hw, Image, Lab as LabTable, Live, Resources, Setup as LabSetup, Trigger,
};

use ohm_cache::{CommandError, run};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{fmt, io};

/// Why a chip could not be built.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ChipError {
    /// A file or directory could not be read or written.
    #[error("{}: {source}", path.display())]
    Io {
        /// The file or directory.
        path: PathBuf,
        /// Why.
        source: io::Error,
    },
    /// One of the chip's files says what the chip cannot be.
    #[error("{}: {why}", path.display())]
    Invalid {
        /// The file: its manifest, a register file, its top module or its
        /// Kbuild.
        path: PathBuf,
        /// What is wrong.
        why: String,
    },
    /// A name that cannot be a chip's.
    #[error("{0}: a chip's name is lower case letters, digits and _")]
    Name(String),
    /// `rdl.py`'s description of the registers did not parse.
    #[error("rdl.py: {0}")]
    Registers(#[from] serde_json::Error),
    /// `build` was run outside a build script: this variable is unset.
    #[error("{0}: not a build script")]
    NotBuildScript(&'static str),
    /// A tool failed.
    #[error(transparent)]
    Command(#[from] CommandError),
    /// A package could not be read or resolved.
    #[error(transparent)]
    Package(#[from] ohm_package::PackageError),
    /// A tool of the toolchain is missing.
    #[error(transparent)]
    Toolchain(#[from] ohm_toolchain::ToolchainError),
    /// Verilator could not build the model.
    #[error(transparent)]
    Verilate(#[from] ohm_verilator::BuildError),
}

impl ChipError {
    fn invalid(path: &Path, why: impl fmt::Display) -> Self {
        Self::Invalid {
            path: path.to_path_buf(),
            why: why.to_string(),
        }
    }
}

/// What a chip builds with: the standard IP of `ip/`, the simulator and
/// its crates, and the toolchain the kit pins.
#[derive(Clone, Debug)]
pub struct Kit {
    pub root: PathBuf,
    pub toolchain: Toolchain,
}

impl Kit {
    /// The kit at `root`.
    pub fn open(root: &Path) -> Result<Self, ChipError> {
        let root = root.canonicalize().map_err(|e| io(root, e))?;
        let toolchain = Toolchain::load(&root)?;
        Ok(Self { root, toolchain })
    }

    /// The kit this crate is part of, as a chip's build script uses it.
    pub fn here() -> Result<Self, ChipError> {
        Self::open(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
    }

    /// A tool of its toolchain.
    pub fn tool(&self, tool: Tool) -> Result<PathBuf, ChipError> {
        Ok(self.toolchain.find(tool)?)
    }

    /// The standard IP package `name`, if the kit has it.
    pub fn ip(&self, name: &str) -> Option<PathBuf> {
        let dir = self.root.join("ip").join(name);
        dir.join(ohm_package::MANIFEST).is_file().then_some(dir)
    }

    /// `tool` on `SystemRDL`, with `args`, then `-I` and each IP block's
    /// directory, where `include`s are found.
    pub fn rdl<I, S>(&self, tool: Tool, args: I) -> Result<Command, ChipError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = Command::new(self.tool(tool)?);
        command.args(args);
        for dir in self.ip_dirs()? {
            command.arg("-I").arg(dir);
        }
        Ok(command)
    }

    /// The directory of each IP block, where its RDL is.
    fn ip_dirs(&self) -> Result<Vec<PathBuf>, ChipError> {
        let ip = self.root.join("ip");
        let mut dirs: Vec<_> = (std::fs::read_dir(&ip).map_err(|e| io(&ip, e))?)
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        Ok(dirs)
    }
}

/// A chip's directory.
#[derive(Clone, Debug)]
pub struct Chip {
    /// Its package's name, which its top module and registers share.
    pub name: String,
    pub version: ohm_package::Version,
    pub dir: PathBuf,
    /// The configuration of `[chip.config]` it is in, whose values its
    /// parameters have, if not its own.
    pub config: Option<String>,
    /// Its `[chip]`.
    pub manifest: Manifest,
    /// Its resources, from the tables beside `[chip]`.
    pub resources: Resources,
}

impl Chip {
    /// The chip in `dir`.
    pub fn open(dir: &Path) -> Result<Self, ChipError> {
        Self::open_in(dir, None)
    }

    /// The chip in `dir`, in configuration `config`, if one is named.
    pub fn open_in(dir: &Path, config: Option<&str>) -> Result<Self, ChipError> {
        let package = ohm_package::Package::open(dir)?;
        let path = package.manifest();
        let table = (package.tables.get("chip").cloned())
            .ok_or_else(|| ChipError::invalid(&path, "no [chip]"))?;
        let mut manifest: Manifest =
            (table.try_into()).map_err(|e| ChipError::invalid(&path, format!("[chip]: {e}")))?;
        (manifest.check_configs())
            .and_then(|()| config.map_or(Ok(()), |c| manifest.configure(c)))
            .and_then(|()| manifest.check_params())
            .map_err(|e| ChipError::invalid(&path, format!("[chip]: {e}")))?;
        let resources = Resources::of(&package.tables, &package.name, &package.dir)
            .map_err(|e| ChipError::invalid(&path, e))?;
        Ok(Self {
            name: package.name,
            version: package.version,
            dir: package.dir,
            config: config.map(str::to_owned),
            manifest,
            resources,
        })
    }

    /// Whether it is written in Rust: it has `src/lib.rs`, and no `rtl/`.
    pub fn rust(&self) -> bool {
        self.dir.join("src/lib.rs").is_file() && !self.dir.join("rtl").exists()
    }

    /// Its model at transaction level, if it has one: `model/lib.rs`.
    pub fn model(&self) -> Option<PathBuf> {
        let path = self.dir.join("model/lib.rs");
        path.is_file().then_some(path)
    }

    /// Whether its model is all there is of its logic: it has no `rtl/` yet,
    /// and is not written in Rust.
    pub fn only_model(&self) -> bool {
        self.model().is_some() && !self.rust() && !self.dir.join("rtl").exists()
    }

    /// Its Linux driver, if it has one: `driver/`, where its Makefile builds
    /// a kernel module, and the module's name, its Kbuild's `obj-m`.
    pub fn driver(&self) -> Result<Option<(PathBuf, String)>, ChipError> {
        let dir = self.dir.join("driver");
        let kbuild = dir.join("Kbuild");
        if !kbuild.is_file() {
            return Ok(None);
        }
        let name = read(&kbuild)?
            .lines()
            .find_map(|line| {
                let objects = line.strip_prefix("obj-m")?.trim_start();
                let objects = objects
                    .strip_prefix(":=")
                    .or_else(|| objects.strip_prefix("+="))?;
                objects.trim().strip_suffix(".o").map(str::to_owned)
            })
            .ok_or_else(|| ChipError::invalid(&kbuild, "no obj-m, the module"))?;
        Ok(Some((dir, name)))
    }

    /// Its `Dockerfile`, if it has one: the image of the pods of its
    /// guest on Ubuntu.
    pub fn dockerfile(&self) -> Option<PathBuf> {
        let path = self.dir.join("Dockerfile");
        path.is_file().then_some(path)
    }

    /// Its Helm chart, `chart/`, if it has one: installed in its guest's
    /// Kubernetes before the check.
    pub fn chart(&self) -> Option<PathBuf> {
        let dir = self.dir.join("chart");
        dir.join("Chart.yaml").is_file().then_some(dir)
    }

    /// The files of its `guest/`, which each guest has in its `PATH`.
    pub fn guest_files(&self) -> Result<Vec<PathBuf>, ChipError> {
        files(&self.dir.join("guest"))
    }

    /// The files of the directories `[guest]` names, each with its path in
    /// the chip, where a guest has it under `/opt/ohm/chip/`.
    pub fn guest_data(&self) -> Result<Vec<(PathBuf, String)>, ChipError> {
        let mut data = Vec::new();
        for dir in &self.resources.guest.dirs {
            for file in files(&self.dir.join(dir))? {
                let name = file.strip_prefix(&self.dir).unwrap_or(&file);
                let name = name.to_string_lossy().into_owned();
                data.push((file, name));
            }
        }
        Ok(data)
    }

    /// The name of its device's type, if it is written in Rust, and of its
    /// model's.
    pub fn device_type(&self) -> String {
        camel_case(&self.name)
    }

    /// Its manifest, `ohm.toml`.
    pub fn manifest_path(&self) -> PathBuf {
        self.dir.join(ohm_package::MANIFEST)
    }

    /// Generates the register block of each link and the chip's package in
    /// `out`, and checks `[chip]` against the registers. Files that would
    /// not change are left alone.
    pub fn generate(&self, kit: &Kit, out: &Path) -> Result<Generated, ChipError> {
        let manifest = self.manifest_path();
        let library = out.join("gen");
        let scratch = out.join("peakrdl");
        let regs = self.regblock(kit, "regs", &self.manifest.pcie, &scratch, &library)?;
        let groups = core::groups(&read(&kit.root.join(SVH))?);
        let mut links = Vec::new();
        for (name, link) in &self.manifest.link {
            core::check_link_name(name, &groups).map_err(|e| ChipError::invalid(&manifest, e))?;
            let regs = self.regblock(kit, name, &link.pcie, &scratch, &library)?;
            links.push((name.clone(), regs));
        }

        let package = library.join(format!("{}_pcie_pkg.sv", self.name));
        write(&package, &sv::package(self, &regs, &links))?;
        let mut files = vec![package];
        if !self.manifest.params.is_empty() {
            let params = library.join(format!("{}_params_pkg.sv", self.name));
            write(&params, &sv::params(self))?;
            files.push(params);
        }
        for addrmap in std::iter::once(&regs).chain(links.iter().map(|(_, r)| r)) {
            let name = &addrmap.name;
            files.push(library.join(format!("{name}_pkg.sv")));
            files.push(library.join(format!("{name}.sv")));
        }
        Ok(Generated { files, regs, links })
    }

    /// The chip's packages: its own, the kit's `axi`, whose ports it has,
    /// and those it depends on: the kit's standard IP by version, git's at
    /// the commits of its `ohm.lock` where they still match.
    pub fn packages(&self, kit: &Kit, fetch: Fetch) -> Result<Design, ChipError> {
        let lock = Lock::read(&self.lock_path())?;
        let mut design = (Design::new().fetch(fetch).locked(lock)).library(kit.root.join("ip"));
        design.package(&kit.root.join("ip/axi"))?;
        design.package(&self.dir)?;
        Ok(design)
    }

    /// The chip's design: its packages, from the cache, and what
    /// `generate` made.
    pub fn design(&self, kit: &Kit, generated: &Generated) -> Result<Design, ChipError> {
        let mut design = self.packages(kit, Fetch::offline())?;
        design.files(generated.files.iter().cloned());
        Ok(design)
    }

    /// Its `target/`: what is generated from it, its crate, and its logs;
    /// or a configuration's own, `target/config/<name>/`.
    pub fn out(&self) -> PathBuf {
        self.within(self.dir.join("target"))
    }

    /// `dir`, or its configuration's directory there, so that builds of the
    /// chip in one do not take the place of those in another.
    pub fn within(&self, dir: PathBuf) -> PathBuf {
        match &self.config {
            Some(config) => dir.join("config").join(config),
            None => dir,
        }
    }

    /// Its lock file, `ohm.lock`.
    pub fn lock_path(&self) -> PathBuf {
        self.dir.join(LOCK)
    }

    /// The register file of a link, `<file>.rdl`: the addrmap
    /// `<chip>_regs` of link 0's `regs.rdl`, `<chip>_<file>_regs` of
    /// another's. Generates its block in `library`, and checks that `pcie`
    /// has room for it.
    fn regblock(
        &self,
        kit: &Kit,
        file: &str,
        pcie: &Pcie,
        scratch: &Path,
        library: &Path,
    ) -> Result<rdl::Regs, ChipError> {
        let rdl = self.dir.join(format!("{file}.rdl"));
        let addrmap = self.addrmap(file);
        let blocks = [format!("{addrmap}.sv"), format!("{addrmap}_pkg.sv")];
        // PeakRDL runs only when what it is made from has changed.
        let (json, stamp) = (
            scratch.join(format!("{addrmap}.json")),
            scratch.join(format!("{addrmap}.stamp")),
        );
        let made = rdl::stamp(kit, &rdl, pcie.caps_at())?;
        let fresh = read(&stamp).is_ok_and(|s| s == made)
            && blocks.iter().all(|f| library.join(f).is_file());
        let elaborated = if fresh {
            read(&json)?
        } else {
            rdl::elaborate(kit, &rdl, pcie.caps_at())?
        };
        let regs = rdl::parse(&elaborated)?;
        if regs.name != addrmap {
            return Err(ChipError::invalid(
                &rdl,
                format!("the addrmap is {}; name it {addrmap}", regs.name),
            ));
        }
        (pcie.check(regs.size)).map_err(|e| ChipError::invalid(&self.manifest_path(), e))?;
        if (pcie.bar1 != 0 || pcie.bar3 != 0) && !(self.only_model() || self.rust()) {
            let why = "bar1 and bar3 are for a chip without RTL: its shell has BAR0 and BAR2";
            return Err(ChipError::invalid(&self.manifest_path(), why));
        }
        if !fresh {
            let args = ["regblock", "--cpuif", "axi4-lite-flat", "-o"].map(OsStr::new);
            let args = args
                .into_iter()
                .chain([scratch.as_os_str(), rdl.as_os_str()]);
            run(&mut kit.rdl(Tool::Peakrdl, args)?)?;
            for file in &blocks {
                write(&library.join(file), &read(&scratch.join(file))?)?;
            }
            write(&json, &elaborated)?;
            write(&stamp, &made)?;
        }
        Ok(regs)
    }

    /// The addrmap of register file `<file>.rdl`.
    pub fn addrmap(&self, file: &str) -> String {
        if file == "regs" {
            format!("{}_regs", self.name)
        } else {
            format!("{}_{file}_regs", self.name)
        }
    }
}

/// The files in `dir`, but not in directories of it, by name; none if it is
/// not there.
fn files(dir: &Path) -> Result<Vec<PathBuf>, ChipError> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| io(dir, e))? {
        let path = entry.map_err(|e| io(dir, e))?.path();
        if path.is_file() {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// The design of the package in `dir`, its dependencies resolved as
/// `fetch` allows: a chip's, with the kit's `axi`, or another package's.
pub fn design(kit: &Kit, dir: &Path, fetch: Fetch) -> Result<Design, ChipError> {
    let package = ohm_package::Package::open(dir)?;
    if package.tables.contains_key("chip") {
        return Chip::open(dir)?.packages(kit, fetch);
    }
    let lock = Lock::read(&dir.join(LOCK))?;
    let mut design = (Design::new().fetch(fetch).locked(lock)).library(kit.root.join("ip"));
    design.package(dir)?;
    Ok(design)
}

/// Checks that `name` may name a chip: lower case letters, digits and _,
/// as its top module's name and Cargo package's may both be.
pub fn check_name(name: &str) -> Result<(), ChipError> {
    let valid = name.starts_with(|c: char| c.is_ascii_lowercase())
        && (name.chars()).all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if valid {
        Ok(())
    } else {
        Err(ChipError::Name(name.to_owned()))
    }
}

/// `name` in `CamelCase`: `virtio_net0` is `VirtioNet0`.
pub fn camel_case(name: &str) -> String {
    (name.split('_'))
        .map(|w| {
            let mut c = w.chars();
            c.next().map_or_else(String::new, |f| {
                f.to_ascii_uppercase().to_string() + c.as_str()
            })
        })
        .collect()
}

/// What `Chip::generate` made.
#[derive(Debug)]
pub struct Generated {
    /// The chip's package and register blocks.
    pub files: Vec<PathBuf>,
    regs: rdl::Regs,
    /// The registers of each link but link 0, by name.
    links: Vec<(String, rdl::Regs)>,
}

/// The groups of ports a core declares.
const SVH: &str = "ip/axi/rtl/pcie_core.svh";

/// Builds the chip in `dir` from its crate's build script; a build that
/// fails exits.
pub fn build(dir: &str) {
    build_in(dir, None, None);
}

/// `build`, of the chip in configuration `config`, if one is named, at
/// transaction level: of its model, or its device if it is written in Rust.
pub fn build_model(dir: &str, config: Option<&str>) {
    or_exit(try_build(Path::new(dir), config, &Logic::Model));
}

/// What a chip is built from.
enum Logic<'a> {
    /// Its RTL, or its device in Rust.
    Own,
    /// The Verilog Yosys made of its RTL.
    Netlist(&'a Path),
    /// Its model.
    Model,
}

/// `build`, of the chip in configuration `config`, if one is named; and
/// from `netlist`, the Verilog Yosys made of it, if there is one, in place
/// of its RTL.
pub fn build_in(dir: &str, config: Option<&str>, netlist: Option<&str>) {
    let logic = netlist.map_or(Logic::Own, |n| Logic::Netlist(Path::new(n)));
    or_exit(try_build(Path::new(dir), config, &logic));
}

#[expect(clippy::exit, reason = "a build script fails by exiting non-zero")]
fn or_exit(built: Result<(), ChipError>) {
    if let Err(e) = built {
        eprintln!("\n\nerror: {e}\n\n");
        std::process::exit(1);
    }
}

fn try_build(dir: &Path, config: Option<&str>, logic: &Logic<'_>) -> Result<(), ChipError> {
    let env = |var| std::env::var(var).map_err(|_| ChipError::NotBuildScript(var));
    let out = PathBuf::from(env("OUT_DIR")?);
    let chip = Chip::open_in(dir, config)?;
    let crate_name = env("CARGO_PKG_NAME")?;
    if crate_name != chip.name {
        return Err(ChipError::invalid(
            &chip.manifest_path(),
            format!("the chip is {}, its crate {crate_name}", chip.name),
        ));
    }
    // Not the lock when it is not there, as Cargo would then run this every
    // build: it appears with a git dependency, which changes `ohm.toml`.
    let rdls = (chip.manifest.link.keys()).map(|l| chip.dir.join(format!("{l}.rdl")));
    let lock = Some(chip.lock_path()).filter(|p| p.is_file());
    for path in [chip.manifest_path(), chip.dir.join("regs.rdl")]
        .into_iter()
        .chain(rdls)
        .chain(lock)
    {
        println!("cargo::rerun-if-changed={}", path.display());
    }
    println!("cargo::rerun-if-env-changed=OHM_CACHE");
    let modeled = matches!(logic, Logic::Model);
    if !modeled && chip.only_model() {
        let why = "the chip has a model and no rtl/ yet: --model builds it from that";
        return Err(ChipError::invalid(&chip.dir, why));
    }
    let kit = Kit::here()?;
    // What is generated and Verilated goes in the chip's `target/`, where
    // the builds of every profile share it, one at a time.
    let work = chip.out();
    std::fs::create_dir_all(&work).map_err(|e| io(&work, e))?;
    let lock = work.join(".lock");
    let held = std::fs::File::create(&lock).map_err(|e| io(&lock, e))?;
    held.lock().map_err(|e| io(&lock, e))?;
    let generated = chip.generate(&kit, &work)?;
    if modeled || chip.rust() {
        let code = rust::device(&chip, &generated.regs, &generated.links, modeled);
        return write_formatted(&out.join("chip.rs"), &code);
    }
    let (sources, verilated) = match logic {
        Logic::Netlist(netlist) => (netlist_sources(netlist, &work)?, "verilated-netlist"),
        Logic::Own | Logic::Model => (chip.design(&kit, &generated)?.sources()?, "verilated"),
    };
    let model = ohm_verilator::Verilate::new()
        .root(&kit.root)
        .dir(work.join(verilated))
        .model(&chip.name, &sources)?;
    ohm_verilator::link()?;
    let svh = read(&kit.root.join(SVH))?;
    let code = rust::chip(&chip, &generated.regs, &generated.links, &model, &svh)
        .map_err(|e| ChipError::invalid(&dir.join(format!("rtl/{}.sv", chip.name)), e))?;
    write_formatted(&out.join("chip.rs"), &code)
}

/// `netlist` alone, which Verilator is to neither lint, as no one wrote it,
/// nor trace, as its names are Yosys's. UNOPTFLAT, of a bus whose bits are
/// driven one by one from each other, is off by name or not at all.
fn netlist_sources(netlist: &Path, work: &Path) -> Result<Sources, ChipError> {
    let config = work.join("netlist.vlt");
    write(
        &config,
        "`verilator_config\nlint_off -file \"*\"\nlint_off -rule UNOPTFLAT\n\
         tracing_off -file \"*\"\n",
    )?;
    Ok(Sources {
        files: vec![netlist.to_path_buf()],
        include_dirs: Vec::new(),
        configs: vec![config],
        inputs: vec![netlist.to_path_buf()],
    })
}

/// Writes `code` to `path`, and formats it there if rustfmt can.
fn write_formatted(path: &Path, code: &str) -> Result<(), ChipError> {
    write(path, code)?;
    let rustfmt = std::env::var_os("RUSTFMT").unwrap_or_else(|| "rustfmt".into());
    drop(
        Command::new(rustfmt)
            .args(["--edition", "2024"])
            .arg(path)
            .status(),
    );
    Ok(())
}

fn io(path: &Path, e: io::Error) -> ChipError {
    ChipError::Io {
        path: path.to_path_buf(),
        source: e,
    }
}

fn read(path: &Path) -> Result<String, ChipError> {
    std::fs::read_to_string(path).map_err(|e| io(path, e))
}

/// Writes `contents` to `path` unless it has them already, so that what
/// depends on it is not rebuilt.
fn write(path: &Path, contents: &str) -> Result<(), ChipError> {
    if std::fs::read_to_string(path).is_ok_and(|c| c == contents) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| io(dir, e))?;
    }
    std::fs::write(path, contents).map_err(|e| io(path, e))
}
