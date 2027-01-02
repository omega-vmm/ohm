//! A chip's resources: what `ohm up` builds and makes live in a lab, each
//! from its inputs, in the tables of `ohm.toml` beside `[chip]`. A chip
//! needs a table only to differ from its defaults: `driver/`, a
//! `Dockerfile` and `chart/` are each a resource of their own without one.
//!
//! ```toml
//! [hw]
//! trigger = "manual"              # only when asked: a slow build
//!
//! [device-plugin]                 # each /dev/tensorN is one
//! resource = "tensor0.dev/matmul"
//! devices = "/dev/tensor[0-9]*"
//!
//! [image.tensor0]                 # ./Dockerfile, pushed as ohm.local/tensor0
//! inputs = ["pytorch/", "driver/tensor0.h", "guest/", "mnist/"]
//! # Changes to only these are copied into the running containers.
//! live = { sync = { "guest/" = "/opt/tensor0/" }, run = "kill -HUP 1" }
//!
//! [check.serve]                   # in the lab, once the chart is live
//! after = ["chart"]
//! run = "helm test tensor0 --logs"
//!
//! [lab]
//! forward = ["8080=svc/tensor0-mnist:80"]
//! ```

use crate::grade::Grade;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// When a resource updates.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Trigger {
    /// Whenever its inputs change.
    #[default]
    Auto,
    /// Only when asked.
    Manual,
}

/// `[hw]`: the chip's server, built from its packages.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hw {
    #[serde(default)]
    pub trigger: Trigger,
}

/// `[driver]`: the kernel module of `driver/`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Driver {
    #[serde(default)]
    pub trigger: Trigger,
}

/// `[image.NAME]`: an image, built with Docker and pushed to ohm's
/// registry as `ohm.local/NAME`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Image {
    /// Its Dockerfile, in the chip's directory: `Dockerfile` unless set.
    #[serde(default = "Image::default_dockerfile")]
    pub dockerfile: PathBuf,
    /// Its build's context, in the chip's directory: the chip's directory
    /// unless set.
    #[serde(default = "Image::default_context")]
    pub context: PathBuf,
    /// The files and directories whose change updates it: its context, but
    /// `target/`, unless set.
    pub inputs: Option<Vec<PathBuf>>,
    pub live: Option<Live>,
    #[serde(default)]
    pub trigger: Trigger,
}

impl Image {
    fn default_dockerfile() -> PathBuf {
        PathBuf::from("Dockerfile")
    }

    fn default_context() -> PathBuf {
        PathBuf::from(".")
    }
}

/// An image's live update.
///
/// When only files under `sync`'s directories change, they are copied into
/// each running container of the image, and `run` runs there after them;
/// a change to anything else rebuilds it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Live {
    /// Each directory of the chip's, and where its files go in a container.
    pub sync: BTreeMap<PathBuf, String>,
    /// A shell command, run in each container once its files are there:
    /// one that has its server take up the new files, say.
    pub run: Option<String>,
}

impl Live {
    /// Where `path`, of the chip in `dir`, goes in a container, if it is
    /// under one of `sync`'s directories.
    #[must_use]
    pub fn target(&self, dir: &Path, path: &Path) -> Option<String> {
        self.sync.iter().find_map(|(from, to)| {
            let rest = path.strip_prefix(dir.join(from)).ok()?;
            let to = to.trim_end_matches('/');
            Some(format!("{to}/{}", rest.to_string_lossy()))
        })
    }
}

/// `[device-plugin]`: ohm's Kubernetes device plugin, a DaemonSet that
/// offers each device node of `devices` as one `resource`.
///
/// A container that asks for one gets its node. The pods that hold one
/// start again when the chip or its driver is swapped, and the devices are
/// unhealthy meanwhile, so that no pod is started on one.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevicePlugin {
    /// The resource, as `tensor0.dev/matmul`.
    pub resource: String,
    /// The device nodes, a pattern: `/dev/tensor[0-9]*`.
    pub devices: String,
    #[serde(default)]
    pub trigger: Trigger,
}

/// `[chart]`: a Helm chart, installed as the release the chip's name names.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chart {
    /// Its directory, in the chip's: `chart/` unless set.
    #[serde(default = "Chart::default_dir")]
    pub dir: PathBuf,
    #[serde(default)]
    pub trigger: Trigger,
}

impl Chart {
    fn default_dir() -> PathBuf {
        PathBuf::from("chart")
    }
}

/// `[check.NAME]`: a check, a command that passes if it exits 0.
///
/// It runs in the lab once each resource it comes after is live, or on the
/// host, against the lab's forwards. It prints a line `ok ...` for each
/// thing that passed and `FAIL ...` for each that did not.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    /// The resources it comes after, as `image.tensor0` or `chart`: under
    /// `ohm up`, it runs again when one of them, or a resource that goes
    /// live before one of them, goes live again. Every resource unless set.
    pub after: Option<Vec<String>>,
    /// A shell command: in the lab, as root, with `guest/` and `kubectl` on
    /// its `PATH`; or on the host, in the chip's directory.
    pub run: String,
    /// It runs on the host, after every check in the lab.
    #[serde(default)]
    pub host: bool,
    /// How long it has, in seconds: 300 unless set.
    pub timeout: Option<u64>,
    /// Commands on the guests of the chip's other links, by link, that run
    /// first: `run` runs once each has said `step ready`, and then each is
    /// told `done`, and must pass too.
    #[serde(default)]
    pub links: BTreeMap<String, String>,
}

/// `[guest]`: what a guest has beside the files of `guest/`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Guest {
    /// Directories of the chip's, whose files each guest has under
    /// `/opt/ohm/chip/`, to read: `sw/` is `/opt/ohm/chip/sw/`.
    #[serde(default)]
    pub dirs: Vec<PathBuf>,
}

/// `[lab]`: the chip's lab.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lab {
    /// Ports of the host's, on 127.0.0.1, each joined to something in the
    /// lab while it runs: `8080=svc/NAME:80`, a Service's port, in the
    /// default namespace or as `svc/NAME.NAMESPACE:80`; `8080=pod/NAME:80`;
    /// or `8080=80`, the lab's own.
    #[serde(default)]
    pub forward: Vec<String>,
    /// A script that sets up the guests' disk, once: ohm keeps the disk in
    /// its cache until the script, `files` or its own base disk changes.
    pub setup: Option<PathBuf>,
    /// What `setup` installs from, as a guest has no network: a file with a
    /// line for each download, its SHA-256 and its URL, and a name for the
    /// file if not the URL's last part.
    pub files: Option<PathBuf>,
    /// What else that disk can have, by name: a lab's has those that
    /// `OHM_LAB_WITH` names.
    #[serde(default)]
    pub with: BTreeMap<String, Setup>,
    /// How many of the chip each guest has, each with a server of its own: 1
    /// unless set, and up to `Lab::DEVICES`.
    pub devices: Option<u8>,
    /// They are behind one PCI Express switch, where they reach each other,
    /// and not each on a root port of its own.
    #[serde(default)]
    pub switch: bool,
}

/// `[lab.with.NAME]`: a script and its downloads, as `[lab]` has them.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Setup {
    pub setup: PathBuf,
    pub files: Option<PathBuf>,
}

impl Lab {
    /// The most devices: a guest's root bus has room for 32, its disks and the
    /// rest of it among them.
    const DEVICES: u8 = 16;

    fn check(&self) -> Result<(), String> {
        match self.devices {
            Some(n) if !(1..=Self::DEVICES).contains(&n) => {
                Err(format!("devices is 1 to {}, not {n}", Self::DEVICES))
            }
            _ => Ok(()),
        }
    }

    /// What sets up the disk of a lab with `names`, separated by commas: each
    /// on the disk of the one before. `[lab]`'s own is first, and the rest
    /// are in order of name, so that the same ones make the same disk.
    pub fn setups(&self, names: &str) -> Result<Vec<Setup>, String> {
        let mut setups = Vec::new();
        match (&self.setup, &self.files) {
            (Some(setup), files) => setups.push(Setup {
                setup: setup.clone(),
                files: files.clone(),
            }),
            (None, Some(_)) => return Err("[lab] has files, and no setup to install them".into()),
            (None, None) => {}
        }
        let names: BTreeSet<&str> = (names.split(',').map(str::trim))
            .filter(|name| !name.is_empty())
            .collect();
        for name in names {
            let setup = (self.with.get(name))
                .ok_or_else(|| format!("OHM_LAB_WITH: no [lab.with.{name}]"))?;
            setups.push(setup.clone());
        }
        Ok(setups)
    }

    /// The downloads of `list`, the text of `files`, as (SHA-256, URL, name).
    /// Blank lines and those that start with `#` are not of it.
    pub fn downloads(list: &str) -> Result<Vec<(&str, &str, &str)>, String> {
        (list.lines().map(str::trim))
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|line| {
                let words: Vec<_> = line.split_whitespace().collect();
                let (sha256, url, name) = match words[..] {
                    [sha256, url] => (sha256, url, url.rsplit('/').next().unwrap_or(url)),
                    [sha256, url, name] => (sha256, url, name),
                    _ => return Err(format!("{line}: not a SHA-256, a URL and maybe a name")),
                };
                if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(format!("{sha256}: not a SHA-256"));
                }
                if name.contains('/') {
                    return Err(format!("{name}: a name has no /"));
                }
                Ok((sha256, url, name))
            })
            .collect()
    }
}

/// A chip's resources but its hardware's, which every chip has.
#[derive(Clone, Debug, Default)]
pub struct Resources {
    pub hw: Hw,
    /// Its driver's table, if it has a driver.
    pub driver: Option<Driver>,
    pub device_plugin: Option<DevicePlugin>,
    pub images: BTreeMap<String, Image>,
    pub chart: Option<Chart>,
    pub checks: BTreeMap<String, Check>,
    pub guest: Guest,
    pub lab: Lab,
    /// How its candidates are scored, if they are.
    pub grade: Option<Grade>,
}

impl Resources {
    /// The resources of `tables`, those of `ohm.toml` beside `[chip]`, of
    /// the chip `name` in `dir`, with the defaults of what is there.
    pub(crate) fn of(tables: &toml::Table, name: &str, dir: &Path) -> Result<Self, String> {
        fn table<T: for<'de> Deserialize<'de>>(
            tables: &toml::Table,
            key: &str,
        ) -> Result<Option<T>, String> {
            (tables.get(key).cloned())
                .map(|t| t.try_into().map_err(|e| format!("[{key}]: {e}")))
                .transpose()
        }
        let hw = table(tables, "hw")?.unwrap_or_default();
        let driver = (table(tables, "driver")?)
            .or_else(|| dir.join("driver/Kbuild").is_file().then(Driver::default));
        let device_plugin = table(tables, "device-plugin")?;
        let mut images: BTreeMap<String, Image> = table(tables, "image")?.unwrap_or_default();
        if images.is_empty() && dir.join("Dockerfile").is_file() {
            let image = Image {
                dockerfile: Image::default_dockerfile(),
                context: Image::default_context(),
                inputs: None,
                live: None,
                trigger: Trigger::Auto,
            };
            images.insert(name.to_owned(), image);
        }
        let chart = table(tables, "chart")?.or_else(|| {
            dir.join("chart/Chart.yaml").is_file().then(|| Chart {
                dir: Chart::default_dir(),
                trigger: Trigger::Auto,
            })
        });
        let checks = table(tables, "check")?.unwrap_or_default();
        let guest = table(tables, "guest")?.unwrap_or_default();
        let lab: Lab = table(tables, "lab")?.unwrap_or_default();
        lab.check().map_err(|e| format!("[lab]: {e}"))?;
        let grade: Option<Grade> = table(tables, "grade")?;
        if let Some(grade) = &grade {
            grade.check().map_err(|e| format!("[grade]: {e}"))?;
        }
        Ok(Self {
            hw,
            driver,
            device_plugin,
            images,
            chart,
            checks,
            guest,
            lab,
            grade,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sync_directory_maps_its_files() {
        let live: Live =
            toml::from_str("sync = { \"guest/\" = \"/opt/x/\" }\nrun = \"kill -HUP 1\"").unwrap();
        let dir = Path::new("/c");
        assert_eq!(
            live.target(dir, Path::new("/c/guest/a/b.py")).as_deref(),
            Some("/opt/x/a/b.py")
        );
        assert_eq!(live.target(dir, Path::new("/c/pytorch/x.cpp")), None);
    }

    #[test]
    fn a_labs_files_are_pinned() {
        let sha = "0123456789abcdef".repeat(4);
        let list = format!(
            "# a comment\n\n{sha}  https://x/a_1%3a2.deb\n{sha}  https://x/long.whl  b.whl\n"
        );
        assert_eq!(
            Lab::downloads(&list).unwrap(),
            [
                (sha.as_str(), "https://x/a_1%3a2.deb", "a_1%3a2.deb"),
                (sha.as_str(), "https://x/long.whl", "b.whl"),
            ]
        );
        for name in ["../b", "b c"] {
            assert!(Lab::downloads(&format!("{sha}  https://x/a.deb  {name}")).is_err());
        }
        assert!(Lab::downloads("https://x/a.deb").is_err());
        assert!(Lab::downloads("0123  https://x/a.deb").is_err());
    }

    #[test]
    fn a_lab_is_set_up_with_what_is_named() {
        let lab: Lab = toml::from_str(
            "setup = \"base\"\n[with.a]\nsetup = \"a\"\nfiles = \"a.lock\"\n\
             [with.b]\nsetup = \"b\"",
        )
        .unwrap();
        let scripts = |names| -> Result<Vec<_>, _> {
            let setups = lab.setups(names)?;
            Ok::<_, String>(setups.into_iter().map(|s| s.setup).collect())
        };
        assert_eq!(scripts("").unwrap(), [Path::new("base")]);
        let all = ["base", "a", "b"].map(Path::new);
        assert_eq!(scripts("a,b").unwrap(), all);
        assert_eq!(scripts("b, a,b,").unwrap(), all);
        assert_eq!(scripts("c").unwrap_err(), "OHM_LAB_WITH: no [lab.with.c]");

        let lab: Lab = toml::from_str("files = \"x.lock\"").unwrap();
        assert!(lab.setups("").is_err());
        assert!(toml::from_str::<Lab>("[with.a]\nfiles = \"x.lock\"").is_err());
    }

    #[test]
    fn a_lab_has_a_device_at_least() {
        let lab = |text| {
            let tables = toml::from_str(text).unwrap();
            Resources::of(&tables, "x", Path::new("/nowhere")).map(|r| r.lab)
        };
        let two = lab("[lab]\ndevices = 2\nswitch = true").unwrap();
        assert_eq!((two.devices, two.switch), (Some(2), true));
        let unset = lab("").unwrap();
        assert_eq!((unset.devices, unset.switch), (None, false));
        assert!(lab("[lab]\ndevices = 16").is_ok());
        assert!(lab("[lab]\ndevices = 0").is_err());
        assert!(lab("[lab]\ndevices = 17").is_err());
    }

    #[test]
    fn tables_override_what_is_there() {
        let tables: toml::Table = toml::from_str(
            "[image.a]\ninputs = [\"src/\"]\ntrigger = \"manual\"\n[hw]\ntrigger = \"manual\"",
        )
        .unwrap();
        let resources = Resources::of(&tables, "x", Path::new("/nowhere")).unwrap();
        assert_eq!(resources.hw.trigger, Trigger::Manual);
        assert_eq!(resources.images["a"].trigger, Trigger::Manual);
        assert_eq!(resources.images["a"].dockerfile, Path::new("Dockerfile"));
        assert!(resources.driver.is_none() && resources.chart.is_none());
        assert!(
            Resources::of(&toml::from_str("[hw]\nx = 1").unwrap(), "x", Path::new("/")).is_err()
        );
    }
}
