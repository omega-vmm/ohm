//! `regs.rdl`, elaborated by `rdl.py`.

use crate::{ChipError, Kit};
use serde::Deserialize;
use std::path::Path;
use std::process::Command;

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
    let mut command = Command::new(kit.tool(".venv/bin/python")?);
    command.arg(kit.root.join("sim/chip-build/rdl.py")).arg(rdl);
    for dir in kit.ip_dirs()? {
        command.arg("-I").arg(dir);
    }
    let json = crate::output(&mut command)?;
    serde_json::from_str(&json).map_err(|e| ChipError::new(format!("rdl.py: {e}")))
}
