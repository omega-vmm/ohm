use std::fmt;
use std::io;
use std::path::PathBuf;
use std::process::ExitStatus;

pub enum Error {
    NotCargo(&'static str),
    Missing { tool: PathBuf, setup: &'static str },
    Spawn { command: String, source: io::Error },
    Failed { command: String, status: ExitStatus },
    Io { path: PathBuf, source: io::Error },
    Compile(cc::Error),
    Unsupported(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotCargo(var) => write!(f, "{var} is not set: run from a Cargo build script"),
            Error::Missing { tool, setup } => {
                write!(f, "no {}: run `{setup}`", tool.display())
            }
            Error::Spawn { command, source } if source.kind() == io::ErrorKind::NotFound => {
                write!(f, "cannot run `{command}`: not found (is it installed?)")
            }
            Error::Spawn { command, source } => write!(f, "cannot run `{command}`: {source}"),
            Error::Failed { command, status } => write!(f, "`{command}` failed ({status})"),
            Error::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Error::Compile(e) => write!(f, "compiling the shim: {e}"),
            Error::Unsupported(what) => f.write_str(what),
        }
    }
}
