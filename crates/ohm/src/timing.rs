//! `ohm timing`: the chip's timing in a standard-cell library, ASAP7, before
//! layout.
//!
//! Yosys maps each of the blocks of `[chip.timing]`, by itself, to the
//! library's cells; `netlist` gives nets of many pins their buffers; and
//! `OpenSTA` finds the longest paths. A path between two blocks is in neither
//! whole: the chip as one, which takes some minutes, has those.
//!
//! How Yosys maps a block changes its longest path by a tenth and more,
//! either way. So it is mapped by each of `RECIPES`, the best is reported,
//! and beside it what the other came to: a block that only one of them has in
//! time is not to be counted on.
//!
//! ASAP7 is a predictive 7 nm library, for research, that no foundry makes.
//! And what is left out makes the chip look faster than it is: wires'
//! resistance and true lengths, the clock's skew, variation on the chip, and
//! crosstalk. So this finds the paths that cannot work, and does not sign off
//! those that do.

use crate::commands::read_slang;
use crate::netlist::{Library, Netlist, PORT_FF, SLEW};
use crate::project::{self, Project};
use crate::ui;
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use ohm_build::{Kit, Tool};
use ohm_toolchain::Component;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

#[derive(clap::Args)]
pub(crate) struct Args {
    /// The instances to time, as `u_esw.u_table` [default: those of
    /// `[chip.timing]`, or the chip as one if it has none]
    blocks: Vec<String>,
    /// Time the chip as one, with the paths between its blocks
    #[arg(long, conflicts_with = "blocks")]
    whole: bool,
    /// Typical, 0.7 V and 25 C, or slow, 0.63 V and 100 C
    #[arg(long, value_enum, default_value = "tt")]
    corner: Corner,
    /// The cells' threshold: a lower is faster, and leaks more
    #[arg(long, value_enum, default_value = "rvt")]
    vt: Threshold,
    /// The paths to list of each block
    #[arg(long, default_value_t = 12)]
    paths: usize,
    /// Show `OpenSTA`'s report of each block's longest path, cell by cell
    #[arg(long)]
    report: bool,
    /// Exit 1 if a path is too long
    #[arg(long)]
    check: bool,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Corner {
    Tt,
    Ss,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Threshold {
    Rvt,
    Lvt,
    Slvt,
}

/// abc's, by name: restructured and mapped for depth, then sized for its
/// loads. Its own buffering makes chains of them, so `netlist` does that.
const RECIPES: [(&str, &str); 2] = [
    ("dch", "&get,-n;&st;&dch;&nf;&put"),
    ("if-synch2", "&get,-n;&st;&if,-g,-K,6;&synch2;&nf;&put"),
];

/// A block to time: its instance, or the chip; its module; and the modules
/// of the blocks within it, left out.
struct Block {
    name: String,
    module: String,
    within: Vec<String>,
}

/// What each run of Yosys and `OpenSTA` is given.
struct Tools {
    yosys: PathBuf,
    sta: PathBuf,
    design: PathBuf,
    libs: Vec<PathBuf>,
    library: Library,
    buffer: &'static str,
    clock: f64,
}

/// A block mapped by a recipe, and timed.
struct Timed {
    recipe: &'static str,
    /// One for each pair of registers, whatever their bits, the longest
    /// first.
    paths: Vec<Timing>,
    report: String,
    netlist: Netlist,
}

struct Timing {
    ps: f64,
    gates: usize,
    from: String,
    to: String,
}

/// Estimates the chip's timing; whether it is in time, or was not to be
/// checked.
pub(crate) fn run(kit: &Kit, project: &Project, args: &Args) -> Result<bool> {
    ensure!(
        !project.chip.rust(),
        "{} is written in Rust: it has no RTL to time",
        project.name()
    );
    let sta = on_path("sta").context(
        "no `sta` on the PATH: ohm timing needs OpenSTA, https://github.com/parallaxsw/OpenSTA",
    )?;
    project::install(kit, &[Component::Cad, Component::Rdl])?;
    let vt = match args.vt {
        Threshold::Rvt => ("RVT", "BUFx6f_ASAP7_75t_R"),
        Threshold::Lvt => ("LVT", "BUFx6f_ASAP7_75t_L"),
        Threshold::Slvt => ("SLVT", "BUFx6f_ASAP7_75t_SL"),
    };
    let corner = match args.corner {
        Corner::Tt => "TT",
        Corner::Ss => "SS",
    };
    let libs = (kit.toolchain)
        .asap7(vt.0, corner, &mut |verb, what| ui::status(verb, what))
        .context("downloading ASAP7")?;
    let mut library = Library::default();
    for lib in &libs {
        library.add(&read(lib)?);
    }

    let began = Instant::now();
    ui::status("Timing", project.name());
    let budget = &project.chip.manifest.timing;
    let out = project.out.join("timing");
    fs::create_dir_all(&out)?;
    let tools = Tools {
        yosys: kit.tool(Tool::Yosys)?,
        sta,
        design: out.join("design.il"),
        libs,
        library,
        buffer: vt.1,
        clock: budget.clock_ps.into(),
    };
    let modules = tools.elaborate(&read_slang(&project.sources(kit)?, project.name()), &out)?;
    let names = match args.blocks.as_slice() {
        _ if args.whole => &[],
        [] => budget.blocks.as_slice(),
        some => some,
    };
    let blocks = blocks(project.name(), names, &budget.blocks, &modules)?;
    let timed = time_all(&tools, &blocks, &out);
    drop(fs::remove_file(&tools.design));

    let limit = f64::from(budget.clock_ps) - f64::from(budget.margin_ps);
    let mut late = 0;
    for (block, timed) in blocks.iter().zip(timed) {
        let mut timed = timed.with_context(|| block.name.clone())?;
        timed.sort_by(|a, b| a.longest().total_cmp(&b.longest()));
        late += usize::from(timed.first().is_some_and(|t| t.longest() > limit));
        print(&block.name, &timed, limit, budget.margin_ps.into(), args);
    }
    let what = match late {
        0 => format!("each path in {limit} ps"),
        _ => format!("{late} of {} with a path over {limit} ps", blocks.len()),
    };
    ui::status(
        "Finished",
        &format!("{}: {what} ({})", project.name(), ui::since(began)),
    );
    Ok(late == 0 || !args.check)
}

/// `name` in a directory of the PATH.
fn on_path(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|p| (p.metadata()).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

/// A Liberty file's text, unpacked if it is a `.gz`.
fn read(path: &Path) -> Result<String> {
    let name = || path.display().to_string();
    if path.extension().is_none_or(|e| e != "gz") {
        return fs::read_to_string(path).with_context(name);
    }
    let mut text = String::new();
    let file = fs::File::open(path).with_context(name)?;
    (flate2::read::GzDecoder::new(file).read_to_string(&mut text)).with_context(name)?;
    Ok(text)
}

/// The blocks `names` of chip `top`, or the chip if there are none, each
/// without those of `known` or `names` within it. A module kept apart is
/// named `<module>$<top>.<instance>`.
fn blocks(top: &str, names: &[String], known: &[String], modules: &[String]) -> Result<Vec<Block>> {
    let module = |name: &str| {
        let end = format!("${top}.{name}");
        let found = modules.iter().find(|m| m.ends_with(&end));
        found.cloned().with_context(|| {
            let start = format!("${top}.");
            let mut names: Vec<_> = (modules.iter())
                .filter_map(|m| Some(m.split_once(&start)?.1))
                .filter(|m| m.matches('.').count() <= name.matches('.').count())
                .collect();
            names.sort_unstable();
            format!("no instance {name} in {top}; there is {}", names.join(", "))
        })
    };
    if names.is_empty() {
        return Ok(vec![Block {
            name: top.to_owned(),
            module: top.to_owned(),
            within: Vec::new(),
        }]);
    }
    (names.iter())
        .map(|name| {
            let inside =
                |n: &str, of: &str| n.strip_prefix(of).is_some_and(|rest| rest.starts_with('.'));
            let all: BTreeSet<_> = (names.iter().chain(known))
                .filter(|n| inside(n, name))
                .collect();
            // Not those within another, which go with it.
            let within = (all.iter())
                .filter(|n| !all.iter().any(|of| inside(n, of)))
                .map(|n| module(n))
                .collect::<Result<_>>()?;
            Ok(Block {
                name: name.clone(),
                module: module(name)?,
                within,
            })
        })
        .collect()
}

/// Times each block by each recipe, as many at once as half the processors:
/// abc's runs of large ones take memory.
fn time_all(tools: &Tools, blocks: &[Block], out: &Path) -> Vec<Result<Vec<Timed>>> {
    let jobs: Vec<_> = (0..blocks.len())
        .flat_map(|b| RECIPES.map(|recipe| (b, recipe)))
        .collect();
    let done: Mutex<Vec<Result<Vec<Timed>>>> =
        Mutex::new(blocks.iter().map(|_| Ok(Vec::new())).collect());
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2));
    std::thread::scope(|scope| {
        for _ in 0..workers.min(jobs.len()) {
            scope.spawn(|| {
                while let Some(&(b, recipe)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let timed = tools.time(&blocks[b], recipe, out);
                    let mut done = done
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    match (&mut done[b], timed) {
                        (Ok(all), Ok(timed)) => all.push(timed),
                        (all @ Ok(_), Err(e)) => *all = Err(e),
                        (Err(_), _) => {}
                    }
                }
            });
        }
    });
    done.into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Tools {
    fn yosys(&self, log: &Path, script: &[String]) -> Result<()> {
        let output = Command::new(&self.yosys)
            .args(["-m", "slang", "-q", "-l"])
            .arg(log)
            .args(["-p", &script.join("; ")])
            .output()?;
        ensure!(
            output.status.success(),
            "Yosys failed; its log is {}\n{}",
            log.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    /// Reads the design once, for every block, each instance a module of its
    /// own; their names.
    fn elaborate(&self, read: &str, out: &Path) -> Result<Vec<String>> {
        let list = out.join("modules.txt");
        self.yosys(
            &out.join("design.log"),
            &[
                format!("{read} --keep-hierarchy"),
                format!("tee -q -o {} ls", list.display()),
                format!("write_rtlil {}", self.design.display()),
            ],
        )?;
        let list = fs::read_to_string(list)?;
        Ok(list.lines().map(|l| l.trim().to_owned()).collect())
    }

    fn time(
        &self,
        block: &Block,
        (recipe, map): (&'static str, &str),
        out: &Path,
    ) -> Result<Timed> {
        let plain = |c: char| {
            if c.is_ascii_alphanumeric() || "._".contains(c) {
                c
            } else {
                '_'
            }
        };
        let dir = out.join(format!(
            "{}.{recipe}",
            block.name.replace(|c| plain(c) != c, "_")
        ));
        fs::create_dir_all(&dir)?;
        let json = dir.join("mapped.json");
        self.map(block, map, &json, &dir.join("yosys.log"))?;
        let netlist = Netlist::new(
            &fs::read_to_string(&json)?,
            &block.module,
            &self.library,
            self.buffer,
        )?;
        fs::remove_file(&json)?;
        let (paths, report) = self.sta(&netlist, &dir)?;
        Ok(Timed {
            recipe,
            paths,
            report,
            netlist,
        })
    }

    /// The block, of the library's cells, in Yosys's JSON.
    fn map(&self, block: &Block, recipe: &str, json: &Path, log: &Path) -> Result<()> {
        let (flops, others): (Vec<_>, Vec<_>) = (self.libs.iter())
            .map(|p| p.display().to_string())
            .partition(|p| p.contains("_SEQ_"));
        let flops = flops.first().context("no flip-flops in the library")?;
        let others = others.join(" -liberty ");
        let clock = self.clock;
        let mut script = vec![format!("read_rtlil {}", self.design.display())];
        script.extend(block.within.iter().map(|m| format!("blackbox {m}")));
        script.extend([
            format!("hierarchy -top {}", block.module),
            "synth -flatten -run :fine".into(),
            "opt -fast -full".into(),
            "memory_map -attr !ram_block".into(),
            "opt -full".into(),
            // Kogge and Stone's adders, the shallowest, as a path in need
            // would have.
            "techmap -map +/techmap.v -map +/choices/kogge-stone.v".into(),
            "opt -fast".into(),
            format!("dfflibmap -liberty {flops}"),
            "opt -fast".into(),
            // Not the drives too weak to route, as OpenROAD-flow-scripts.
            format!(
                "abc -liberty {others} -dont_use *x1p* -dont_use *xp* \
                 -script +{recipe};topo;upsize,-D,{clock};dnsize,-D,{clock}"
            ),
            "setundef -zero".into(),
            "opt_clean -purge".into(),
            format!("write_json {}", json.display()),
        ]);
        self.yosys(log, &script)
    }

    /// `OpenSTA`'s paths, and its report of the longest.
    fn sta(&self, netlist: &Netlist, dir: &Path) -> Result<(Vec<Timing>, String)> {
        let file = |name: &str| dir.join(name).display().to_string();
        let (verilog, liberty) = (file("netlist.v"), file("macros.lib"));
        let (ends, longest) = (file("ends.txt"), file("longest.rpt"));
        fs::write(&verilog, &netlist.verilog)?;
        fs::write(&liberty, &netlist.liberty)?;
        drop(fs::remove_file(&longest));
        let libs = (self.libs.iter())
            .map(|p| format!("read_liberty {{{}}}", p.display()))
            .collect::<Vec<_>>()
            .join("\n");
        let clock = self.clock;
        let script = format!(
            "{libs}
read_liberty {{{liberty}}}
read_verilog {{{verilog}}}
link_design top
create_clock -name clk -period {clock} [get_ports clk]
set_clock_transition {SLEW} [get_clocks clk]
set_wire_load_model -name a_pin -library macros
set_wire_load_mode top
set in [all_inputs -no_clocks]
if {{[llength $in]}} {{
  set_input_delay 0 -clock clk $in
  set_input_transition {SLEW} $in
}}
set out [all_outputs]
if {{[llength $out]}} {{
  set_output_delay 0 -clock clk $out
  set_load {PORT_FF} $out
}}
set f [open {{{ends}}} w]
foreach p [find_timing_paths -path_delay max -group_path_count 10000000 -endpoint_path_count 1] {{
  puts $f \"[get_property $p slack] [get_full_name [get_property $p startpoint]] \
[get_full_name [get_property $p endpoint]] [llength [get_property $p points]]\"
}}
close $f
report_checks -path_delay max -format full -fields {{slew capacitance fanout}} > {{{longest}}}
exit
"
        );
        let run = dir.join("run.tcl");
        fs::write(&run, script)?;
        let output = Command::new(&self.sta)
            .args(["-no_init", "-no_splash", "-exit"])
            .arg(&run)
            .output()?;
        let said =
            String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
        fs::write(dir.join("sta.log"), said.as_bytes())?;
        if !output.status.success() || !Path::new(&longest).exists() {
            let error = said.lines().find(|l| l.starts_with("Error"));
            bail!(
                "OpenSTA failed: {}; its log is {}",
                error.unwrap_or("no reason given"),
                dir.join("sta.log").display()
            );
        }
        let paths = paths(&fs::read_to_string(&ends)?, clock, netlist)?;
        ensure!(!paths.is_empty(), "OpenSTA found no paths");
        let report = named(&fs::read_to_string(&longest)?, netlist);
        fs::write(&longest, &report)?;
        Ok((paths, report))
    }
}

/// The longest path of each pair of registers, of `ends`: a line for each
/// end, of its slack, start, end and pins.
fn paths(ends: &str, clock: f64, netlist: &Netlist) -> Result<Vec<Timing>> {
    let mut all = (ends.lines())
        .map(|line| {
            let mut words = line.split(' ');
            let mut word = || words.next().with_context(|| format!("OpenSTA's {line:?}"));
            let slack: f64 = word()?.parse()?;
            let (from, to) = (word()?, word()?);
            let pins: usize = word()?.parse()?;
            Ok((clock - slack, from, to, pins))
        })
        .collect::<Result<Vec<_>>>()?;
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    for (ps, from, to, pins) in all {
        let name = |pin: &str| {
            (netlist.name(pin)).ok_or_else(|| anyhow!("OpenSTA's {pin} is not in the netlist"))
        };
        let (from, to) = (name(from)?, name(to)?);
        if seen.insert((without_bits(&from), without_bits(&to))) {
            paths.push(Timing {
                ps,
                gates: (pins / 2).saturating_sub(1),
                from,
                to,
            });
        }
    }
    Ok(paths)
}

/// `name` without the numbers in brackets.
fn without_bits(name: &str) -> String {
    let mut parts = name.split('[');
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        out.push('[');
        out.push_str(part.trim_start_matches(|c: char| c.is_ascii_digit()));
    }
    out
}

/// `OpenSTA`'s report, with each cell's kind and what it is in the RTL for
/// `c7/Y (KIND)`.
fn named(report: &str, netlist: &Netlist) -> String {
    let name = |line: &str| {
        let (rest, kind) = line.strip_suffix(')')?.rsplit_once(" (")?;
        let (rest, pin) = rest.rsplit_once(' ')?;
        Some(format!("{rest} {kind}  {}", netlist.name(pin)?))
    };
    (report.lines())
        .map(|line| name(line).unwrap_or_else(|| line.to_owned()) + "\n")
        .collect()
}

impl Timed {
    fn longest(&self) -> f64 {
        self.paths.first().map_or(0.0, |p| p.ps)
    }
}

/// Prints what `timed`, the best first, came to.
fn print(name: &str, timed: &[Timed], limit: f64, margin: f64, args: &Args) {
    let [best, others @ ..] = timed else { return };
    let longest = best.longest();
    let others = (others.iter())
        .map(|t| format!(", {:.0} by {}", t.longest(), t.recipe))
        .collect::<Vec<_>>()
        .concat();
    let over = best.paths.iter().filter(|p| p.ps > limit).count();
    let size = &best.netlist.size;
    println!(
        "\n{name}: {longest:.0} ps by {}{others}; {:.2} GHz with {margin} ps of margin; \
         {over} of {} register pairs over {limit} ps",
        best.recipe,
        1e3 / (longest + margin),
        best.paths.len(),
    );
    println!(
        "  {} gates, {} buffers, {} flip-flops, {:.0} um2 without buffers, {} RAMs of {} KiB",
        size.gates,
        size.buffers,
        size.flops,
        size.area,
        size.rams,
        size.ram_bits.div_ceil(8192),
    );
    for p in best.paths.iter().take(args.paths) {
        println!(
            "  {:6.0} ps {:3} gates  {}  ->  {}",
            p.ps, p.gates, p.from, p.to
        );
    }
    if args.report {
        println!("\n{}", best.report);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(of: &[&str]) -> Vec<String> {
        of.iter().map(|&s| s.to_owned()).collect()
    }

    #[test]
    fn a_block_is_without_those_within_it() {
        let modules = strings(&[
            "c",
            "sw$c.u_sw",
            "table$c.u_sw.u_table",
            "table$c.u_other.u_table",
        ]);
        let known = strings(&["u_sw", "u_sw.u_table"]);
        let all = blocks("c", &known, &known, &modules).unwrap();
        assert_eq!(all[0].module, "sw$c.u_sw");
        assert_eq!(all[0].within, ["table$c.u_sw.u_table"]);
        assert!(all[1].within.is_empty());
        let sw = strings(&["u_sw"]);
        let deep = strings(&["u_sw.u_table", "u_sw.u_table.u_ram"]);
        let deep = blocks("c", &sw, &deep, &modules).unwrap();
        assert_eq!(deep[0].within, ["table$c.u_sw.u_table"]);
        // By itself, still without the other, as when both are timed.
        let one = blocks("c", &known[..1], &known, &modules).unwrap();
        assert_eq!(one[0].within, ["table$c.u_sw.u_table"]);
        let whole = blocks("c", &[], &known, &modules).unwrap();
        assert!(whole[0].module == "c" && whole[0].within.is_empty());
        let error = blocks("c", &strings(&["u_no"]), &known, &modules);
        assert_eq!(
            error.err().unwrap().to_string(),
            "no instance u_no in c; there is u_sw"
        );
    }

    #[test]
    fn registers_are_told_apart_without_their_bits() {
        assert_eq!(without_bits("g[2].a_q[13]"), "g[].a_q[]");
        assert_eq!(without_bits("m (RAM) D[1]"), "m (RAM) D[]");
        assert_eq!(without_bits("a"), "a");
    }
}
