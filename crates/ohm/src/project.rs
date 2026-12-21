//! The chip ohm works on, and where what it builds of it goes.

use crate::{glue, ui};
use anyhow::{Context, Result};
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
    /// Cargo's target directory, shared by every chip of the kit:
    /// `$CARGO_TARGET_DIR`, or the kit's `target/`.
    pub(crate) target: PathBuf,
    /// The chip's `target/`: its logs, waveforms, documentation and guest
    /// image.
    pub(crate) out: PathBuf,
}

impl Project {
    /// The chip in `dir` or above it, resolved, with its glue written.
    pub(crate) fn open(kit: &Kit, dir: &Path) -> Result<Self> {
        let chip = chip(dir)?;
        resolve(kit, &chip.dir)?;
        let out = chip.out();
        let manifest = glue::write(kit, &chip, &out.join("crate"))?;
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map_or_else(|| kit.root.join("target"), PathBuf::from);
        Ok(Self {
            chip,
            manifest,
            target,
            out,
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
            .env("CARGO_TARGET_DIR", &self.target)
            .current_dir(&kit.root);
        cargo
    }

    /// Generates the chip's register blocks, and gathers its design's
    /// sources.
    pub(crate) fn sources(&self, kit: &Kit) -> Result<Sources> {
        let generated = self.chip.generate(kit, &self.out)?;
        Ok(self.chip.design(kit, &generated)?.sources()?)
    }

    /// Builds the chip's server, for release, and returns its path.
    pub(crate) fn server(&self, kit: &Kit) -> Result<PathBuf> {
        install(kit, &[Component::Cad, Component::Rdl])?;
        let start = Instant::now();
        ui::status("Building", self.name());
        crate::status(&mut self.cargo(kit, &["build", "--release", "--quiet"]))?;
        let server = self.target.join("release").join(self.name());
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

    /// The names of the chip's links, link 0's first.
    pub(crate) fn links(&self) -> Vec<&str> {
        let others = self.chip.manifest.link.keys().map(String::as_str);
        std::iter::once("host").chain(others).collect()
    }
}

/// The chip in `dir` or above it, as it is: neither resolved nor built.
pub(crate) fn chip(dir: &Path) -> Result<Chip> {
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
    Ok(Chip::open(&dir)?)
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

/// Builds `packages` of the kit's own workspace, for release, as `ohm dev`
/// and `ohm e2e` run them: `ohm-guest` for the guest, and the e2e runner.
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
    }
    crate::status(&mut cargo)
}
