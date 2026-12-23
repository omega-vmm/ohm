//! `ohm synth`: the chip in Yosys's generic gates, the size of that, and
//! its netlist, `target/synth/netlist.v`, which `ohm grade` simulates.
//!
//! Area is in gates, each the size of a two-input NAND: roughly what each
//! cell is in a standard-cell library. A RAM's bit is half of one, and a RAM
//! with more than two ports has as much again for each two, so that logic
//! hidden in a RAM is not free. It ranks designs of one chip; it is no
//! foundry's figure.

use crate::project::{self, Project};
use crate::ui;
use anyhow::{Context, Result, bail, ensure};
use ohm_build::{Kit, Sources, Tool};
use ohm_toolchain::Component;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

/// ABC's script: as good as its default, which takes a minute more to sweep
/// a few multipliers.
const ABC: &str = "+strash;dc2;strash;&get,-n;&dch,-f;&nf;&put";

/// Yosys's command that reads the design.
pub(crate) fn read_slang(sources: &Sources, top: &str) -> String {
    let includes = (sources.include_dirs.iter()).map(|d| format!("-I {}", d.display()));
    let files = sources.files.iter().map(|f| f.display().to_string());
    std::iter::once(format!("read_slang --top {top}"))
        .chain(includes)
        .chain(files)
        .collect::<Vec<_>>()
        .join(" ")
}

/// What synthesis made of a chip.
#[derive(Debug)]
pub(crate) struct Synth {
    /// In NAND2s.
    pub(crate) area: u64,
    pub(crate) cells: u64,
    pub(crate) flops: u64,
    pub(crate) rams: u64,
    pub(crate) ram_bits: u64,
    /// Whether a RAM reads with no clock, as no macro does.
    pub(crate) unclocked: bool,
    /// The most gates between two registers.
    pub(crate) depth: u64,
    /// The netlist, in Verilog.
    pub(crate) netlist: PathBuf,
}

/// Synthesizes the chip, and says its size.
pub(crate) fn run(kit: &Kit, project: &Project) -> Result<()> {
    let began = Instant::now();
    ui::status("Synthesizing", project.name());
    let (mut yosys, log) = command(kit, project)?;
    let ok = yosys.status()?.success();
    ensure!(ok, "synthesis failed; its log is {}", log.display());
    let synth = read(project)?;
    ui::status(
        "Finished",
        &format!(
            "{}: {} cells, {} flip-flops, {} RAMs of {} bits, area {}, logic depth {} ({})",
            project.name(),
            synth.cells,
            synth.flops,
            synth.rams,
            synth.ram_bits,
            synth.area,
            synth.depth,
            ui::since(began)
        ),
    );
    Ok(())
}

/// Yosys, to synthesize the chip to generic gates, and its log: it fails on
/// code it cannot synthesize, latches, or problems its `check` finds. RAMs
/// marked `(* ram_block *)` stay memories, as macros would.
pub(crate) fn command(kit: &Kit, project: &Project) -> Result<(Command, PathBuf)> {
    ensure!(
        !project.chip.rust(),
        "{} is written in Rust: it has no RTL to synthesize",
        project.name()
    );
    project::install(kit, &[Component::Cad, Component::Rdl])?;
    let sources = project.sources(kit)?;
    let top = project.name();
    let out = project.out.join("synth");
    fs::create_dir_all(&out)?;
    // None of the last run's, should this one fail.
    for file in ["stat.json", "ltp.txt", "rams.txt", "netlist.v"] {
        drop(fs::remove_file(out.join(file)));
    }
    let script = [
        read_slang(&sources, top),
        format!("synth -flatten -top {top} -run :fine"),
        "opt -fast -full".into(),
        "memory_map -attr !ram_block".into(),
        "opt -full".into(),
        "techmap".into(),
        "opt -fast".into(),
        format!("abc -script {ABC}"),
        "opt -fast".into(),
        "hierarchy -check".into(),
        "check -assert".into(),
        "select -assert-none t:$_DLATCH*".into(),
        format!("tee -q -o {} stat -json", out.join("stat.json").display()),
        format!("tee -q -o {} ltp -noff", out.join("ltp.txt").display()),
        format!(
            "tee -q -o {} dump t:$mem_v2",
            out.join("rams.txt").display()
        ),
        // What it prints is no part of the chip.
        "delete t:$print t:$scopeinfo".into(),
        format!("write_verilog -noattr {}", out.join("netlist.v").display()),
    ]
    .join("; ");
    let log = out.join("yosys.log");
    let mut yosys = Command::new(kit.tool(Tool::Yosys)?);
    yosys
        .args(["-m", "slang", "-q", "-l"])
        .arg(&log)
        .args(["-p", &script]);
    Ok((yosys, log))
}

/// What `command` made of the chip, once it has.
pub(crate) fn read(project: &Project) -> Result<Synth> {
    let out = project.out.join("synth");
    let top = project.name();
    let stat: Value = serde_json::from_str(&fs::read_to_string(out.join("stat.json"))?)?;
    let module = &stat["modules"][format!("\\{top}")];
    let types = module["num_cells_by_type"]
        .as_object()
        .context("no cells in Yosys's stat")?;
    let rams = rams(&fs::read_to_string(out.join("rams.txt"))?)?;
    let (mut milli, mut flops) = (0, 0);
    for (cell, n) in types {
        let n = n.as_u64().unwrap_or(0);
        if cell.contains("DFF") {
            flops += n;
        }
        milli += n * area(cell)?;
    }
    milli += rams.iter().map(Ram::area).sum::<u64>();
    let ltp = fs::read_to_string(out.join("ltp.txt"))?;
    let depth = (ltp.split("length=").nth(1))
        .and_then(|d| d.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok())
        .context("no logic depth in Yosys's ltp")?;
    Ok(Synth {
        area: milli.div_ceil(1000),
        cells: module["num_cells"].as_u64().unwrap_or(0),
        flops,
        rams: types.get("$mem_v2").and_then(Value::as_u64).unwrap_or(0),
        ram_bits: rams.iter().map(|r| r.bits).sum(),
        unclocked: rams.iter().any(|r| !r.clocked),
        depth,
        netlist: out.join("netlist.v"),
    })
}

/// A RAM: its words' bits, and its ports, read and write.
#[derive(Debug, PartialEq, Eq)]
struct Ram {
    bits: u64,
    /// Those whose area it takes.
    charged: u64,
    ports: u64,
    /// Each port reads at a clock's edge, as a macro's does.
    clocked: bool,
}

impl Ram {
    /// In thousandths of a NAND2.
    fn area(&self) -> u64 {
        500 * self.charged * self.ports.div_ceil(2).max(1)
    }
}

/// The RAMs of Yosys's `dump` of them.
fn rams(dump: &str) -> Result<Vec<Ram>> {
    let mut rams = Vec::new();
    for cell in dump.split("cell $mem_v2 ").skip(1) {
        let parameter = |name: &str| {
            let key = format!("parameter \\{name} ");
            let value = cell.lines().find_map(|l| l.trim().strip_prefix(&key));
            value
                .and_then(constant)
                .with_context(|| format!("a RAM's {name} in Yosys's dump"))
        };
        rams.push(Ram {
            bits: parameter("SIZE")? * parameter("WIDTH")?,
            charged: crate::netlist::ram_bits(parameter("SIZE")?, parameter("WIDTH")?),
            ports: parameter("RD_PORTS")? + parameter("WR_PORTS")?,
            clocked: !cell.lines().any(|l| {
                (l.trim().strip_prefix("parameter \\RD_CLK_ENABLE "))
                    .is_some_and(|v| v.split_once('\'').map_or(v, |v| v.1).contains('0'))
            }),
        });
    }
    Ok(rams)
}

/// A constant of Yosys's: `64`, or `32'` and its bits.
fn constant(text: &str) -> Option<u64> {
    match text.split_once('\'') {
        None => text.parse().ok(),
        Some((_, bits)) => u64::from_str_radix(bits.trim_start_matches('s'), 2).ok(),
    }
}

/// A cell's area but a RAM's, in thousandths of a NAND2. Fails on a cell
/// that is no gate: a black box, or one for formal tools.
fn area(cell: &str) -> Result<u64> {
    if let Some(ff) = cell.strip_prefix("$_").and_then(|c| c.strip_suffix('_')) {
        let kind = ff.split('_').next().unwrap_or(ff);
        if kind.contains("DFF") {
            // A synchronous reset is a gate, and an enable a multiplexer.
            let reset = kind.starts_with("SDFF") || kind.starts_with("ALDFF");
            let enable = kind.contains("DFFE") || kind.contains("DFFCE") || kind == "DFFSRE";
            return Ok(5670 + 1330 * u64::from(reset) + 2330 * u64::from(enable));
        }
    }
    Ok(match cell {
        "$mem_v2" | "$scopeinfo" | "$print" | "$_BUF_" => 0,
        "$_NOT_" => 670,
        "$_NAND_" | "$_NOR_" => 1000,
        "$_AND_" | "$_OR_" | "$_ANDNOT_" | "$_ORNOT_" | "$_AOI3_" | "$_OAI3_" => 1330,
        "$_AOI4_" | "$_OAI4_" => 1670,
        "$_XOR_" | "$_XNOR_" | "$_NMUX_" => 2000,
        "$_MUX_" => 2330,
        _ => bail!("{cell} is not a gate: a black box, or a module that is missing?"),
    })
}

#[cfg(test)]
mod tests {
    use super::{Ram, area, rams};

    #[test]
    fn rams_are_read_from_a_dump() {
        let dump = "  cell $mem_v2 \\u_a.mem\n    parameter \\RD_CLK_ENABLE 1'1\n    parameter \\RD_PORTS 1\n    parameter \\SIZE 64\n\
                    \x20   parameter \\WIDTH 32'00000000000000000000000000001000\n    parameter \\WR_PORTS 1\n  end\n\
                    \x20 cell $mem_v2 \\u_b.mem\n    parameter \\RD_CLK_ENABLE 5'11011\n    parameter \\RD_PORTS 5\n    parameter \\SIZE 4\n\
                    \x20   parameter \\WIDTH 2\n    parameter \\WR_PORTS 1\n  end\n";
        let found = rams(dump).unwrap();
        let ram = |bits, charged, ports, clocked| Ram {
            bits,
            charged,
            ports,
            clocked,
        };
        assert_eq!(found, [ram(512, 1280, 2, true), ram(8, 72, 6, false)]);
        assert_eq!(found[0].area(), 640_000);
        assert_eq!(found[1].area(), 108_000, "three times a RAM of two ports");
    }

    #[test]
    fn a_cell_that_is_no_gate_has_no_area() {
        assert!(area("$_DFFE_PP_").unwrap() > area("$_DFF_P_").unwrap());
        assert!(area("$_SDFFCE_PN0P_").unwrap() > area("$_DFFE_PP_").unwrap());
        assert!(area("mybox").is_err() && area("$anyseq").is_err());
    }
}
