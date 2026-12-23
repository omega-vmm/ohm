//! Installing a component: downloads, checked against their pins, unpacked
//! into the cache; omega-vmm, cloned and built.

use crate::{Component, Pin, Toolchain, ToolchainError as Error, hex, io, prefix, short};
use ohm_cache::run;
use sha2::Digest as _;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::os::unix::fs::PermissionsExt as _;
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
        Self::unpack(&archive, "oss-cad-suite", &self.cad())
    }

    fn install_rdl(&self, report: Report<'_>) -> Result<(), Error> {
        let uv = self.uv();
        if !ohm_cache::is_done(&uv) {
            let pin = &self.spec.uv;
            let archive = self.download(pin, "uv", report)?;
            Self::unpack(&archive, "uv-x86_64-unknown-linux-musl", &uv)?;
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
        let k3s = self.k3s_dir();
        if !ohm_cache::is_done(&k3s) {
            let file = self.download(&self.spec.k3s.pin, "k3s", report)?;
            fs::create_dir_all(&k3s).map_err(io(&k3s))?;
            let to = self.k3s();
            fs::copy(&file, &to).map_err(io(&to))?;
            fs::set_permissions(&to, fs::Permissions::from_mode(0o755)).map_err(io(&to))?;
            mark(&k3s)?;
        }
        let helm = self.helm_dir();
        if !ohm_cache::is_done(&helm) {
            let archive = self.download(&self.spec.helm, "helm", report)?;
            Self::unpack(&archive, "linux-amd64", &helm)?;
        }
        report("Fetching", "Ubuntu's cloud image");
        run(Command::new("make")
            .args(["-s", "-C"])
            .arg(self.omega_vmm()?)
            .arg("fetch-ubuntu"))?;
        mark(&self.cloudimg()?)?;
        mark(&dir)
    }

    /// ASAP7's Liberty files of threshold `vt`, as `RVT`, and `corner`, as
    /// `TT`, downloaded unless they are there: combinational cells' and, the
    /// last, flip-flops'.
    pub fn asap7(&self, vt: &str, corner: &str, report: Report<'_>) -> Result<Vec<PathBuf>, Error> {
        let asap7 = &self.spec.asap7;
        let of = format!("_{vt}_{corner}_");
        (asap7.libs.iter())
            .filter(|lib| lib.path.contains(&of))
            .map(|lib| {
                let pin = Pin {
                    version: String::new(),
                    url: format!("{}/{}", asap7.pool, lib.path),
                    sha256: lib.sha256.clone(),
                };
                self.download(&pin, &lib.path, report)
            })
            .collect()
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
        // This process's own, as another may be at the same file.
        let partial = file.with_extension(format!("{}.part", std::process::id()));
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
    fn unpack(archive: &Path, top: &str, dir: &Path) -> Result<(), Error> {
        ohm_cache::fill(dir, |scratch| {
            let file = File::open(archive).map_err(io(archive))?;
            let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
            tar.set_preserve_permissions(true);
            tar.unpack(scratch).map_err(io(archive))?;
            let unpacked = scratch.join(top);
            for entry in fs::read_dir(&unpacked).map_err(io(&unpacked))? {
                let from = entry.map_err(io(&unpacked))?.path();
                let to = scratch.join(from.file_name().unwrap_or_default());
                fs::rename(&from, &to).map_err(io(&to))?;
            }
            fs::remove_dir(&unpacked).map_err(io(&unpacked))?;
            Ok(())
        })
    }
}

const OMEGA_VMM_GIT: &str = "https://github.com/omega-vmm/omega-vmm";

fn file_name(url: &str) -> &str {
    url.rsplit('/').next().unwrap_or(url)
}

fn mark(dir: &Path) -> Result<(), Error> {
    ohm_cache::mark(dir).map_err(io(dir))
}

fn git(dir: &Path, args: &[&str]) -> Result<(), Error> {
    fs::create_dir_all(dir).map_err(io(dir))?;
    run(Command::new("git").arg("-C").arg(dir).args(args))?;
    Ok(())
}
