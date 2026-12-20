//! `ohm new`: a chip from `template/`, its name for `mychip`.

use anyhow::{Context, Result, ensure};
use std::path::Path;

const TEMPLATE: &[(&str, &str)] = &[
    (".gitignore", "/.ohm/\n"),
    ("ohm.toml", include_str!("../template/ohm.toml")),
    ("regs.rdl", include_str!("../template/regs.rdl")),
    ("rtl/mychip.sv", include_str!("../template/rtl/mychip.sv")),
    ("tests/sum.rs", include_str!("../template/tests/sum.rs")),
];

pub(crate) fn chip(path: &Path) -> Result<()> {
    ensure!(!path.exists(), "{} exists", path.display());
    let name =
        (path.file_name().and_then(|n| n.to_str())).context("a chip's path ends in its name")?;
    chip_build::check_name(name)?;
    for (file, text) in TEMPLATE {
        let file = path.join(file.replace("mychip", name));
        std::fs::create_dir_all(file.parent().unwrap())?;
        let text = text
            .replace("mychip", name)
            .replace("MYCHIP", &name.to_uppercase());
        std::fs::write(&file, text).with_context(|| file.display().to_string())?;
    }
    let at = path.display();
    println!(
        "{at}: ohm.toml is what it presents on PCI Express, regs.rdl its registers, rtl/ its \
         logic and tests/ its tests.\n\n    cd {at} && ohm test"
    );
    Ok(())
}
