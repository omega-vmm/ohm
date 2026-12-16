//! A core's ports: the groups of `pcie_core.svh` it declares, checked
//! against its manifest, and the `pcie_sim::rtl::Core` that drives them.

use crate::manifest::Manifest;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use verilate::{Model, Port};

/// The ports a core may declare outside the groups, besides `clk`.
const SINGLES: [&str; 4] = ["rst_n", "fn_active", "cfg_msix_table_size", "busy"];

/// How a group of `pcie_core.svh` meets `pcie_sim::rtl`: port `<prefix>x`
/// is `<path>x` of `CoreIn`, or, an output, of `CoreOut`. The AXI groups'
/// bursts are all INCR.
struct Bus {
    prefix: &'static str,
    path: &'static str,
}

const fn bus(group: &str) -> Option<Bus> {
    let (prefix, path) = match group.as_bytes() {
        b"PCIE_BAR0" => ("s_axil_", "links[0].bar0."),
        b"PCIE_BAR2" => ("s_axi_", "links[0].bar2."),
        b"PCIE_DMA" => ("m_axi_", "links[0].dma."),
        b"PCIE_CFG_EXT" => ("cfg_ext_", "links[0].cfg.ext_"),
        b"PCIE_ETH" => ("eth_", "eth."),
        _ => return None,
    };
    Some(Bus { prefix, path })
}

/// Each group `pcie_core.svh` defines, and its ports.
pub(crate) fn groups(svh: &str) -> BTreeMap<String, Vec<String>> {
    let mut groups = BTreeMap::new();
    let mut lines = svh.lines();
    while let Some(line) = lines.next() {
        let Some(name) = line.strip_prefix("`define ") else {
            continue;
        };
        let name = name.trim_end_matches('\\').trim().to_owned();
        let mut ports = Vec::new();
        for line in lines.by_ref() {
            let decl = line.trim_end_matches('\\').trim().trim_end_matches(',');
            if let Some(port) = decl.split_whitespace().last() {
                ports.push(port.to_owned());
            }
            if !line.ends_with('\\') {
                break;
            }
        }
        groups.insert(name, ports);
    }
    groups
}

/// The groups `model` has, or why its ports are not a core's for
/// `manifest`, with `caps` of its own in configuration space.
fn present<'a>(
    model: &Model,
    groups: &'a BTreeMap<String, Vec<String>>,
    manifest: &Manifest,
    caps: bool,
) -> Result<Vec<&'a str>, String> {
    let mut errors = Vec::new();
    for p in &model.ports {
        let known = p.name == "clk" || SINGLES.contains(&p.name.as_str());
        if !known && !groups.values().any(|g| g.contains(&p.name)) {
            errors.push(format!("port {} is not one a core has", p.name));
        }
    }
    for clock in ["clk", "rst_n"] {
        if model.port(clock).is_none() {
            errors.push(format!("the core has no {clock}"));
        }
    }
    let mut present = Vec::new();
    for (name, ports) in groups {
        let missing: Vec<_> = ports.iter().filter(|p| model.port(p).is_none()).collect();
        if missing.len() == ports.len() {
            continue;
        }
        if !missing.is_empty() {
            let missing: Vec<_> = missing.iter().map(|p| p.as_str()).collect();
            errors.push(format!("{name} lacks {}", missing.join(", ")));
        }
        present.push(name.as_str());
    }
    let pcie = &manifest.pcie;
    for (group, needed, given, not_given) in [
        ("PCIE_BAR0", true, "every chip has bar0", ""),
        (
            "PCIE_BAR2",
            pcie.bar2 != 0,
            "chip.toml gives bar2",
            "chip.toml has no bar2",
        ),
        (
            "PCIE_MSIX",
            pcie.msix_vectors() != 0,
            "chip.toml gives msix",
            "chip.toml has no msix",
        ),
        (
            "PCIE_ETH",
            manifest.ethernet,
            "chip.toml has ethernet",
            "chip.toml has no ethernet",
        ),
    ] {
        match (needed, present.contains(&group)) {
            (true, false) => errors.push(format!("{given}, but the core has no {group}")),
            (false, true) => errors.push(format!("the core has {group}, but {not_given}")),
            _ => {}
        }
    }
    if caps && !present.contains(&"PCIE_CFG_EXT") {
        errors.push("regs.rdl gives capabilities, but the core has no PCIE_CFG_EXT".into());
    }
    if errors.is_empty() {
        Ok(present)
    } else {
        Err(errors.join("\n"))
    }
}

/// The core's `cycle`: statements that drive its inputs from `input`,
/// fields of `output` set from its outputs, and those `CoreOut` gives a
/// value of its own.
#[derive(Default)]
struct Cycle {
    drive: String,
    sample: String,
    fields: String,
}

impl Cycle {
    fn connect(&mut self, bus: &Bus, port: &Port) {
        const LANES: &str = "::pcie_sim::rtl::Lanes";
        let name = &port.name;
        let field = name.strip_prefix(bus.prefix).unwrap_or(name);
        let path = format!("{}{field}", bus.path);
        let beat = bus.prefix.contains("axi") && matches!(field, "wdata" | "rdata");
        let wire = |v: String| {
            if port.width() == 1 {
                v
            } else {
                format!("::pcie_sim::rtl::wire({v})")
            }
        };
        let line = match (port.input, beat) {
            _ if matches!(field, "awburst" | "arburst") => {
                if port.input {
                    writeln!(self.drive, "self.{name} = 1;").unwrap();
                }
                return;
            }
            (true, true) => format!("{LANES}::set(&mut self.{name}, &input.{path});"),
            (true, false) => format!("self.{name} = {};", wire(format!("input.{path}"))),
            (false, true) => format!("output.{path} = {LANES}::get(&self.{name});"),
            (false, false) => format!("output.{path} = {};", wire(format!("self.{name}"))),
        };
        let lines = if port.input {
            &mut self.drive
        } else {
            &mut self.sample
        };
        writeln!(lines, "{line}").unwrap();
    }

    fn new(model: &Model, groups: &BTreeMap<String, Vec<String>>, present: &[&str]) -> Self {
        let mut cycle = Self {
            drive: "self.rst_n = input.links[0].rst_n;\n".into(),
            ..Self::default()
        };
        for &name in present {
            let Some(bus) = bus(name) else {
                debug_assert_eq!(name, "PCIE_MSIX");
                cycle.sample += "output.links[0].irq = self.irq_valid.then_some((self.irq_fn, self.irq_vector));\n";
                continue;
            };
            for port in groups[name].iter().filter_map(|p| model.port(p)) {
                cycle.connect(&bus, port);
            }
            if name == "PCIE_BAR0" {
                cycle.sample += "output.links[0].bar0.rlast = true;\n";
            }
        }
        if model.port("fn_active").is_some() {
            cycle.drive += "self.fn_active = input.links[0].fn_active;\n";
        }
        if model.port("cfg_msix_table_size").is_some() {
            cycle.sample += "output.links[0].cfg.msix_table_size = self.cfg_msix_table_size;\n";
        }
        if model.port("busy").is_some() {
            cycle.fields += "busy: self.busy,\n";
        }
        cycle
    }
}

/// `impl pcie_sim::rtl::Core` for the model of type `ty`, given the groups
/// `pcie_core.svh` defines.
pub(crate) fn implement(
    model: &Model,
    ty: &str,
    svh: &str,
    manifest: &Manifest,
    caps: bool,
) -> Result<String, String> {
    let groups = groups(svh);
    let present = present(model, &groups, manifest, caps)?;
    let Cycle {
        drive,
        sample,
        fields,
    } = Cycle::new(model, &groups, &present);
    let width = ["s_axi_wdata", "m_axi_wdata"]
        .iter()
        .find_map(|p| model.port(p))
        .map_or_else(
            || "16".to_owned(),
            |p| format!("::pcie_sim::rtl::lanes(&self.{})", p.name),
        );
    let eth = model.port("eth_tx_valid").is_some();
    let output = if fields.is_empty() {
        "::pcie_sim::rtl::CoreOut::default()".to_owned()
    } else {
        format!("::pcie_sim::rtl::CoreOut {{\n{fields}..::pcie_sim::rtl::CoreOut::default()\n}}")
    };
    let mutable = if sample.is_empty() { "" } else { "mut " };
    Ok(format!(
        "impl ::pcie_sim::rtl::Core for {ty} {{
const IDENTITY: ::pcie_sim::Identity = super::IDENTITY;
const ETH: bool = {eth};

fn new(trace: Option<&::std::path::Path>, plusargs: &[&str]) -> Self {{
Self::new(trace, plusargs)
}}

fn width(&self) -> usize {{
{width}
}}

fn cycle(&mut self, input: &::pcie_sim::rtl::CoreIn) -> ::pcie_sim::rtl::CoreOut {{
{drive}self.eval();
let {mutable}output = {output};
{sample}self.tick();
output
}}

fn flush_trace(&mut self) {{
Self::flush_trace(self);
}}
}}
"
    ))
}
