mod cpp;
mod error;
mod port;
mod rust;
mod verilator;

use std::path::{Path, PathBuf};
use std::process::Command;

pub use error::BuildError;
pub use ohm_package::{Design, Sources};
pub use ohm_toolchain::{Tool, Toolchain};
pub use port::Port;
use verilator::Verilator;

#[macro_export]
macro_rules! include_model {
    ($top:ident) => {
        include!(concat!(env!("OUT_DIR"), "/", stringify!($top), ".rs"));
    };
}

/// Verilates each of `tops`, modules of the ohm package the crate is in, or
/// its testbenches, for `include_model!`, and links them; a build script
/// that cannot exits.
#[expect(clippy::exit, reason = "a build script fails by exiting non-zero")]
pub fn build(tops: &[&str]) {
    let built = (|| {
        let dir = PathBuf::from(cargo_env("CARGO_MANIFEST_DIR")?);
        let kit = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut design = Design::new().library(kit.join("ip"));
        design.tests(&dir)?;
        let sources = design.sources()?;
        let verilate = Verilate::new();
        for top in tops {
            verilate.model(top, &sources)?;
        }
        link()
    })();
    if let Err(e) = built {
        eprintln!("\n\nerror: ohm-verilator: {e}\n\n");
        std::process::exit(1);
    }
}

/// A Verilated model: its top module and ports.
#[derive(Debug)]
pub struct Model {
    pub top: String,
    pub ports: Vec<Port>,
}

impl Model {
    /// The name of its Rust type: its top module's, in upper camel case.
    pub fn type_name(&self) -> String {
        rust::type_name(&self.top)
    }

    pub fn port(&self, name: &str) -> Option<&Port> {
        self.ports.iter().find(|p| p.name == name)
    }
}

/// Verilates modules in a Cargo build script, each into a Rust model
/// `include_model!` includes.
#[derive(Debug, Default)]
pub struct Verilate {
    root: Option<PathBuf>,
    dir: Option<PathBuf>,
}

impl Verilate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes Verilator from the ohm checkout at `root`, rather than this
    /// crate's.
    #[must_use]
    pub fn root<P: Into<PathBuf>>(mut self, root: P) -> Self {
        self.root = Some(root.into());
        self
    }

    /// Builds each model in `dir`, rather than in `OUT_DIR`: one for each
    /// target, which the builds of every profile share. Two builds must
    /// not use `dir` at once.
    #[must_use]
    pub fn dir<P: Into<PathBuf>>(mut self, dir: P) -> Self {
        self.dir = Some(dir.into());
        self
    }

    /// Verilates `top`, of `sources`, and compiles its model, unless its
    /// sources are as they were when it last did.
    pub fn model(&self, top: &str, sources: &Sources) -> Result<Model, BuildError> {
        let out = PathBuf::from(cargo_env("OUT_DIR")?);
        let root = (self.root.clone())
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."));
        let verilator = Verilator::pinned(&root)?;
        let include = verilator.include_dir()?;

        let mut args: Vec<String> = Vec::new();
        args.extend(sources.configs.iter().map(|c| c.display().to_string()));
        args.extend((sources.include_dirs.iter()).map(|d| format!("+incdir+{}", d.display())));
        args.extend(sources.files.iter().map(|f| f.display().to_string()));
        args.extend(["--top-module".to_owned(), top.to_owned()]);
        let prefix = format!("V{top}");
        let obj_dir = match &self.dir {
            Some(dir) => dir.join(format!("{top}-{}", cargo_env("TARGET")?)),
            None => out.join(top),
        };
        if !verilator.fresh(&obj_dir, &prefix, &args) {
            verilator.build(&prefix, &obj_dir, &args)?;
            verilator.record(&obj_dir, &prefix, &args)?;
        }
        for path in verilator::inputs(&obj_dir, &prefix)? {
            println!("cargo::rerun-if-changed={path}");
        }
        for path in &sources.inputs {
            println!("cargo::rerun-if-changed={}", path.display());
        }

        let ports = verilator::ports(&obj_dir, &prefix)?;
        write(&out.join(format!("{top}.rs")), &rust::model(top, &ports))?;
        let shim = format!("{top}_shim");
        let source = cpp::shim(top, &ports);
        let header = read(&obj_dir.join(format!("{prefix}.h")))?;
        let stamp = obj_dir.join(format!("{shim}.stamp"));
        let made = format!("{:x}", hash(&(&source, &header, verilator::TIME)));
        if read(&stamp).ok().as_deref() != Some(&made) {
            let path = obj_dir.join(format!("{shim}.cpp"));
            write(&path, &source)?;
            cc::Build::new()
                .cpp(true)
                .std("c++17")
                .define(verilator::TIME, None)
                .file(&path)
                .include(&obj_dir)
                .include(&include)
                .include(include.join("vltstd"))
                .opt_level(2)
                .debug(false)
                .warnings(false)
                .out_dir(&obj_dir)
                .cargo_metadata(false)
                .try_compile(&shim)
                .map_err(BuildError::Compile)?;
            write(&stamp, &made)?;
        }
        println!("cargo::rustc-link-search=native={}", obj_dir.display());
        println!("cargo::rustc-link-lib=static={shim}");
        println!("cargo::rustc-link-lib=static={prefix}");
        Ok(Model {
            top: top.to_owned(),
            ports,
        })
    }
}

/// A hash of `value`, to stamp what a build was made from: the same for
/// as long as the build script is.
fn hash(value: &impl std::hash::Hash) -> u64 {
    use std::hash::Hasher as _;
    let mut hasher = std::hash::DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// Links Verilator's runtime and the C++ library, once the models are built.
pub fn link() -> Result<(), BuildError> {
    println!("cargo::rustc-link-lib=static=verilated");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("musl") {
        let lib = static_libstdcxx()?;
        println!(
            "cargo::rustc-link-search=native={}",
            lib.parent().unwrap().display()
        );
        println!("cargo::rustc-link-lib=static=stdc++");
    } else if std::env::var("CARGO_CFG_TARGET_VENDOR").as_deref() == Ok("apple") {
        println!("cargo::rustc-link-lib=dylib=c++");
    } else {
        println!("cargo::rustc-link-lib=dylib=stdc++");
    }
    Ok(())
}

fn cargo_env(var: &'static str) -> Result<String, BuildError> {
    std::env::var(var).map_err(|_| BuildError::NotCargo(var))
}

fn static_libstdcxx() -> Result<PathBuf, BuildError> {
    let compiler = cc::Build::new()
        .cpp(true)
        .try_get_compiler()
        .map_err(BuildError::Compile)?;
    let path = PathBuf::from(output(
        compiler.to_command().arg("-print-file-name=libstdc++.a"),
    )?);
    if !path.is_absolute() {
        return Err(BuildError::Unsupported(
            "no libstdc++.a for a static build".into(),
        ));
    }
    Ok(path)
}

fn run(command: &mut Command) -> Result<(), BuildError> {
    let status = command.status().map_err(|source| BuildError::Spawn {
        command: describe(command),
        source,
    })?;
    if !status.success() {
        return Err(BuildError::Failed {
            command: describe(command),
            status,
        });
    }
    Ok(())
}

fn output(command: &mut Command) -> Result<String, BuildError> {
    let out = command.output().map_err(|source| BuildError::Spawn {
        command: describe(command),
        source,
    })?;
    if !out.status.success() {
        return Err(BuildError::Failed {
            command: describe(command),
            status: out.status,
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn describe(command: &Command) -> String {
    std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}

fn read(path: &Path) -> Result<String, BuildError> {
    std::fs::read_to_string(path).map_err(|source| BuildError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn write(path: &Path, contents: &str) -> Result<(), BuildError> {
    std::fs::write(path, contents).map_err(|source| BuildError::Io {
        path: path.to_path_buf(),
        source,
    })
}
