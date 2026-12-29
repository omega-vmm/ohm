//! The chip ohm works on, and where what it builds of it goes.

use crate::glue::{self, Logic};
use crate::ui;
use anyhow::{Context, Result, ensure};
use ohm_build::{Chip, Fetch, Kit, Sources};
use ohm_toolchain::Component;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

/// A chip, opened with its dependencies resolved and its crate written.
pub(crate) struct Project {
    pub(crate) chip: Chip,
    /// The manifest of its Rust crate, which ohm writes in `target/crate/`.
    pub(crate) manifest: PathBuf,
    /// The name of the server that crate builds.
    server: String,
    /// Cargo's target directory, shared by every chip of the kit:
    /// `$CARGO_TARGET_DIR`, or the kit's `target/`.
    pub(crate) target: PathBuf,
    /// The chip's `target/`: its logs, waveforms, documentation and guest
    /// image.
    pub(crate) out: PathBuf,
}

impl Project {
    /// The chip in `dir` or above it, resolved, with its glue written.
    pub(crate) fn open(kit: &Kit, dir: &Path, config: Option<&str>) -> Result<Self> {
        let chip = chip(dir, config)?;
        resolve(kit, &chip.dir)?;
        let out = chip.out();
        let manifest = glue::write(kit, &chip, &out.join("crate"), Logic::Own)?;
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map_or_else(|| kit.root.join("target"), PathBuf::from);
        let server = glue::server_name(&chip, &out.join("crate"), Logic::Own);
        Ok(Self {
            chip,
            manifest,
            server,
            target,
            out,
        })
    }

    /// The same chip, built from `netlist`, what Yosys made of it, and not
    /// from its RTL.
    pub(crate) fn of_netlist(self, kit: &Kit, netlist: &Path) -> Result<Self> {
        self.of(kit, "crate-netlist", Logic::Netlist(netlist))
    }

    /// The same chip at transaction level, built from its model, or from its
    /// device if it is written in Rust.
    pub(crate) fn of_model(self, kit: &Kit) -> Result<Self> {
        ensure!(
            self.chip.model().is_some() || self.chip.rust(),
            "{} has no model: write one in model/lib.rs",
            self.name()
        );
        ensure!(
            self.chip.model().is_none() || !self.chip.manifest.ethernet,
            "{}: a model has no Ethernet port yet",
            self.name()
        );
        self.of(kit, "crate-model", Logic::Model)
    }

    /// The same chip, built from `logic` by a crate in `dir` of its `out`.
    fn of(self, kit: &Kit, dir: &str, logic: Logic<'_>) -> Result<Self> {
        let dir = self.out.join(dir);
        let manifest = glue::write(kit, &self.chip, &dir, logic)?;
        let server = glue::server_name(&self.chip, &dir, logic);
        Ok(Self {
            manifest,
            server,
            ..self
        })
    }

    pub(crate) fn name(&self) -> &str {
        &self.chip.name
    }

    /// `cargo <args>` on the chip's crate.
    pub(crate) fn cargo(&self, kit: &Kit, args: &[&str]) -> Command {
        let mut cargo = Command::new(cargo_bin());
        cargo
            .args(args)
            .arg("--manifest-path")
            .arg(&self.manifest)
            .env("CARGO_TARGET_DIR", self.chip.within(self.target.clone()))
            .current_dir(&kit.root);
        cargo
    }

    /// Generates the chip's register blocks, and gathers its design's
    /// sources.
    pub(crate) fn sources(&self, kit: &Kit) -> Result<Sources> {
        let generated = self.chip.generate(kit, &self.out)?;
        Ok(self.chip.design(kit, &generated)?.sources()?)
    }

    /// Where Cargo puts the chip's server, built for release.
    pub(crate) fn server_path(&self) -> PathBuf {
        let target = self.chip.within(self.target.clone());
        target.join("release").join(&self.server)
    }

    /// Builds the chip's server, for release, and returns its path.
    pub(crate) fn server(&self, kit: &Kit) -> Result<PathBuf> {
        install(kit, &[Component::Cad, Component::Rdl])?;
        let start = Instant::now();
        ui::status("Building", self.name());
        crate::status(&mut self.cargo(kit, &["build", "--release", "--quiet"]))?;
        let server = self.server_path();
        ui::status(
            "Built",
            &format!("{} in {}", server.display(), ui::since(start)),
        );
        Ok(server)
    }

    /// The server's arguments for its Ethernet port, if it has one.
    pub(crate) fn tap<'a>(&self, tap: &'a str) -> Vec<&'a str> {
        if self.chip.manifest.ethernet {
            vec!["--tap", tap]
        } else {
            Vec::new()
        }
    }

    /// The IOMMU in front of the chip: VT-d for one with Address
    /// Translation Services, which virtio-iommu lacks.
    pub(crate) fn iommu(&self) -> &'static str {
        let m = &self.chip.manifest;
        if m.pcie.ats || m.link.values().any(|l| l.pcie.ats) {
            "intel"
        } else {
            "virtio"
        }
    }
}

/// The chip in `dir` or above it, in configuration `config` if one is named,
/// as it is: neither resolved nor built.
pub(crate) fn chip(dir: &Path, config: Option<&str>) -> Result<Chip> {
    // A manifest that does not parse is taken for the chip's, so that what
    // is wrong with it is shown.
    let is_chip = |d: &Path| {
        ohm_package::Package::open(d).map_or_else(
            |_| d.join(ohm_package::MANIFEST).is_file(),
            |p| p.tables.contains_key("chip"),
        )
    };
    let dir = root(dir, is_chip).with_context(|| {
        format!(
            "{} is not in a chip: no ohm.toml with a [chip] here or above",
            dir.display()
        )
    })?;
    Ok(Chip::open_in(&dir, config)?)
}

/// The package directory at or above `dir` that `is` takes.
pub(crate) fn root(dir: &Path, is: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let dir = std::path::absolute(dir).ok()?;
    dir.ancestors().find(|d| is(d)).map(Path::to_path_buf)
}

/// Resolves the dependencies of the package in `dir`, fetching what git
/// dependencies it must, and writes its `ohm.lock`.
pub(crate) fn resolve(kit: &Kit, dir: &Path) -> Result<ohm_build::Design> {
    let start = Instant::now();
    let design = ohm_build::design(kit, dir, Fetch::online())?;
    design.lock().write(&dir.join(ohm_build::LOCK))?;
    let count = design.packages().len();
    ui::status(
        "Resolved",
        &format!(
            "{count} package{} in {}",
            if count == 1 { "" } else { "s" },
            ui::since(start)
        ),
    );
    Ok(design)
}

/// Installs `components` of the kit's toolchain, unless they are.
pub(crate) fn install(kit: &Kit, components: &[Component]) -> Result<()> {
    for &component in components {
        kit.toolchain
            .install(component, &mut |verb, what| ui::status(verb, what))
            .with_context(|| format!("installing {component}"))?;
    }
    Ok(())
}

pub(crate) fn cargo_bin() -> PathBuf {
    std::env::var_os("CARGO").map_or_else(|| "cargo".into(), PathBuf::from)
}

/// Builds `packages` of the kit's own workspace, for release, as a lab runs
/// them: `ohm-guest`, for its guests.
pub(crate) fn build_kit(kit: &Kit, packages: &[&str], target: Option<&str>) -> Result<()> {
    let mut cargo = Command::new(cargo_bin());
    cargo
        .args(["build", "--release", "--quiet", "--manifest-path"])
        .arg(kit.root.join("Cargo.toml"))
        .current_dir(&kit.root);
    for package in packages {
        cargo.args(["-p", package]);
    }
    if let Some(target) = target {
        cargo.args(["--target", target]);
        if cfg!(target_os = "macos") {
            // Its cc links no ELF; the toolchain's own linker does.
            let target = target.replace('-', "_").to_uppercase();
            cargo.env(format!("CARGO_TARGET_{target}_LINKER"), "rust-lld");
        }
    }
    crate::status(&mut cargo)
}
