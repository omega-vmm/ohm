use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::port::Port;
use crate::{Error, output, read, run};

pub(crate) struct Verilator {
    bin: PathBuf,
}

impl Verilator {
    pub(crate) fn pinned(root: &Path) -> Result<Self, Error> {
        let bin = root.join("build/bin/verilator");
        if !bin.exists() {
            return Err(Error::Missing {
                tool: bin,
                setup: "make fetch-cad",
            });
        }
        Ok(Self { bin })
    }

    pub(crate) fn include_dir(&self) -> Result<PathBuf, Error> {
        let root = output(Command::new(&self.bin).args(["--getenv", "VERILATOR_ROOT"]))?;
        Ok(Path::new(&root).join("include"))
    }

    pub(crate) fn build(&self, prefix: &str, obj_dir: &Path, args: &[String]) -> Result<(), Error> {
        // From scratch: make's dependency files in a previous build would
        // point into whichever Verilator made it.
        drop(std::fs::remove_dir_all(obj_dir));
        let mut command = Command::new(&self.bin);
        if let Ok(flags) = std::env::var("CARGO_MAKEFLAGS") {
            command.env("MAKEFLAGS", flags);
        }
        run(command
            .args(["--cc", "--build", "-j", "0", "-Wall", "--trace", "--prefix"])
            .arg(prefix)
            .args(["-CFLAGS", "-fPIC", "-Mdir"])
            .arg(obj_dir)
            .args(args))
    }
}

pub(crate) fn inputs(obj_dir: &Path, prefix: &str) -> Result<BTreeSet<String>, Error> {
    let path = obj_dir.join(format!("{prefix}__ver.d"));
    let depfile = read(&path)?;
    let (_, inputs) = depfile
        .split_once(" : ")
        .ok_or_else(|| Error::Unsupported(format!("{}: no ` : ` separator", path.display())))?;
    Ok(inputs.split_whitespace().map(str::to_owned).collect())
}

pub(crate) fn ports(obj_dir: &Path, prefix: &str) -> Result<Vec<Port>, Error> {
    let header = read(&obj_dir.join(format!("{prefix}.h")))?;
    let mut ports = Vec::new();
    for line in header.lines().map(str::trim) {
        let Some((dir, rest)) = line.split_once("(&") else {
            continue;
        };
        let input = if dir.starts_with("VL_INOUT") {
            return Err(Error::Unsupported(format!("inout port: {line}")));
        } else if dir.starts_with("VL_IN") {
            true
        } else if dir.starts_with("VL_OUT") {
            false
        } else {
            continue;
        };
        let unexpected = || Error::Unsupported(format!("unexpected port declaration: {line}"));
        let mut fields = rest.trim_end_matches(");").split(',');
        let (Some(name), Some(msb), Some(lsb)) = (fields.next(), fields.next(), fields.next())
        else {
            return Err(unexpected());
        };
        if ["raw", "self", "Self", "super", "crate"].contains(&name) {
            return Err(Error::Unsupported(format!(
                "port name `{name}` is reserved"
            )));
        }
        ports.push(Port {
            name: name.to_owned(),
            input,
            msb: msb.parse().map_err(|_| unexpected())?,
            lsb: lsb.parse().map_err(|_| unexpected())?,
        });
    }
    Ok(ports)
}
