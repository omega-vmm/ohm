//! The tools ohm builds and runs chips with, and where they live.
//!
//! A kit pins its tools in `toolchain.toml`: Verilator and Yosys from the
//! OSS CAD Suite, and the uv that installs PeakRDL and its Python from
//! `crates/ohm-build/rdl`. Each is installed once per version into ohm's cache,
//! `~/.cache/ohm` (or `$OHM_CACHE`), and shared by every chip and checkout.
//!
//! omega-vmm, which boots a guest with the chip in it, is built from source
//! at the commit the kit's `Cargo.lock` pins, also in the cache; `OMEGA_VMM`
//! names a checkout of your own instead.
//!
//! Finding a tool never downloads anything, so a Cargo build script may do
//! it. Installing is behind the `install` feature.

#[cfg(feature = "install")]
mod fetch;
mod guest;
#[cfg(feature = "install")]
mod install;

pub use guest::{REGISTRY, REGISTRY_PORT, overlay};
#[cfg(feature = "install")]
pub use install::Report;

use serde::Deserialize;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// The kit's pin file, at its root.
pub const SPEC: &str = "toolchain.toml";

/// A tool a chip's build runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Verilator,
    Yosys,
    Python,
    Peakrdl,
}

impl Tool {
    /// The component that provides it.
    pub const fn component(self) -> Component {
        match self {
            Self::Verilator | Self::Yosys => Component::Cad,
            Self::Python | Self::Peakrdl => Component::Rdl,
        }
    }

    /// Its name, as `ohm toolchain which` takes it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Verilator => "verilator",
            Self::Yosys => "yosys",
            Self::Python => "python",
            Self::Peakrdl => "peakrdl",
        }
    }

    pub const ALL: [Self; 4] = [Self::Verilator, Self::Yosys, Self::Python, Self::Peakrdl];
}

/// Something `ohm toolchain install` installs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Component {
    /// Verilator and Yosys, from the OSS CAD Suite.
    Cad,
    /// PeakRDL and the Python it runs on.
    Rdl,
    /// omega-vmm and its guest image, built from source.
    Vm,
    /// Ubuntu's cloud image, and the packages, k3s and Helm a guest on it
    /// adds.
    Ubuntu,
}

impl Component {
    pub const ALL: [Self; 4] = [Self::Cad, Self::Rdl, Self::Vm, Self::Ubuntu];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Cad => "cad",
            Self::Rdl => "rdl",
            Self::Vm => "vm",
            Self::Ubuntu => "ubuntu",
        }
    }
}

impl fmt::Display for Component {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Why a tool could not be found or installed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ToolchainError {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{}: {source}", path.display())]
    Spec {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("{tool} is not installed: run `ohm toolchain install {component}`")]
    Missing {
        tool: &'static str,
        component: Component,
    },
    #[error("{0}")]
    Lock(String),
    #[error("downloading {url}: {message}")]
    Download { url: String, message: String },
    #[error("{url}: SHA-256 is {actual}, not the pinned {expected}")]
    Checksum {
        url: String,
        expected: String,
        actual: String,
    },
    #[error(transparent)]
    Command(#[from] ohm_cache::CommandError),
    #[error("ohm's cache: {0}")]
    Cache(#[from] io::Error),
}

/// A pinned download.
#[derive(Clone, Debug, Deserialize)]
pub struct Pin {
    pub version: String,
    pub url: String,
    pub sha256: String,
}

/// A file of a pool, pinned.
#[derive(Clone, Debug, Deserialize)]
pub struct Item {
    pub path: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Ubuntu {
    pub pool: String,
    pub debs: Vec<Item>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct K3s {
    #[serde(flatten)]
    pub pin: Pin,
    /// The image of the registry on the host, by digest.
    pub registry: String,
    /// The images of k3s's own pods, by digest, as Docker Hub has them.
    pub images: Vec<String>,
}

/// A standard-cell library's Liberty files, of each threshold and corner.
#[derive(Clone, Debug, Deserialize)]
pub struct Asap7 {
    pub pool: String,
    pub libs: Vec<Item>,
}

/// `toolchain.toml`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Spec {
    pub oss_cad_suite: Pin,
    pub uv: Pin,
    pub ubuntu: Ubuntu,
    pub k3s: K3s,
    pub helm: Pin,
    pub asap7: Asap7,
}

/// A kit's tools, in a cache.
#[derive(Clone, Debug)]
pub struct Toolchain {
    kit: PathBuf,
    cache: PathBuf,
    pub spec: Spec,
}

impl Toolchain {
    /// The tools the kit at `kit` pins, in ohm's cache.
    pub fn load(kit: &Path) -> Result<Self, ToolchainError> {
        let path = kit.join(SPEC);
        let text = std::fs::read_to_string(&path).map_err(io(&path))?;
        let spec = toml::from_str(&text).map_err(|source| ToolchainError::Spec { path, source })?;
        Ok(Self {
            kit: kit.to_path_buf(),
            cache: ohm_cache::dir(),
            spec,
        })
    }

    /// Where `tool` is once installed.
    pub fn path(&self, tool: Tool) -> PathBuf {
        match tool {
            Tool::Verilator => self.cad().join("bin/verilator"),
            Tool::Yosys => self.cad().join("bin/yosys"),
            Tool::Python => self.rdl().join("bin/python"),
            Tool::Peakrdl => self.rdl().join("bin/peakrdl"),
        }
    }

    /// `tool`, if it is installed.
    pub fn find(&self, tool: Tool) -> Result<PathBuf, ToolchainError> {
        let component = tool.component();
        if !self.installed(component) {
            return Err(ToolchainError::Missing {
                tool: tool.name(),
                component,
            });
        }
        Ok(self.path(tool))
    }

    /// Whether `component` is installed. A VM of your own, `OMEGA_VMM`, is
    /// never: ohm builds it each time, as you may have changed it.
    pub fn installed(&self, component: Component) -> bool {
        let dir = match component {
            Component::Cad => self.cad(),
            Component::Rdl => self.rdl(),
            Component::Vm if std::env::var_os("OMEGA_VMM").is_some() => return false,
            Component::Vm => self.omega_vmm().unwrap_or_default(),
            Component::Ubuntu => {
                return ohm_cache::is_done(&self.debs())
                    && ohm_cache::is_done(&self.k3s_dir())
                    && ohm_cache::is_done(&self.helm_dir())
                    && self.cloudimg().is_ok_and(|d| ohm_cache::is_done(&d));
            }
        };
        ohm_cache::is_done(&dir)
    }

    /// The OSS CAD Suite.
    fn cad(&self) -> PathBuf {
        let pin = &self.spec.oss_cad_suite;
        self.tools().join(format!(
            "oss-cad-suite-{}-{}",
            pin.version,
            short(&pin.sha256)
        ))
    }

    /// uv's directory.
    #[cfg(feature = "install")]
    fn uv(&self) -> PathBuf {
        let pin = &self.spec.uv;
        (self.tools()).join(format!("uv-{}-{}", pin.version, short(&pin.sha256)))
    }

    /// The Python environment of `crates/ohm-build/rdl`, named after its lock.
    fn rdl(&self) -> PathBuf {
        let lock = std::fs::read(self.rdl_project().join("uv.lock")).unwrap_or_default();
        let python = std::fs::read(self.rdl_project().join(".python-version")).unwrap_or_default();
        let key = sha256([lock.as_slice(), &python, self.spec.uv.version.as_bytes()]);
        self.tools().join(format!("rdl-{}", short(&key)))
    }

    fn rdl_project(&self) -> PathBuf {
        self.kit.join("crates/ohm-build/rdl")
    }

    /// The packages a guest on Ubuntu's cloud image adds.
    pub fn debs(&self) -> PathBuf {
        let sums: Vec<&[u8]> = (self.spec.ubuntu.debs.iter())
            .map(|d| d.sha256.as_bytes())
            .collect();
        self.tools().join(format!("debs-{}", short(&sha256(sums))))
    }

    /// k3s, for a guest on Ubuntu's cloud image.
    pub fn k3s(&self) -> PathBuf {
        self.k3s_dir().join("k3s")
    }

    fn k3s_dir(&self) -> PathBuf {
        let pin = &self.spec.k3s.pin;
        (self.tools()).join(format!("k3s-{}-{}", pin.version, short(&pin.sha256)))
    }

    /// Helm, for the host and a guest on Ubuntu's cloud image.
    pub fn helm(&self) -> PathBuf {
        self.helm_dir().join("helm")
    }

    fn helm_dir(&self) -> PathBuf {
        let pin = &self.spec.helm;
        (self.tools()).join(format!("helm-{}-{}", pin.version, short(&pin.sha256)))
    }

    /// Ubuntu's cloud image, which omega-vmm's checkout fetches.
    pub fn cloudimg(&self) -> Result<PathBuf, ToolchainError> {
        Ok(self.omega_vmm()?.join("build/cloudimg"))
    }

    /// The omega-vmm checkout chips boot under: `$OMEGA_VMM`, or the
    /// commit of the kit's `Cargo.lock`, in the cache.
    pub fn omega_vmm(&self) -> Result<PathBuf, ToolchainError> {
        if let Some(dir) = std::env::var_os("OMEGA_VMM") {
            return Ok(self.kit.join(dir));
        }
        let rev = self.omega_vmm_rev()?;
        Ok(self.cache.join("omega-vmm").join(prefix(&rev, 12)))
    }

    /// The commit of omega-vmm that the kit's `Cargo.lock` has.
    pub fn omega_vmm_rev(&self) -> Result<String, ToolchainError> {
        let path = self.kit.join("Cargo.lock");
        let lock = std::fs::read_to_string(&path).map_err(io(&path))?;
        let mut revs: Vec<&str> = (lock.lines())
            .filter_map(|l| l.strip_prefix("source = \"git+https://github.com/omega-vmm/omega-vmm"))
            .filter_map(|l| l.rsplit_once('#')?.1.strip_suffix('"'))
            .collect();
        revs.sort_unstable();
        revs.dedup();
        match revs[..] {
            [rev] if rev.len() == 40 => Ok(rev.to_owned()),
            _ => Err(ToolchainError::Lock(format!(
                "{}: expected one commit of omega-vmm, found {}",
                path.display(),
                revs.len()
            ))),
        }
    }

    fn tools(&self) -> PathBuf {
        self.cache.join("tools")
    }
}

/// The first 16 hex digits of a SHA-256.
fn short(hex: &str) -> &str {
    prefix(hex, 16)
}

/// The first `n` bytes of `s`, an ASCII string.
pub(crate) fn prefix(s: &str, n: usize) -> &str {
    s.get(..n).unwrap_or(s)
}

/// The SHA-256 of `parts`, each length-prefixed, in hex.
fn sha256<'a>(parts: impl IntoIterator<Item = &'a [u8]>) -> String {
    use sha2::Digest as _;
    let mut hasher = sha2::Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    hex(&hasher.finalize())
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    (bytes.iter())
        .flat_map(|b| [DIGITS[usize::from(b >> 4)], DIGITS[usize::from(b & 0xf)]])
        .map(char::from)
        .collect()
}

fn io(path: &Path) -> impl FnOnce(io::Error) -> ToolchainError + '_ {
    move |source| ToolchainError::Io {
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kit_pins_every_tool() {
        let kit = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let toolchain = Toolchain::load(&kit).unwrap();
        assert_eq!(toolchain.omega_vmm_rev().unwrap().len(), 40);
        for tool in Tool::ALL {
            assert!(
                toolchain
                    .path(tool)
                    .starts_with(ohm_cache::dir().join("tools"))
            );
        }
    }

    #[test]
    fn hashes_are_lower_hex() {
        assert_eq!(hex(&[0x00, 0xab, 0x7f]), "00ab7f");
        assert_eq!(short("0123456789abcdef0123"), "0123456789abcdef");
    }
}
