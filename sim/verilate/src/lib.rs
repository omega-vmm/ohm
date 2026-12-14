mod cpp;
mod error;
mod fusesoc;
mod port;
mod rust;
mod verilator;

use std::path::{Path, PathBuf};
use std::process::Command;

use error::Error;
use verilator::Verilator;

#[macro_export]
macro_rules! include_model {
    ($top:ident) => {
        include!(concat!(env!("OUT_DIR"), "/", stringify!($top), ".rs"));
    };
}

#[expect(clippy::exit, reason = "a build script fails by exiting non-zero")]
pub fn build(cores: &[&str]) {
    if let Err(e) = try_build(cores) {
        eprintln!("\n\nerror: omega_verilate: {e}\n\n");
        std::process::exit(1);
    }
}

fn try_build(cores: &[&str]) -> Result<(), Error> {
    let out = PathBuf::from(cargo_env("OUT_DIR")?);
    let root = repo_root(Path::new(&cargo_env("CARGO_MANIFEST_DIR")?))?;
    let verilator = Verilator::pinned(&root)?;
    let include = verilator.include_dir()?;

    for name in cores {
        let core = fusesoc::setup(
            &root,
            name,
            &out.join("fusesoc").join(name.replace(':', "_")),
        )?;
        let top = &core.top;
        let prefix = format!("V{top}");
        let obj_dir = out.join(top);
        verilator.build(&prefix, &obj_dir, &core.verilator_args)?;
        for path in verilator::inputs(&obj_dir, &prefix)? {
            println!("cargo::rerun-if-changed={path}");
        }
        for path in &core.files {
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
            .map_err(Error::Compile)?;
        println!("cargo::rustc-link-search=native={}", obj_dir.display());
        println!("cargo::rustc-link-lib=static={prefix}");
    }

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

    for file in ["fusesoc.conf", "uv.lock"] {
        println!("cargo::rerun-if-changed={}", root.join(file).display());
    }
    Ok(())
}

fn cargo_env(var: &'static str) -> Result<String, Error> {
    std::env::var(var).map_err(|_| Error::NotCargo(var))
}

fn repo_root(manifest_dir: &Path) -> Result<PathBuf, Error> {
    manifest_dir
        .ancestors()
        .find(|d| d.join("fusesoc.conf").exists())
        .map(Path::to_path_buf)
        .ok_or_else(|| Error::Unsupported("no fusesoc.conf above the crate".into()))
}

fn static_libstdcxx() -> Result<PathBuf, Error> {
    let compiler = cc::Build::new()
        .cpp(true)
        .try_get_compiler()
        .map_err(Error::Compile)?;
    let path = PathBuf::from(output(
        compiler.to_command().arg("-print-file-name=libstdc++.a"),
    )?);
    if !path.is_absolute() {
        return Err(Error::Unsupported(
            "no libstdc++.a for a static build".into(),
        ));
    }
    Ok(path)
}

fn run(command: &mut Command) -> Result<(), Error> {
    let status = command.status().map_err(|source| Error::Spawn {
        command: describe(command),
        source,
    })?;
    if !status.success() {
        return Err(Error::Failed {
            command: describe(command),
            status,
        });
    }
    Ok(())
}

fn output(command: &mut Command) -> Result<String, Error> {
    let out = command.output().map_err(|source| Error::Spawn {
        command: describe(command),
        source,
    })?;
    if !out.status.success() {
        return Err(Error::Failed {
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

fn read(path: &Path) -> Result<String, Error> {
    std::fs::read_to_string(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn write(path: &Path, contents: &str) -> Result<(), Error> {
    std::fs::write(path, contents).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })
}
