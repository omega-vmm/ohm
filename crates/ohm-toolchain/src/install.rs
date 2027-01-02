//! Installing a component: downloads, checked against their pins, unpacked
//! into the cache; omega-vmm, cloned and built.

use crate::fetch::{BACKOFF, FetchError, fetch};
use crate::{Component, Item, Pin, Toolchain, ToolchainError as Error, Ubuntu, io, prefix, short};
use ohm_cache::run;
use std::fs::{self, File};
use std::io::Error as IoError;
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
        Self::unpack(&archive, &self.cad())
    }

    fn install_rdl(&self, report: Report<'_>) -> Result<(), Error> {
        let uv = self.uv();
        if !ohm_cache::is_done(&uv) {
            let pin = &self.spec.uv;
            let archive = self.download(pin, "uv", report)?;
            Self::unpack(&archive, &uv)?;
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
        for task in ["vmm", "guest"] {
            // Its scripts take what it builds from its own `target/`.
            run(Command::new("cargo")
                .args(["--quiet", "xtask", task])
                .current_dir(&dir)
                .env_remove("CARGO_TARGET_DIR"))?;
        }
        self.install_headers(report)?;
        if std::env::var_os("OMEGA_VMM").is_none() {
            mark(&dir)?;
        }
        Ok(())
    }

    fn install_headers(&self, report: Report<'_>) -> Result<(), Error> {
        if self.has_headers() {
            return Ok(());
        }
        let ubuntu = &self.spec.ubuntu;
        let mut debs = Vec::new();
        for deb in &ubuntu.headers {
            debs.push(self.download(&ubuntu.pin(deb), file_name(&deb.path), report)?);
        }
        ohm_cache::fill(&self.headers_dir(), |scratch| {
            for deb in &debs {
                // As dpkg-deb does, which only Debian has.
                run(Command::new("sh")
                    .args([
                        "-c",
                        r#"ar p "$1" data.tar.zst | zstd -dc | tar -xf - -C "$2""#,
                        "sh",
                    ])
                    .args([deb, scratch]))?;
            }
            Ok(())
        })
    }

    fn install_ubuntu(&self, report: Report<'_>) -> Result<(), Error> {
        self.install(Component::Vm, report)?;
        let dir = self.debs();
        fs::create_dir_all(&dir).map_err(io(&dir))?;
        let ubuntu = &self.spec.ubuntu;
        for deb in &ubuntu.debs {
            let name = file_name(&deb.path);
            let file = self.download(&ubuntu.pin(deb), name, report)?;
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
        // The same but on macOS, whose guests are Linux.
        for pin in [&self.spec.helm, &self.spec.guest_helm] {
            let helm = self.helm_dir(pin);
            if !ohm_cache::is_done(&helm) {
                let archive = self.download(pin, "helm", report)?;
                Self::unpack(&archive, &helm)?;
            }
        }
        report("Fetching", "Ubuntu's cloud image");
        run(Command::new(self.omega_vmm()?.join("tools/fetch.sh")).arg("ubuntu"))?;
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

    /// The file at `url`, whose SHA-256 is `sha256`, downloaded unless it is
    /// there.
    pub fn file(&self, url: &str, sha256: &str, report: Report<'_>) -> Result<PathBuf, Error> {
        let pin = Pin {
            version: String::new(),
            url: url.to_owned(),
            sha256: sha256.to_owned(),
        };
        self.download(&pin, file_name(url), report)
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
        let dir = file.parent().unwrap_or(&file);
        fs::create_dir_all(dir).map_err(io(dir))?;
        // This process's own, as another may be at the same file.
        let partial = file.with_extension(format!("{}.part", std::process::id()));
        let fetched = fetch(&pin.url, &partial, &BACKOFF)
            .map_err(|e| match e {
                FetchError::Write(source) => io(&partial)(source),
                FetchError::Http(_) | FetchError::Body(_) => Error::Download {
                    url: pin.url.clone(),
                    message: e.to_string(),
                },
            })
            .and_then(|fetched| {
                if fetched.sha256 == pin.sha256 {
                    Ok(fetched)
                } else {
                    Err(Error::Checksum {
                        url: pin.url.clone(),
                        expected: pin.sha256.clone(),
                        actual: fetched.sha256,
                    })
                }
            })
            .inspect_err(|_| drop(fs::remove_file(&partial)))?;
        fs::rename(&partial, &file).map_err(io(&file))?;
        report(
            "Downloaded",
            &format!(
                "{what} ({} MiB in {:.1}s)",
                fetched.size >> 20,
                start.elapsed().as_secs_f32()
            ),
        );
        Ok(file)
    }

    /// Unpacks the one directory of tar.gz `archive` as `dir`.
    fn unpack(archive: &Path, dir: &Path) -> Result<(), Error> {
        ohm_cache::fill(dir, |scratch| {
            let file = File::open(archive).map_err(io(archive))?;
            let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
            tar.set_preserve_permissions(true);
            tar.unpack(scratch).map_err(io(archive))?;
            let unpacked = fs::read_dir(scratch)
                .and_then(|mut entries| {
                    let none = || IoError::other("an empty archive");
                    Ok(entries.next().ok_or_else(none)??.path())
                })
                .map_err(io(archive))?;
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

impl Ubuntu {
    fn pin(&self, item: &Item) -> Pin {
        Pin {
            version: String::new(),
            url: format!("{}/{}", self.pool, item.path),
            sha256: item.sha256.clone(),
        }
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
