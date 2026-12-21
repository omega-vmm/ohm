//! ohm's packages of RTL.
//!
//! A package is a directory with an `ohm.toml`: its name, its version and
//! the packages it depends on. Its SystemVerilog is in `rtl/`, its
//! testbenches in `tb/`, and Verilator configuration files, `*.vlt`, beside
//! `ohm.toml`. No package lists its files: a [`Design`] gathers a package
//! and those it depends on, and orders their sources so that each
//! SystemVerilog `package` compiles before the files that use it. A
//! dependency may instead be a Bender package or a FuseSoC core, which
//! ohm converts as it opens it, and whose files are as it lists them.
//!
//! ```toml
//! [package]
//! name = "virtio_pci"
//! version = "0.1.0"
//!
//! [dependencies]
//! axi = { path = "../axi" }
//! common_cells = { git = "https://github.com/pulp-platform/common_cells", version = "1.21" }
//! ```
//!
//! A git dependency is the newest tag of a version it matches, or the
//! commit it names, checked out in a cache shared by every design. Which
//! commit is recorded in `ohm.lock`, beside the design's root package, and
//! it stays until the lock is removed or no longer matches.

mod design;
mod foreign;
mod git;
mod lock;
mod manifest;
mod scan;

pub use design::{Design, Sources};
pub use git::{Fetch, cache_dir};
pub use lock::{LOCK, Lock, Locked};
pub use manifest::{Dependency, GitRef, Layout, Package};
pub use semver::Version;

use std::io;
use std::path::PathBuf;

/// The name of a package's manifest.
pub const MANIFEST: &str = "ohm.toml";

/// Why a package or a design could not be read.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PackageError {
    /// A file or directory could not be read.
    #[error("{}: {source}", path.display())]
    Io {
        /// What could not be read.
        path: PathBuf,
        /// Why.
        source: io::Error,
    },
    /// A manifest is not valid TOML of the expected shape.
    #[error("{}: {source}", path.display())]
    Manifest {
        /// The manifest.
        path: PathBuf,
        /// Why it is invalid.
        source: Box<toml::de::Error>,
    },
    /// A Bender package or FuseSoC core could not be converted.
    #[error("{}: {why}", path.display())]
    Convert {
        /// Its manifest, or directory.
        path: PathBuf,
        /// Why.
        why: String,
    },
    /// A package depends on one by name alone, as a FuseSoC core does, and
    /// no package of the design has the name.
    #[error("{}: depends on `{name}`, which no package of the design is: add it to [dependencies]", path.display())]
    Missing {
        /// The dependent's manifest.
        path: PathBuf,
        /// The name.
        name: String,
    },
    /// A dependency by version alone is not in the design's library, or not
    /// of a version it matches.
    #[error("{}: no `{name}` {req} in the standard IP{}", path.display(), found.as_ref().map(|v| format!(" (it has {v})")).unwrap_or_default())]
    NotInLibrary {
        /// The dependent's manifest.
        path: PathBuf,
        /// The dependency.
        name: String,
        /// The versions it may be.
        req: semver::VersionReq,
        /// The version the library has, if it has the package.
        found: Option<Version>,
    },
    /// A package's name is not lower case letters, digits and `_`.
    #[error("{}: `{name}`: a package's name is lower case letters, digits and _", path.display())]
    Name {
        /// The manifest.
        path: PathBuf,
        /// The name.
        name: String,
    },
    /// A manifest names a dependency by one name, and its package has
    /// another.
    #[error("{}: dependency `{name}` is package `{actual}`", path.display())]
    Renamed {
        /// The manifest.
        path: PathBuf,
        /// The name the manifest gives it.
        name: String,
        /// The name of the package it is.
        actual: String,
    },
    /// Two packages of one name, in different directories, are in one design.
    #[error("two packages `{name}`: {} and {}", first.display(), second.display())]
    Conflict {
        /// Their name.
        name: String,
        /// The directory of the first.
        first: PathBuf,
        /// The directory of the second.
        second: PathBuf,
    },
    /// Two source files of one design define one module or package.
    #[error("{kind} `{name}` is defined in {} and in {}", first.display(), second.display())]
    Redefined {
        /// `module`, `package` or `interface`.
        kind: &'static str,
        /// Its name.
        name: String,
        /// The first file that defines it.
        first: PathBuf,
        /// The second.
        second: PathBuf,
    },
    /// No tag of a git dependency is of a version it matches.
    #[error("{name}: no tag of {url} matches {req}")]
    NoVersion {
        /// The dependency.
        name: String,
        /// Its repository.
        url: String,
        /// The versions it may be.
        req: semver::VersionReq,
    },
    /// Two packages depend on one git package, and no one commit is of
    /// what both name.
    #[error("{name}: one package wants {first}, another {second}")]
    Unsatisfiable {
        /// The package they depend on.
        name: String,
        /// What the first wants: a version, or a commit.
        first: String,
        /// What the second does.
        second: String,
    },
    /// A git dependency is not in the cache, and may not be fetched.
    #[error("{url} is not fetched: run ohm, which fetches it")]
    Offline {
        /// Its repository.
        url: String,
    },
    /// Git failed.
    #[error("{command} failed: {stderr}")]
    Git {
        /// What was run.
        command: String,
        /// What it said.
        stderr: String,
    },
    /// A lock file is not valid.
    #[error("{}: {why}", path.display())]
    Lock {
        /// The lock file.
        path: PathBuf,
        /// What is wrong with it.
        why: String,
    },
    /// The SystemVerilog packages of some files use each other in a cycle.
    #[error("these files' packages use each other: {}", display(files))]
    Cycle {
        /// The files in the cycle, and those that wait on them.
        files: Vec<PathBuf>,
    },
}

fn display(files: &[PathBuf]) -> String {
    let names: Vec<_> = files.iter().map(|f| f.display().to_string()).collect();
    names.join(", ")
}

fn io(path: impl Into<PathBuf>) -> impl FnOnce(io::Error) -> PackageError {
    let path = path.into();
    |source| PackageError::Io { path, source }
}
