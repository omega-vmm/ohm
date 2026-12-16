//! `regs.rdl`, elaborated by `rdl.py`.

use crate::{ChipError, Kit, Tool};
use pcie_sim::config::CAPS;
use serde::Deserialize;
use std::path::Path;

#[derive(Debug, Deserialize)]
pub(crate) struct Regs {
    pub name: String,
    pub size: u64,
    pub arrays: Vec<Array>,
    pub registers: Vec<Register>,
    /// The chip's capabilities, as DWs of configuration space.
    pub caps: Vec<u32>,
    /// The configuration DW of the `virtio_pci_cfg_cap`'s window, 0 for none.
    pub window: u32,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Array {
    pub name: String,
    pub count: u64,
    pub stride: u64,
    pub doc: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Register {
    pub name: String,
    pub offset: u64,
    pub reset: Option<u32>,
    pub doc: Vec<String>,
    pub fields: Vec<Field>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Field {
    pub name: String,
    pub low: u32,
    pub width: u32,
    pub doc: Vec<String>,
}

pub(crate) fn elaborate(kit: &Kit, rdl: &Path) -> Result<Regs, ChipError> {
    let script = kit.root.join("sim/chip-build/rdl.py");
    let caps = CAPS.to_string();
    let args = [
        script.as_os_str(),
        rdl.as_os_str(),
        "--caps".as_ref(),
        caps.as_ref(),
    ];
    let json = crate::output(&mut kit.rdl(Tool::Python, args)?)?;
    serde_json::from_str(&json).map_err(|e| ChipError::new(format!("rdl.py: {e}")))
}
