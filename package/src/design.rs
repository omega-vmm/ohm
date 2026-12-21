use std::collections::{BTreeMap, BTreeSet, btree_map};
use std::path::{Path, PathBuf};

use crate::{Dependency, Fetch, GitRef, Layout, Lock, Locked, Package, PackageError, io, scan};

/// Packages and loose files that compile together: a package added brings
/// those it depends on.
#[derive(Clone, Debug)]
pub struct Design {
    /// Each package, after those it depends on.
    packages: Vec<Package>,
    /// The packages whose testbenches are in it.
    tests: BTreeSet<String>,
    files: Vec<PathBuf>,
    /// Where dependencies by version alone are: a directory of packages,
    /// each in a directory named after it.
    library: Option<PathBuf>,
    fetch: Fetch,
    /// The commits to keep, where they still match.
    locked: Lock,
    /// The commits of its git dependencies.
    lock: Lock,
}

impl Default for Design {
    fn default() -> Self {
        Self {
            packages: Vec::new(),
            tests: BTreeSet::new(),
            files: Vec::new(),
            library: None,
            fetch: Fetch::offline(),
            locked: Lock::default(),
            lock: Lock::default(),
        }
    }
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
    /// An empty design, which takes git dependencies from the cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes git dependencies as `fetch` does.
    #[must_use]
    pub fn fetch(mut self, fetch: Fetch) -> Self {
        self.fetch = fetch;
        self
    }

    /// Takes dependencies by version alone from `dir`, a directory of
    /// packages each named after its directory.
    #[must_use]
    pub fn library<P: Into<PathBuf>>(mut self, dir: P) -> Self {
        self.library = Some(dir.into());
        self
    }

    /// Keeps the commits of `lock`, where they match what is asked for.
    #[must_use]
    pub fn locked(mut self, lock: Lock) -> Self {
        self.locked = lock;
        self
    }

    /// The commits its git dependencies resolved to.
    pub const fn lock(&self) -> &Lock {
        &self.lock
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
            let dir = match dep {
                Dependency::Library(req) => self.library_package(&package, name, req)?,
                Dependency::Path(path) => canonical(&package.dir.join(path))?,
                Dependency::Git { url, at } => self.git(name, url, at)?,
                // Checked once the design has every package.
                Dependency::Named => continue,
            };
            let mut dependency = Package::open(&dir)?;
            if let (Layout::Listed { .. }, Some(locked)) = (&dependency.layout, self.lock.get(name))
            {
                dependency.version = locked.version.clone();
            }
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

    /// The directory of library package `name`, if its version is one
    /// `req` matches.
    fn library_package(
        &self,
        dependent: &Package,
        name: &str,
        req: &semver::VersionReq,
    ) -> Result<PathBuf, PackageError> {
        let not_found = |found: Option<semver::Version>| PackageError::NotInLibrary {
            path: dependent.manifest(),
            name: name.to_owned(),
            req: req.clone(),
            found,
        };
        let dir = (self.library.as_ref())
            .map(|l| l.join(name))
            .filter(|d| d.join(crate::MANIFEST).is_file())
            .ok_or_else(|| not_found(None))?;
        let package = Package::open(&dir)?;
        if !req.matches(&package.version) {
            return Err(not_found(Some(package.version)));
        }
        canonical(&dir)
    }

    /// The directory of git dependency `name`: its commit locked, if that
    /// is still what is asked for, or else resolved now.
    fn git(&mut self, name: &str, url: &str, at: &GitRef) -> Result<PathBuf, PackageError> {
        if let Some(have) = self.lock.get(name) {
            if !have.satisfies(url, at) {
                return Err(PackageError::Unsatisfiable {
                    name: name.to_owned(),
                    first: format!("{} {} ({})", have.url, have.version, have.commit),
                    second: format!("{url} {}", describe(at)),
                });
            }
            return self.fetch.checkout(url, &have.commit);
        }
        let (commit, tag) = match self.locked.get(name).filter(|l| l.satisfies(url, at)) {
            Some(locked) => (locked.commit.clone(), Some(locked.version.clone())),
            None => self.fetch.resolve(name, url, at)?,
        };
        let dir = self.fetch.checkout(url, &commit)?;
        // A converted package's version is its tag's.
        let package = Package::open(&dir)?;
        let version = match (package.layout, tag) {
            (Layout::Listed { .. }, Some(tag)) => tag,
            _ => package.version,
        };
        let locked = Locked {
            version,
            url: url.to_owned(),
            commit,
        };
        self.lock.insert(name.to_owned(), locked);
        Ok(dir)
    }

    /// Its sources: those of its packages, each after those it depends
    /// on, then its loose files, reordered so that each SystemVerilog
    /// package comes just before the first file that uses it.
    pub fn sources(&self) -> Result<Sources, PackageError> {
        let mut sources = Sources::default();
        let mut svh_dirs = BTreeSet::new();
        let mut files = Vec::new();
        for package in &self.packages {
            for (name, dep) in &package.dependencies {
                if *dep == Dependency::Named && !self.packages.iter().any(|p| &p.name == name) {
                    return Err(PackageError::Missing {
                        path: package.manifest(),
                        name: name.clone(),
                    });
                }
            }
            sources.inputs.push(package.manifest());
            if let Layout::Listed {
                files: listed,
                tests,
                include_dirs,
                configs,
                ..
            } = &package.layout
            {
                files.extend(listed.iter().cloned());
                if self.tests.contains(&package.name) {
                    files.extend(tests.iter().cloned());
                }
                svh_dirs.extend(include_dirs.iter().cloned());
                sources.configs.extend(configs.iter().cloned());
                continue;
            }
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

fn describe(at: &GitRef) -> String {
    match at {
        GitRef::Version(req) => req.to_string(),
        GitRef::Rev(rev) => rev.clone(),
    }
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

        /// Commits what is in `dir` to its repository, made if need be,
        /// and tags the commit `tag`.
        fn commit(&self, dir: &str, tag: &str) -> &Self {
            let git = |args: &[&str]| {
                let status = std::process::Command::new("git")
                    .arg("-C")
                    .arg(self.0.join(dir))
                    .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                    .args(args)
                    .output()
                    .unwrap();
                assert!(status.status.success(), "{status:?}");
            };
            git(&["init", "--quiet"]);
            git(&["add", "."]);
            git(&["commit", "--quiet", "--allow-empty", "-m", tag]);
            git(&["tag", tag]);
            self
        }

        fn url(&self, dir: &str) -> String {
            format!("file://{}", self.0.join(dir).display())
        }

        fn design(&self) -> Design {
            Design::new().fetch(Fetch::online().cache(self.0.join("cache")))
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
    fn versions_alone_come_from_the_library() {
        let t = Tree::new("library");
        t.file(
            "top/ohm.toml",
            "[package]\nname = \"top\"\nversion = \"0.1.0\"\n[dependencies]\nram = \"0.2\"\n",
        )
        .package("ip/ram", "ram", &[("bus", "../bus")])
        .package("ip/bus", "bus", &[]);
        let ram = |version: &str| {
            let manifest = format!("[package]\nname = \"ram\"\nversion = \"{version}\"\n");
            t.file("ip/ram/ohm.toml", &manifest);
        };

        let e = Design::new().package(&t.0.join("top")).unwrap_err();
        assert!(
            matches!(&e, PackageError::NotInLibrary { found: None, .. }),
            "{e}"
        );

        ram("0.1.0");
        let mut design = Design::new().library(t.0.join("ip"));
        let e = design.package(&t.0.join("top")).unwrap_err();
        assert!(
            matches!(&e, PackageError::NotInLibrary { found: Some(v), .. } if v.minor == 1),
            "{e}"
        );

        ram("0.2.3");
        let mut design = Design::new().library(t.0.join("ip"));
        design.package(&t.0.join("top")).unwrap();
        let names: Vec<_> = design.packages().iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["ram", "top"]);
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

    #[test]
    fn git_dependencies_are_their_newest_matching_tag() {
        let t = Tree::new("git");
        for v in ["1.0.0", "1.1.0", "2.0.0"] {
            t.package("repo", "b", &[])
                .file(
                    "repo/ohm.toml",
                    &format!("[package]\nname = \"b\"\nversion = \"{v}\"\n"),
                )
                .commit("repo", &format!("v{v}"));
        }
        let url = t.url("repo");
        t.file(
            "a/ohm.toml",
            &format!(
                "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\
                 [dependencies]\nb = {{ git = \"{url}\", version = \"1\" }}\n"
            ),
        );
        let mut design = t.design();
        design.package(&t.0.join("a")).unwrap();
        let locked = design.lock().get("b").unwrap().clone();
        assert_eq!(locked.version, semver::Version::new(1, 1, 0));
        assert_eq!(design.packages()[0].version, locked.version);

        // A lock keeps its commit, while it matches.
        let v1_0 = GitRef::Version("=1.0.0".parse().unwrap());
        let (commit, _) = t.design().fetch.resolve("b", &url, &v1_0).unwrap();
        let mut old = Lock::default();
        let version = semver::Version::new(1, 0, 0);
        old.insert(
            "b".into(),
            Locked {
                version,
                url,
                commit,
            },
        );
        let mut design = t.design().locked(old.clone());
        design.package(&t.0.join("a")).unwrap();
        assert_eq!(design.lock(), &old);

        // The lock survives a round trip through its file.
        let path = t.0.join("ohm.lock");
        old.write(&path).unwrap();
        assert_eq!(Lock::read(&path).unwrap(), old);

        // Offline, with nothing cached, it cannot be had.
        let mut offline = Design::new().fetch(Fetch::offline().cache(t.0.join("empty")));
        let e = offline.package(&t.0.join("a")).map(drop).unwrap_err();
        assert!(matches!(e, PackageError::Offline { .. }), "{e}");
    }

    #[test]
    fn git_dependencies_agree() {
        let t = Tree::new("git-agree");
        for v in ["1.0.0", "2.0.0"] {
            t.file(
                "repo/ohm.toml",
                &format!("[package]\nname = \"b\"\nversion = \"{v}\"\n"),
            )
            .commit("repo", &format!("v{v}"));
        }
        let url = t.url("repo");
        let dep = |v: &str| format!("b = {{ git = \"{url}\", version = \"{v}\" }}\n");
        t.file(
            "c/ohm.toml",
            &format!("[package]\nname = \"c\"\nversion = \"0.1.0\"\n[dependencies]\n{}", dep("2")),
        )
        .file(
            "a/ohm.toml",
            &format!(
                "[package]\nname = \"a\"\nversion = \"0.1.0\"\n[dependencies]\n{}c = {{ path = \"../c\" }}\n",
                dep("1")
            ),
        );
        let e = t.design().package(&t.0.join("a")).map(drop).unwrap_err();
        assert!(matches!(e, PackageError::Unsatisfiable { .. }), "{e}");

        let e = t
            .design()
            .package(&t.0.join("nowhere"))
            .map(drop)
            .unwrap_err();
        assert!(matches!(e, PackageError::Io { .. }), "{e}");
        let e = (t.design().fetch)
            .resolve("b", &url, &GitRef::Version("3".parse().unwrap()))
            .unwrap_err();
        assert!(matches!(e, PackageError::NoVersion { .. }), "{e}");
    }

    #[test]
    fn bender_packages_are_converted() {
        let t = Tree::new("bender");
        t.package("top", "top", &[])
            .file(
                "top/ohm.toml",
                &format!(
                    "[package]\nname = \"top\"\nversion = \"0.1.0\"\n[dependencies]\n\
                     common_cells = {{ git = \"{}\", version = \"1.2\" }}\n",
                    t.url("cells")
                ),
            )
            .file("top/rtl/top.sv", "module top; endmodule")
            .file(
                "cells/Bender.yml",
                "package:\n  name: common_cells\n\
                 dependencies:\n  tech_cells: { path: \"tech\" }\n\
                 export_include_dirs:\n  - include\n\
                 sources:\n\
                 \x20 - src/a_pkg.sv\n\
                 \x20 - target: not(all(xilinx, vivado))\n\
                 \x20   files:\n\
                 \x20     - src/b.sv\n\
                 \x20     - target: fpga\n\
                 \x20       files: [src/fpga.sv]\n\
                 \x20 - target: test\n\
                 \x20   files: [test/tb.sv]\n\
                 \x20 - target: any(verilator, vcs)\n\
                 \x20   include_dirs: [src/inc]\n\
                 \x20   files: [src/c.sv]\n",
            )
            .file("cells/src/a_pkg.sv", "package a_pkg; endpackage")
            .file("cells/src/b.sv", "module b; import a_pkg::*; endmodule")
            .file("cells/src/c.sv", "module c; endmodule")
            .file("cells/src/fpga.sv", "module fpga; endmodule")
            .file("cells/test/tb.sv", "module tb; endmodule")
            .file("cells/include/cells.svh", "")
            .file(
                "cells/tech/Bender.yml",
                "package: { name: tech_cells }\nsources: [rtl/clk.sv]\n",
            )
            .file("cells/tech/rtl/clk.sv", "module clk; endmodule")
            .commit("cells", "v1.2.3");
        let mut design = t.design();
        design.package(&t.0.join("top")).unwrap();
        let sources = design.sources().unwrap();
        let cells = (design.packages().iter())
            .find(|p| p.name == "common_cells")
            .unwrap()
            .dir
            .clone();
        let checkout = |f: &str| cells.join(f);
        assert_eq!(
            sources.files,
            [
                checkout("tech/rtl/clk.sv"),
                checkout("src/a_pkg.sv"),
                checkout("src/b.sv"),
                checkout("src/c.sv"),
                t.0.join("top/rtl/top.sv"),
            ]
        );
        assert_eq!(
            sources.include_dirs,
            [checkout("include"), checkout("src/inc")]
        );
        assert_eq!(
            design.lock().get("common_cells").unwrap().version,
            semver::Version::new(1, 2, 3)
        );
        design.tests(&checkout("")).unwrap();
        assert!(
            design
                .sources()
                .unwrap()
                .files
                .contains(&checkout("test/tb.sv"))
        );
    }

    #[test]
    fn cores_are_converted() {
        let t = Tree::new("core");
        t.package("top", "top", &[("prim", "../prim")])
            .file("top/rtl/top.sv", "module top; endmodule")
            .file(
                "prim/prim.core",
                "CAPI=2:\nname: lowrisc:ip:prim:0.1\n\
                 filesets:\n\
                 \x20 rtl:\n\
                 \x20   depend: [\">=lowrisc:prim:util\"]\n\
                 \x20   file_type: systemVerilogSource\n\
                 \x20   files:\n\
                 \x20     - rtl/prim_pkg.sv\n\
                 \x20     - rtl/inc/prim.svh: {is_include_file: true, include_path: rtl/inc}\n\
                 \x20     - rtl/prim.sv\n\
                 \x20     - lint/prim.vlt: {file_type: vlt}\n\
                 \x20     - doc/prim.md: {file_type: user}\n\
                 \x20 verilator:\n\
                 \x20   files: [rtl/sim.sv]\n\
                 \x20   file_type: verilogSource\n\
                 \x20 vivado:\n\
                 \x20   files: [rtl/xil.sv]\n\
                 \x20   file_type: verilogSource\n\
                 targets:\n\
                 \x20 default:\n\
                 \x20   filesets: [rtl, tool_verilator ? (verilator), tool_vivado ? (vivado)]\n",
            )
            .file("prim/rtl/prim_pkg.sv", "package prim_pkg; endpackage")
            .file("prim/rtl/prim.sv", "module prim; endmodule")
            .file("prim/rtl/sim.sv", "module sim; endmodule")
            .file("prim/rtl/xil.sv", "module xil; endmodule")
            .file("prim/lint/prim.vlt", "")
            .file(
                "util/util.core",
                "CAPI=2:\nname: lowrisc:prim:util\ntargets: { default: {} }\n",
            );
        let mut design = Design::new();
        design.package(&t.0.join("top")).unwrap();
        assert!(matches!(
            design.sources(),
            Err(PackageError::Missing { name, .. }) if name == "util"
        ));
        design.package(&t.0.join("util")).unwrap();
        let sources = design.sources().unwrap();
        assert_eq!(
            t.names(&sources.files),
            [
                "prim/rtl/prim_pkg.sv",
                "prim/rtl/prim.sv",
                "prim/rtl/sim.sv",
                "top/rtl/top.sv"
            ]
        );
        assert_eq!(t.names(&sources.include_dirs), ["prim/rtl/inc"]);
        assert_eq!(t.names(&sources.configs), ["prim/lint/prim.vlt"]);
        let prim = design.packages().iter().find(|p| p.name == "prim").unwrap();
        assert_eq!(prim.version, semver::Version::new(0, 1, 0));
    }
}
