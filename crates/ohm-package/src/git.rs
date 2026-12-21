//! Git dependencies: a mirror of each repository, and a checkout of each
//! commit a design uses, in a cache shared by every design.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::{GitRef, PackageError};

/// Where git dependencies are cached, and whether they may be fetched.
#[derive(Clone, Debug)]
pub struct Fetch {
    cache: PathBuf,
    online: bool,
}

impl Fetch {
    /// Fetches what a design needs into `~/.cache/ohm`, or `$OHM_CACHE`.
    pub fn online() -> Self {
        Self {
            cache: cache_dir(),
            online: true,
        }
    }

    /// Takes only what is in the cache already, as a build script must.
    pub fn offline() -> Self {
        Self {
            cache: cache_dir(),
            online: false,
        }
    }

    /// The cache in `dir`, rather than the default.
    #[must_use]
    pub fn cache<P: Into<PathBuf>>(mut self, dir: P) -> Self {
        self.cache = dir.into();
        self
    }

    /// Whether it may fetch.
    pub const fn is_online(&self) -> bool {
        self.online
    }

    /// The commit of `url` that `at` names: its newest tag of a version
    /// `at` matches, or the commit `at` is; and its version, if a tag's.
    pub(crate) fn resolve(
        &self,
        name: &str,
        url: &str,
        at: &GitRef,
    ) -> Result<(String, Option<semver::Version>), PackageError> {
        let db = self.mirror(url)?;
        match at {
            GitRef::Version(req) => {
                let tags = git(Command::new("git")
                    .arg("-C")
                    .arg(&db)
                    .args(["tag", "--list"]))?;
                let newest = (tags.lines())
                    .filter_map(|tag| {
                        Some((tag.strip_prefix('v').unwrap_or(tag).parse().ok()?, tag))
                    })
                    .filter(|(v, _): &(semver::Version, _)| req.matches(v))
                    .max_by(|a, b| a.0.cmp(&b.0));
                let Some((version, tag)) = newest else {
                    return Err(PackageError::NoVersion {
                        name: name.to_owned(),
                        url: url.to_owned(),
                        req: req.clone(),
                    });
                };
                Ok((commit(&db, tag)?, Some(version)))
            }
            GitRef::Rev(rev) => Ok((commit(&db, rev)?, None)),
        }
    }

    /// The directory of commit `commit` of `url`, checked out unless it
    /// is already.
    pub(crate) fn checkout(&self, url: &str, commit: &str) -> Result<PathBuf, PackageError> {
        let dir = self
            .cache
            .join("git/checkouts")
            .join(slug(url))
            .join(commit);
        if dir.join(".ohm-ok").exists() {
            return Ok(dir);
        }
        let db = self.db(url);
        if !db.exists() {
            self.mirror(url)?;
        }
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).map_err(crate::io(&dir))?;
        let mut archive = Command::new("git")
            .arg("-C")
            .arg(&db)
            .args(["archive", "--format=tar", commit])
            .stdout(Stdio::piped())
            .spawn()
            .map_err(crate::io("git"))?;
        let tar = Command::new("tar")
            .arg("-x")
            .arg("-C")
            .arg(&dir)
            .stdin(archive.stdout.take().unwrap())
            .status()
            .map_err(crate::io("tar"))?;
        let archived = archive.wait().map_err(crate::io("git"))?;
        if !archived.success() || !tar.success() {
            return Err(PackageError::Git {
                command: format!("git archive {commit} of {url}"),
                stderr: String::new(),
            });
        }
        std::fs::write(dir.join(".ohm-ok"), "").map_err(crate::io(&dir))?;
        Ok(dir)
    }

    fn db(&self, url: &str) -> PathBuf {
        self.cache.join("git/db").join(slug(url))
    }

    /// The mirror of `url`, fetched now if online.
    fn mirror(&self, url: &str) -> Result<PathBuf, PackageError> {
        let db = self.db(url);
        if !self.online {
            return if db.exists() {
                Ok(db)
            } else {
                Err(PackageError::Offline {
                    url: url.to_owned(),
                })
            };
        }
        if db.exists() {
            git(Command::new("git")
                .arg("-C")
                .arg(&db)
                .args(["fetch", "--quiet", "--prune", "--tags", "origin"]))?;
        } else {
            std::fs::create_dir_all(db.parent().unwrap()).map_err(crate::io(&db))?;
            git(Command::new("git")
                .args(["clone", "--quiet", "--mirror", url])
                .arg(&db))?;
        }
        Ok(db)
    }
}

/// The commit `rev` names in `db`.
fn commit(db: &Path, rev: &str) -> Result<String, PackageError> {
    git(Command::new("git")
        .arg("-C")
        .arg(db)
        .args(["rev-parse", "--verify", "--quiet"])
        .arg(format!("{rev}^{{commit}}")))
}

fn git(command: &mut Command) -> Result<String, PackageError> {
    let describe = format!("{command:?}");
    let out = command
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(crate::io("git"))?;
    if !out.status.success() {
        return Err(PackageError::Git {
            command: describe,
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// A directory name for `url`: its last part, and a hash of it all.
fn slug(url: &str) -> String {
    let last = url
        .trim_end_matches('/')
        .rsplit(['/', ':'])
        .next()
        .unwrap_or("repo");
    let last = last.strip_suffix(".git").unwrap_or(last);
    // FNV-1a: stable across builds, unlike std's hasher.
    let hash = url.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{last}-{:08x}", hash >> 32)
}

/// ohm's cache, shared by every design: `$OHM_CACHE`, or `ohm` in the
/// user's cache directory.
pub fn cache_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("OHM_CACHE") {
        return dir.into();
    }
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    cache.join("ohm")
}
