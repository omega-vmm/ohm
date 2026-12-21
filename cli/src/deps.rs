//! `ohm add`, `remove`, `tree` and `update`: a package's dependencies.
//!
//! Edits keep the rest of `ohm.toml` as it was, and a change that does not
//! resolve is undone.

use crate::{project, ui};
use anyhow::{Context, Result, bail, ensure};
use chip_build::{Design, Kit, LOCK, Lock};
use ohm_package::{Dependency, MANIFEST, Package};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub(crate) struct Add {
    /// The dependency: NAME, or NAME@VERSION for a version requirement
    spec: String,
    /// A git repository, whose newest tag of the version is taken
    #[arg(long, conflicts_with = "path")]
    git: Option<String>,
    /// A commit of the git repository, instead of a version
    #[arg(long, requires = "git")]
    rev: Option<String>,
    /// A directory, relative to the package's
    #[arg(long)]
    path: Option<PathBuf>,
}

pub(crate) fn add(kit: &Kit, dir: &Path, add: &Add) -> Result<()> {
    let root = package_root(dir)?;
    let (name, version) = match add.spec.split_once('@') {
        Some((name, version)) => (name, Some(version)),
        None => (add.spec.as_str(), None),
    };
    ensure!(
        !(version.is_some() && (add.rev.is_some() || add.path.is_some())),
        "a version is for the standard IP or a git dependency's tags, not a rev or a path"
    );
    let mut table = toml_edit::InlineTable::new();
    let (value, source) = match (&add.git, &add.path) {
        (Some(url), _) => {
            table.insert("git", url.as_str().into());
            match (&add.rev, version) {
                (Some(rev), _) => table.insert("rev", rev.as_str().into()),
                (None, version) => table.insert("version", version.unwrap_or("*").into()),
            };
            (toml_edit::value(table.clone()), format!("from {url}"))
        }
        (None, Some(path)) => {
            table.insert("path", path.display().to_string().into());
            (toml_edit::value(table), format!("from {}", path.display()))
        }
        (None, None) => {
            let version = if let Some(version) = version {
                version.to_owned()
            } else {
                let ip = kit.ip(name).with_context(|| {
                    format!("no {name} in the standard IP: give --git or --path")
                })?;
                let v = Package::open(&ip)?.version;
                format!("{}.{}", v.major, v.minor)
            };
            let source = format!("{version} from the standard IP");
            (toml_edit::value(version), source)
        }
    };
    edit(kit, &root, |doc| {
        doc.entry("dependencies")
            .or_insert_with(toml_edit::table)
            .as_table_mut()
            .context("[dependencies] is not a table")?
            .insert(name, value.clone());
        Ok(())
    })?;
    // A git dependency of any version is pinned to the one it resolved to.
    if add.git.is_some() && add.rev.is_none() && version.is_none() {
        let lock = Lock::read(&root.join(LOCK))?;
        let locked = lock
            .get(name)
            .context("the dependency resolved, unlocked")?;
        let v = &locked.version;
        let req = format!("{}.{}", v.major, v.minor);
        edit(kit, &root, |doc| {
            doc["dependencies"][name]["version"] = toml_edit::value(req.as_str());
            Ok(())
        })?;
        ui::status("Added", &format!("{name} {req} {source}"));
        return Ok(());
    }
    ui::status("Added", &format!("{name} {source}"));
    Ok(())
}

pub(crate) fn remove(kit: &Kit, dir: &Path, name: &str) -> Result<()> {
    let root = package_root(dir)?;
    edit(kit, &root, |doc| {
        let removed = (doc.get_mut("dependencies"))
            .and_then(toml_edit::Item::as_table_like_mut)
            .and_then(|t| t.remove(name));
        ensure!(removed.is_some(), "no dependency {name}");
        Ok(())
    })?;
    ui::status("Removed", name);
    Ok(())
}

pub(crate) fn tree(kit: &Kit, dir: &Path) -> Result<()> {
    let root = package_root(dir)?;
    let design = project::resolve(kit, &root)?;
    let lock = Lock::read(&root.join(LOCK))?;
    let package = (design.packages().iter())
        .find(|p| p.dir == root)
        .context("the package is not in its design")?;
    println!("{} {}", package.name, package.version);
    print_children(&design, &lock, package, "", &mut BTreeSet::new());
    Ok(())
}

fn print_children(
    design: &Design,
    lock: &Lock,
    package: &Package,
    indent: &str,
    seen: &mut BTreeSet<String>,
) {
    let count = package.dependencies.len();
    for (i, (name, dep)) in package.dependencies.iter().enumerate() {
        let last = i + 1 == count;
        let (branch, more) = if last {
            ("└── ", "    ")
        } else {
            ("├── ", "│   ")
        };
        let found = design.packages().iter().find(|p| &p.name == name);
        let version = found.map(|p| p.version.to_string()).unwrap_or_default();
        let source = match dep {
            Dependency::Library(_) => "standard IP".to_owned(),
            Dependency::Path(path) => path.display().to_string(),
            Dependency::Git { url, .. } => lock.get(name).map_or_else(
                || url.clone(),
                |locked| format!("{url}#{}", locked.commit.get(..7).unwrap_or("")),
            ),
            Dependency::Named | _ => "by name".to_owned(),
        };
        let again = !seen.insert(name.clone());
        let mark = if again && found.is_some_and(|p| !p.dependencies.is_empty()) {
            " (*)"
        } else {
            ""
        };
        println!("{indent}{branch}{name} {version} ({source}){mark}");
        if let Some(child) = found.filter(|_| !again) {
            print_children(design, lock, child, &format!("{indent}{more}"), seen);
        }
    }
}

pub(crate) fn update(kit: &Kit, dir: &Path, name: Option<&str>) -> Result<()> {
    let root = package_root(dir)?;
    let path = root.join(LOCK);
    let before = Lock::read(&path)?;
    let mut lock = before.clone();
    match name {
        Some(name) => {
            if lock.remove(name).is_none() {
                bail!("{name} is not a git dependency of the package");
            }
        }
        None => lock = Lock::default(),
    }
    lock.write(&path)?;
    if let Err(e) = project::resolve(kit, &root) {
        before.write(&path)?;
        return Err(e);
    }
    let after = Lock::read(&path)?;
    let mut changed = false;
    for (name, new) in after.iter() {
        match before.get(name) {
            Some(old) if old.commit == new.commit => {}
            Some(old) => {
                changed = true;
                ui::status(
                    "Updated",
                    &format!("{name} {} → {}", old.version, new.version),
                );
            }
            None => {
                changed = true;
                ui::status("Locked", &format!("{name} {}", new.version));
            }
        }
    }
    if !changed {
        ui::status("Unchanged", "every git dependency is at its newest");
    }
    Ok(())
}

/// The package at or above `dir`.
fn package_root(dir: &Path) -> Result<PathBuf> {
    project::root(dir, |d| d.join(MANIFEST).is_file()).with_context(|| {
        format!(
            "{} is not in a package: no ohm.toml here or above",
            dir.display()
        )
    })
}

/// Edits the package's manifest with `change`, and resolves it; undoes
/// the edit if it does not resolve.
fn edit(
    kit: &Kit,
    root: &Path,
    change: impl FnOnce(&mut toml_edit::DocumentMut) -> Result<()>,
) -> Result<()> {
    let path = root.join(MANIFEST);
    let before = std::fs::read_to_string(&path)?;
    let mut doc: toml_edit::DocumentMut =
        before.parse().with_context(|| path.display().to_string())?;
    change(&mut doc)?;
    std::fs::write(&path, doc.to_string())?;
    if let Err(e) = project::resolve(kit, root) {
        std::fs::write(&path, before)?;
        return Err(e.context("the change does not resolve, and is undone"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_tables_keep_their_shape() {
        let mut doc: toml_edit::DocumentMut =
            "[package]\nname = \"a\"\n\n[dependencies]\nb = \"0.1\" # why\n"
                .parse()
                .unwrap();
        doc["dependencies"]["c"] = toml_edit::value("0.2");
        assert_eq!(
            doc.to_string(),
            "[package]\nname = \"a\"\n\n[dependencies]\nb = \"0.1\" # why\nc = \"0.2\"\n"
        );
    }
}
