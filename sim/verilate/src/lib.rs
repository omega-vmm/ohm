mod cpp;
mod error;
mod fusesoc;
mod port;
mod rust;
mod tool;
mod verilator;

use std::path::{Path, PathBuf};
use std::process::Command;

pub use error::BuildError;
pub use port::Port;
pub use tool::Tool;
use verilator::Verilator;

#[macro_export]
macro_rules! include_model {
    ($top:ident) => {
        include!(concat!(env!("OUT_DIR"), "/", stringify!($top), ".rs"));
    };
}

/// Verilates each `FuseSoC` core of `cores`, from the libraries in
/// `fusesoc.conf`, for `include_model!`, and links them; a build script
/// that cannot exits.
#[expect(clippy::exit, reason = "a build script fails by exiting non-zero")]
pub fn build(cores: &[&str]) {
    let verilate = Verilate::new();
    let built = cores.iter().try_for_each(|c| verilate.model(c).map(drop));
    if let Err(e) = built.and_then(|()| link()) {
        eprintln!("\n\nerror: verilate: {e}\n\n");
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

/// Verilates `FuseSoC` cores in a Cargo build script, each into a Rust model
/// `include_model!` includes.
#[derive(Debug, Default)]
pub struct Verilate {
    root: Option<PathBuf>,
    libraries: Vec<PathBuf>,
}

impl Verilate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes `fusesoc.conf`, `FuseSoC` and Verilator from `root`, rather than
    /// from the first directory above the crate with a `fusesoc.conf`.
    #[must_use]
    pub fn root<P: Into<PathBuf>>(mut self, root: P) -> Self {
        self.root = Some(root.into());
        self
    }

    /// Finds cores in `dir` too, besides the libraries of `fusesoc.conf`.
    #[must_use]
    pub fn library<P: Into<PathBuf>>(mut self, dir: P) -> Self {
        self.libraries.push(dir.into());
        self
    }

    /// Verilates `core` and compiles its model, unless its sources are as
    /// they were when it last did.
    pub fn model(&self, core: &str) -> Result<Model, BuildError> {
        let out = PathBuf::from(cargo_env("OUT_DIR")?);
        let root = match &self.root {
            Some(root) => root.clone(),
            None => repo_root(Path::new(&cargo_env("CARGO_MANIFEST_DIR")?))?,
        };
        let verilator = Verilator::pinned(&root)?;
        let include = verilator.include_dir()?;

        let setup = fusesoc::setup(
            &root,
            &self.libraries,
            core,
            &out.join("fusesoc").join(core.replace(':', "_")),
        )?;
        let top = &setup.top;
        let prefix = format!("V{top}");
        let obj_dir = out.join(top);
        let stamp = obj_dir.join("verilate.stamp");
        let fresh = verilator::stamp(&obj_dir, &prefix, &setup.verilator_args).ok();
        if fresh.is_none() || fresh != read(&stamp).ok() {
            verilator.build(&prefix, &obj_dir, &setup.verilator_args)?;
            write(
                &stamp,
                &verilator::stamp(&obj_dir, &prefix, &setup.verilator_args)?,
            )?;
        }
        for path in verilator::inputs(&obj_dir, &prefix)? {
            println!("cargo::rerun-if-changed={path}");
        }
        for path in &setup.files {
            println!("cargo::rerun-if-changed={}", path.display());
        }

        let ports = verilator::ports(&obj_dir, &prefix)?;
        let shim = out.join(format!("{top}.cpp"));
        write(&shim, &cpp::shim(top, &ports))?;
        write(&out.join(format!("{top}.rs")), &rust::model(top, &ports))?;
        cc::Build::new()
            .cpp(true)
            .std("c++17")
            .file(&shim)
            .include(&obj_dir)
            .include(&include)
            .include(include.join("vltstd"))
            .warnings(false)
            .try_compile(&format!("{top}_shim"))
            .map_err(BuildError::Compile)?;
        println!("cargo::rustc-link-search=native={}", obj_dir.display());
        println!("cargo::rustc-link-lib=static={prefix}");
        for file in ["fusesoc.conf", "uv.lock"] {
            println!("cargo::rerun-if-changed={}", root.join(file).display());
        }
        Ok(Model {
            top: top.clone(),
            ports,
        })
    }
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
    } else {
        println!("cargo::rustc-link-lib=dylib=stdc++");
    }
    Ok(())
}

fn cargo_env(var: &'static str) -> Result<String, BuildError> {
    std::env::var(var).map_err(|_| BuildError::NotCargo(var))
}

fn repo_root(manifest_dir: &Path) -> Result<PathBuf, BuildError> {
    manifest_dir
        .ancestors()
        .find(|d| d.join("fusesoc.conf").exists())
        .map(Path::to_path_buf)
        .ok_or_else(|| BuildError::Unsupported("no fusesoc.conf above the crate".into()))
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
