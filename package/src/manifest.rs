use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::{MANIFEST, PackageError, io};

/// A package: its directory and manifest.
#[derive(Clone, Debug, PartialEq)]
pub struct Package {
    /// Its name, which its dependents give it.
    pub name: String,
    /// Its version.
    pub version: semver::Version,
    /// What it is, in a line.
    pub description: Option<String>,
    /// Its directory, where `ohm.toml` is.
    pub dir: PathBuf,
    /// The packages it depends on, by name.
    pub dependencies: BTreeMap<String, Dependency>,
    /// The manifest's other tables, for the tools that read them: a
    /// chip's `[chip]`.
    pub tables: toml::Table,
}

/// Where a dependency is.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct Dependency {
    /// Its directory, relative to the dependent's.
    pub path: PathBuf,
}

#[derive(serde::Deserialize)]
struct Manifest {
    package: Header,
    #[serde(default)]
    dependencies: BTreeMap<String, Dependency>,
    #[serde(flatten)]
    tables: toml::Table,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    name: String,
    version: semver::Version,
    description: Option<String>,
}

impl Package {
    /// The package in `dir`.
    pub fn open(dir: &Path) -> Result<Self, PackageError> {
        let path = dir.join(MANIFEST);
        let text = std::fs::read_to_string(&path).map_err(io(&path))?;
        Self::parse(dir, &text).map_err(|e| match e {
            Parse::Toml(source) => PackageError::Manifest {
                path,
                source: Box::new(source),
            },
            Parse::Name(name) => PackageError::Name { path, name },
        })
    }

    fn parse(dir: &Path, text: &str) -> Result<Self, Parse> {
        let manifest: Manifest = toml::from_str(text).map_err(Parse::Toml)?;
        let Header {
            name,
            version,
            description,
        } = manifest.package;
        if let Some(bad) = std::iter::once(&name)
            .chain(manifest.dependencies.keys())
            .find(|n| !valid(n))
        {
            return Err(Parse::Name(bad.clone()));
        }
        Ok(Self {
            name,
            version,
            description,
            dir: dir.to_path_buf(),
            dependencies: manifest.dependencies,
            tables: manifest.tables,
        })
    }

    /// Its manifest, `ohm.toml`.
    pub fn manifest(&self) -> PathBuf {
        self.dir.join(MANIFEST)
    }

    /// Its RTL: `rtl/`.
    pub fn rtl(&self) -> PathBuf {
        self.dir.join("rtl")
    }

    /// Its testbenches: `tb/`.
    pub fn tb(&self) -> PathBuf {
        self.dir.join("tb")
    }

    /// The directory of dependency `dep`.
    pub fn dependency_dir(&self, dep: &Dependency) -> PathBuf {
        self.dir.join(&dep.path)
    }
}

enum Parse {
    Toml(toml::de::Error),
    Name(String),
}

/// Whether `name` may name a package: lower case letters, digits and `_`,
/// as a SystemVerilog module's name may be.
fn valid(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && (name.chars()).all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Package, Parse> {
        Package::parse(Path::new("/p"), text)
    }

    #[test]
    fn a_manifest() {
        let package = parse(
            r#"
            [package]
            name = "virtio_pci"
            version = "0.3.1"
            description = "virtio over PCI"

            [dependencies]
            axi = { path = "../axi" }
            "#,
        )
        .ok()
        .unwrap();
        assert_eq!(package.name, "virtio_pci");
        assert_eq!(package.version, semver::Version::new(0, 3, 1));
        assert_eq!(
            package.dependency_dir(&package.dependencies["axi"]),
            Path::new("/p/../axi")
        );
    }

    #[test]
    fn names_are_sv_identifiers() {
        let manifest = |name| format!("[package]\nname = \"{name}\"\nversion = \"1.0.0\"\n");
        assert!(matches!(parse(&manifest("Virtio")), Err(Parse::Name(_))));
        assert!(matches!(
            parse(&manifest("virtio-pci")),
            Err(Parse::Name(_))
        ));
        assert!(matches!(parse(&manifest("9p")), Err(Parse::Name(_))));
        assert!(parse(&manifest("virtio_pci2")).is_ok());
    }

    #[test]
    fn unknown_fields_are_errors() {
        let text = "[package]\nname = \"a\"\nversion = \"1.0.0\"\nfiles = []\n";
        assert!(matches!(parse(text), Err(Parse::Toml(_))));
    }

    #[test]
    fn other_tables_are_for_tools() {
        let text = "[package]\nname = \"a\"\nversion = \"1.0.0\"\n[chip]\ne2e = \"x\"\n";
        let package = parse(text).ok().unwrap();
        assert_eq!(package.tables["chip"]["e2e"].as_str(), Some("x"));
    }
}
