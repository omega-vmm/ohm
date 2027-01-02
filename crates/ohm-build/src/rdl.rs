//! `regs.rdl`, elaborated by `rdl.py`.

use crate::{ChipError, Kit, Tool};
use serde::Deserialize;
use std::fmt::Write as _;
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

/// Elaborates `rdl` with `rdl.py`, into its JSON, its capabilities from
/// configuration byte `caps`.
pub(crate) fn elaborate(kit: &Kit, rdl: &Path, caps: u16) -> Result<String, ChipError> {
    let script = kit.root.join("crates/ohm-build/rdl/rdl.py");
    let caps = caps.to_string();
    let args = [
        script.as_os_str(),
        rdl.as_os_str(),
        "--caps".as_ref(),
        caps.as_ref(),
    ];
    Ok(ohm_cache::run(&mut kit.rdl(Tool::Python, args)?)?)
}

pub(crate) fn parse(json: &str) -> Result<Regs, ChipError> {
    Ok(serde_json::from_str(json)?)
}

/// What `rdl`'s elaboration and register block are made from: the tools,
/// where its capabilities start, `caps`, and the size and modification time of
/// `rdl` and of each IP block's RDL, which it may include.
pub(crate) fn stamp(kit: &Kit, rdl: &Path, caps: u16) -> Result<String, ChipError> {
    let mut stamp = format!("{}\n{caps}", kit.tool(Tool::Peakrdl)?.display());
    let mut inputs = vec![rdl.to_path_buf()];
    for dir in kit.ip_dirs()? {
        let files = std::fs::read_dir(&dir).map_err(|e| crate::io(&dir, e))?;
        inputs.extend(
            (files.filter_map(|e| e.ok().map(|e| e.path())))
                .filter(|p| p.extension().is_some_and(|e| e == "rdl")),
        );
    }
    inputs[1..].sort();
    for path in inputs {
        let meta = std::fs::metadata(&path).map_err(|e| crate::io(&path, e))?;
        let modified = meta.modified().map_err(|e| crate::io(&path, e))?;
        write!(stamp, "\n{} {} {modified:?}", path.display(), meta.len()).unwrap();
    }
    Ok(stamp)
}
