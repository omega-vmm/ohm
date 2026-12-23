//! `ohm new`: a chip from a template, renamed. The templates are `blank`,
//! in SystemVerilog, and `rust`, its device written in Rust, both of
//! `template/`, and each chip of the kit's `examples/`, with its tests,
//! guest check and driver.

use crate::ui;
use anyhow::{Context, Result, bail, ensure};
use ohm_build::{Chip, Kit};
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

/// What a chip's build writes: `target/`, and its driver's build.
const GITIGNORE: &str = "\
/target/
/driver/gen/
*.o
*.ko
*.mod
*.mod.c
.*.cmd
Module.symvers
modules.order
compile_commands.json
";

const MANIFEST: (&str, &str) = ("ohm.toml", include_str!("../template/ohm.toml"));
const REGS: (&str, &str) = ("regs.rdl", include_str!("../template/regs.rdl"));
const TEST: (&str, &str) = ("tests/sum.rs", include_str!("../template/tests/sum.rs"));

/// The templates of `template/`, each a chip `mychip` that sums.
const TEMPLATES: &[(&str, &[(&str, &str)])] = &[
    (
        "blank",
        &[
            MANIFEST,
            REGS,
            ("rtl/mychip.sv", include_str!("../template/rtl/mychip.sv")),
            TEST,
        ],
    ),
    (
        "rust",
        &[
            MANIFEST,
            REGS,
            ("src/lib.rs", include_str!("../template/src/lib.rs")),
            TEST,
        ],
    ),
];

#[derive(clap::Args)]
pub(crate) struct New {
    /// Where: a new directory, whose name is the chip's
    path: PathBuf,
    /// blank (SystemVerilog), rust, or one of the kit's examples; asked
    /// for in a terminal
    #[arg(long)]
    template: Option<String>,
}

/// A new chip, from its template or one asked for.
pub(crate) fn run(kit: &Kit, dir: &Path, new: &New) -> Result<()> {
    let path = &dir.join(&new.path);
    let template = new.template.as_deref();
    ensure!(!path.exists(), "{} exists", path.display());
    let name =
        (path.file_name().and_then(|n| n.to_str())).context("a chip's path ends in its name")?;
    ohm_build::check_name(name)?;
    let examples = examples(kit)?;
    let template = match template {
        Some(t) => t.to_owned(),
        None if std::io::stdin().is_terminal() => ask(&examples)?,
        None => "blank".to_owned(),
    };
    if let Some((_, files)) = TEMPLATES.iter().find(|(t, _)| *t == template) {
        for (file, text) in *files {
            write(
                &path.join(file.replace("mychip", name)),
                &rename(text, "mychip", name),
            )?;
        }
    } else {
        ensure!(
            examples.contains(&template),
            "no template {template}; templates: blank, rust, {}",
            examples.join(", ")
        );
        copy(
            &kit.root.join("examples").join(&template),
            path,
            &template,
            name,
        )?;
    }
    write(&path.join(".gitignore"), GITIGNORE)?;
    let logic = if path.join("src/lib.rs").exists() {
        "src/lib.rs"
    } else {
        "rtl/"
    };
    ui::status("Created", &format!("{name} from {template}"));
    println!(
        "\n  ohm.toml   what it presents on PCI Express\n  regs.rdl   its registers\n  \
         {logic:<10} its logic\n  tests/     its tests\n\nNext:\n\n  cd {}\n  ohm test\n  ohm up",
        new.path.display()
    );
    Ok(())
}

/// The kit's examples, by name.
fn examples(kit: &Kit) -> Result<Vec<String>> {
    let mut names: Vec<_> = (std::fs::read_dir(kit.root.join("examples"))?)
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|d| Chip::open(d).is_ok())
        .filter_map(|d| Some(d.file_name()?.to_str()?.to_owned()))
        .collect();
    names.sort();
    Ok(names)
}

/// Asks which template, in a terminal.
fn ask(examples: &[String]) -> Result<String> {
    let templates: Vec<&str> = (TEMPLATES.iter().map(|(t, _)| *t))
        .chain(examples.iter().map(String::as_str))
        .collect();
    let mut out = std::io::stderr();
    writeln!(out, "Template:")?;
    for (i, t) in templates.iter().enumerate() {
        writeln!(out, "  {}) {t}", i + 1)?;
    }
    write!(out, "› [1] ")?;
    out.flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    let line = line.trim();
    if line.is_empty() {
        return Ok("blank".to_owned());
    }
    let pick = (line.parse::<usize>().ok())
        .and_then(|n| templates.get(n.checked_sub(1)?))
        .or_else(|| templates.iter().find(|t| **t == line));
    match pick {
        Some(t) => Ok((*t).to_owned()),
        None => bail!("no template {line}"),
    }
}

/// Copies chip `from`, named `old`, to `to` as `new`: its name in each
/// file and file name, in both cases, and its dependencies' paths, from
/// where it is now.
fn copy(from: &Path, to: &Path, old: &str, new: &str) -> Result<()> {
    for file in walk(from)? {
        let rel = file.strip_prefix(from)?;
        if rel.starts_with("target") || rel == Path::new(ohm_build::LOCK) || built(rel) {
            continue;
        }
        let dest = to.join(rel.to_string_lossy().replace(old, new));
        let mut text = rename(&std::fs::read_to_string(&file)?, old, new);
        if rel == Path::new("ohm.toml") {
            text = repath(&text, from, to)?;
        }
        write(&dest, &text)?;
    }
    Ok(())
}

/// Copies the chip in `from` to `to` as it is, its lock too, but not what
/// was built of it.
pub(crate) fn copy_chip(from: &Path, to: &Path) -> Result<()> {
    for file in walk(from)? {
        let rel = file.strip_prefix(from)?;
        if rel.starts_with("target") || rel.starts_with(".git") || built(rel) {
            continue;
        }
        let dest = to.join(rel);
        std::fs::create_dir_all(dest.parent().unwrap())?;
        if rel == Path::new("ohm.toml") {
            std::fs::write(&dest, repath(&std::fs::read_to_string(&file)?, from, to)?)?;
        } else {
            std::fs::copy(&file, &dest).with_context(|| dest.display().to_string())?;
        }
    }
    Ok(())
}

/// Whether `rel`, of a chip, is what its driver's build makes: all of
/// `driver/` but its Kbuild and C sources.
pub(crate) fn built(rel: &Path) -> bool {
    let Ok(file) = rel.strip_prefix("driver") else {
        return false;
    };
    let source = file.extension().is_some_and(|e| e == "c" || e == "h")
        && !file.to_string_lossy().ends_with(".mod.c");
    file.starts_with("gen") || !(source || file == Path::new("Kbuild"))
}

/// `text`, its `path = "…"`s from `from` made to work from `to`.
fn repath(text: &str, from: &Path, to: &Path) -> Result<String> {
    let to = std::path::absolute(to)?;
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("path = \"") {
        let (head, tail) = rest.split_at(at + "path = \"".len());
        let (path, after) = tail.split_once('"').context("an unterminated path")?;
        let path = crate::glue::relative(&from.join(path), &to);
        out.push_str(head);
        out.push_str(&path.display().to_string());
        out.push('"');
        rest = after;
    }
    out.push_str(rest);
    Ok(out)
}

/// `text`, chip `old`'s name in it `new`'s: as it is, in upper case,
/// and in `CamelCase`, as a Rust device's type is.
fn rename(text: &str, old: &str, new: &str) -> String {
    let camel = ohm_build::camel_case;
    text.replace(old, new)
        .replace(&old.to_uppercase(), &new.to_uppercase())
        .replace(&camel(old), &camel(new))
}

fn write(path: &Path, text: &str) -> Result<()> {
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(path, text).with_context(|| path.display().to_string())
}

fn walk(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            files.extend(walk(&path)?);
        } else {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}
