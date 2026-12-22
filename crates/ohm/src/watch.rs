//! Files to watch: each with when it last changed and its size, and what
//! changed between two looks at them.

use anyhow::Result;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Files, each with when it last changed and its size.
pub(crate) type Files = BTreeMap<PathBuf, (SystemTime, u64)>;

/// The files under `dir` that `wanted` takes, but those under `skip`, of
/// its tests, of what ohm writes and of hidden directories.
pub(crate) fn walk(
    dir: &Path,
    skip: Option<&Path>,
    files: &mut Files,
    wanted: &dyn Fn(&Path) -> bool,
) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let meta = entry.metadata()?;
        if name.starts_with('.') {
            continue;
        }
        if meta.is_dir() {
            if !matches!(&*name, "tests" | "target" | "gen") && skip != Some(path.as_path()) {
                walk(&path, skip, files, wanted)?;
            }
        } else if wanted(&path) {
            files.insert(path, (meta.modified()?, meta.len()));
        }
    }
    Ok(())
}

/// The files added, removed or changed between `old` and `new`.
pub(crate) fn changes(old: &Files, new: &Files) -> Vec<PathBuf> {
    let changed = new
        .iter()
        .filter(|(p, v)| old.get(*p) != Some(v))
        .map(|(p, _)| p);
    let removed = old.keys().filter(|p| !new.contains_key(*p));
    changed.chain(removed).cloned().collect()
}

/// Adds `path`, a file, or each file under it, a directory, to `files`,
/// but for hidden ones and those under `target/`. A path that is not there
/// adds nothing.
pub(crate) fn tree(path: &Path, files: &mut Files) -> Result<()> {
    let Ok(meta) = std::fs::metadata(path) else {
        return Ok(());
    };
    if !meta.is_dir() {
        files.insert(path.to_owned(), (meta.modified()?, meta.len()));
        return Ok(());
    }
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with('.') && name != "target" {
            tree(&entry.path(), files)?;
        }
    }
    Ok(())
}
