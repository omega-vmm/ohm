use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{BuildError, read, run};

pub(crate) struct Core {
    pub top: String,
    pub verilator_args: Vec<String>,
    pub files: Vec<PathBuf>,
}

pub(crate) fn setup(
    root: &Path,
    libraries: &[PathBuf],
    core: &str,
    build_root: &Path,
) -> Result<Core, BuildError> {
    let mut command = Command::new(fusesoc(root)?);
    command.arg("--config").arg(root.join("fusesoc.conf"));
    for dir in libraries {
        command.arg("--cores-root").arg(dir);
    }
    run(command
        .args(["run", "--no-export", "--setup", "--target", "sim"])
        .arg("--build-root")
        .arg(build_root)
        .arg(core)
        .current_dir(root))?;

    let vc = find_vc(build_root).ok_or_else(|| {
        BuildError::Unsupported(format!("no .vc file under {}", build_root.display()))
    })?;
    let dir = vc.parent().unwrap();

    let mut top = None;
    let mut verilator_args = Vec::new();
    let text = read(&vc)?;
    let mut tokens = text.split_whitespace();
    while let Some(tok) = tokens.next() {
        match tok {
            "--cc" | "--exe" => {}
            "--Mdir" => {
                tokens.next();
            }
            "--top-module" => {
                let name = tokens.next().ok_or_else(|| {
                    BuildError::Unsupported(format!(
                        "{}: --top-module without a value",
                        vc.display()
                    ))
                })?;
                verilator_args.extend([tok.to_owned(), name.to_owned()]);
                top = Some(name.to_owned());
            }
            l if l.starts_with("+incdir+") => {
                let inc = dir.join(l.trim_start_matches("+incdir+"));
                verilator_args.push(format!("+incdir+{}", inc.display()));
            }
            l if l.starts_with('-') || l.starts_with('+') => verilator_args.push(l.to_owned()),
            src => verilator_args.push(dir.join(src).display().to_string()),
        }
    }
    let top = top.ok_or_else(|| BuildError::Unsupported(format!("{core} has no toplevel")))?;

    let files = read(&vc.with_extension("eda.yml"))?
        .lines()
        .filter_map(|l| l.trim().strip_prefix("core_file: "))
        .map(|f| dir.join(f))
        .collect();

    Ok(Core {
        top,
        verilator_args,
        files,
    })
}

fn fusesoc(root: &Path) -> Result<PathBuf, BuildError> {
    let bin = root.join(".venv/bin/fusesoc");
    if !bin.exists() {
        return Err(BuildError::Missing {
            tool: bin,
            setup: "make venv",
        });
    }
    Ok(bin)
}

fn find_vc(dir: &Path) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()? {
        let path = entry.ok()?.path();
        if path.is_dir() {
            if let Some(vc) = find_vc(&path) {
                return Some(vc);
            }
        } else if path.extension().is_some_and(|e| e == "vc") {
            return Some(path);
        }
    }
    None
}
