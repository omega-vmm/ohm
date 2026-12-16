//! dpu0's functions before their drivers: their registers, through BAR0 in
//! sysfs. The eSwitch manager's guest then asks for step `ready`, for the
//! host's to boot.

use crate::check::{expect, ok, step};
use crate::mem::Pages;
use crate::pci;
use crate::sys::set_attr;
use anyhow::{Context, Result};
use e2e_protocol::step::READY;
use std::fs::File;

const VENDOR: &str = "0x1234";
const ID: usize = 0x00;
const SCRATCH: usize = 0x04;

#[derive(clap::ValueEnum, Clone, Copy, Debug)]
pub(crate) enum Function {
    /// The host's, on link 0.
    Host,
    /// The eSwitch manager, on the DPU's side.
    Ecpf,
}

pub(crate) fn run(function: Function) -> Result<()> {
    let (device, id) = match function {
        Function::Host => ("0x0d00", 0x4450_5530),
        Function::Ecpf => ("0x0d01", 0x4543_5046),
    };
    let dev = pci::find(VENDOR, device)?;
    ok(format_args!("{VENDOR}:{device} at {}", pci::bdf(&dev)));
    set_attr(&dev, "enable", "1")?;
    let path = dev.join("resource0");
    let bar0 = File::options().read(true).write(true).open(&path);
    let regs = Pages::of(&bar0.with_context(|| path.display().to_string())?, 1)?;
    expect(
        "ID",
        &format!("{:#010x}", regs.read32(ID)),
        &format!("{id:#010x}"),
    )?;
    regs.write32(SCRATCH, 0xcafe_f00d);
    expect(
        "SCRATCH",
        &format!("{:#010x}", regs.read32(SCRATCH)),
        "0xcafef00d",
    )?;
    if matches!(function, Function::Ecpf) {
        step(READY);
    }
    Ok(())
}
