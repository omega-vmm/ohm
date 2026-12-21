use std::fmt;
use std::io;
use std::path::PathBuf;
use std::process::ExitStatus;

/// Why a model could not be built.
#[derive(Debug)]
pub enum BuildError {
    NotCargo(&'static str),
    Toolchain(ohm_toolchain::ToolchainError),
    Spawn { command: String, source: io::Error },
    Failed { command: String, status: ExitStatus },
    Io { path: PathBuf, source: io::Error },
    Compile(cc::Error),
    Package(ohm_package::PackageError),
    Unsupported(String),
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotCargo(var) => write!(f, "{var} is not set: run from a Cargo build script"),
            Self::Toolchain(e) => e.fmt(f),
            Self::Spawn { command, source } if source.kind() == io::ErrorKind::NotFound => {
                write!(f, "cannot run `{command}`: not found (is it installed?)")
            }
            Self::Spawn { command, source } => write!(f, "cannot run `{command}`: {source}"),
            Self::Failed { command, status } => write!(f, "`{command}` failed ({status})"),
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::Compile(e) => write!(f, "compiling the shim: {e}"),
            Self::Package(e) => e.fmt(f),
            Self::Unsupported(what) => f.write_str(what),
        }
    }
}

impl std::error::Error for BuildError {}

impl From<ohm_toolchain::ToolchainError> for BuildError {
    fn from(e: ohm_toolchain::ToolchainError) -> Self {
        Self::Toolchain(e)
    }
}

impl From<ohm_package::PackageError> for BuildError {
    fn from(e: ohm_package::PackageError) -> Self {
        Self::Package(e)
    }
}
