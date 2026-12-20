//! accel0 and its VFs through the accel driver's attributes.

use anyhow::{Context, Result, ensure};
use e2e_guest::check::{expect, ok};
use e2e_guest::pci;
use e2e_guest::sys::{attr, set_attr};
use std::path::Path;

pub(crate) fn run() -> Result<()> {
    let dev = pci::bound("accel").into_iter().next();
    let dev = dev.context("accel did not bind to any device")?;
    ok(format_args!("driver bound to {}", pci::bdf(&dev)));
    expect("version", &attr(&dev, "version")?, "0x00010000")?;
    scratch(&dev, "0xcafef00d")?;
    set_attr(&dev, "op_a", "1234")?;
    set_attr(&dev, "op_b", "4321")?;
    expect("sum", &attr(&dev, "sum")?, "0x000015b3")?;
    let (c0, c1) = (cycles(&dev)?, cycles(&dev)?);
    ensure!(c1 > c0, "cycles did not advance ({c0:#x} -> {c1:#x})");
    ok(format_args!("cycles {c0:#x} -> {c1:#x}"));
    Ok(())
}

/// Writes `value` to the scratch register of `dev`, and reads it back.
pub(crate) fn scratch(dev: &Path, value: &str) -> Result<()> {
    set_attr(dev, "scratch", value)?;
    let name = format!("scratch of {}", pci::bdf(dev));
    expect(&name, &attr(dev, "scratch")?, value)
}

fn cycles(dev: &Path) -> Result<u64> {
    let v = attr(dev, "cycles")?;
    let hex = v.strip_prefix("0x").context("cycles in hex")?;
    Ok(u64::from_str_radix(hex, 16)?)
}
