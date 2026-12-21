//! Installing a component: downloads, checked against their pins, unpacked
//! into the cache; omega-vmm, cloned and built.

use crate::{
    Component, INSTALLED, Pin, Toolchain, ToolchainError as Error, hex, io, prefix, short,
};
use sha2::Digest as _;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

/// Reports progress: a verb, such as `Downloading`, and what.
pub type Report<'a> = &'a mut dyn FnMut(&str, &str);

impl Toolchain {
    /// Installs `component`, unless it is already; reports what it does.
    pub fn install(&self, component: Component, report: Report<'_>) -> Result<(), Error> {
        if self.installed(component) {
            return Ok(());
        }
        match component {
            Component::Cad => self.install_cad(report),
            Component::Rdl => self.install_rdl(report),
            Component::Vm => self.install_vm(report),
            Component::Ubuntu => self.install_ubuntu(report),
        }
    }

    fn install_cad(&self, report: Report<'_>) -> Result<(), Error> {
        let pin = &self.spec.oss_cad_suite;
        let archive = self.download(pin, "oss-cad-suite", report)?;
        report("Unpacking", &format!("oss-cad-suite {}", pin.version));
        self.unpack(&archive, "oss-cad-suite", &self.cad())
    }

    fn install_rdl(&self, report: Report<'_>) -> Result<(), Error> {
        let uv = self.uv();
        if !uv.join(INSTALLED).is_file() {
            let pin = &self.spec.uv;
            let archive = self.download(pin, "uv", report)?;
            self.unpack(&archive, "uv-x86_64-unknown-linux-musl", &uv)?;
        }
        let env = self.rdl();
        report("Installing", "PeakRDL");
        run(Command::new(uv.join("uv"))
            .args(["sync", "--locked", "--quiet", "--project"])
            .arg(self.rdl_project())
            .env("UV_PROJECT_ENVIRONMENT", &env)
            .env("UV_PYTHON_INSTALL_DIR", self.cache.join("python"))
            .env("UV_PYTHON_PREFERENCE", "only-managed"))?;
        mark(&env)
    }

    fn install_vm(&self, report: Report<'_>) -> Result<(), Error> {
        let dir = self.omega_vmm()?;
        if std::env::var_os("OMEGA_VMM").is_none() {
            let rev = self.omega_vmm_rev()?;
            if !dir.join(".git").is_dir() {
                report("Cloning", &format!("omega-vmm {}", prefix(&rev, 12)));
                git(&dir, &["init", "-q"])?;
                git(&dir, &["remote", "add", "origin", OMEGA_VMM_GIT])?;
            }
            git(&dir, &["fetch", "-q", "--depth", "1", "origin", &rev])?;
            git(
                &dir,
                &["-c", "advice.detachedHead=false", "checkout", "-q", &rev],
            )?;
        }
        report("Building", "omega-vmm and its guest image");
        run(Command::new("make")
            .args(["-s", "-C"])
            .arg(&dir)
            .args(["vmm", "guest"]))?;
        if std::env::var_os("OMEGA_VMM").is_none() {
            mark(&dir)?;
        }
        Ok(())
    }

    fn install_ubuntu(&self, report: Report<'_>) -> Result<(), Error> {
        self.install(Component::Vm, report)?;
        let dir = self.debs();
        fs::create_dir_all(&dir).map_err(io(&dir))?;
        let ubuntu = &self.spec.ubuntu;
        for deb in &ubuntu.debs {
            let name = deb.path.rsplit('/').next().unwrap_or(&deb.path);
            let pin = Pin {
                version: String::new(),
                url: format!("{}/{}", ubuntu.pool, deb.path),
                sha256: deb.sha256.clone(),
            };
            let file = self.download(&pin, name, report)?;
            let link = dir.join(name);
            drop(fs::remove_file(&link));
            std::os::unix::fs::symlink(&file, &link).map_err(io(&link))?;
        }
        report("Fetching", "Ubuntu's cloud image");
        run(Command::new("make")
            .args(["-s", "-C"])
            .arg(self.omega_vmm()?)
            .arg("fetch-ubuntu"))?;
        mark(&dir)
    }

    /// `pin`, downloaded into the cache and checked, unless it is there.
    fn download(&self, pin: &Pin, name: &str, report: Report<'_>) -> Result<PathBuf, Error> {
        let file = (self.cache.join("downloads")).join(format!(
            "{}-{}",
            short(&pin.sha256),
            file_name(&pin.url)
        ));
        if file.is_file() {
            return Ok(file);
        }
        let what = if pin.version.is_empty() {
            name.to_owned()
        } else {
            format!("{name} {}", pin.version)
        };
        report("Downloading", &what);
        let start = Instant::now();
        let fail = |message: String| Error::Download {
            url: pin.url.clone(),
            message,
        };
        let response = ureq::get(&pin.url)
            .call()
            .map_err(|e| fail(e.to_string()))?;
        let dir = file.parent().unwrap_or(&file);
        fs::create_dir_all(dir).map_err(io(dir))?;
        let partial = file.with_extension("part");
        let mut out = BufWriter::new(File::create(&partial).map_err(io(&partial))?);
        let mut body = response.into_body().into_reader();
        let mut hasher = sha2::Sha256::new();
        let mut buf = vec![0; 1 << 16];
        let mut size = 0_u64;
        loop {
            let n = body.read(&mut buf).map_err(|e| fail(e.to_string()))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n]).map_err(io(&partial))?;
            size += n as u64;
        }
        out.flush().map_err(io(&partial))?;
        let actual = hex(&hasher.finalize());
        if actual != pin.sha256 {
            drop(fs::remove_file(&partial));
            return Err(Error::Checksum {
                url: pin.url.clone(),
                expected: pin.sha256.clone(),
                actual,
            });
        }
        fs::rename(&partial, &file).map_err(io(&file))?;
        report(
            "Downloaded",
            &format!(
                "{what} ({} MiB in {:.1}s)",
                size >> 20,
                start.elapsed().as_secs_f32()
            ),
        );
        Ok(file)
    }

    /// Unpacks `top`, the directory of tar.gz `archive`, as `dir`.
    fn unpack(&self, archive: &Path, top: &str, dir: &Path) -> Result<(), Error> {
        let scratch = self
            .tools()
            .join(format!(".unpacking-{}", std::process::id()));
        drop(fs::remove_dir_all(&scratch));
        fs::create_dir_all(&scratch).map_err(io(&scratch))?;
        let file = File::open(archive).map_err(io(archive))?;
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
        tar.set_preserve_permissions(true);
        tar.unpack(&scratch).map_err(io(archive))?;
        drop(fs::remove_dir_all(dir));
        fs::rename(scratch.join(top), dir).map_err(io(dir))?;
        drop(fs::remove_dir_all(&scratch));
        mark(dir)
    }
}

const OMEGA_VMM_GIT: &str = "https://github.com/omega-vmm/omega-vmm";

fn file_name(url: &str) -> &str {
    url.rsplit('/').next().unwrap_or(url)
}

fn mark(dir: &Path) -> Result<(), Error> {
    let path = dir.join(INSTALLED);
    fs::write(&path, "").map_err(io(&path))
}

fn git(dir: &Path, args: &[&str]) -> Result<(), Error> {
    fs::create_dir_all(dir).map_err(io(dir))?;
    run(Command::new("git").arg("-C").arg(dir).args(args))
}

/// Runs `command`; its output is shown only if it fails.
fn run(command: &mut Command) -> Result<(), Error> {
    let describe = format!(
        "{} {}",
        command.get_program().to_string_lossy(),
        (command.get_args())
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ")
    );
    let out = command.output().map_err(|e| Error::Command {
        command: describe.clone(),
        message: e.to_string(),
    })?;
    if out.status.success() {
        return Ok(());
    }
    let mut message = String::from_utf8_lossy(&out.stderr).trim_end().to_owned();
    if message.is_empty() {
        String::from_utf8_lossy(&out.stdout)
            .trim_end()
            .clone_into(&mut message);
    }
    Err(Error::Command {
        command: describe,
        message,
    })
}
