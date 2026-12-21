//! Finding the kit: the standard IP, the simulator's crates and the
//! toolchain pins that chips build with.
//!
//! An `ohm` built from a checkout uses that checkout while it exists, so
//! `cargo install --path cli` and `cargo ohm` work on the code in front of
//! you. A release binary, or one whose checkout is gone, uses its own
//! commit of the kit, cloned once into the cache. `OHM_KIT` names a kit
//! directory instead.

use crate::ui;
use anyhow::{Context, Result, ensure};
use ohm_build::Kit;
use std::path::{Path, PathBuf};
use std::process::Command;

const REPOSITORY: &str = "https://github.com/omega-vmm/ohm";

/// Marks a kit clone that finished.
const CLONED: &str = ".ohm-cloned";

pub(crate) fn locate() -> Result<Kit> {
    if let Some(dir) = std::env::var_os("OHM_KIT") {
        return Kit::open(Path::new(&dir)).context("OHM_KIT");
    }
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if checkout.join(ohm_toolchain::SPEC).is_file() {
        return Ok(Kit::open(&checkout)?);
    }
    let commit = option_env!("OHM_COMMIT").context(
        "this ohm was built outside a git checkout, and its own is gone: \
         set OHM_KIT to a checkout of ohm",
    )?;
    let dir = clone(commit)?;
    Ok(Kit::open(&dir)?)
}

/// The kit at `commit`, cloned into the cache unless it is there.
fn clone(commit: &str) -> Result<PathBuf> {
    let short = commit.get(..12).unwrap_or(commit);
    let dir = ohm_toolchain::cache_dir().join("kit").join(short);
    if dir.join(CLONED).is_file() {
        return Ok(dir);
    }
    ui::status("Cloning", &format!("the ohm kit at {short}"));
    std::fs::create_dir_all(&dir)?;
    for args in [
        &["init", "-q"][..],
        &["fetch", "-q", "--depth", "1", REPOSITORY, commit],
        &[
            "-c",
            "advice.detachedHead=false",
            "checkout",
            "-q",
            "FETCH_HEAD",
        ],
    ] {
        let status = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(args)
            .status()?;
        ensure!(status.success(), "git {} failed", args.join(" "));
    }
    std::fs::write(dir.join(CLONED), "")?;
    Ok(dir)
}
