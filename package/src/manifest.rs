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
    /// Where its sources are.
    pub layout: Layout,
}

/// Where a package's sources are.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Layout {
    /// ohm's: its RTL in `rtl/`, its testbenches in `tb/`, and Verilator
    /// configuration files, `*.vlt`, beside `ohm.toml`.
    Ohm,
    /// As the manifest of another tool it was converted from lists them:
    /// a Bender package's or a FuseSoC core's.
    Listed {
        /// The manifest: `Bender.yml`, or a `.core`.
        manifest: PathBuf,
        /// Its SystemVerilog and Verilog, in the order it lists them.
        files: Vec<PathBuf>,
        /// Its testbenches.
        tests: Vec<PathBuf>,
        /// The directories its sources include headers from.
        include_dirs: Vec<PathBuf>,
        /// Its Verilator configuration files.
        configs: Vec<PathBuf>,
    },
}

/// Where a dependency is.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(try_from = "RawDependency")]
#[non_exhaustive]
pub enum Dependency {
    /// A package of the design's library, by version: `"0.1"`. The library
    /// is the standard IP of the kit the design builds with.
    Library(semver::VersionReq),
    /// A directory, relative to the dependent's: `{ path = "../axi" }`.
    Path(PathBuf),
    /// A git repository: `{ git = "https://…", version = "1.2" }`, the
    /// newest tag `v1.2.x` or `1.2.x` matches, or `{ git = "…", rev =
    /// "<commit>" }`.
    Git {
        /// Where to clone it from.
        url: String,
        /// Which of its commits.
        at: GitRef,
    },
    /// Whichever package of the design has the name: a FuseSoC core's
    /// dependency, which names a core but not where it is.
    Named,
}

/// A commit of a git dependency.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GitRef {
    /// The newest tag of a version it matches.
    Version(semver::VersionReq),
    /// A commit, or a prefix of one's hash.
    Rev(String),
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum RawDependency {
    Version(semver::VersionReq),
    Table(RawTable),
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTable {
    path: Option<PathBuf>,
    git: Option<String>,
    version: Option<semver::VersionReq>,
    rev: Option<String>,
}

impl TryFrom<RawDependency> for Dependency {
    type Error = &'static str;

    fn try_from(raw: RawDependency) -> Result<Self, Self::Error> {
        let raw = match raw {
            RawDependency::Version(version) => return Ok(Self::Library(version)),
            RawDependency::Table(table) => table,
        };
        match raw {
            RawTable {
                path: None,
                git: None,
                version: Some(version),
                rev: None,
            } => Ok(Self::Library(version)),
            RawTable {
                path: Some(path),
                git: None,
                version: None,
                rev: None,
            } => Ok(Self::Path(path)),
            RawTable {
                path: None,
                git: Some(url),
                version,
                rev,
            } => match (version, rev) {
                (Some(version), None) => Ok(Self::Git {
                    url,
                    at: GitRef::Version(version),
                }),
                (None, Some(rev)) => Ok(Self::Git {
                    url,
                    at: GitRef::Rev(rev),
                }),
                _ => Err("a git dependency has a version or a rev"),
            },
            RawTable { .. } => {
                Err("a dependency is a version, a path, or git with a version or a rev")
            }
        }
    }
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
    /// The package in `dir`: its `ohm.toml`, or else, converted, its
    /// `Bender.yml` or FuseSoC core.
    pub fn open(dir: &Path) -> Result<Self, PackageError> {
        let path = dir.join(MANIFEST);
        if !path.exists()
            && let Some(package) = crate::foreign::open(dir)?
        {
            return Ok(package);
        }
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
            layout: Layout::Ohm,
        })
    }

    /// Its manifest: `ohm.toml`, or the one it was converted from.
    pub fn manifest(&self) -> PathBuf {
        match &self.layout {
            Layout::Listed { manifest, .. } => manifest.clone(),
            Layout::Ohm => self.dir.join(MANIFEST),
        }
    }

    /// Its RTL, if its layout is ohm's: `rtl/`.
    pub fn rtl(&self) -> PathBuf {
        self.dir.join("rtl")
    }

    /// Its testbenches, if its layout is ohm's: `tb/`.
    pub fn tb(&self) -> PathBuf {
        self.dir.join("tb")
    }
}

enum Parse {
    Toml(toml::de::Error),
    Name(String),
}

/// Whether `name` may name a package: lower case letters, digits and `_`,
/// as a SystemVerilog module's name may be.
pub(crate) fn valid(name: &str) -> bool {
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
            package.dependencies["axi"],
            Dependency::Path("../axi".into())
        );
    }

    #[test]
    fn git_dependencies() {
        let deps = |deps: &str| {
            parse(&format!(
                "[package]\nname = \"a\"\nversion = \"1.0.0\"\n[dependencies]\n{deps}"
            ))
            .map(|p| p.dependencies)
        };
        let ok = deps("b = { git = \"https://x/b\", version = \"1.2\" }\n")
            .ok()
            .unwrap();
        assert_eq!(
            ok["b"],
            Dependency::Git {
                url: "https://x/b".into(),
                at: GitRef::Version("1.2".parse().unwrap()),
            }
        );
        let ok = deps("b = { git = \"https://x/b\", rev = \"1a2b\" }\n")
            .ok()
            .unwrap();
        assert!(matches!(&ok["b"], Dependency::Git { at: GitRef::Rev(r), .. } if r == "1a2b"));
        for bad in [
            "b = { git = \"https://x/b\" }",
            "b = { git = \"u\", version = \"1\", rev = \"1a2b\" }",
            "b = { path = \"../b\", version = \"1\" }",
            "b = { path = \"../b\", git = \"u\" }",
            "b = { path = \"../b\", tag = \"v1\" }",
        ] {
            assert!(matches!(deps(bad), Err(Parse::Toml(_))), "{bad}");
        }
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
