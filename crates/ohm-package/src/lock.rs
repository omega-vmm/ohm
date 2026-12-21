//! `ohm.lock`: the commit each git dependency of a design resolved to, so
//! that it builds the same until it is updated.

use std::collections::BTreeMap;
use std::path::Path;

use crate::{GitRef, PackageError};

/// The name of a design's lock file, beside its root package's manifest.
pub const LOCK: &str = "ohm.lock";

/// The git dependencies of a design, by name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lock {
    packages: BTreeMap<String, Locked>,
}

/// A git dependency, resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locked {
    /// Its version, as its manifest gives it.
    pub version: semver::Version,
    /// Its repository.
    pub url: String,
    /// Its commit.
    pub commit: String,
}

impl Locked {
    /// Whether it is of `url` and what `at` names.
    pub fn satisfies(&self, url: &str, at: &GitRef) -> bool {
        self.url == url
            && match at {
                GitRef::Version(req) => req.matches(&self.version),
                GitRef::Rev(rev) => self.commit.starts_with(rev.as_str()),
            }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    package: Vec<Entry>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    version: semver::Version,
    source: String,
}

impl Lock {
    /// The lock in `path`, or none if there is no such file.
    pub fn read(path: &Path) -> Result<Self, PackageError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(crate::io(path)(e)),
        };
        let bad = |why: String| PackageError::Lock {
            path: path.to_path_buf(),
            why,
        };
        let file: File = toml::from_str(&text).map_err(|e| bad(e.to_string()))?;
        let mut lock = Self::default();
        for Entry {
            name,
            version,
            source,
        } in file.package
        {
            let (url, commit) = (source.strip_prefix("git+"))
                .and_then(|s| s.rsplit_once('#'))
                .ok_or_else(|| bad(format!("{name}: source is not git+<url>#<commit>")))?;
            let locked = Locked {
                version,
                url: url.to_owned(),
                commit: commit.to_owned(),
            };
            lock.packages.insert(name, locked);
        }
        Ok(lock)
    }

    /// Writes it to `path`, unless it is there already; none at all if it
    /// is empty.
    pub fn write(&self, path: &Path) -> Result<(), PackageError> {
        if self.packages.is_empty() {
            return match std::fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(crate::io(path)(e)),
                _ => Ok(()),
            };
        }
        let text = self.to_string();
        if std::fs::read_to_string(path).is_ok_and(|t| t == text) {
            return Ok(());
        }
        std::fs::write(path, text).map_err(crate::io(path))
    }

    /// The git dependency `name`.
    pub fn get(&self, name: &str) -> Option<&Locked> {
        self.packages.get(name)
    }

    /// Forgets `name`, so that it resolves again.
    pub fn remove(&mut self, name: &str) -> Option<Locked> {
        self.packages.remove(name)
    }

    /// Each git dependency, by name.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Locked)> {
        self.packages.iter().map(|(n, l)| (n.as_str(), l))
    }

    pub(crate) fn insert(&mut self, name: String, locked: Locked) {
        self.packages.insert(name, locked);
    }
}

impl std::fmt::Display for Lock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("# Written by ohm: the commit of each git dependency.\n")?;
        for (name, locked) in &self.packages {
            let Locked {
                version,
                url,
                commit,
            } = locked;
            write!(
                f,
                "\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = \"git+{url}#{commit}\"\n"
            )?;
        }
        Ok(())
    }
}
