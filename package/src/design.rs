use std::collections::{BTreeMap, BTreeSet, btree_map};
use std::path::{Path, PathBuf};

use crate::{Package, PackageError, io, scan};

/// Packages and loose files that compile together: a package added brings
/// those it depends on.
#[derive(Clone, Debug, Default)]
pub struct Design {
    /// Each package, after those it depends on.
    packages: Vec<Package>,
    /// The packages whose testbenches are in it.
    tests: BTreeSet<String>,
    files: Vec<PathBuf>,
}

/// A design's sources, as a tool takes them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sources {
    /// Its SystemVerilog, each `package` before the files that use it.
    pub files: Vec<PathBuf>,
    /// The directories its headers are in, for `` `include ``.
    pub include_dirs: Vec<PathBuf>,
    /// Verilator configuration files.
    pub configs: Vec<PathBuf>,
    /// What, changed, changes them: each package's manifest and the
    /// directories its sources are in, and each loose file.
    pub inputs: Vec<PathBuf>,
}

impl Design {
    /// An empty design.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the package in `dir`, and those it depends on.
    pub fn package(&mut self, dir: &Path) -> Result<&Package, PackageError> {
        let package = Package::open(&canonical(dir)?)?;
        let name = package.name.clone();
        self.add(package, &mut Vec::new())?;
        Ok(self.packages.iter().find(|p| p.name == name).unwrap())
    }

    /// Adds the package in `dir`, those it depends on, and its testbenches.
    pub fn tests(&mut self, dir: &Path) -> Result<&Package, PackageError> {
        let name = self.package(dir)?.name.clone();
        self.tests.insert(name.clone());
        Ok(self.packages.iter().find(|p| p.name == name).unwrap())
    }

    /// Adds SystemVerilog files of no package, such as generated ones.
    pub fn files<I: IntoIterator<Item = PathBuf>>(&mut self, files: I) {
        self.files.extend(files);
    }

    /// Its packages, each after those it depends on.
    pub fn packages(&self) -> &[Package] {
        &self.packages
    }

    fn add(&mut self, package: Package, path: &mut Vec<PathBuf>) -> Result<(), PackageError> {
        if let Some(have) = self.packages.iter().find(|p| p.name == package.name) {
            return if have.dir == package.dir {
                Ok(())
            } else {
                Err(PackageError::Conflict {
                    name: package.name,
                    first: have.dir.clone(),
                    second: package.dir,
                })
            };
        }
        path.push(package.manifest());
        if path[..path.len() - 1].contains(&package.manifest()) {
            return Err(PackageError::Cycle {
                files: std::mem::take(path),
            });
        }
        for (name, dep) in &package.dependencies {
            let dependency = Package::open(&canonical(&package.dependency_dir(dep))?)?;
            if &dependency.name != name {
                return Err(PackageError::Renamed {
                    path: package.manifest(),
                    name: name.clone(),
                    actual: dependency.name,
                });
            }
            self.add(dependency, path)?;
        }
        path.pop();
        self.packages.push(package);
        Ok(())
    }

    /// Its sources: those of its packages, each after those it depends
    /// on, then its loose files, reordered so that each SystemVerilog
    /// package comes just before the first file that uses it.
    pub fn sources(&self) -> Result<Sources, PackageError> {
        let mut sources = Sources::default();
        let mut svh_dirs = BTreeSet::new();
        let mut files = Vec::new();
        for package in &self.packages {
            sources.inputs.push(package.manifest());
            let mut dirs = vec![package.rtl()];
            if self.tests.contains(&package.name) {
                dirs.push(package.tb());
            }
            for dir in dirs.into_iter().filter(|d| d.is_dir()) {
                for file in walk(&dir)? {
                    match file.extension().and_then(|e| e.to_str()) {
                        Some("sv" | "v") => files.push(file),
                        Some("svh" | "vh") => {
                            svh_dirs.insert(file.parent().unwrap().to_path_buf());
                        }
                        _ => {}
                    }
                }
                sources.inputs.push(dir);
            }
            for file in list(&package.dir)? {
                if file.extension().is_some_and(|e| e == "vlt") {
                    sources.configs.push(file);
                }
            }
        }
        files.extend(self.files.iter().cloned());
        sources.inputs.extend(self.files.iter().cloned());
        sources.include_dirs = svh_dirs.into_iter().collect();
        sources.files = order(files)?;
        Ok(sources)
    }
}

/// `files`, each that defines a package just before the first that uses
/// it, and otherwise as they were.
fn order(files: Vec<PathBuf>) -> Result<Vec<PathBuf>, PackageError> {
    let mut units = Vec::with_capacity(files.len());
    let mut defined: BTreeMap<(&str, String), usize> = BTreeMap::new();
    for (i, file) in files.iter().enumerate() {
        let text = std::fs::read_to_string(file).map_err(io(file))?;
        let unit = scan::scan(&text);
        for (kind, name) in &unit.defines {
            match defined.entry((kind, name.clone())) {
                btree_map::Entry::Vacant(e) => {
                    e.insert(i);
                }
                btree_map::Entry::Occupied(e) => {
                    return Err(PackageError::Redefined {
                        kind,
                        name: name.clone(),
                        first: files[*e.get()].clone(),
                        second: file.clone(),
                    });
                }
            }
        }
        units.push(unit);
    }
    // What each file waits on: the files of the packages it uses.
    let waits: Vec<BTreeSet<usize>> = (units.iter().enumerate())
        .map(|(i, unit)| {
            (unit.uses.iter())
                .filter_map(|u| defined.get(&("package", u.clone())).copied())
                .filter(|&d| d != i)
                .collect()
        })
        .collect();
    let mut state = vec![Visit::New; files.len()];
    let mut ordered = Vec::with_capacity(files.len());
    for i in 0..files.len() {
        if let Err(cycle) = visit(i, &waits, &mut state, &mut ordered) {
            return Err(PackageError::Cycle {
                files: cycle.into_iter().map(|i| files[i].clone()).collect(),
            });
        }
    }
    let mut files: Vec<Option<PathBuf>> = files.into_iter().map(Some).collect();
    Ok(ordered
        .into_iter()
        .map(|i| files[i].take().unwrap())
        .collect())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visit {
    New,
    Open,
    Done,
}

/// Orders file `i` after those it waits on, depth first, so that a
/// package comes just before the first file that uses it; or, of a cycle,
/// its files and those that wait on them.
fn visit(
    i: usize,
    waits: &[BTreeSet<usize>],
    state: &mut [Visit],
    ordered: &mut Vec<usize>,
) -> Result<(), Vec<usize>> {
    match state[i] {
        Visit::Done => return Ok(()),
        Visit::Open => return Err(vec![i]),
        Visit::New => {}
    }
    state[i] = Visit::Open;
    for &w in &waits[i] {
        visit(w, waits, state, ordered).map_err(|mut cycle| {
            cycle.push(i);
            cycle
        })?;
    }
    state[i] = Visit::Done;
    ordered.push(i);
    Ok(())
}

/// `dir`, absolute, with no `..` or links.
fn canonical(dir: &Path) -> Result<PathBuf, PackageError> {
    dir.canonicalize().map_err(io(dir))
}

/// The entries of `dir`, by name.
fn list(dir: &Path) -> Result<Vec<PathBuf>, PackageError> {
    let mut entries = (std::fs::read_dir(dir).map_err(io(dir))?)
        .map(|e| e.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(io(dir))?;
    entries.sort();
    Ok(entries)
}

/// The files under `dir`, by path.
fn walk(dir: &Path) -> Result<Vec<PathBuf>, PackageError> {
    let mut files = Vec::new();
    for entry in list(dir)? {
        if entry.is_dir() {
            files.extend(walk(&entry)?);
        } else {
            files.push(entry);
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory of packages for one test, empty to start.
    struct Tree(PathBuf);

    impl Tree {
        fn new(test: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("ohm-package-{}-{test}", std::process::id()));
            drop(std::fs::remove_dir_all(&dir));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir.canonicalize().unwrap())
        }

        fn file(&self, path: &str, text: &str) -> &Self {
            let path = self.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
            self
        }

        fn package(&self, dir: &str, name: &str, deps: &[(&str, &str)]) -> &Self {
            let deps = deps
                .iter()
                .map(|(dep, path)| format!("{dep} = {{ path = \"{path}\" }}\n"));
            let manifest = format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n")
                + "[dependencies]\n"
                + &deps.collect::<String>();
            self.file(&format!("{dir}/ohm.toml"), &manifest)
        }

        fn names(&self, files: &[PathBuf]) -> Vec<String> {
            let rel = |f: &PathBuf| f.strip_prefix(&self.0).unwrap().display().to_string();
            files.iter().map(rel).collect()
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            drop(std::fs::remove_dir_all(&self.0));
        }
    }

    #[test]
    fn packages_compile_before_their_users() {
        let t = Tree::new("order");
        t.package("top", "top", &[("lib", "../lib")])
            .file("top/rtl/a.sv", "module a; import z_pkg::*; endmodule")
            .file("top/rtl/m.sv", "module m; endmodule")
            .file(
                "top/rtl/z_pkg.sv",
                "package z_pkg; localparam int N = lib_pkg::N; endpackage",
            )
            .file("top/rtl/inc/top.svh", "")
            .file("top/tb/tb.sv", "module tb; endmodule")
            .file("top/waive.vlt", "")
            .package("lib", "lib", &[])
            .file(
                "lib/rtl/lib_pkg.sv",
                "package lib_pkg; localparam int N = 1; endpackage",
            );
        let mut design = Design::new();
        design.package(&t.0.join("top")).unwrap();
        let sources = design.sources().unwrap();
        assert_eq!(
            t.names(&sources.files),
            [
                "lib/rtl/lib_pkg.sv",
                "top/rtl/z_pkg.sv",
                "top/rtl/a.sv",
                "top/rtl/m.sv"
            ]
        );
        assert_eq!(t.names(&sources.include_dirs), ["top/rtl/inc"]);
        assert_eq!(t.names(&sources.configs), ["top/waive.vlt"]);

        let mut design = Design::new();
        design.tests(&t.0.join("top")).unwrap();
        assert!(
            t.names(&design.sources().unwrap().files)
                .contains(&"top/tb/tb.sv".to_owned())
        );
    }

    #[test]
    fn one_package_of_a_name() {
        let t = Tree::new("conflict");
        t.package("top", "top", &[("a", "../a"), ("b", "../b")])
            .package("a", "a", &[("c", "../c1")])
            .package("b", "b", &[("c", "../c2")])
            .package("c1", "c", &[])
            .package("c2", "c", &[])
            .package("d", "d", &[("a", "../a"), ("b", "../a/../b")]);
        let mut design = Design::new();
        let e = design.package(&t.0.join("top")).unwrap_err();
        assert!(
            matches!(&e, PackageError::Conflict { name, .. } if name == "c"),
            "{e}"
        );
    }

    #[test]
    fn a_dependency_has_the_name_it_is_given() {
        let t = Tree::new("renamed");
        t.package("top", "top", &[("a", "../b")])
            .package("b", "b", &[]);
        let e = Design::new().package(&t.0.join("top")).unwrap_err();
        assert!(matches!(e, PackageError::Renamed { .. }), "{e}");
    }

    #[test]
    fn cycles_are_errors() {
        let t = Tree::new("cycle");
        t.package("a", "a", &[("b", "../b")])
            .package("b", "b", &[("a", "../a")]);
        let e = Design::new().package(&t.0.join("a")).unwrap_err();
        assert!(matches!(e, PackageError::Cycle { .. }), "{e}");

        let t = Tree::new("file-cycle");
        t.package("a", "a", &[])
            .file(
                "a/rtl/x_pkg.sv",
                "package x_pkg; localparam int N = y_pkg::N; endpackage",
            )
            .file(
                "a/rtl/y_pkg.sv",
                "package y_pkg; localparam int N = x_pkg::N; endpackage",
            );
        let mut design = Design::new();
        design.package(&t.0.join("a")).unwrap();
        let e = design.sources().unwrap_err();
        assert!(matches!(e, PackageError::Cycle { .. }), "{e}");
    }

    #[test]
    fn a_module_is_defined_once() {
        let t = Tree::new("redefined");
        t.package("a", "a", &[])
            .file("a/rtl/one.sv", "module m; endmodule")
            .file("a/rtl/two.sv", "module m; endmodule");
        let mut design = Design::new();
        design.package(&t.0.join("a")).unwrap();
        let e = design.sources().unwrap_err();
        assert!(
            matches!(e, PackageError::Redefined { kind: "module", .. }),
            "{e}"
        );
    }
}
