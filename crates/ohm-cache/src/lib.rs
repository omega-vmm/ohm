//! ohm's cache, shared by every chip and every `ohm`: the tools it installs,
//! the git dependencies it checks out, and the kit a release binary
//! clones.
//!
//! A directory of the cache is done once it holds a marker. `fill` writes
//! one beside it and renames it into place, so that a process that fails,
//! or races another, never leaves half of one. A directory that cannot
//! move once built, such as a Python environment, is built in place and
//! then `mark`ed.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Marks a directory that is done.
const DONE: &str = ".ohm-done";

/// The cache: `$OHM_CACHE`, or `ohm` in the user's cache directory.
pub fn dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("OHM_CACHE") {
        return dir.into();
    }
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    cache.join("ohm")
}

/// Whether `dir` is done.
pub fn is_done(dir: &Path) -> bool {
    dir.join(DONE).is_file()
}

/// Marks `dir` done.
pub fn mark(dir: &Path) -> io::Result<()> {
    std::fs::write(dir.join(DONE), "")
}

/// Makes `dir`, unless it is done, by calling `make` on an empty directory
/// that then becomes `dir`.
pub fn fill<E, F>(dir: &Path, make: F) -> Result<(), E>
where
    E: From<io::Error>,
    F: FnOnce(&Path) -> Result<(), E>,
{
    if is_done(dir) {
        return Ok(());
    }
    let name = dir.file_name().ok_or_else(|| io::Error::other("no name"))?;
    let parent = dir.parent().ok_or_else(|| io::Error::other("no parent"))?;
    let scratch = parent.join(format!(
        ".{}.{}",
        name.to_string_lossy(),
        std::process::id()
    ));
    drop(std::fs::remove_dir_all(&scratch));
    std::fs::create_dir_all(&scratch)?;
    let result = make(&scratch).and_then(|()| Ok(mark(&scratch)?));
    if result.is_ok() && std::fs::rename(&scratch, dir).is_err() && !is_done(dir) {
        drop(std::fs::remove_dir_all(dir));
        std::fs::rename(&scratch, dir)?;
    }
    drop(std::fs::remove_dir_all(&scratch));
    result
}

/// A command that could not run, or failed.
#[derive(Debug, thiserror::Error)]
#[error("`{command}` failed: {message}")]
pub struct CommandError {
    /// The command line.
    pub command: String,
    /// What it said on stderr, or else stdout; or why it did not run.
    pub message: String,
}

/// Runs `command` and returns its stdout, trimmed. Its output is shown
/// only if it fails.
pub fn run(command: &mut Command) -> Result<String, CommandError> {
    let line = |command: &Command| {
        let args = command.get_args().map(|a| a.to_string_lossy());
        std::iter::once(command.get_program().to_string_lossy())
            .chain(args)
            .collect::<Vec<_>>()
            .join(" ")
    };
    let out = command.output().map_err(|e| CommandError {
        command: line(command),
        message: e.to_string(),
    })?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if out.status.success() {
        return Ok(stdout);
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    Err(CommandError {
        command: line(command),
        message: if stderr.is_empty() { stdout } else { stderr },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ohm-cache-{name}-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        dir
    }

    #[test]
    fn a_directory_is_filled_once() {
        let dir = scratch("once").join("entry");
        let mut calls = 0;
        for _ in 0..2 {
            fill(&dir, |d| {
                calls += 1;
                std::fs::write(d.join("file"), "x")
            })
            .unwrap();
        }
        assert_eq!(calls, 1);
        assert!(is_done(&dir) && dir.join("file").is_file());
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_failed_fill_leaves_nothing() {
        let root = scratch("failed");
        let dir = root.join("entry");
        let failed = fill(&dir, |d| {
            std::fs::write(d.join("half"), "x")?;
            Err(io::Error::other("no"))
        });
        assert!(failed.is_err());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_half_made_directory_is_replaced() {
        let dir = scratch("half").join("entry");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("half"), "x").unwrap();
        fill(&dir, |d| std::fs::write(d.join("whole"), "x")).unwrap();
        assert!(!dir.join("half").exists() && dir.join("whole").is_file());
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn failures_say_what_ran_and_what_it_said() {
        let e = run(Command::new("sh").args(["-c", "echo oops >&2; exit 3"])).unwrap_err();
        assert_eq!(e.command, "sh -c echo oops >&2; exit 3");
        assert_eq!(e.message, "oops");
        assert_eq!(run(Command::new("echo").arg(" hi ")).unwrap(), "hi");
    }
}
