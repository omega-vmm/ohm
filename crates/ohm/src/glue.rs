//! A chip's Rust crate, which ohm writes in the chip's `target/crate/`: a
//! build script that builds the chip, a library of its model, or of its
//! device in `src/` if it is written in Rust, and a binary that serves it,
//! its `tests/` and the kit's crates they use. A chip in the kit follows
//! the kit's lints.

use anyhow::{Context, Result};
use ohm_build::{Chip, Kit};
use std::fmt::Write as _;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::path::{Component, Path, PathBuf};

/// The kit's crates a chip's crate depends on.
const DEPENDENCIES: &[&str] = &["ohm-server", "ohm-sim"];
/// Those its tests do, with `ohm-server`'s `testing`.
const DEV_DEPENDENCIES: &[&str] = &[
    "nvme-spec",
    "pci-testing",
    "pci-spec",
    "pcie-link",
    "virtio-bindings",
    "virtio-testing",
];

/// What a chip's crate is built from.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Logic<'a> {
    /// The chip's RTL, or its device in Rust.
    Own,
    /// The netlist Yosys made of its RTL.
    Netlist(&'a Path),
    /// Its model, or its device in Rust, at transaction level.
    Model,
}

/// Writes the crate of `chip` in `dir`, built from `logic`, and returns its
/// manifest. Files that would not change are left alone, so that Cargo
/// rebuilds nothing.
pub(crate) fn write(kit: &Kit, chip: &Chip, dir: &Path, logic: Logic<'_>) -> Result<PathBuf> {
    let name = &chip.name;
    let at = chip.dir.display().to_string();
    let config = &chip.config;
    let build = match logic {
        Logic::Own => format!("build_in({at:?}, {config:?}, None)"),
        Logic::Netlist(n) => {
            let netlist = n.display().to_string();
            format!("build_in({at:?}, {config:?}, Some({netlist:?}))")
        }
        Logic::Model => format!("build_model({at:?}, {config:?})"),
    };
    update(
        &dir.join("build.rs"),
        &format!("fn main() {{\n    ohm_build::{build};\n}}\n"),
    )?;
    let mut lib = "include!(concat!(env!(\"OUT_DIR\"), \"/chip.rs\"));\n".to_owned();
    let model = chip.model().filter(|_| matches!(logic, Logic::Model));
    let device = chip.rust().then(|| chip.dir.join("src/lib.rs"));
    if let Some(device) = model.or(device) {
        write!(
            lib,
            "\n#[path = {:?}]\nmod device;\n",
            device.display().to_string()
        )?;
    }
    update(&dir.join("lib.rs"), &lib)?;
    update(
        &dir.join("main.rs"),
        &format!(
            "fn main() -> std::process::ExitCode {{\n    ohm_server::main::<{name}::Top>()\n}}\n"
        ),
    )?;
    let manifest = dir.join("Cargo.toml");
    update(&manifest, &cargo_toml(kit, chip, dir, logic)?)?;
    // The versions the kit is tested with, each time they change.
    let kit_lock = std::fs::read_to_string(kit.root.join("Cargo.lock"))?;
    let copied = dir.join("Cargo.lock.kit");
    if std::fs::read_to_string(&copied).ok().as_ref() != Some(&kit_lock) {
        std::fs::write(dir.join("Cargo.lock"), &kit_lock)?;
        std::fs::write(&copied, &kit_lock)?;
    }
    Ok(manifest)
}

/// The name of the server that the crate in `dir` builds. A netlist's is not
/// the chip's, as another copy of the chip, built at once, would replace it;
/// nor is a model's, which would replace the chip's own.
pub(crate) fn server_name(chip: &Chip, dir: &Path, logic: Logic<'_>) -> String {
    match logic {
        Logic::Own => chip.name.clone(),
        Logic::Netlist(_) => format!("{}-{}", chip.name, id(dir)),
        Logic::Model => format!("{}-model", chip.name),
    }
}

/// What tells the crate in `dir` from another copy's of the same chip.
fn id(dir: &Path) -> String {
    let mut hasher = DefaultHasher::new();
    dir.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn cargo_toml(kit: &Kit, chip: &Chip, dir: &Path, logic: Logic<'_>) -> Result<String> {
    let path = kit.root.join("Cargo.toml");
    let workspace: toml::Table = toml::from_str(&std::fs::read_to_string(&path)?)
        .with_context(|| path.display().to_string())?;
    let workspace = workspace["workspace"]
        .as_table()
        .context("the kit's Cargo.toml has no [workspace]")?;
    let deps = workspace["dependencies"]
        .as_table()
        .context("the kit's Cargo.toml has no [workspace.dependencies]")?;
    let dep = |name: &str, features: &[&str]| -> Result<String> {
        let spec = deps
            .get(name)
            .with_context(|| format!("no {name} in the kit"))?;
        let mut spec = if let Some(version) = spec.as_str() {
            toml::Table::from_iter([("version".to_owned(), version.into())])
        } else {
            (spec.as_table().cloned())
                .with_context(|| format!("{name}: an unexpected dependency in the kit"))?
        };
        if let Some(path) = spec.get("path").and_then(toml::Value::as_str) {
            let path = relative(&kit.root.join(path), dir);
            spec.insert("path".into(), path.display().to_string().into());
        }
        if !features.is_empty() {
            spec.insert("features".into(), features.to_vec().into());
        }
        Ok(format!("{name} = {}\n", toml::Value::Table(spec)))
    };

    let name = &chip.name;
    let server = server_name(chip, dir, logic);
    // Cargo names what it builds by a package's name and version, and not
    // where it is. Copies of a chip share its target directory, and without
    // this one's tests could be replaced by another's before they are run.
    let plus = if chip.version.build.is_empty() {
        '+'
    } else {
        '.'
    };
    let version = format!("{}{plus}{}", chip.version, id(dir));
    let mut out = format!(
        "# Written by ohm from the chip's ohm.toml.
[package]
name = \"{name}\"
version = \"{version}\"
edition = \"2024\"
publish = false
build = \"build.rs\"
autobins = false
autoexamples = false
autotests = false
autobenches = false

[lib]
path = \"lib.rs\"

[[bin]]
name = \"{server}\"
path = \"main.rs\"
"
    );
    for (test, path) in tests(&chip.dir)? {
        let path = chip.dir.join(path).display().to_string();
        write!(out, "\n[[test]]\nname = \"{test}\"\npath = {path:?}\n")?;
    }
    out.push_str("\n[dependencies]\n");
    for name in DEPENDENCIES {
        out.push_str(&dep(name, &[])?);
    }
    out.push_str("\n[dev-dependencies]\n");
    out.push_str(&dep("ohm-test", &[])?);
    for name in DEV_DEPENDENCIES {
        out.push_str(&dep(name, &[])?);
    }
    out.push_str("\n[build-dependencies]\n");
    out.push_str(&dep("ohm-build", &[])?);
    if chip.dir.starts_with(&kit.root)
        && let Some(lints) = workspace.get("lints")
    {
        let mut table = toml::Table::new();
        table.insert("lints".into(), lints.clone());
        write!(out, "\n{table}")?;
    }
    out.push_str(
        "
# The simulator runs millions of cycles a test: optimize it even in tests.
[profile.dev]
opt-level = 2

[workspace]
",
    );
    Ok(out)
}

/// Its tests, as Cargo finds them: `tests/<name>.rs` and
/// `tests/<name>/main.rs`, by name, each with its path.
fn tests(dir: &Path) -> Result<Vec<(String, String)>> {
    let tests = dir.join("tests");
    let mut found = Vec::new();
    if !tests.is_dir() {
        return Ok(found);
    }
    for entry in std::fs::read_dir(&tests)? {
        let path = entry?.path();
        let Some(name) = path.file_stem().and_then(|n| n.to_str()) else {
            continue;
        };
        if path.extension().is_some_and(|e| e == "rs") {
            found.push((name.to_owned(), format!("tests/{name}.rs")));
        } else if path.join("main.rs").is_file() {
            found.push((name.to_owned(), format!("tests/{name}/main.rs")));
        }
    }
    found.sort();
    Ok(found)
}

/// Writes `contents` to `path` unless it has them already, so that Cargo
/// rebuilds nothing.
fn update(path: &Path, contents: &str) -> Result<()> {
    if std::fs::read_to_string(path).is_ok_and(|c| c == contents) {
        return Ok(());
    }
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(path, contents).with_context(|| path.display().to_string())
}

/// `to`, from directory `from`, both absolute; or `to`, if they share
/// only the root.
pub(crate) fn relative(to: &Path, from: &Path) -> PathBuf {
    let (to, from) = (normal(to), normal(from));
    let common = to.iter().zip(&from).take_while(|(a, b)| a == b).count();
    if common <= 1 {
        return to.iter().collect();
    }
    let mut path: PathBuf = from[common..]
        .iter()
        .map(|_| Component::ParentDir)
        .collect();
    path.extend(&to[common..]);
    path
}

/// The components of `path`, with no `.` and no `..` after a name.
fn normal(path: &Path) -> Vec<Component<'_>> {
    let mut out = Vec::new();
    for c in path.components() {
        if c == Component::ParentDir && matches!(out.last(), Some(Component::Normal(_))) {
            out.pop();
        } else if c != Component::CurDir {
            out.push(c);
        }
    }
    out
}
