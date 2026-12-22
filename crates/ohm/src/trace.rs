//! A path as the RTL has it: the operators between two registers, each with
//! its file and line.
//!
//! A mapped gate has no name of the RTL's, but the registers either side of
//! it do. So the path is found again between those in the design as Yosys has
//! it before it maps it, of adders and multiplexers. Of the routes there that
//! join the two, it is the deepest by a guess of each operator's depth, which
//! is likely, but not certain, to be the one that was timed.

use crate::netlist::{Bit, Cell, Module, RAM, module};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// The design before it is mapped.
pub(crate) struct Rtl {
    module: Module,
    /// What drives each net: a cell, a pin of it and a bit of that.
    drivers: HashMap<usize, (String, String, usize)>,
    /// Each net's name in the RTL, if it has one.
    names: HashMap<usize, String>,
}

/// The operators of a line of the RTL that a path goes through, one after
/// another.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct Step {
    /// Where, as `rtl/a.sv:12`; empty if Yosys made it.
    pub(crate) at: String,
    /// As `add, compare`.
    pub(crate) ops: String,
    /// The RTL there.
    pub(crate) text: String,
    /// The signal it comes to, if it has a name.
    pub(crate) signal: Option<String>,
}

/// Where a path begins.
enum Start {
    Net(usize),
    /// A read port of a memory: its registers are the memory's own until it
    /// is mapped.
    Read(String, usize),
    /// A word of a memory, which any of its read ports may read.
    Word(String),
}

const FLOPS: [&str; 9] = [
    "$dff", "$dffe", "$sdff", "$sdffe", "$sdffce", "$adff", "$adffe", "$aldff", "$dffsr",
];

impl Rtl {
    pub(crate) fn new(json: &str, top: &str) -> Result<Self> {
        let module = module(json, top)?;
        let mut drivers = HashMap::new();
        for (name, cell) in &module.cells {
            for (pin, bits) in &cell.connections {
                if cell.is_output(pin, None) {
                    for (i, net) in nets(bits) {
                        drivers.insert(net, (name.clone(), pin.clone(), i));
                    }
                }
            }
        }
        let mut names: HashMap<usize, String> = HashMap::new();
        for (name, of) in module.netnames.iter().filter(|(_, n)| n.hide_name == 0) {
            for (_, net) in nets(&of.bits) {
                let best = names.entry(net).or_insert_with(|| name.clone());
                if (name.len(), name) < (best.len(), best) {
                    best.clone_from(name);
                }
            }
        }
        Ok(Self {
            module,
            drivers,
            names,
        })
    }

    /// The operators from `from` to `to`, as `Netlist::name` has them, or
    /// none if no route joins them. `source` is a file's text, by its path.
    pub(crate) fn path(
        &self,
        from: &str,
        to: &str,
        source: &mut impl FnMut(&str) -> Option<String>,
    ) -> Vec<Step> {
        self.route(from, to)
            .map(|route| self.steps(&route, source))
            .unwrap_or_default()
    }

    /// The nets of the deepest route, from the first operator's output on.
    fn route(&self, from: &str, to: &str) -> Option<Vec<usize>> {
        let start = self.start(from)?;
        (self.route_from(&start, to)).or_else(|| match start {
            // Yosys may number the ports again as it maps the memory.
            Start::Read(ram, _) => self.route_from(&Start::Word(ram), to),
            Start::Net(_) | Start::Word(_) => None,
        })
    }

    fn route_from(&self, start: &Start, to: &str) -> Option<Vec<usize>> {
        let ends = self.ends(to);
        // Each net after those it depends on; a loop, which is of bits taken
        // to depend on more than they do, is cut where it closes.
        let (mut order, mut seen) = (Vec::new(), HashSet::new());
        let mut stack: Vec<_> = ends.iter().map(|&n| (n, false)).collect();
        while let Some((net, done)) = stack.pop() {
            if done {
                order.push(net);
            } else if seen.insert(net) {
                stack.push((net, true));
                stack.extend(self.inputs(net).into_iter().map(|n| (n, false)));
            }
        }
        // The deepest route to each net from the start: its depth, and the
        // net before it.
        let mut best: HashMap<usize, (f64, Option<usize>)> = HashMap::new();
        for net in order {
            if matches!(start, Start::Net(n) if *n == net) {
                best.insert(net, (0.0, None));
                continue;
            }
            let Some((name, pin, bit)) = self.drivers.get(&net) else {
                continue;
            };
            let cell = &self.module.cells[name];
            let begins = pin == "RD_DATA"
                && match start {
                    Start::Read(ram, port) => ram == name && *port == port_of(cell, *bit),
                    Start::Word(ram) => ram == name,
                    Start::Net(_) => false,
                };
            let before = if begins {
                Some((0.0, None))
            } else {
                (self.inputs(net).into_iter())
                    .filter_map(|n| Some((best.get(&n)?.0, Some(n))))
                    .max_by(|a, b| a.0.total_cmp(&b.0))
            };
            if let Some((depth, before)) = before {
                best.insert(net, (depth + depth_of(cell), before));
            }
        }
        let mut net = (ends.iter().copied())
            .filter(|n| best.contains_key(n))
            .max_by(|a, b| best[a].0.total_cmp(&best[b].0))?;
        let mut route = vec![net];
        while let Some(before) = best[&net].1 {
            route.push(before);
            net = before;
        }
        if matches!(start, Start::Net(_)) {
            route.pop();
        }
        route.reverse();
        Some(route)
    }

    fn steps(&self, route: &[usize], source: &mut impl FnMut(&str) -> Option<String>) -> Vec<Step> {
        let mut steps: Vec<(Step, Option<Span>)> = Vec::new();
        for net in route {
            let Some((name, ..)) = self.drivers.get(net) else {
                continue;
            };
            let cell = &self.module.cells[name];
            let span = (cell.attributes.get("src"))
                .and_then(serde_json::Value::as_str)
                .and_then(Span::parse);
            let op = op(cell);
            let signal = self.names.get(net).cloned();
            match (steps.last_mut(), span) {
                // Yosys's own, such as a tree it made of an operator.
                (Some((last, _)), None) => {
                    last.add(&op);
                    last.signal = signal.or_else(|| last.signal.take());
                }
                (Some((last, Some(of))), Some(span))
                    if (&of.file, of.line) == (&span.file, span.line) =>
                {
                    last.add(&op);
                    last.signal = signal.or_else(|| last.signal.take());
                    of.join(&span);
                }
                (_, span) => steps.push((
                    Step {
                        at: (span.as_ref())
                            .map_or_else(String::new, |s| format!("{}:{}", s.file, s.line)),
                        ops: op,
                        text: String::new(),
                        signal,
                    },
                    span,
                )),
            }
        }
        (steps.into_iter())
            .map(|(mut step, span)| {
                step.text = span
                    .and_then(|s| s.text(&source(&s.file)?))
                    .unwrap_or_default();
                step
            })
            .collect()
    }

    fn start(&self, name: &str) -> Option<Start> {
        if let Some((ram, pin)) = name.split_once(" (RAM) ") {
            let (_, bit) = split_bit(pin)?;
            let port = port_of(self.module.cells.get(ram)?, bit);
            return Some(Start::Read(ram.to_owned(), port));
        }
        if let Some((ram, port)) = self.read_port(name) {
            return Some(Start::Read(ram.to_owned(), port));
        }
        if let Some((ram, _)) = self.word(name) {
            return Some(Start::Word(ram.to_owned()));
        }
        self.pin(name).map(Start::Net)
    }

    /// The memory and read port that `name` is a register of, as
    /// `$\\m$rdreg[0]$q[3]`: Yosys makes those as it maps the memory.
    fn read_port(&self, name: &str) -> Option<(&str, usize)> {
        let (memory, port) = name.split_once("$rdreg[")?;
        let ram = self.memory(memory.trim_start_matches(['$', '\\']))?;
        Some((ram, port.split(']').next()?.parse().ok()?))
    }

    /// The memory that `name`, as `m[8][3]`, is of, and which bit of a word.
    fn word(&self, name: &str) -> Option<(&str, usize)> {
        let (word, bit) = split_bit(name)?;
        Some((self.memory(split_bit(word)?.0)?, bit))
    }

    fn memory(&self, name: &str) -> Option<&str> {
        (self.module.cells.iter())
            .find(|(n, c)| c.kind == RAM && n.trim_start_matches('\\') == name)
            .map(|(n, _)| n.as_str())
    }

    /// The nets that a memory's port takes, `pins` of it: all of each's bits
    /// for the port, or with `bit` one of a word's.
    fn port(
        &self,
        ram: &str,
        port: usize,
        pins: &[(&str, &str)],
        bit: Option<usize>,
    ) -> Vec<usize> {
        let ram = &self.module.cells[ram];
        let mut found = Vec::new();
        for (pin, width) in pins {
            let width = if width.is_empty() {
                1
            } else {
                ram.parameter(width) as usize
            };
            let bits = ram.connections.get(*pin).into_iter().flatten();
            let of = bits.skip(port * width).take(width).enumerate();
            let whole = bit.is_none() || *pin == "WR_ADDR";
            found.extend(
                of.filter(|(i, _)| whole || Some(*i) == bit)
                    .filter_map(|(_, b)| b.net()),
            );
        }
        found
    }

    /// The nets that end at `name`: a flip-flop's data, enable and reset, for
    /// all of them become logic before its data.
    fn ends(&self, name: &str) -> Vec<usize> {
        let register = !name.contains(" (");
        if let Some((ram, port)) = self.read_port(name) {
            let pins = [("RD_ADDR", "ABITS"), ("RD_EN", ""), ("RD_SRST", "")];
            return self.port(ram, port, &pins, None);
        }
        if let Some((ram, bit)) = self.word(name).filter(|_| self.pin(name).is_none()) {
            let ports = self.module.cells[ram].parameter("WR_PORTS") as usize;
            let pins = [
                ("WR_DATA", "WIDTH"),
                ("WR_EN", "WIDTH"),
                ("WR_ADDR", "ABITS"),
            ];
            return (0..ports)
                .flat_map(|port| self.port(ram, port, &pins, Some(bit)))
                .collect();
        }
        let Some(net) = self.pin(name) else {
            return Vec::new();
        };
        if !register {
            return vec![net];
        }
        let Some((cell, _, bit)) = self.drivers.get(&net) else {
            return Vec::new();
        };
        let cell = &self.module.cells[cell];
        if !FLOPS.contains(&cell.kind.as_str()) {
            return Vec::new();
        }
        let mut ends: Vec<_> = (cell.connections.get("D").and_then(|d| d.get(*bit)))
            .and_then(Bit::net)
            .into_iter()
            .collect();
        for pin in ["EN", "SRST"] {
            ends.extend((cell.connections.get(pin).into_iter()).flat_map(|b| nets(b).map(|n| n.1)));
        }
        ends
    }

    /// The net of a port's, a cell's pin or a signal's bit.
    fn pin(&self, name: &str) -> Option<usize> {
        let bits = |name: &str, of: &dyn Fn(&str) -> Option<Vec<Bit>>| {
            let (name, bit) = split_bit(name)?;
            of(name)?.get(bit)?.net()
        };
        if let Some(port) = name.strip_suffix(" (port)") {
            return bits(port, &|n| Some(self.module.ports.get(n)?.bits.clone()));
        }
        if let Some((cell, pin)) =
            (name.split_once(" (RAM) ")).or_else(|| name.split_once(" (block) "))
        {
            let cell = self.module.cells.get(cell)?;
            return bits(pin, &|n| cell.connections.get(n).cloned());
        }
        bits(name, &|n| Some(self.module.netnames.get(n)?.bits.clone()))
    }

    /// The nets `net` depends on within a cycle.
    fn inputs(&self, net: usize) -> Vec<usize> {
        let Some((name, pin, bit)) = self.drivers.get(&net) else {
            return Vec::new();
        };
        let cell = &self.module.cells[name];
        let kind = cell.kind.as_str();
        if FLOPS.contains(&kind) || !kind.starts_with('$') {
            return Vec::new();
        }
        let connections = &cell.connections;
        if kind == RAM {
            let port = port_of(cell, *bit);
            let clocked = cell.bit("RD_CLK_ENABLE", port);
            let width = cell.parameter("ABITS") as usize;
            return (connections.get("RD_ADDR").into_iter().flatten())
                .skip(port * width)
                .take(if clocked { 0 } else { width })
                .filter_map(Bit::net)
                .collect();
        }
        let width = connections.get(pin).map_or(1, Vec::len);
        let mut inputs = Vec::new();
        for (of, bits) in connections.iter().filter(|(p, _)| !cell.is_output(p, None)) {
            let data = of == "A" || of == "B";
            let all = nets(bits);
            match kind {
                "$and" | "$or" | "$xor" | "$xnor" | "$not" | "$pos" | "$mux" | "$bwmux"
                    if of != "S" || kind == "$bwmux" =>
                {
                    inputs.extend(all.filter(|(i, _)| i == bit).map(|n| n.1));
                }
                "$pmux" if data => {
                    inputs.extend(all.filter(|(i, _)| i % width == *bit).map(|n| n.1));
                }
                "$alu" if data => inputs.extend(all.filter(|(i, _)| i <= bit).map(|n| n.1)),
                _ => inputs.extend(all.map(|n| n.1)),
            }
        }
        inputs
    }
}

fn nets(bits: &[Bit]) -> impl Iterator<Item = (usize, usize)> + '_ {
    (bits.iter().enumerate()).filter_map(|(i, b)| Some((i, b.net()?)))
}

/// `a[3]` as `a` and 3.
fn split_bit(name: &str) -> Option<(&str, usize)> {
    let (name, bit) = name.strip_suffix(']')?.rsplit_once('[')?;
    Some((name, bit.parse().ok()?))
}

/// The read port of a RAM that bit `bit` of its `RD_DATA` is of.
fn port_of(ram: &Cell, bit: usize) -> usize {
    bit / (ram.parameter("WIDTH") as usize).max(1)
}

/// About how many gates deep a cell is.
fn depth_of(cell: &Cell) -> f64 {
    let width = |pin| cell.connections.get(pin).map_or(1, Vec::len);
    let log = |n: usize| f64::from(n.max(2).next_power_of_two().ilog2());
    match cell.kind.as_str() {
        "$mux" | "$bwmux" | "$and" | "$or" => 1.0,
        "$not" => 0.3,
        "$logic_not" if width("A") == 1 => 0.3,
        "$alu" | "$macc_v2" | "$macc" | "$lt" | "$le" | "$gt" | "$ge" | "$add" | "$sub" => {
            2.0 + log(width("Y"))
        }
        "$eq" | "$ne" => 1.0 + log(width("A")) / 2.0,
        "$pmux" => 1.0 + log(width("S")) / 2.0,
        "$shl" | "$shr" | "$sshl" | "$sshr" | "$shift" | "$shiftx" => log(width("A")),
        RAM => log(cell.parameter("SIZE") as usize),
        _ => (log(width("A")) / 2.0).max(1.0),
    }
}

fn op(cell: &Cell) -> String {
    let width = |pin| cell.connections.get(pin).map_or(1, Vec::len);
    match cell.kind.as_str() {
        RAM => format!("read of {}", cell.parameter("SIZE")),
        "$alu" | "$macc_v2" | "$macc" | "$add" | "$sub" => format!("add {}b", width("Y")),
        "$lt" | "$le" | "$gt" | "$ge" | "$eq" | "$ne" => format!("compare {}b", width("A")),
        "$mux" | "$bwmux" => "mux".into(),
        "$pmux" => format!("mux of {}", width("S") + 1),
        "$shl" | "$shr" | "$sshl" | "$sshr" | "$shift" | "$shiftx" => {
            format!("shift {}b", width("A"))
        }
        "$reduce_and" | "$reduce_or" | "$reduce_bool" | "$reduce_xor" if width("A") > 2 => {
            format!("{} of {}", kind_of(cell), width("A"))
        }
        "$logic_not" if width("A") > 2 => format!("zero {}b", width("A")),
        _ => kind_of(cell).to_owned(),
    }
}

fn kind_of(cell: &Cell) -> &str {
    let kind = cell.kind.trim_start_matches('$');
    let kind = kind.strip_prefix("logic_").unwrap_or(kind);
    match kind.strip_prefix("reduce_").unwrap_or(kind) {
        "bool" => "or",
        kind => kind,
    }
}

impl Step {
    fn add(&mut self, op: &str) {
        if self.ops.rsplit(", ").next() != Some(op) {
            self.ops.push_str(", ");
            self.ops.push_str(op);
        }
    }
}

/// Where Yosys says a cell is: `a.sv:12.3-12.9`.
#[derive(Debug, PartialEq, Eq)]
struct Span {
    file: String,
    line: usize,
    /// Its first and last columns, if it ends on its line.
    columns: Option<(usize, usize)>,
}

impl Span {
    fn parse(src: &str) -> Option<Self> {
        let (file, at) = src.split('|').next()?.rsplit_once(':')?;
        let place = |s: &str| {
            let (line, column) = s.split_once('.')?;
            Some((line.parse().ok()?, column.parse().ok()?))
        };
        let (from, to) = at.split_once('-').unwrap_or((at, ""));
        let (line, first): (usize, usize) = place(from)?;
        Some(Self {
            file: file.to_owned(),
            line,
            columns: place(to)
                .filter(|(l, _)| *l == line)
                .map(|(_, last)| (first, last)),
        })
    }

    fn join(&mut self, other: &Self) {
        self.columns = (self.columns.zip(other.columns))
            .map(|(a, b): ((usize, usize), _)| (a.0.min(b.0), a.1.max(b.1)));
    }

    /// The RTL there, or its line if it goes on past that.
    fn text(&self, source: &str) -> Option<String> {
        let line = source.lines().nth(self.line.checked_sub(1)?)?;
        let text = (self.columns)
            .and_then(|(a, b)| line.get(a.checked_sub(1)?..b.checked_sub(1)?))
            .unwrap_or(line);
        Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `q <= (a_q + 1 == b) ? m[p_q] : q`, of 2 bits.
    const DESIGN: &str = r#"{"modules": {"t": {
        "ports": {"b": {"direction": "input", "bits": [20, 21]}},
        "cells": {
            "a": {"type": "$dff", "port_directions": {"D": "input", "Q": "output"},
                  "connections": {"D": [90, 91], "Q": [1, 2]}},
            "add": {"type": "$alu", "attributes": {"src": "t.sv:2.11-2.16"},
                    "port_directions": {"A": "input", "Y": "output"},
                    "connections": {"A": [1, 2], "Y": [3, 4]}},
            "eq": {"type": "$eq", "attributes": {"src": "t.sv:2.10-2.22"},
                   "port_directions": {"A": "input", "B": "input", "Y": "output"},
                   "connections": {"A": [3, 4], "B": [20, 21], "Y": [5]}},
            "m": {"type": "$mem_v2", "attributes": {"src": "t.sv:1.3"},
                  "parameters": {"WIDTH": "10", "SIZE": "100", "ABITS": "10", "RD_CLK_ENABLE": "0",
                                 "WR_PORTS": "1"},
                  "port_directions": {"RD_ADDR": "input", "RD_DATA": "output",
                                      "WR_ADDR": "input", "WR_DATA": "input", "WR_EN": "input"},
                  "connections": {"RD_ADDR": [30, 31], "RD_DATA": [6, 7],
                                  "WR_ADDR": [5, 5], "WR_DATA": [8, 9], "WR_EN": ["1", "1"]}},
            "q": {"type": "$dffe",
                  "port_directions": {"D": "input", "EN": "input", "Q": "output"},
                  "connections": {"D": [6, 7], "EN": [5], "Q": [8, 9]}}},
        "netnames": {"a_q": {"bits": [1, 2]}, "same": {"bits": [5]}, "q": {"bits": [8, 9]},
                     "$x": {"hide_name": 1, "bits": [3, 4]}}}}}"#;
    const SOURCE: &str = "  logic [1:0] m[4];\n  if (   (a_q + 1) == b) q <= m[p_q];\n";

    fn path(from: &str, to: &str) -> Vec<Step> {
        let rtl = Rtl::new(DESIGN, "t").unwrap();
        rtl.path(from, to, &mut |file| {
            (file == "t.sv").then(|| SOURCE.to_owned())
        })
    }

    #[test]
    fn a_path_is_the_operators_of_each_line() {
        let step = Step {
            at: "t.sv:2".into(),
            ops: "add 2b, compare 2b".into(),
            text: "(a_q + 1) ==".into(),
            signal: Some("same".into()),
        };
        // By the enable, which each bit of the register has.
        assert_eq!(path("a_q[0]", "q[1]"), [step]);
    }

    #[test]
    fn a_memorys_read_register_begins_a_path_at_its_port() {
        let steps = path("$\\m$rdreg[0]$q[1]", "q[0]");
        assert_eq!(steps.len(), 1);
        assert_eq!((&*steps[0].at, &*steps[0].ops), ("t.sv:1", "read of 4"));
        assert_eq!(steps[0].text, "logic [1:0] m[4];");
    }

    #[test]
    fn a_word_of_a_memory_begins_and_ends_paths() {
        assert_eq!(path("m[3][1]", "q[1]")[0].ops, "read of 4");
        // Its write's address is what the comparison comes to.
        assert_eq!(path("a_q[0]", "m[3][1]")[0].ops, "add 2b, compare 2b");
    }

    #[test]
    fn registers_nothing_joins_have_no_path() {
        assert!(path("q[0]", "q[1]").is_empty());
        assert!(path("no[0]", "q[1]").is_empty());
        assert!(path("a_q[0]", "no[1]").is_empty());
    }
}
