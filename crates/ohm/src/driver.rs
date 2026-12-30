//! A chip's Linux driver, `driver/`: a kernel module, its `Kbuild` and C
//! sources. ohm generates a C header of each register file in
//! `driver/gen/`, as PeakRDL writes them for the kernel, and builds the
//! module against the guest's kernel.

use crate::linux::{self, BUILDS_MODULES, CC};
use crate::project::Project;
use crate::watch::{Files, tree, walk};
use anyhow::{Context, Result, ensure};
use ohm_build::{Kit, Tool};
use ohm_cache::run;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

pub(crate) struct Driver {
    pub(crate) dir: PathBuf,
    /// The module's name, its Kbuild's `obj-m`.
    pub(crate) name: String,
    /// Each register file, `<file>.rdl`, and the header it becomes.
    headers: Vec<(PathBuf, PathBuf)>,
    /// The guest kernel's version.
    kver: String,
}

impl Driver {
    /// The project's driver, if it has one, to build for the guest of
    /// `omega_vmm`.
    pub(crate) fn of(project: &Project, omega_vmm: &Path) -> Result<Option<Self>> {
        let chip = &project.chip;
        let Some((dir, name)) = chip.driver()? else {
            return Ok(None);
        };
        let kver = kver(omega_vmm)?;
        let files = std::iter::once("regs").chain(chip.manifest.link.keys().map(String::as_str));
        let headers = files
            .map(|file| {
                let rdl = chip.dir.join(format!("{file}.rdl"));
                let header = dir.join(format!("gen/{}.h", chip.addrmap(file)));
                (rdl, header)
            })
            .collect();
        Ok(Some(Self {
            dir,
            name,
            headers,
            kver,
        }))
    }

    /// The module, once built.
    pub(crate) fn module(&self) -> PathBuf {
        self.dir.join(format!("{}.ko", self.name))
    }

    /// Builds the module, and `compile_commands.json` beside it for an
    /// editor; what they say is shown only if they fail.
    pub(crate) fn build(&self, kit: &Kit) -> Result<PathBuf> {
        for (rdl, header) in &self.headers {
            if modified(header).is_some_and(|h| modified(rdl).is_some_and(|r| r <= h)) {
                continue;
            }
            if let Some(dir) = header.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let args = [
                "c-header".as_ref(),
                "--linux-kernel".as_ref(),
                rdl.as_os_str(),
                "-o".as_ref(),
                header.as_os_str(),
            ];
            run(&mut kit.rdl(Tool::Peakrdl, args)?)?;
        }
        let (mut make, kernel) = if BUILDS_MODULES {
            let headers = kit.toolchain.headers(&self.kver);
            ensure!(
                headers.exists(),
                "{} has no headers of the guest's kernel, {}",
                ohm_toolchain::SPEC,
                self.kver
            );
            (Command::new("make"), headers)
        } else {
            let make = linux::make(kit, &self.kver, &self.dir)?;
            (make, linux::headers(&self.kver).into())
        };
        run(make
            .arg("-C")
            .arg(&kernel)
            .arg(format!("M={}", self.dir.display()))
            .arg(format!("CC={CC}"))
            .args(["modules", "compile_commands.json"]))?;
        Ok(self.module())
    }

    /// The files whose change rebuilds the module.
    pub(crate) fn inputs(&self) -> Result<Files> {
        let mut files = Files::new();
        walk(&self.dir, None, &mut files, &|path| self.wants(path))?;
        for (rdl, _) in &self.headers {
            tree(rdl, &mut files)?;
        }
        Ok(files)
    }

    /// The files whose change rebuilds the module: its sources and
    /// register files.
    pub(crate) fn wants(&self, path: &Path) -> bool {
        if self.headers.iter().any(|(rdl, _)| rdl == path) {
            return true;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        let ext = Path::new(name).extension().and_then(|e| e.to_str());
        path.starts_with(&self.dir)
            && !path.starts_with(self.dir.join("gen"))
            && ((matches!(ext, Some("c" | "h")) && !name.ends_with(".mod.c")) || name == "Kbuild")
    }
}

/// The version of the guest's kernel, omega-vmm's.
fn kver(omega_vmm: &Path) -> Result<String> {
    let versions = omega_vmm.join("versions.env");
    let text = std::fs::read_to_string(&versions)
        .with_context(|| format!("{}: omega-vmm's versions", versions.display()))?;
    let kver = (text.lines())
        .find_map(|l| l.strip_prefix("KVER="))
        .with_context(|| format!("{}: no KVER", versions.display()))?
        .trim_matches('"');
    Ok(kver.to_owned())
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}
