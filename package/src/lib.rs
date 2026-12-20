//! ohm's packages of RTL.
//!
//! A package is a directory with an `ohm.toml`: its name, its version and
//! the packages it depends on. Its SystemVerilog is in `rtl/`, its
//! testbenches in `tb/`, and Verilator configuration files, `*.vlt`, beside
//! `ohm.toml`. No package lists its files: a [`Design`] gathers a package
//! and those it depends on, and orders their sources so that each
//! SystemVerilog `package` compiles before the files that use it.
//!
//! ```toml
//! [package]
//! name = "virtio_pci"
//! version = "0.1.0"
//!
//! [dependencies]
//! axi = { path = "../axi" }
//! ```

mod design;
mod manifest;
mod scan;

pub use design::{Design, Sources};
pub use manifest::{Dependency, Package};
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
