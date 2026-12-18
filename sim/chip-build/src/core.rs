//! A core's ports: the groups of `pcie_core.svh` it declares on each link,
//! checked against its manifest, and the `pcie_sim::rtl::Core` that drives
//! them.

use crate::manifest::{Manifest, Pcie};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use verilate::{Model, Port};

/// The ports a core may declare on each link outside the groups.
const SINGLES: [&str; 3] = ["rst_n", "fn_active", "cfg_msix_table_size"];

/// The chip's own ports outside the groups.
const CHIP_SINGLES: [&str; 2] = ["clk", "busy"];

/// A group of `pcie_core.svh`: its ports, and whether each link has it,
/// under its name, or the chip once.
pub(crate) struct Group {
    pub ports: Vec<String>,
    pub per_link: bool,
}

/// How a group meets `pcie_sim::rtl`: port `<prefix>x` is `<path>x` of the
/// link's `CoreLinkIn` (or, of a chip's group, `CoreIn`), or, an output, of
/// its `CoreLinkOut` (`CoreOut`). The AXI groups' bursts are all INCR.
struct Bus {
    prefix: &'static str,
    path: &'static str,
}

const fn bus(group: &str) -> Option<Bus> {
    let (prefix, path) = match group.as_bytes() {
        b"PCIE_BAR0" => ("s_axil_", "bar0."),
        b"PCIE_BAR2" => ("s_axi_", "bar2."),
        b"PCIE_DMA" => ("m_axi_", "dma."),
        b"PCIE_CFG_EXT" => ("cfg_ext_", "cfg.ext_"),
        b"PCIE_ETH" => ("eth_", "eth."),
        _ => return None,
    };
    Some(Bus { prefix, path })
}

/// A link of the core: its index, the prefix of its ports, and what it
/// presents.
struct Link<'a> {
    index: usize,
    prefix: String,
    pcie: &'a Pcie,
}

fn links(manifest: &Manifest) -> Vec<Link<'_>> {
    let mut links = vec![Link {
        index: 0,
        prefix: String::new(),
        pcie: &manifest.pcie,
    }];
    for (i, (name, link)) in manifest.link.iter().enumerate() {
        links.push(Link {
            index: i + 1,
            prefix: format!("{name}_"),
            pcie: &link.pcie,
        });
    }
    links
}

/// Each group `pcie_core.svh` defines, by name: `PCIE_BAR0` for
/// `PCIE_BAR0_OF(p, ...)`, its ports without `p`.
pub(crate) fn groups(svh: &str) -> BTreeMap<String, Group> {
    let mut groups = BTreeMap::new();
    let mut lines = svh.lines();
    while let Some(line) = lines.next() {
        let Some(head) = line.strip_prefix("`define ") else {
            continue;
        };
        if !head.ends_with('\\') {
            continue;
        }
        let head = head.trim_end_matches('\\').trim();
        let (name, per_link) = match head.split_once('(') {
            Some((name, _)) => (name.strip_suffix("_OF").unwrap_or(name), true),
            None => (head, false),
        };
        let mut ports = Vec::new();
        for line in lines.by_ref() {
            let decl = line.trim_end_matches('\\').trim().trim_end_matches(',');
            if let Some(port) = decl.split_whitespace().last() {
                ports.push(port.trim_start_matches("p``").to_owned());
            }
            if !line.ends_with('\\') {
                break;
            }
        }
        groups.insert(name.to_owned(), Group { ports, per_link });
    }
    groups
}

/// Why `name` may not name a link: one of its ports would read as another
/// of the chip's.
pub(crate) fn check_link_name(name: &str, groups: &BTreeMap<String, Group>) -> Result<(), String> {
    let valid = name.starts_with(|c: char| c.is_ascii_lowercase())
        && (name.chars()).all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    if !valid {
        return Err(format!(
            "link {name}: a link's name is lower case letters and digits"
        ));
    }
    let prefix = format!("{name}_");
    let ports = (groups.values().flat_map(|g| &g.ports))
        .map(String::as_str)
        .chain(SINGLES)
        .chain(CHIP_SINGLES);
    for port in ports {
        if port.starts_with(&prefix) {
            return Err(format!("link {name}: its ports would read as {port}'s"));
        }
    }
    Ok(())
}

/// The groups `model` has on each link, and whether it has `PCIE_ETH`; or
/// why its ports are not a core's for `manifest`, with `caps` of its own in
/// link 0's configuration space.
fn present<'a>(
    model: &Model,
    groups: &'a BTreeMap<String, Group>,
    manifest: &Manifest,
    caps: bool,
) -> Result<Vec<Vec<&'a str>>, String> {
    let links = links(manifest);
    let mut errors = Vec::new();
    for p in &model.ports {
        let name = p.name.as_str();
        let chip = CHIP_SINGLES.contains(&name)
            || (groups.values()).any(|g| !g.per_link && g.ports.iter().any(|q| q == name));
        let on_link = links.iter().any(|l| {
            name.strip_prefix(&l.prefix).is_some_and(|n| {
                SINGLES.contains(&n)
                    || (groups.values()).any(|g| g.per_link && g.ports.iter().any(|q| q == n))
            })
        });
        if !chip && !on_link {
            errors.push(format!("port {name} is not one a core has"));
        }
    }
    if model.port("clk").is_none() {
        errors.push("the core has no clk".into());
    }
    let mut present = Vec::new();
    for link in &links {
        let p = &link.prefix;
        if model.port(&format!("{p}rst_n")).is_none() {
            errors.push(format!("the core has no {p}rst_n"));
        }
        let mut has = Vec::new();
        for (name, group) in groups {
            let on = |port: &String| {
                let port = if group.per_link {
                    format!("{p}{port}")
                } else {
                    port.clone()
                };
                model.port(&port).is_some()
            };
            if !group.per_link && link.index != 0 {
                continue;
            }
            let missing: Vec<_> = group.ports.iter().filter(|&q| !on(q)).collect();
            if missing.len() == group.ports.len() {
                continue;
            }
            if !missing.is_empty() {
                let missing: Vec<_> = missing.iter().map(|q| format!("{p}{q}")).collect();
                errors.push(format!("{name} lacks {}", missing.join(", ")));
            }
            has.push(name.as_str());
        }
        let pcie = link.pcie;
        let at = if p.is_empty() {
            String::new()
        } else {
            format!(" of link {}", p.trim_end_matches('_'))
        };
        let mut needs = vec![
            ("PCIE_BAR0", true, "every link has bar0", ""),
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
        ];
        if link.index == 0 {
            needs.push((
                "PCIE_ETH",
                manifest.ethernet,
                "chip.toml has ethernet",
                "chip.toml has no ethernet",
            ));
        }
        for (group, needed, given, not_given) in needs {
            match (needed, has.contains(&group)) {
                (true, false) => errors.push(format!("{given}, but the core has no {group}{at}")),
                (false, true) => errors.push(format!("the core has {group}{at}, but {not_given}")),
                _ => {}
            }
        }
        if link.index == 0 && caps && !has.contains(&"PCIE_CFG_EXT") {
            errors.push("regs.rdl gives capabilities, but the core has no PCIE_CFG_EXT".into());
        }
        present.push(has);
    }
    if errors.is_empty() {
        Ok(present)
    } else {
        Err(errors.join("\n"))
    }
}

/// The core's `cycle`: statements that drive its inputs from `input`, and
/// that set `output` from its outputs.
#[derive(Default)]
struct Cycle {
    drive: String,
    sample: String,
}

impl Cycle {
    /// Connects `port` of `bus`, at `at` of `input` and `output`.
    fn connect(&mut self, bus: &Bus, at: &str, port: &Port, field: &str) {
        const LANES: &str = "::pcie_sim::rtl::Lanes";
        let name = &port.name;
        let field = field.strip_prefix(bus.prefix).unwrap_or(field);
        let path = format!("{at}{}{field}", bus.path);
        let beat = (bus.prefix.contains("axi") && matches!(field, "wdata" | "rdata"))
            || (bus.prefix == "eth_" && matches!(field, "rx_data" | "tx_data"));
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

    fn new(
        model: &Model,
        groups: &BTreeMap<String, Group>,
        manifest: &Manifest,
        present: &[Vec<&str>],
    ) -> Self {
        let mut cycle = Self::default();
        for (link, has) in links(manifest).iter().zip(present) {
            let (p, at) = (&link.prefix, format!("links[{}].", link.index));
            writeln!(cycle.drive, "self.{p}rst_n = input.{at}rst_n;").unwrap();
            for &name in has {
                let per_link = groups[name].per_link;
                let Some(bus) = bus(name) else {
                    debug_assert_eq!(name, "PCIE_MSIX");
                    writeln!(
                        cycle.sample,
                        "output.{at}irq = self.{p}irq_valid.then_some((self.{p}irq_fn, self.{p}irq_vector));"
                    )
                    .unwrap();
                    continue;
                };
                for field in &groups[name].ports {
                    let port = if per_link {
                        format!("{p}{field}")
                    } else {
                        field.clone()
                    };
                    let path = if per_link { at.as_str() } else { "" };
                    if let Some(port) = model.port(&port) {
                        cycle.connect(&bus, path, port, field);
                    }
                }
                if name == "PCIE_BAR0" {
                    writeln!(cycle.sample, "output.{at}bar0.rlast = true;").unwrap();
                }
            }
            if model.port(&format!("{p}fn_active")).is_some() {
                writeln!(cycle.drive, "self.{p}fn_active = input.{at}fn_active;").unwrap();
            }
            if model.port(&format!("{p}cfg_msix_table_size")).is_some() {
                writeln!(
                    cycle.sample,
                    "output.{at}cfg.msix_table_size = \
                     ::pcie_sim::chip::msix_table_sizes(self.{p}cfg_msix_table_size);"
                )
                .unwrap();
            }
        }
        if model.port("busy").is_some() {
            cycle.sample += "output.busy = self.busy;\n";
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
    let Cycle { drive, sample } = Cycle::new(model, &groups, manifest, &present);
    let width = links(manifest)
        .iter()
        .flat_map(|l| ["s_axi_wdata", "m_axi_wdata"].map(|p| format!("{}{p}", l.prefix)))
        .find_map(|p| model.port(&p))
        .map_or_else(
            || "16".to_owned(),
            |p| format!("::pcie_sim::rtl::lanes(&self.{})", p.name),
        );
    let eth = model.port("eth_tx_valid").is_some();
    let links = if manifest.link.is_empty() {
        String::new()
    } else {
        let names: Vec<_> = std::iter::once("&[super::IDENTITY]".to_owned())
            .chain(
                manifest
                    .link
                    .keys()
                    .map(|n| format!("&[super::{n}::IDENTITY]")),
            )
            .collect();
        format!(
            "const LINKS: &'static [&'static [::pcie_sim::Identity]] = &[{}];\n",
            names.join(", ")
        )
    };
    Ok(format!(
        "impl {ty} {{
/// Drives the core's inputs from `input`.
fn drive(&mut self, input: &::pcie_sim::rtl::CoreIn) {{
{drive}}}

/// The core's outputs.
fn sample(&self) -> ::pcie_sim::rtl::CoreOut {{
let mut output = ::pcie_sim::rtl::CoreOut::default();
{sample}output
}}
}}

impl ::pcie_sim::rtl::Core for {ty} {{
const IDENTITY: ::pcie_sim::Identity = super::IDENTITY;
{links}const ETH: bool = {eth};

fn new(trace: Option<&::std::path::Path>, plusargs: &[&str]) -> Self {{
Self::new(trace, plusargs)
}}

fn width(&self) -> usize {{
{width}
}}

fn cycle(&mut self, input: &::pcie_sim::rtl::CoreIn) -> ::pcie_sim::rtl::CoreOut {{
self.drive(input);
self.eval();
let output = self.sample();
self.tick();
output
}}

fn flush_trace(&mut self) {{
Self::flush_trace(self);
}}
}}
"
    ))
}
