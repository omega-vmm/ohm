//! The VMM's PCI Express hierarchy with accel0 chips, as the host boots it,
//! both root ports behind the IOMMU:
//!
//! ```text
//! rp0 - sw0 -.0- PF with 2 VFs
//!            '.1  (empty)
//! rp1           (empty)
//! ```
//!
//! At each step the host hot-plugs or unplugs, and this waits to see it: a
//! chip into sw0.1, then into rp1 a switch with a chip in sw1.0, then
//! another chip into sw1.1, whose server it then kills: a surprise
//! removal.

use crate::accel::scratch;
use crate::check::{expect, ok, step, until};
use crate::pci;
use crate::sys::{attr, link, set_attr};
use anyhow::{Context, Result, ensure};
use e2e_protocol::step::{KILL_SW1_1, PLUG_RP1, PLUG_SW0_1, PLUG_SW1_1, UNPLUG_RP1, UNPLUG_SW0_1};
use std::path::{Path, PathBuf};

const ROOT: &str = "/sys/devices/pci0000:00";

pub(crate) fn run() -> Result<()> {
    let root = Path::new(ROOT);
    let (rp0, rp1) = (root.join("0000:00:01.0"), root.join("0000:00:02.0"));

    expect("accel functions at boot", &accels(), &1)?;
    let up = below(&rp0)?;
    expect("upstream port", &attr(&up, "device")?, "0x0e02")?;
    let dps = pci::functions(&up);
    expect("downstream ports", &dps.len(), &2)?;
    expect("downstream port", &attr(&dps[1], "device")?, "0x0e03")?;
    let pf = below(&dps[0])?;
    expect("PF driver", &pci::driver(&pf), "accel")?;
    scratch(&pf, "0x11111111")?;

    expect("total VFs", &attr(&pf, "sriov_totalvfs")?, "2")?;
    set_attr(&pf, "sriov_numvfs", "2").context("enabling VFs")?;
    has_accels(3)?;
    let vf1 = link(&pf, "virtfn1").context("no VF 1")?;
    let want = format!("{}.2", pci::bdf(&pf).trim_end_matches(".0"));
    expect("VF 1", &vf1, &want)?;
    let vf1 = pci::at(&vf1);
    scratch(&vf1, "0x22222222")?;
    scratch(&pf, "0x33333333")?;
    let group = |dev: &Path| link(dev, "iommu_group").unwrap_or_default();
    ensure!(
        group(&vf1) != group(&pf),
        "VF 1 shares the PF's IOMMU group"
    );
    ok(format_args!(
        "VF 1 in IOMMU group {} of its own",
        group(&vf1)
    ));
    set_attr(&pf, "sriov_numvfs", "0").context("disabling VFs")?;
    has_accels(1)?;

    step(PLUG_SW0_1);
    has_accels(2)?;
    scratch(&below(&dps[1])?, "0x44444444")?;
    step(UNPLUG_SW0_1);
    has_accels(1)?;

    step(PLUG_RP1);
    has_accels(2)?;
    let up1 = below(&rp1)?;
    scratch(&below(&downstream(&up1, 0)?)?, "0x55555555")?;
    step(PLUG_SW1_1);
    has_accels(3)?;
    let sw1_1 = downstream(&up1, 1)?;
    scratch(&below(&sw1_1)?, "0x66666666")?;
    step(KILL_SW1_1);
    has_accels(2)?;
    until("sw1.1 to empty", || pci::functions(&sw1_1).is_empty())?;
    ok("surprise removal from sw1.1");
    step(UNPLUG_RP1);
    has_accels(1)?;
    until("the switch to go", || !up1.exists())?;
    ok("switch removed");
    Ok(())
}

fn accels() -> usize {
    pci::bound("accel").len()
}

fn has_accels(n: usize) -> Result<()> {
    until(&format!("{n} accel functions"), || accels() == n)
}

/// The function below port `dev`.
fn below(dev: &Path) -> Result<PathBuf> {
    let f = pci::functions(dev).into_iter().next();
    f.with_context(|| format!("nothing below {}", pci::bdf(dev)))
}

/// Downstream port `n` of the switch whose upstream port is `up`.
fn downstream(up: &Path, n: u8) -> Result<PathBuf> {
    let suffix = format!(":{n:02x}.0");
    let mut ports = pci::functions(up).into_iter();
    ports
        .find(|p| pci::bdf(p).ends_with(&suffix))
        .with_context(|| format!("no downstream port {n}"))
}
