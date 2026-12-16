//! Builds a chip from its directory: `chip.toml`, `regs.rdl` and the RTL in
//! `rtl/`, its top module named after the chip.
//!
//! A chip's build script calls `build`, which generates its register block
//! and packages, Verilates it, and writes `chip.rs` for its `lib.rs` to
//! include: its `regs`, its `IDENTITY`, those of each other link in a
//! module named after it, the core's model, and `Top`, the chip on the AXI
//! bridge in Rust. The IP library and the tools come from
//! the checkout of this crate, `Kit::here`, so a chip may live anywhere.

mod core;
mod manifest;
mod rdl;
mod rust;
mod sv;

pub use manifest::{Link, Manifest, Msix, Pcie, Sriov};

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug)]
pub struct ChipError(String);

impl ChipError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for ChipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ChipError {}

impl From<verilate::BuildError> for ChipError {
    fn from(e: verilate::BuildError) -> Self {
        Self(e.to_string())
    }
}

/// The IP library, the RTL tools and the simulator a chip builds with.
#[derive(Clone, Debug)]
pub struct Kit {
    pub root: PathBuf,
}

impl Kit {
    /// The checkout this crate is in.
    pub fn here() -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        Self {
            root: root.canonicalize().unwrap_or(root),
        }
    }

    /// A tool the kit sets up, at `path` in it.
    pub fn tool(&self, path: &str) -> Result<PathBuf, ChipError> {
        let tool = self.root.join(path);
        if !tool.exists() {
            return Err(ChipError::new(format!(
                "no {}: run `make -C {} fetch-cad venv`",
                tool.display(),
                self.root.display()
            )));
        }
        Ok(tool)
    }

    /// The directory of each IP block, where its RDL is.
    pub fn ip_dirs(&self) -> Result<Vec<PathBuf>, ChipError> {
        let ip = self.root.join("ip");
        let mut dirs: Vec<_> = (std::fs::read_dir(&ip).map_err(|e| io(&ip, &e))?)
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
    /// Its Cargo package's name, which its top module and registers share.
    pub name: String,
    pub dir: PathBuf,
    pub manifest: Manifest,
}

impl Chip {
    /// The chip in `dir`.
    pub fn open(dir: &Path) -> Result<Self, ChipError> {
        #[derive(serde::Deserialize)]
        struct Cargo {
            package: Package,
        }
        #[derive(serde::Deserialize)]
        struct Package {
            name: String,
        }
        let cargo: Cargo = parse(&dir.join("Cargo.toml"))?;
        Self::new(cargo.package.name, dir)
    }

    fn new(name: String, dir: &Path) -> Result<Self, ChipError> {
        let valid = name.starts_with(|c: char| c.is_ascii_lowercase())
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        if !valid {
            return Err(ChipError::new(format!(
                "{name}: a chip's name is lower case letters, digits and _, as its top module's is"
            )));
        }
        Ok(Self {
            manifest: parse(&dir.join("chip.toml"))?,
            name,
            dir: dir.to_path_buf(),
        })
    }

    /// The `FuseSoC` core of the chip's RTL.
    pub fn core(&self) -> String {
        format!("omega:chip:{}", self.name)
    }

    /// Its RTL, packages first: `rtl/*.sv`, and the headers there.
    pub fn sources(&self) -> Result<(Vec<PathBuf>, Vec<PathBuf>), ChipError> {
        let rtl = self.dir.join("rtl");
        let mut files: Vec<_> = (std::fs::read_dir(&rtl).map_err(|e| io(&rtl, &e))?)
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        files.sort_by_key(|p| (!p.to_string_lossy().ends_with("_pkg.sv"), p.clone()));
        let ext = |p: &PathBuf, e| p.extension().is_some_and(|x| x == e);
        let sv = files.iter().filter(|p| ext(p, "sv")).cloned().collect();
        let svh = files.iter().filter(|p| ext(p, "svh")).cloned().collect();
        Ok((sv, svh))
    }

    /// Generates the register block of each link, the chip's packages and
    /// its `FuseSoC` core in `out`, the library to find the core in, and
    /// checks `chip.toml` against the registers. Files that would not
    /// change are left alone.
    pub fn generate(&self, kit: &Kit, out: &Path) -> Result<Generated, ChipError> {
        let manifest = self.dir.join("chip.toml");
        let library = out.join("gen");
        let scratch = out.join("peakrdl");
        let regs = self.regblock(kit, "regs", &self.manifest.pcie, &scratch, &library)?;
        if self.manifest.pcie.total_vfs() != 0 && regs.window != 0 {
            return Err(ChipError::new(
                "a virtio_pci_cfg_cap with VFs is not supported",
            ));
        }
        let groups = core::groups(&read(&kit.root.join(SVH))?);
        let mut links = Vec::new();
        for (name, link) in &self.manifest.link {
            core::check_link_name(name, &groups)
                .map_err(|e| ChipError::new(format!("{}: {e}", manifest.display())))?;
            let regs = self.regblock(kit, name, &link.pcie, &scratch, &library)?;
            if !regs.caps.is_empty() {
                return Err(ChipError::new(format!(
                    "{name}.rdl: capabilities are link 0's alone"
                )));
            }
            links.push((name.clone(), regs));
        }

        let (sv, svh) = self.sources()?;
        write(
            &library.join(format!("{}_pcie_pkg.sv", self.name)),
            &sv::package(self, &regs),
        )?;
        write(
            &library.join(format!("{}.core", self.name)),
            &sv::core(self, &sv, &svh),
        )?;
        Ok(Generated {
            library,
            regs,
            links,
        })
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
        let regs = rdl::elaborate(kit, &rdl)?;
        let addrmap = self.addrmap(file);
        if regs.name != addrmap {
            return Err(ChipError::new(format!(
                "{}: the addrmap is {}; name it {addrmap}",
                rdl.display(),
                regs.name
            )));
        }
        (pcie.check(regs.size)).map_err(|e| {
            ChipError::new(format!("{}: {e}", self.dir.join("chip.toml").display()))
        })?;
        let mut peakrdl = Command::new(kit.tool(".venv/bin/peakrdl")?);
        peakrdl
            .args(["regblock", "--cpuif", "axi4-lite-flat", "-o"])
            .arg(scratch)
            .arg(&rdl);
        for dir in kit.ip_dirs()? {
            peakrdl.arg("-I").arg(dir);
        }
        output(&mut peakrdl)?;
        for file in [format!("{addrmap}.sv"), format!("{addrmap}_pkg.sv")] {
            write(&library.join(&file), &read(&scratch.join(&file))?)?;
        }
        Ok(regs)
    }

    /// The addrmap of register file `<file>.rdl`.
    pub(crate) fn addrmap(&self, file: &str) -> String {
        if file == "regs" {
            format!("{}_regs", self.name)
        } else {
            format!("{}_{file}_regs", self.name)
        }
    }
}

/// Checks that `name` may name a chip: lower case letters, digits and _,
/// as its top module's name and Cargo package's may both be.
pub fn check_name(name: &str) -> Result<(), ChipError> {
    let valid = name.starts_with(|c: char| c.is_ascii_lowercase())
        && (name.chars()).all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if valid {
        Ok(())
    } else {
        Err(ChipError::new(format!(
            "{name}: a chip's name is lower case letters, digits and _"
        )))
    }
}

/// What `Chip::generate` made.
#[derive(Debug)]
pub struct Generated {
    /// The directory of the chip's `FuseSoC` core, a library for `FuseSoC`.
    pub library: PathBuf,
    regs: rdl::Regs,
    /// The registers of each link but link 0, by name.
    links: Vec<(String, rdl::Regs)>,
}

/// The groups of ports a core declares.
const SVH: &str = "ip/axi/rtl/pcie_core.svh";

/// Builds the chip whose build script this is; a build that fails exits.
#[expect(clippy::exit, reason = "a build script fails by exiting non-zero")]
pub fn build() {
    if let Err(e) = try_build() {
        eprintln!("\n\nerror: {e}\n\n");
        std::process::exit(1);
    }
}

fn try_build() -> Result<(), ChipError> {
    let env =
        |var| std::env::var(var).map_err(|_| ChipError::new(format!("{var}: not a build script")));
    let dir = PathBuf::from(env("CARGO_MANIFEST_DIR")?);
    let out = PathBuf::from(env("OUT_DIR")?);
    let chip = Chip::new(env("CARGO_PKG_NAME")?, &dir)?;
    let rdls = chip.manifest.link.keys().map(|l| format!("{l}.rdl"));
    for path in ["chip.toml".into(), "regs.rdl".into(), "rtl".into()]
        .into_iter()
        .chain(rdls)
    {
        println!("cargo::rerun-if-changed={}", dir.join(path).display());
    }
    let kit = Kit::here();
    let generated = chip.generate(&kit, &out)?;
    let model = verilate::Verilate::new()
        .root(&kit.root)
        .library(&generated.library)
        .model(&chip.core())?;
    verilate::link()?;
    let svh = read(&kit.root.join(SVH))?;
    let code = rust::chip(&chip, &generated.regs, &generated.links, &model, &svh)
        .map_err(|e| ChipError::new(format!("{}/rtl/{}.sv:\n{e}", dir.display(), chip.name)))?;
    let path = out.join("chip.rs");
    write(&path, &code)?;
    let rustfmt = std::env::var_os("RUSTFMT").unwrap_or_else(|| "rustfmt".into());
    drop(
        Command::new(rustfmt)
            .args(["--edition", "2024"])
            .arg(&path)
            .status(),
    );
    Ok(())
}

fn parse<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, ChipError> {
    toml::from_str(&read(path)?).map_err(|e| ChipError::new(format!("{}: {e}", path.display())))
}

fn io(path: &Path, e: &std::io::Error) -> ChipError {
    ChipError::new(format!("{}: {e}", path.display()))
}

fn read(path: &Path) -> Result<String, ChipError> {
    std::fs::read_to_string(path).map_err(|e| io(path, &e))
}

/// Writes `contents` to `path` unless it has them already, so that what
/// depends on it is not rebuilt.
fn write(path: &Path, contents: &str) -> Result<(), ChipError> {
    if std::fs::read_to_string(path).is_ok_and(|c| c == contents) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| io(dir, &e))?;
    }
    std::fs::write(path, contents).map_err(|e| io(path, &e))
}

fn output(command: &mut Command) -> Result<String, ChipError> {
    let describe = format!("{command:?}");
    let out = (command.output()).map_err(|e| ChipError::new(format!("{describe}: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(ChipError::new(format!(
            "{describe} failed:\n{}",
            stderr.trim_end()
        )));
    }
    String::from_utf8(out.stdout).map_err(|e| ChipError::new(format!("{describe}: {e}")))
}
