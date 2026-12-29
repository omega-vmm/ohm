use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::port::Port;
use crate::{BuildError, Tool, Toolchain, output, read, run, write};

/// How the model is compiled: for speed, where Verilator's default is for
/// size, as tests run millions of cycles.
const OPTIMIZE: [&str; 2] = ["OPT_FAST=-O2", "OPT_GLOBAL=-O2"];

/// Has a model's time be its context's alone, and not `sc_time_stamp`'s,
/// a weak symbol, which macOS's linker takes for one that is missing.
pub(crate) const TIME: &str = "VL_TIME_CONTEXT";

/// Where a model's build records what it was built from.
const STAMP: &str = "verilate.stamp";

pub(crate) struct Verilator {
    bin: PathBuf,
    /// The Python its makefiles run, the toolchain's if it has one.
    python: Option<PathBuf>,
}

impl Verilator {
    pub(crate) fn pinned(root: &Path) -> Result<Self, BuildError> {
        let toolchain = Toolchain::load(root)?;
        let bin = toolchain.find(Tool::Verilator)?;
        println!("cargo::rerun-if-changed={}", bin.display());
        let python = toolchain.find(Tool::Python).ok();
        Ok(Self { bin, python })
    }

    pub(crate) fn include_dir(&self) -> Result<PathBuf, BuildError> {
        let root = output(Command::new(&self.bin).args(["--getenv", "VERILATOR_ROOT"]))?;
        Ok(Path::new(&root).join("include"))
    }

    pub(crate) fn build(
        &self,
        prefix: &str,
        obj_dir: &Path,
        args: &[String],
    ) -> Result<(), BuildError> {
        // Objects whose sources are as they were are kept, Verilator's
        // runtime among them; but make's dependency files point into the
        // Verilator that wrote them, so another starts from scratch.
        let stamp = read(&obj_dir.join(STAMP)).unwrap_or_default();
        if stamp.lines().next() != Some(&*self.bin.to_string_lossy()) {
            drop(std::fs::remove_dir_all(obj_dir));
        }
        std::fs::create_dir_all(obj_dir).map_err(|source| BuildError::Io {
            path: obj_dir.to_path_buf(),
            source,
        })?;
        let mut command = Command::new(&self.bin);
        if let Ok(flags) = std::env::var("CARGO_MAKEFLAGS") {
            command.env("MAKEFLAGS", flags);
        }
        if let Some(python) = &self.python {
            command
                .arg("-MAKEFLAGS")
                .arg(format!("PYTHON3={}", python.display()));
        }
        for flag in OPTIMIZE {
            command.args(["-MAKEFLAGS", flag]);
        }
        run(command
            .args(["--cc", "--build", "-j", "0", "-Wall", "--trace", "--prefix"])
            .arg(prefix)
            .args(["-CFLAGS", "-fPIC", "-CFLAGS"])
            .arg(format!("-D{TIME}"))
            .arg("-Mdir")
            .arg(obj_dir)
            .args(args))
    }

    /// Whether the model in `obj_dir` was built by this Verilator from
    /// `args`, and from its inputs as they are now.
    pub(crate) fn fresh(&self, obj_dir: &Path, prefix: &str, args: &[String]) -> bool {
        let now = self.stamp(obj_dir, prefix, args).ok();
        now.is_some() && now == read(&obj_dir.join(STAMP)).ok()
    }

    /// Records what the model in `obj_dir` was built from, once it is.
    pub(crate) fn record(
        &self,
        obj_dir: &Path,
        prefix: &str,
        args: &[String],
    ) -> Result<(), BuildError> {
        write(&obj_dir.join(STAMP), &self.stamp(obj_dir, prefix, args)?)
    }

    /// What a build of `prefix` in `obj_dir` depends on: this Verilator on
    /// its first line, then its arguments, and the size and modification
    /// time of each input it read.
    fn stamp(&self, obj_dir: &Path, prefix: &str, args: &[String]) -> Result<String, BuildError> {
        let mut stamp = format!(
            "{}\n{} {TIME} {}",
            self.bin.display(),
            OPTIMIZE.join(" "),
            args.join(" ")
        );
        for path in inputs(obj_dir, prefix)? {
            let meta = std::fs::metadata(&path).map_err(|source| BuildError::Io {
                path: path.clone().into(),
                source,
            })?;
            let modified = meta.modified().map_err(|source| BuildError::Io {
                path: path.clone().into(),
                source,
            })?;
            write!(stamp, "\n{path} {} {modified:?}", meta.len()).unwrap();
        }
        Ok(stamp)
    }
}

pub(crate) fn inputs(obj_dir: &Path, prefix: &str) -> Result<BTreeSet<String>, BuildError> {
    let path = obj_dir.join(format!("{prefix}__ver.d"));
    let depfile = read(&path)?;
    let (_, inputs) = depfile.split_once(" : ").ok_or_else(|| {
        BuildError::Unsupported(format!("{}: no ` : ` separator", path.display()))
    })?;
    Ok(inputs.split_whitespace().map(str::to_owned).collect())
}

pub(crate) fn ports(obj_dir: &Path, prefix: &str) -> Result<Vec<Port>, BuildError> {
    let header = read(&obj_dir.join(format!("{prefix}.h")))?;
    let mut ports = Vec::new();
    for line in header.lines().map(str::trim) {
        let Some((dir, rest)) = line.split_once("(&") else {
            continue;
        };
        let input = if dir.starts_with("VL_INOUT") {
            return Err(BuildError::Unsupported(format!("inout port: {line}")));
        } else if dir.starts_with("VL_IN") {
            true
        } else if dir.starts_with("VL_OUT") {
            false
        } else {
            continue;
        };
        let unexpected = || BuildError::Unsupported(format!("unexpected port declaration: {line}"));
        let mut fields = rest.trim_end_matches(");").split(',');
        let (Some(name), Some(msb), Some(lsb)) = (fields.next(), fields.next(), fields.next())
        else {
            return Err(unexpected());
        };
        if ["raw", "self", "Self", "super", "crate"].contains(&name) {
            return Err(BuildError::Unsupported(format!(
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
