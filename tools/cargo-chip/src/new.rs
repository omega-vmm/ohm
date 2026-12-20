//! `cargo chip new`: a chip from `template/`, its name for `mychip`.

use anyhow::{Context, Result, bail, ensure};
use chip_build::Kit;
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

const TEMPLATE: &[(&str, &str)] = &[
    ("build.rs", include_str!("../template/build.rs")),
    ("chip.toml", include_str!("../template/chip.toml")),
    ("regs.rdl", include_str!("../template/regs.rdl")),
    ("rtl/mychip.sv", include_str!("../template/rtl/mychip.sv")),
    ("src/lib.rs", include_str!("../template/src/lib.rs")),
    ("src/main.rs", include_str!("../template/src/main.rs")),
    ("tests/sum.rs", include_str!("../template/tests/sum.rs")),
];

pub(crate) fn chip(kit: &Kit, path: &Path) -> Result<()> {
    ensure!(!path.exists(), "{} exists", path.display());
    let name =
        (path.file_name().and_then(|n| n.to_str())).context("a chip's path ends in its name")?;
    chip_build::check_name(name)?;
    let parent = absolute(path.parent().unwrap_or_else(|| Path::new("")))?;
    let chips = kit.root.join("examples");
    let in_tree = parent == chips;
    if !in_tree && parent.starts_with(&kit.root) {
        bail!("a chip in this checkout goes in {}", chips.display());
    }

    for (file, text) in TEMPLATE {
        let file = path.join(file.replace("mychip", name));
        std::fs::create_dir_all(file.parent().unwrap())?;
        let text = text
            .replace("mychip", name)
            .replace("MYCHIP", &name.to_uppercase());
        std::fs::write(&file, text).with_context(|| file.display().to_string())?;
    }
    let manifest = if in_tree {
        in_tree_manifest(name)
    } else {
        std::fs::copy(
            kit.root.join("rust-toolchain.toml"),
            path.join("rust-toolchain.toml"),
        )?;
        std::fs::write(path.join(".gitignore"), "/target/\n")?;
        let kit_root = kit.root.clone();
        let kit = relative(&kit.root, &parent.join(name));
        std::fs::create_dir_all(path.join(".cargo"))?;
        std::fs::write(path.join(".cargo/config.toml"), alias(&kit_root))?;
        out_of_tree_manifest(name, &kit)
    };
    std::fs::write(path.join("Cargo.toml"), manifest)?;
    if in_tree {
        optimize(kit, name)?;
    }
    let at = path.display();
    println!(
        "{at}: chip.toml is what it presents on PCI Express, regs.rdl its registers, rtl/ its \
         logic and tests/ its tests.\n\n    cd {at} && cargo test"
    );
    Ok(())
}

fn in_tree_manifest(name: &str) -> String {
    format!(
        "[package]
name = \"{name}\"
edition.workspace = true
license.workspace = true
publish.workspace = true

[dependencies]
chip-server.workspace = true
pcie-sim.workspace = true

[dev-dependencies]
chip-server = {{ workspace = true, features = [\"testing\"] }}
pci-host.workspace = true

[build-dependencies]
chip-build.workspace = true

[lints]
workspace = true
"
    )
}

/// `cargo chip`, as the kit at `kit` has it, so the chip runs the version
/// it builds with; Cargo takes an alias's paths from where it runs, so the
/// path is absolute.
fn alias(kit: &Path) -> String {
    let manifest = kit.join("tools/cargo-chip/Cargo.toml");
    format!(
        "[alias]\nchip = [\"run\", \"--quiet\", \"--manifest-path\", \"{}\", \"--\", \"chip\"]\n",
        manifest.display()
    )
}

fn out_of_tree_manifest(name: &str, kit: &Path) -> String {
    let path = |dir: &str| kit.join(dir).display().to_string();
    format!(
        "[package]
name = \"{name}\"
edition = \"2024\"
publish = false

[dependencies]
chip-server = {{ path = \"{chip_server}\" }}
pcie-sim = {{ path = \"{pcie_sim}\" }}

[dev-dependencies]
chip-server = {{ path = \"{chip_server}\", features = [\"testing\"] }}
pci-host = {{ path = \"{pci_host}\" }}

[build-dependencies]
chip-build = {{ path = \"{chip_build}\" }}

# The simulator runs millions of cycles a test: optimize it even in tests.
[profile.dev]
opt-level = 2
",
        chip_server = path("servers/chip-server"),
        pcie_sim = path("sim/pcie-sim"),
        pci_host = path("../omega-vmm/pci/pci-host"),
        chip_build = path("sim/chip-build"),
    )
}

/// Optimizes the chip in tests, as the workspace does its other chips.
fn optimize(kit: &Kit, name: &str) -> Result<()> {
    let path = kit.root.join("Cargo.toml");
    let mut manifest = std::fs::read_to_string(&path)?;
    writeln!(manifest, "[profile.dev.package.{name}]\nopt-level = 2")?;
    std::fs::write(&path, manifest)?;
    Ok(())
}

fn absolute(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    Ok(path.canonicalize().unwrap_or(path))
}

/// `to`, from directory `from`.
fn relative(to: &Path, from: &Path) -> PathBuf {
    let (to, from): (Vec<_>, Vec<_>) = (to.components().collect(), from.components().collect());
    let common = to.iter().zip(&from).take_while(|(a, b)| a == b).count();
    let mut path: PathBuf = from[common..]
        .iter()
        .map(|_| Component::ParentDir)
        .collect();
    path.extend(&to[common..]);
    path
}
