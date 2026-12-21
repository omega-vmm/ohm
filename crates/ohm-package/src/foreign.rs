//! Packages of other tools, converted as they are opened: a Bender
//! package, `Bender.yml`, or a FuseSoC core, `*.core`. Each lists its
//! files, and ohm takes them as listed, for Verilator and Yosys.
//!
//! Of a Bender package, the files of the targets ohm builds for, `ohm`,
//! `rtl`, `simulation` and `verilator`, and with `test` too, its
//! testbenches. Its dependencies are git or path dependencies as ohm's
//! are, its version that of the tag it was checked out at.
//!
//! Of a core, the files of its `default` target, with `tool_verilator`
//! set. A core names each core it depends on but not where it is: some
//! other package of the design must be it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use yaml_rust2::{Yaml, YamlLoader};

use crate::manifest::{Dependency, GitRef, Layout, Package, valid};
use crate::{PackageError, io};

/// Bender's targets ohm builds for.
const TARGETS: &[&str] = &["ohm", "rtl", "simulation", "verilator"];

/// FuseSoC's flags ohm sets.
const FLAGS: &[&str] = &["tool_verilator"];

/// The package of another tool in `dir`, if there is one.
pub(crate) fn open(dir: &Path) -> Result<Option<Package>, PackageError> {
    let bender = dir.join("Bender.yml");
    if bender.is_file() {
        return Ok(Some(convert(&bender, |doc| self::bender(dir, doc))?));
    }
    let entries = std::fs::read_dir(dir).map_err(io(dir))?;
    let mut cores: Vec<PathBuf> = (entries.filter_map(Result::ok))
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "core"))
        .collect();
    cores.sort();
    match cores.as_slice() {
        [] => Ok(None),
        [core] => Ok(Some(convert(core, |doc| self::core(dir, doc))?)),
        _ => Err(PackageError::Convert {
            path: dir.to_path_buf(),
            why: "more than one FuseSoC core".to_owned(),
        }),
    }
}

/// `manifest`, parsed, converted by `to`, and given its path.
fn convert(
    manifest: &Path,
    to: impl FnOnce(&Yaml) -> Result<Package, String>,
) -> Result<Package, PackageError> {
    let text = std::fs::read_to_string(manifest).map_err(io(manifest))?;
    let fail = |why: String| PackageError::Convert {
        path: manifest.to_path_buf(),
        why,
    };
    let docs = YamlLoader::load_from_str(&text).map_err(|e| fail(e.to_string()))?;
    let doc = docs.first().ok_or_else(|| fail("empty".to_owned()))?;
    let mut package = to(doc).map_err(fail)?;
    if let Layout::Listed { manifest: m, .. } = &mut package.layout {
        *m = manifest.to_path_buf();
    }
    Ok(package)
}

fn bender(dir: &Path, doc: &Yaml) -> Result<Package, String> {
    let name = (doc["package"]["name"].as_str()).ok_or("no package.name")?;
    let mut dependencies = BTreeMap::new();
    if let Some(deps) = doc["dependencies"].as_hash() {
        for (name, dep) in deps {
            let name = name.as_str().ok_or("a dependency's name is a string")?;
            dependencies.insert(
                package_name(name)?,
                bender_dependency(dep).map_err(|e| format!("{name}: {e}"))?,
            );
        }
    }
    let mut listed = Listed::default();
    for include in strings(&doc["export_include_dirs"])? {
        listed.include(dir.join(include));
    }
    bender_sources(dir, &doc["sources"], Some(true), &mut listed)?;
    Ok(listed.package(
        dir,
        package_name(name)?,
        semver::Version::new(0, 0, 0),
        dependencies,
    ))
}

fn bender_dependency(dep: &Yaml) -> Result<Dependency, String> {
    if let Some(path) = dep["path"].as_str() {
        return Ok(Dependency::Path(path.into()));
    }
    let url = dep["git"]
        .as_str()
        .ok_or("a dependency is git or a path")?
        .to_owned();
    let at = match (scalar(&dep["version"]), scalar(&dep["rev"])) {
        (Some(version), None) => GitRef::Version(
            version
                .parse()
                .map_err(|e| format!("version {version}: {e}"))?,
        ),
        (None, Some(rev)) => GitRef::Rev(rev),
        _ => return Err("a git dependency has a version or a rev".to_owned()),
    };
    Ok(Dependency::Git { url, at })
}

/// Adds the files of `sources`, a list of files and of groups of them,
/// to `listed`: to its sources if `design`, else to its testbenches if
/// `design` is None, a group only `test` takes.
fn bender_sources(
    dir: &Path,
    sources: &Yaml,
    design: Option<bool>,
    listed: &mut Listed,
) -> Result<(), String> {
    for item in list(sources).ok_or("sources is a list")? {
        if let Some(file) = item.as_str() {
            if file.contains('*') {
                return Err(format!("{file}: globs are not supported"));
            }
            match design {
                Some(true) => listed.file(dir.join(file))?,
                None => listed.test(dir.join(file))?,
                Some(false) => {}
            }
            continue;
        }
        if !matches!(item["defines"], Yaml::BadValue | Yaml::Null) {
            return Err("defines are not supported".to_owned());
        }
        let group = match item["target"].as_str() {
            None => design,
            Some(target) => {
                let target = Target::parse(target)?;
                let tests: Vec<&str> = TARGETS.iter().copied().chain(["test"]).collect();
                match (target.holds(TARGETS), target.holds(&tests)) {
                    (true, _) => design,
                    (false, true) if design != Some(false) => None,
                    _ => Some(false),
                }
            }
        };
        if group != Some(false) {
            for include in strings(&item["include_dirs"])? {
                listed.include(dir.join(include));
            }
        }
        bender_sources(dir, &item["files"], group, listed)?;
    }
    Ok(())
}

/// A Bender target expression: `*`, a target, or `all(…)`, `any(…)` or
/// `not(…)` of them.
enum Target {
    Any,
    Is(String),
    All(Vec<Self>),
    OneOf(Vec<Self>),
    Not(Box<Self>),
}

impl Target {
    fn parse(text: &str) -> Result<Self, String> {
        let (target, rest) = Self::expr(text.trim())?;
        if rest.trim().is_empty() {
            Ok(target)
        } else {
            Err(format!("target {text}: {rest} after its end"))
        }
    }

    fn expr(text: &str) -> Result<(Self, &str), String> {
        let text = text.trim_start();
        if let Some(rest) = text.strip_prefix('*') {
            return Ok((Self::Any, rest));
        }
        let end = text
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .unwrap_or(text.len());
        let (word, rest) = text.split_at(end);
        if word.is_empty() {
            return Err(format!("no target at {text}"));
        }
        let Some(mut rest) = rest.trim_start().strip_prefix('(') else {
            return Ok((Self::Is(word.to_lowercase()), rest));
        };
        let mut args = Vec::new();
        loop {
            if let Some(after) = rest.trim_start().strip_prefix(')') {
                rest = after;
                break;
            }
            let (arg, after) = Self::expr(rest)?;
            args.push(arg);
            rest = after.trim_start();
            rest = rest.strip_prefix(',').unwrap_or(rest);
        }
        let target = match word {
            "all" => Self::All(args),
            "any" => Self::OneOf(args),
            "not" if args.len() == 1 => Self::Not(Box::new(args.remove(0))),
            _ => return Err(format!("no function {word} of {} targets", args.len())),
        };
        Ok((target, rest))
    }

    fn holds(&self, targets: &[&str]) -> bool {
        match self {
            Self::Any => true,
            Self::Is(t) => targets.contains(&t.as_str()),
            Self::All(all) => all.iter().all(|t| t.holds(targets)),
            Self::OneOf(any) => any.iter().any(|t| t.holds(targets)),
            Self::Not(t) => !t.holds(targets),
        }
    }
}

fn core(dir: &Path, doc: &Yaml) -> Result<Package, String> {
    let vlnv = doc["name"].as_str().ok_or("no name")?;
    let (name, version) = vlnv_name(vlnv)?;
    let version = version.map_or(Ok(semver::Version::new(0, 0, 0)), |v| loose_version(&v))?;
    let target = &doc["targets"]["default"];
    if target.is_badvalue() {
        return Err("no default target".to_owned());
    }
    let mut listed = Listed::default();
    let mut dependencies = BTreeMap::new();
    for fileset in strings(&target["filesets"])? {
        let Some(fileset) = flagged(&fileset)? else {
            continue;
        };
        let set = &doc["filesets"][fileset.as_str()];
        if set.is_badvalue() {
            return Err(format!("no fileset {fileset}"));
        }
        let default_type = set["file_type"].as_str().unwrap_or("");
        for file in list(&set["files"]).ok_or("files is a list")? {
            // `path`, or `path: {attributes}`.
            let attributed = file.as_hash().filter(|h| h.len() == 1);
            let entry = attributed.map_or(Some((file.as_str(), &Yaml::Null)), |h| {
                h.iter().next().map(|(path, attrs)| (path.as_str(), attrs))
            });
            let Some((Some(path), attrs)) = entry else {
                return Err(format!(
                    "fileset {fileset}: a file is a path, or a path and its attributes"
                ));
            };
            let path = dir.join(path);
            if attrs["is_include_file"].as_bool() == Some(true) {
                let header_dir = path.parent().unwrap_or(dir).to_path_buf();
                let include = attrs["include_path"].as_str().map(|i| dir.join(i));
                listed.include(include.unwrap_or(header_dir));
                continue;
            }
            let kind = attrs["file_type"].as_str().unwrap_or(default_type);
            match kind.split('-').next().unwrap_or_default() {
                "systemVerilogSource" | "verilogSource" => listed.file(path)?,
                "vlt" => listed.configs.push(path),
                _ => {}
            }
        }
        for depend in strings(&set["depend"])? {
            let (name, _) = vlnv_name(&depend)?;
            dependencies.insert(name, Dependency::Named);
        }
    }
    Ok(listed.package(dir, name, version, dependencies))
}

/// The fileset `item` of a target's list names, if FuseSoC's flags ohm
/// sets take it: `fs`, or `flag ? (fs)` or `!flag ? (fs)`.
fn flagged(item: &str) -> Result<Option<String>, String> {
    let Some((flag, fileset)) = item.split_once('?') else {
        return Ok(Some(item.trim().to_owned()));
    };
    let fileset = (fileset
        .trim()
        .strip_prefix('(')
        .and_then(|f| f.strip_suffix(')')))
    .ok_or_else(|| format!("{item}: no (fileset)"))?;
    let flag = flag.trim();
    let (negated, flag) = flag.strip_prefix('!').map_or((false, flag), |f| (true, f));
    let set = FLAGS.contains(&flag) != negated;
    Ok(set.then(|| fileset.trim().to_owned()))
}

/// The name and version of a core's VLNV, `vendor:library:name:version`,
/// with any comparison before it, as a dependency's has.
fn vlnv_name(vlnv: &str) -> Result<(String, Option<String>), String> {
    let vlnv = vlnv.trim_start_matches(['>', '<', '=', '~', '^', '!']);
    let parts: Vec<&str> = vlnv.split(':').collect();
    match parts[..] {
        [_, _, name] => Ok((package_name(name)?, None)),
        [_, _, name, version] => Ok((package_name(name)?, Some(version.to_owned()))),
        _ => Err(format!("{vlnv}: a core is vendor:library:name:version")),
    }
}

/// `version`, as much of semver as it has: `1.2` is 1.2.0.
fn loose_version(version: &str) -> Result<semver::Version, String> {
    let version = version.trim_start_matches('v');
    let dots = version.matches('.').count();
    let full = format!("{version}{}", ".0".repeat(2_usize.saturating_sub(dots)));
    full.parse().map_err(|e| format!("version {version}: {e}"))
}

/// `name`, as a package's: `-` and `.` become `_`.
fn package_name(name: &str) -> Result<String, String> {
    let name = name.replace(['-', '.'], "_").to_lowercase();
    if valid(&name) {
        Ok(name)
    } else {
        Err(format!("{name}: not a package's name"))
    }
}

/// A string of a YAML scalar: `0.2` is a number to YAML.
fn scalar(yaml: &Yaml) -> Option<String> {
    match yaml {
        Yaml::String(s) | Yaml::Real(s) => Some(s.clone()),
        Yaml::Integer(i) => Some(i.to_string()),
        Yaml::Boolean(_)
        | Yaml::Array(_)
        | Yaml::Hash(_)
        | Yaml::Alias(_)
        | Yaml::Null
        | Yaml::BadValue => None,
    }
}

/// The items of a list, none if it is absent, or None if it is not one.
fn list(yaml: &Yaml) -> Option<&[Yaml]> {
    match yaml {
        Yaml::Array(items) => Some(items),
        Yaml::Null | Yaml::BadValue => Some(&[]),
        Yaml::String(_)
        | Yaml::Real(_)
        | Yaml::Integer(_)
        | Yaml::Boolean(_)
        | Yaml::Hash(_)
        | Yaml::Alias(_) => None,
    }
}

fn strings(yaml: &Yaml) -> Result<Vec<String>, String> {
    (list(yaml).ok_or("a list of strings")?.iter())
        .map(|i| scalar(i).ok_or_else(|| "a list of strings".to_owned()))
        .collect()
}

/// What a manifest lists, as it is gathered.
#[derive(Default)]
struct Listed {
    files: Vec<PathBuf>,
    tests: Vec<PathBuf>,
    include_dirs: Vec<PathBuf>,
    configs: Vec<PathBuf>,
}

impl Listed {
    fn file(&mut self, path: PathBuf) -> Result<(), String> {
        Self::push(&mut self.files, path)
    }

    fn test(&mut self, path: PathBuf) -> Result<(), String> {
        Self::push(&mut self.tests, path)
    }

    /// `path` to `files` if it is SystemVerilog or Verilog; a header's
    /// directory is an include directory.
    fn push(files: &mut Vec<PathBuf>, path: PathBuf) -> Result<(), String> {
        match path.extension().and_then(|e| e.to_str()) {
            Some("sv" | "v") => files.push(path),
            Some("svh" | "vh") => {}
            _ => {
                return Err(format!(
                    "{}: only SystemVerilog and Verilog are supported",
                    path.display()
                ));
            }
        }
        Ok(())
    }

    fn include(&mut self, dir: PathBuf) {
        if !self.include_dirs.contains(&dir) {
            self.include_dirs.push(dir);
        }
    }

    fn package(
        self,
        dir: &Path,
        name: String,
        version: semver::Version,
        dependencies: BTreeMap<String, Dependency>,
    ) -> Package {
        Package {
            name,
            version,
            description: None,
            dir: dir.to_path_buf(),
            dependencies,
            tables: toml::Table::new(),
            layout: Layout::Listed {
                manifest: PathBuf::new(),
                files: self.files,
                tests: self.tests,
                include_dirs: self.include_dirs,
                configs: self.configs,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets() {
        let holds = |e: &str, t: &[&str]| Target::parse(e).unwrap().holds(t);
        assert!(holds("*", &[]));
        assert!(holds("verilator", &["verilator"]));
        assert!(holds("VERILATOR", &["verilator"]));
        assert!(!holds("vcs", &["verilator"]));
        assert!(holds("not(all(xilinx, vivado_ipx))", &["xilinx"]));
        assert!(!holds("all(xilinx,vivado_ipx)", &["xilinx"]));
        assert!(holds("any(vcs, all(rtl, not(fpga)))", &["rtl"]));
        assert!(Target::parse("not(a, b)").is_err());
        assert!(Target::parse("all(a").is_err());
        assert!(Target::parse("a b").is_err());
    }

    #[test]
    fn vlnvs() {
        assert_eq!(
            vlnv_name(">=pulp-platform.org::common_cells:1.37.0").unwrap(),
            ("common_cells".to_owned(), Some("1.37.0".to_owned()))
        );
        assert_eq!(vlnv_name("lowrisc:prim:util").unwrap().0, "util");
        assert_eq!(vlnv_name("::my-ip:1").unwrap().0, "my_ip");
        assert!(vlnv_name("util").is_err());
        assert_eq!(loose_version("1.2").unwrap(), semver::Version::new(1, 2, 0));
        assert_eq!(loose_version("v3").unwrap(), semver::Version::new(3, 0, 0));
    }
}
