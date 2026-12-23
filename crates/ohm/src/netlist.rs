//! A netlist Yosys mapped to a standard-cell library, made ready for
//! `OpenSTA`: its nets of many pins given buffers, as layout would, and its
//! RAMs and the blocks left out of it given timing.
//!
//! There is no placement yet, so a net's wire is `WIRE_FF` for each pin it
//! goes to, and its resistance is left out.

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

/// 10 um of ASAP7's average signal layer, at 0.166 fF/um.
const WIRE_FF: f64 = 1.7;
/// What an output of the block drives.
pub(crate) const PORT_FF: f64 = 4.0;
/// The most pins a net goes to but through buffers.
const FAN: usize = 16;
/// The slew of the clock, and of what comes into the block, in ps.
pub(crate) const SLEW: f64 = 20.0;
/// A RAM's access and setup, in ps, and its pins': those of
/// OpenROAD-flow-scripts' `fakeram7_256x256`, a macro of its ASAP7 platform, at
/// the typical corner, whatever the RAM's size.
const RAM_ACCESS: f64 = 227.0;
const RAM_SETUP: f64 = 13.0;
const RAM_PIN_FF: f64 = 2.0;
/// And its area for each bit, in um2, which it has for its one port.
const RAM_BIT_UM2: f64 = 2751.883 / 65536.0;

/// The bits that a RAM of `words` of `width` bits takes the area of. The
/// least macro of that platform has 32 words, and 1280 bits. One less than it
/// is that, or flip-flops with multiplexers to read them, whose area for a
/// bit is that of 9 of a macro's: whichever is less.
pub(crate) fn ram_bits(words: u64, width: u64) -> u64 {
    (words.max(32) * width).max(1280).min(9 * words * width)
}

pub(crate) const RAM: &str = "$mem_v2";

/// The library's cells: each one's area and outputs.
#[derive(Debug, Default)]
pub(crate) struct Library(HashMap<String, LibCell>);

#[derive(Debug, Default)]
pub(crate) struct LibCell {
    area: f64,
    outputs: BTreeSet<String>,
}

impl Library {
    /// The area of `cell`, in um2.
    pub(crate) fn area(&self, cell: &str) -> f64 {
        self.0.get(cell).map_or(0.0, |c| c.area)
    }

    /// Adds the cells of `text`, a Liberty file of a statement a line.
    pub(crate) fn add(&mut self, text: &str) {
        let (mut cell, mut pin) = (None::<&mut LibCell>, "");
        for line in text.lines().map(str::trim_start) {
            if let Some(name) = group(line, "cell") {
                cell = Some(self.0.entry(name.to_owned()).or_default());
            } else if let Some(name) = group(line, "pin") {
                pin = name;
            } else if let Some(cell) = &mut cell {
                if let Some(area) = value(line, "area") {
                    cell.area = area.parse().unwrap_or_default();
                } else if value(line, "direction") == Some("output") {
                    cell.outputs.insert(pin.to_owned());
                }
            }
        }
    }
}

/// The name of the group of `kind` that `line` begins.
fn group<'a>(line: &'a str, kind: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(kind)?.trim_start().strip_prefix('(')?;
    Some(rest.split_once(')')?.0.trim().trim_matches('"'))
}

/// The value `line` gives attribute `name`.
fn value<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(name)?.trim_start().strip_prefix(':')?;
    Some(rest.split(';').next()?.trim().trim_matches('"'))
}

/// Yosys's JSON.
#[derive(Deserialize)]
struct Design {
    modules: HashMap<String, Module>,
}

#[derive(Deserialize)]
pub(crate) struct Module {
    pub(crate) ports: BTreeMap<String, Port>,
    pub(crate) cells: BTreeMap<String, Cell>,
    pub(crate) netnames: BTreeMap<String, Name>,
}

#[derive(Deserialize)]
pub(crate) struct Port {
    direction: String,
    pub(crate) bits: Vec<Bit>,
}

#[derive(Default, Deserialize)]
pub(crate) struct Cell {
    #[serde(rename = "type")]
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) attributes: HashMap<String, serde_json::Value>,
    #[serde(default)]
    parameters: HashMap<String, serde_json::Value>,
    #[serde(default)]
    port_directions: HashMap<String, String>,
    pub(crate) connections: BTreeMap<String, Vec<Bit>>,
}

#[derive(Deserialize)]
pub(crate) struct Name {
    #[serde(default)]
    pub(crate) hide_name: u8,
    pub(crate) bits: Vec<Bit>,
}

/// A net, or a constant: `0`, `1`, `x` or `z`.
#[derive(Clone, Deserialize)]
#[serde(untagged)]
pub(crate) enum Bit {
    Net(usize),
    Constant(String),
}

impl Bit {
    pub(crate) const fn net(&self) -> Option<usize> {
        match self {
            Self::Net(net) => Some(*net),
            Self::Constant(_) => None,
        }
    }

    fn verilog(&self) -> String {
        match self {
            Self::Net(net) => format!("n{net}"),
            Self::Constant(c) if c == "1" => "1'b1".into(),
            Self::Constant(_) => "1'b0".into(),
        }
    }
}

/// Module `top` of `json`, Yosys's.
pub(crate) fn module(json: &str, top: &str) -> Result<Module> {
    let mut design: Design = serde_json::from_str(json).context("Yosys's netlist")?;
    (design.modules.remove(top)).with_context(|| format!("no module {top}"))
}

/// How good a net's name is, the least the best: one of the RTL's, high in
/// it, and short.
type Rank = (u8, usize, usize, String);

/// A netlist with its buffers.
#[derive(Debug)]
pub(crate) struct Netlist {
    /// In Verilog, module `top`, whose clocks are all one, `clk`.
    pub(crate) verilog: String,
    /// The Liberty of its RAMs and of the blocks left out of it, whose
    /// outputs begin paths and whose other pins end them.
    pub(crate) liberty: String,
    pub(crate) size: Size,
    ports: Vec<String>,
    cells: Vec<Placed>,
}

/// A cell of the netlist as written.
#[derive(Debug)]
struct Placed {
    name: String,
    /// A RAM's or a block's pins.
    of: Vec<String>,
    /// The pins its output goes to, by buffers or not.
    fanout: usize,
    /// It is a buffer put on a net of many pins.
    buffer: bool,
}

/// A cell of a path.
pub(crate) struct Gate<'a> {
    pub(crate) name: &'a str,
    pub(crate) fanout: usize,
    pub(crate) buffer: bool,
}

/// What is in a netlist.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct Size {
    pub(crate) gates: usize,
    pub(crate) flops: usize,
    pub(crate) buffers: usize,
    /// In um2, of cells but the buffers.
    pub(crate) area: f64,
    pub(crate) rams: usize,
    pub(crate) ram_bits: u64,
    /// Of its RAMs, in um2: a pair of ports, to read and write, as one, and
    /// each pair more as much again.
    #[serde(default)]
    pub(crate) ram_area: f64,
}

impl Size {
    /// The area of it all, `buffer` that of each buffer.
    #[expect(clippy::cast_precision_loss, reason = "a count of buffers")]
    pub(crate) fn with(&self, buffer: f64) -> f64 {
        (self.buffers as f64).mul_add(buffer, self.area + self.ram_area)
    }
}

impl Netlist {
    /// Module `top` of `json`, Yosys's, of `library`'s cells; `buffer` is
    /// the cell its buffers are.
    pub(crate) fn new(json: &str, top: &str, library: &Library, buffer: &str) -> Result<Self> {
        let module = module(json, top)?;
        let mut names = names(&module);
        let mut cells: Vec<_> = module.cells.into_iter().collect();
        let mut size = Size::default();
        for (_, cell) in &cells {
            if let Some(lib) = library.0.get(&cell.kind) {
                size.area += lib.area;
                if cell.kind.starts_with("DFF") {
                    size.flops += 1;
                } else {
                    size.gates += 1;
                }
            } else if cell.kind == RAM {
                size.rams += 1;
                let (words, width) = (cell.parameter("SIZE"), cell.parameter("WIDTH"));
                let ports = cell.parameter("RD_PORTS") + cell.parameter("WR_PORTS");
                size.ram_bits += words * width;
                #[expect(clippy::cast_precision_loss, reason = "a count of bits")]
                let bits = (ram_bits(words, width) * ports.div_ceil(2).max(1)) as f64;
                size.ram_area += bits * RAM_BIT_UM2;
            }
        }
        let clocks = clocks(&cells, library);
        let ports: Vec<_> = (module.ports.iter())
            .flat_map(|(name, p)| (p.bits.iter().enumerate()).map(move |(i, b)| (name, i, p, b)))
            .filter_map(|(name, i, p, b)| {
                let net = b.net().filter(|n| !clocks.contains(n))?;
                Some((p.direction == "input", net, format!("{name}[{i}] (port)")))
            })
            .collect();
        let before = cells.len();
        let fanout = add_buffers(&mut cells, &mut names, &ports, &clocks, library, buffer);
        size.buffers = cells.len() - before;
        let mut inverses: HashMap<usize, Vec<usize>> = HashMap::new();
        for (_, cell) in cells.iter().filter(|(_, c)| c.kind.starts_with("INV")) {
            if let (Some(a), Some(y)) = (cell.net("A"), cell.net("Y")) {
                inverses.entry(a).or_default().push(y);
            }
        }

        let mut out = Self {
            verilog: String::new(),
            liberty: header(),
            size,
            ports: Vec::new(),
            cells: Vec::new(),
        };
        out.verilog.push_str("module top (clk");
        for i in 0..ports.len() {
            write!(out.verilog, ", p{i}")?;
        }
        out.verilog.push_str(");\ninput clk;\n");
        for (i, (input, net, name)) in ports.into_iter().enumerate() {
            if input {
                writeln!(out.verilog, "input p{i}; assign n{net} = p{i};")?;
            } else {
                writeln!(out.verilog, "output p{i}; assign p{i} = n{net};")?;
            }
            out.ports.push(name);
        }
        for (i, (name, cell)) in cells.iter().enumerate() {
            if let Some(lib) = library.0.get(&cell.kind) {
                out.gate(cell, lib, &clocks, &names, &inverses)?;
                if let Some(placed) = out.cells.last_mut() {
                    placed.buffer = i >= before;
                    let output = lib.outputs.iter().find_map(|pin| cell.net(pin));
                    placed.fanout = output.and_then(|n| fanout.get(&n).copied()).unwrap_or(0);
                }
            } else {
                out.macro_(name, cell, &clocks)?;
            }
        }
        out.verilog.push_str("endmodule\n");
        out.liberty.push_str("}\n");
        Ok(out)
    }

    /// A cell of the library, by the name of its output, or a flip-flop's
    /// inverted, if that has the better one.
    fn gate(
        &mut self,
        cell: &Cell,
        lib: &LibCell,
        clocks: &HashSet<usize>,
        names: &HashMap<usize, Rank>,
        inverses: &HashMap<usize, Vec<usize>>,
    ) -> Result<()> {
        let mut pins = Vec::new();
        for (pin, bits) in &cell.connections {
            let clock = cell.is_clock(pin, bits, clocks);
            let net = if clock {
                "clk".into()
            } else {
                (bits.first()).map_or_else(|| "1'b0".into(), Bit::verilog)
            };
            pins.push(format!(".{pin}({net})"));
        }
        let output = lib.outputs.iter().find_map(|pin| cell.net(pin));
        let flop = cell.kind.starts_with("DFF");
        let inverse = (output.filter(|_| flop)).and_then(|net| inverses.get(&net));
        let name = (output.iter())
            .chain(inverse.into_iter().flatten())
            .filter_map(|net| names.get(net))
            .min()
            .map_or_else(String::new, |(.., name)| name.clone());
        let (kind, n) = (&cell.kind, self.cells.len());
        writeln!(self.verilog, "{kind} c{n} ({});", pins.join(", "))?;
        self.cells.push(Placed {
            name,
            of: Vec::new(),
            fanout: 0,
            buffer: false,
        });
        Ok(())
    }

    /// A RAM, or a block timed by itself, and its Liberty.
    fn macro_(&mut self, name: &str, cell: &Cell, clocks: &HashSet<usize>) -> Result<()> {
        let n = self.cells.len();
        let ram = cell.kind == RAM;
        let (access, setup, load) = if ram {
            (RAM_ACCESS, RAM_SETUP, RAM_PIN_FF)
        } else {
            (0.0, 0.0, PORT_FF)
        };
        let lib = &mut self.liberty;
        writeln!(
            lib,
            "cell (macro{n}) {{ area : 0;\n\
             pin (clk) {{ direction : input; clock : true; capacitance : 0; }}"
        )?;
        let (mut wires, mut of) = (String::from(".clk(clk)"), Vec::new());
        for (pin, bits) in &cell.connections {
            if cell.is_clock(pin, bits, clocks) {
                continue;
            }
            for (i, bit) in bits.iter().enumerate() {
                let Some(net) = bit.net() else { continue };
                let x = of.len();
                write!(wires, ", .x{x}(n{net})")?;
                of.push(format!(" {pin}[{i}]"));
                if cell.is_output(pin, None) {
                    writeln!(
                        lib,
                        "pin (x{x}) {{ direction : output; timing () {{ related_pin : \"clk\"; \
                         timing_type : rising_edge; timing_sense : non_unate; {} }} }}",
                        tables(&[
                            ("cell_rise", access),
                            ("cell_fall", access),
                            ("rise_transition", SLEW),
                            ("fall_transition", SLEW),
                        ])
                    )?;
                } else {
                    writeln!(
                        lib,
                        "pin (x{x}) {{ direction : input; capacitance : {load}; \
                         timing () {{ related_pin : \"clk\"; timing_type : setup_rising; {} }} }}",
                        tables(&[("rise_constraint", setup), ("fall_constraint", setup)])
                    )?;
                }
            }
        }
        lib.push_str("}\n");
        writeln!(self.verilog, "macro{n} c{n} ({wires});")?;
        let what = if ram { "RAM" } else { "block" };
        self.cells.push(Placed {
            name: format!("{name} ({what})"),
            of,
            fanout: 0,
            buffer: false,
        });
        Ok(())
    }

    /// What `pin`, of the netlist as written, is in the RTL: a port's `p2`,
    /// or a cell's `c7/D`.
    pub(crate) fn name(&self, pin: &str) -> Option<String> {
        let Some((cell, pin)) = pin.split_once('/') else {
            return self.ports.get(index(pin, 'p')?).cloned();
        };
        let Placed { name, of, .. } = self.cells.get(index(cell, 'c')?)?;
        let bit = index(pin, 'x').and_then(|x| of.get(x));
        Some(format!("{name}{}", bit.map_or("", String::as_str)))
    }

    /// The cell that `pin`, as `c7/Y`, is of.
    pub(crate) fn gate_of(&self, pin: &str) -> Option<Gate<'_>> {
        let placed = self.cells.get(index(pin.split_once('/')?.0, 'c')?)?;
        Some(Gate {
            name: &placed.name,
            fanout: placed.fanout,
            buffer: placed.buffer,
        })
    }
}

fn index(name: &str, prefix: char) -> Option<usize> {
    name.strip_prefix(prefix)?.parse().ok()
}

impl Cell {
    fn net(&self, pin: &str) -> Option<usize> {
        self.connections.get(pin)?.first()?.net()
    }

    /// A number of a memory's, which Yosys writes in binary.
    pub(crate) fn parameter(&self, name: &str) -> u64 {
        (self.parameters.get(name))
            .and_then(serde_json::Value::as_str)
            .and_then(|v| u64::from_str_radix(v, 2).ok())
            .unwrap_or(0)
    }

    /// Bit `bit` of parameter `name`, of any width.
    pub(crate) fn bit(&self, name: &str, bit: usize) -> bool {
        (self.parameters.get(name))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|v| v.bytes().rev().nth(bit) == Some(b'1'))
    }

    pub(crate) fn is_output(&self, pin: &str, lib: Option<&LibCell>) -> bool {
        match lib {
            Some(lib) => lib.outputs.contains(pin),
            None if self.kind == RAM => pin == "RD_DATA",
            None => self.port_directions.get(pin).is_some_and(|d| d == "output"),
        }
    }

    /// Whether `pin` is its clock: by name, or, of a block, by what it is on.
    fn is_clock(&self, pin: &str, bits: &[Bit], clocks: &HashSet<usize>) -> bool {
        pin == "CLK"
            || (self.kind == RAM && pin.ends_with("_CLK"))
            || (self.port_directions.get(pin).is_some_and(|d| d == "input")
                && (bits.iter()).any(|b| b.net().is_some_and(|n| clocks.contains(&n))))
    }
}

/// The nets that clock a flip-flop or a RAM.
fn clocks(cells: &[(String, Cell)], library: &Library) -> HashSet<usize> {
    (cells.iter())
        .filter(|(_, c)| c.kind == RAM || library.0.contains_key(&c.kind))
        .flat_map(|(_, c)| c.connections.iter().map(move |(pin, bits)| (c, pin, bits)))
        .filter(|(c, pin, _)| *pin == "CLK" || (c.kind == RAM && pin.ends_with("_CLK")))
        .flat_map(|(_, _, bits)| bits.iter().filter_map(Bit::net))
        .collect()
}

/// Each net's best name.
fn names(module: &Module) -> HashMap<usize, Rank> {
    let mut names: HashMap<usize, Rank> = HashMap::new();
    for (name, of) in &module.netnames {
        for (i, net) in (of.bits.iter().enumerate()).filter_map(|(i, b)| Some((i, b.net()?))) {
            let rank = (
                of.hide_name,
                name.matches('.').count(),
                name.len(),
                format!("{name}[{i}]"),
            );
            match names.get_mut(&net) {
                Some(best) if *best <= rank => {}
                Some(best) => *best = rank,
                None => drop(names.insert(net, rank)),
            }
        }
    }
    names
}

/// Puts a tree of buffers, each of `FAN` pins, on each net of more; the pins
/// each net had.
fn add_buffers(
    cells: &mut Vec<(String, Cell)>,
    names: &mut HashMap<usize, Rank>,
    ports: &[(bool, usize, String)],
    clocks: &HashSet<usize>,
    library: &Library,
    buffer: &str,
) -> HashMap<usize, usize> {
    // Each net's pins: a cell, a pin of it and a bit of that.
    let mut pins: BTreeMap<usize, Vec<(usize, String, usize)>> = BTreeMap::new();
    let mut last = ports.iter().map(|p| p.1).max().unwrap_or(0);
    for (c, (_, cell)) in cells.iter().enumerate() {
        let lib = library.0.get(&cell.kind);
        for (pin, bits) in &cell.connections {
            last = (bits.iter().filter_map(Bit::net)).fold(last, usize::max);
            if cell.is_output(pin, lib) || cell.is_clock(pin, bits, clocks) {
                continue;
            }
            for (i, net) in (bits.iter().enumerate()).filter_map(|(i, b)| Some((i, b.net()?))) {
                pins.entry(net).or_default().push((c, pin.clone(), i));
            }
        }
    }
    let fanout = pins.iter().map(|(net, to)| (*net, to.len())).collect();
    for (net, mut to) in pins {
        while to.len() > FAN {
            let mut above = Vec::new();
            for some in to.chunks(FAN) {
                last += 1;
                for (c, pin, i) in some {
                    if let Some(bits) = cells[*c].1.connections.get_mut(pin) {
                        bits[*i] = Bit::Net(last);
                    }
                }
                if let Some((.., name)) = names.get(&net) {
                    let name = format!("{name} (buffered)");
                    names.insert(last, (u8::MAX, 0, 0, name));
                }
                above.push((cells.len(), "A".to_owned(), 0));
                let connections = [("A", net), ("Y", last)];
                cells.push((
                    String::new(),
                    Cell {
                        kind: buffer.to_owned(),
                        connections: connections
                            .map(|(p, n)| (p.into(), vec![Bit::Net(n)]))
                            .into(),
                        ..Cell::default()
                    },
                ));
            }
            to = above;
        }
    }
    fanout
}

fn tables(values: &[(&str, f64)]) -> String {
    (values.iter())
        .map(|(name, v)| format!("{name} (scalar) {{ values (\"{v}\"); }}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The start of the RAMs' and blocks' Liberty, with the wires' load.
fn header() -> String {
    format!(
        "library (macros) {{\n\
         delay_model : table_lookup; time_unit : \"1ps\"; voltage_unit : \"1V\";\n\
         current_unit : \"1mA\"; pulling_resistance_unit : \"1kohm\";\n\
         leakage_power_unit : \"1pW\"; capacitive_load_unit (1, ff);\n\
         nom_process : 1; nom_voltage : 0.7; nom_temperature : 25;\n\
         input_threshold_pct_rise : 50; input_threshold_pct_fall : 50;\n\
         output_threshold_pct_rise : 50; output_threshold_pct_fall : 50;\n\
         slew_lower_threshold_pct_rise : 10; slew_upper_threshold_pct_rise : 90;\n\
         slew_lower_threshold_pct_fall : 10; slew_upper_threshold_pct_fall : 90;\n\
         wire_load (\"a_pin\") {{ capacitance : {WIRE_FF}; resistance : 0; area : 0; \
         slope : 1; fanout_length (1, 1); }}\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIBERTY: &str = r#"
library (l) {
  cell (INVx1) {
    area : 0.5;
    pin (Y) {
      direction : "output";
    }
    pin (A) {
      direction : "input";
    }
  }
  cell (BUFx1) {
    area : 0.7;
    pin (Y) {
      direction : "output";
    }
  }
  cell (DFFx1) {
    area : 2.5;
    pin (QN) {
      direction : "output";
    }
  }
}
"#;

    fn library() -> Library {
        let mut library = Library::default();
        library.add(LIBERTY);
        library
    }

    #[test]
    fn a_ram_is_no_less_than_a_macro_or_flops() {
        assert_eq!(ram_bits(256, 512), 256 * 512);
        assert_eq!(ram_bits(8, 128), 32 * 128);
        assert_eq!(ram_bits(64, 4), 1280);
        assert_eq!(ram_bits(4, 8), 9 * 32);
    }

    #[test]
    fn a_librarys_cells_have_areas_and_outputs() {
        let library = library();
        assert_eq!(library.0.len(), 3);
        let inv = &library.0["INVx1"];
        assert!((inv.area - 0.5).abs() < 1e-9);
        assert_eq!(inv.outputs, BTreeSet::from(["Y".to_owned()]));
    }

    /// A flip-flop, net 3 and its inverse, `q`, net 4, to `n` inverters.
    fn netlist(n: usize) -> Netlist {
        let mut sinks = String::new();
        for i in 0..n {
            write!(
                sinks,
                r#", "g{i}": {{"type": "INVx1", "connections": {{"A": [4], "Y": [{}]}}}}"#,
                10 + i
            )
            .unwrap();
        }
        let json = format!(
            r#"{{"modules": {{"t": {{
                "ports": {{"clk": {{"direction": "input", "bits": [2]}},
                          "d": {{"direction": "input", "bits": ["0", 5]}}}},
                "cells": {{
                    "ff": {{"type": "DFFx1", "connections": {{"CLK": [2], "D": [5], "QN": [3]}}}},
                    "i": {{"type": "INVx1", "connections": {{"A": [3], "Y": [4]}}}}{sinks}}},
                "netnames": {{"q": {{"hide_name": 0, "bits": [4]}},
                             "$1": {{"hide_name": 1, "bits": [3]}}}}}}}}}}"#
        );
        Netlist::new(&json, "t", &library(), "BUFx1").unwrap()
    }

    #[test]
    fn a_register_has_the_name_of_its_output_inverted() {
        let netlist = netlist(1);
        let c = (netlist.verilog.lines())
            .find_map(|l| l.strip_prefix("DFFx1 ")?.split(' ').next())
            .unwrap();
        assert_eq!(netlist.name(&format!("{c}/D")).as_deref(), Some("q[0]"));
        assert_eq!(netlist.name("p0").as_deref(), Some("d[1] (port)"));
        assert_eq!(netlist.name("p1"), None, "the clock is no port");
    }

    #[test]
    fn a_net_of_many_pins_goes_through_buffers() {
        assert_eq!(netlist(FAN).size.buffers, 0);
        assert_eq!(netlist(FAN + 1).size.buffers, 2);
        // 17 buffers, more than a net's pins, so 2 before them.
        let many = netlist(FAN * FAN + 1);
        assert_eq!(many.size.buffers, 17 + 2);
        for net in many.verilog.split(".A(").skip(1) {
            let net = format!(".A({})", net.split(')').next().unwrap());
            assert!(many.verilog.matches(&net).count() <= FAN, "{net}");
        }
        assert_eq!(many.size.gates, FAN * FAN + 2);
        assert_eq!(many.size.flops, 1);
    }
}
