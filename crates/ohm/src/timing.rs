//! `ohm timing`: the chip's timing in a standard-cell library, ASAP7, before
//! layout.
//!
//! Yosys maps each of the blocks of `[chip.timing]`, by itself, to the
//! library's cells; `netlist` gives nets of many pins their buffers; and
//! `OpenSTA` finds the longest paths. A path between two blocks is in neither
//! whole: the chip as one, which takes some minutes, has those.
//!
//! The order Yosys happens to do its work in changes a block's longest path by
//! a tenth, either way. So one that only just makes it is said to be close.
//!
//! Of a block that is late it says why: the registers its long paths share,
//! and the operators of the RTL between them. A block that has not changed
//! since it was last timed is not timed again, and one that has is compared
//! with how it was.
//!
//! ASAP7 is a predictive 7 nm library, for research, that no foundry makes.
//! And what is left out makes the chip look faster than it is: wires'
//! resistance and true lengths, the clock's skew, variation on the chip, and
//! crosstalk. So this finds the paths that cannot work, and does not sign off
//! those that do.

use crate::causes::{self, Cause, Change, Path as TimingPath, Spent, Verdict};
use crate::netlist::{Library, Netlist, PORT_FF, SLEW, Size};
use crate::project::{self, Project};
use crate::synth::read_slang;
use crate::trace::Rtl;
use crate::ui;
use anyhow::{Context as _, Result, bail, ensure};
use ohm_build::{Kit, Tool};
use ohm_toolchain::Component;
use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

#[derive(clap::Args)]
#[expect(clippy::struct_excessive_bools, reason = "they are flags")]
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
    /// How many causes to show of each block that is late, each a register
    /// that long paths share [default: 1, or 3 of a block by itself]
    #[arg(long, value_name = "N")]
    causes: Option<usize>,
    /// Print it all as JSON: every cause, and every path too long
    #[arg(long, conflicts_with = "report")]
    json: bool,
    /// Give Yosys its work in another order, which no result should depend
    /// on, to see how much one does
    #[arg(long, value_name = "N", default_value_t = 0)]
    seed: u32,
    /// Show `OpenSTA`'s report of each block's longest path, cell by cell
    #[arg(long)]
    report: bool,
    /// Exit 1 if a path is too long
    #[arg(long)]
    check: bool,
}

#[derive(Clone, Copy, clap::ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Corner {
    Tt,
    Ss,
}

#[derive(Clone, Copy, clap::ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Threshold {
    Rvt,
    Lvt,
    Slvt,
}

impl Corner {
    const fn name(self) -> &'static str {
        match self {
            Self::Tt => "TT",
            Self::Ss => "SS",
        }
    }
}

impl Threshold {
    /// The library's name for it, and its buffer.
    const fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::Rvt => ("RVT", "BUFx6f_ASAP7_75t_R"),
            Self::Lvt => ("LVT", "BUFx6f_ASAP7_75t_L"),
            Self::Slvt => ("SLVT", "BUFx6f_ASAP7_75t_SL"),
        }
    }
}

/// abc's script: restructured and mapped for depth, then sized for its
/// loads. Its own buffering makes chains of them, so `netlist` does that.
const MAP: &str = "&get,-n;&st;&if,-g,-K,6;&synch2;&nf;&put";

/// A block to time: its instance, or the chip; its module; and the modules
/// of the blocks within it, left out.
#[derive(Clone)]
struct Block {
    name: String,
    module: String,
    within: Vec<String>,
    /// What Yosys reads before it, for its work to be in another order.
    seed: Option<PathBuf>,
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
    margin: f64,
    /// The seconds each run of a tool may take.
    timeout: Option<u64>,
}

/// A block mapped, and timed.
#[derive(Clone, Deserialize, Serialize)]
struct Timed {
    /// The longest first.
    paths: Vec<TimingPath>,
    /// The ends of paths too long, and by how much in all.
    failing_endpoints: usize,
    late_ps: f64,
    /// `OpenSTA`'s, of the longest.
    report: String,
    size: Size,
}

/// A block's timing, kept for the next run.
#[derive(Deserialize, Serialize)]
struct Saved {
    /// The clock, corner and such: only runs of the same are compared.
    settings: String,
    /// The hash of the block and all that its timing depends on.
    key: String,
    timed: Timed,
}

/// A block as it is reported.
#[derive(Serialize)]
struct Report {
    block: String,
    verdict: Verdict,
    longest_ps: f64,
    /// The worst slack, and that of every end in all, as `OpenSTA`'s WNS and
    /// TNS but against the clock less its margin.
    wns_ps: f64,
    tns_ps: f64,
    failing_endpoints: usize,
    failing_pairs: usize,
    pairs: usize,
    before: Option<Before>,
    size: Size,
    causes: Vec<Cause>,
    failing_paths: Vec<TimingPath>,
    #[serde(skip)]
    text: String,
}

/// How the block was when it was last timed.
#[derive(Serialize)]
struct Before {
    change: Change,
    longest_ps: f64,
    failing_endpoints: usize,
}

/// What `ohm grade` measures of the chip as one, at the typical corner.
#[derive(Clone, Copy)]
pub(crate) struct Measured {
    /// The shortest period its clock could have, the margin in it, in ps.
    pub(crate) period: f64,
    /// Of its cells, the buffers too, and its RAMs, in um2.
    pub(crate) area: f64,
}

/// A run of a tool that took longer than it was given.
#[derive(Debug)]
pub(crate) struct TooLong(u64);

impl std::fmt::Display for TooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "timing took more than {} s", self.0)
    }
}

impl std::error::Error for TooLong {}

/// The medians of `runs` maps of the chip, each with Yosys's work in another
/// order. One alone is of little use as a
/// score: gemm0's period, unchanged, is within 12% nine times in ten, and
/// the median of nine within 2 to 5%. Each run of a tool has `timeout`
/// seconds.
pub(crate) fn measure(kit: &Kit, project: &Project, runs: u32, timeout: u64) -> Result<Measured> {
    let out = project.out.join("timing");
    let mut tools = Tools::new(kit, project, Threshold::Rvt, Corner::Tt, &out)?;
    tools.timeout = Some(timeout);
    tools.elaborate(&read_slang(&project.sources(kit)?, project.name()), &out)?;
    let jobs = (0..runs)
        .map(|run| {
            // Orders of numbers close together are often the same.
            let block = Block {
                name: project.name().to_owned(),
                module: project.name().to_owned(),
                within: Vec::new(),
                seed: seed(7 * run, &out)?,
            };
            let dir = out.join(format!("run{run}"));
            fs::create_dir_all(&dir)?;
            Ok((block, dir))
        })
        .collect::<Result<Vec<_>>>()?;
    let timed = each(&jobs, |(block, dir)| tools.time(block, dir));
    drop(fs::remove_file(&tools.design));
    let timed = timed.into_iter().collect::<Result<Vec<_>>>()?;
    let buffer = tools.library.area(tools.buffer);
    Ok(Measured {
        period: median(timed.iter().map(|t| t.longest() + tools.margin)),
        area: median(timed.iter().map(|t| t.size.with(buffer))),
    })
}

fn median(of: impl Iterator<Item = f64>) -> f64 {
    let mut of: Vec<_> = of.collect();
    of.sort_by(f64::total_cmp);
    of.get(of.len() / 2).copied().unwrap_or(f64::NAN)
}

/// Estimates the chip's timing; whether it is in time, or was not to be
/// checked.
pub(crate) fn run(kit: &Kit, project: &Project, args: &Args) -> Result<bool> {
    let began = Instant::now();
    let budget = &project.chip.manifest.timing;
    let out = project.out.join("timing");
    let tools = Tools::new(kit, project, args.vt, args.corner, &out)?;
    ui::status("Timing", project.name());
    let modules = tools.elaborate(&read_slang(&project.sources(kit)?, project.name()), &out)?;
    let names = match args.blocks.as_slice() {
        _ if args.whole => &[],
        [] => budget.blocks.as_slice(),
        some => some,
    };
    let mut blocks = blocks(project.name(), names, &budget.blocks, &modules)?;
    let order = seed(args.seed, &out)?;
    for block in &mut blocks {
        block.seed.clone_from(&order);
    }
    let settings = format!(
        "{} {} {} {} {}",
        budget.clock_ps,
        budget.margin_ps,
        args.corner.name(),
        args.vt.names().0,
        args.seed
    );
    let reports = report_all(&tools, &blocks, &settings, &out)?;
    drop(fs::remove_file(&tools.design));

    let limit = tools.limit();
    if args.json {
        let all = serde_json::json!({
            "chip": project.name(),
            "config": project.chip.config,
            "clock_ps": budget.clock_ps,
            "margin_ps": budget.margin_ps,
            "limit_ps": limit,
            "corner": args.corner,
            "vt": args.vt,
            "blocks": reports,
        });
        println!("{}", serde_json::to_string_pretty(&all)?);
    } else {
        print(&reports, limit, budget.clock_ps, args);
    }
    let count = |v| reports.iter().filter(|r| r.verdict == v).count();
    let (late, borderline) = (count(Verdict::Fails), count(Verdict::Borderline));
    ui::status(
        "Finished",
        &format!(
            "{}: of {}, {late} over {limit} ps and {borderline} borderline ({})",
            project.name(),
            reports.len(),
            ui::since(began)
        ),
    );
    Ok(late == 0 || !args.check)
}

/// Prints a row for each block, the slowest first, then why each is late: one
/// cause of each, or of one block by itself, three.
fn print(reports: &[Report], limit: f64, clock: u32, args: &Args) {
    let mut sorted: Vec<_> = reports.iter().collect();
    sorted.sort_by(|a, b| a.wns_ps.total_cmp(&b.wns_ps));
    println!(
        "\n{:.2} GHz leaves a path {limit:.0} ps\n",
        1e3 / f64::from(clock)
    );
    let width = sorted.iter().map(|r| r.block.len()).max().unwrap_or(0);
    for report in &sorted {
        report.row(width);
    }
    let most = args
        .causes
        .unwrap_or(if reports.len() == 1 { 3 } else { 1 });
    for report in &sorted {
        if !report.causes.is_empty() && most > 0 {
            report.explain(most);
        }
        if args.report {
            println!("\n{}", report.text);
        }
    }
    println!();
}

/// RTLIL of modules nothing uses, `n` of them, read before the design: Yosys
/// then has other numbers for the design's names, and so another order.
fn seed(n: u32, out: &Path) -> Result<Option<PathBuf>> {
    if n == 0 {
        return Ok(None);
    }
    let file = out.join(format!("seed{n}.il"));
    let modules: Vec<_> = (0..n)
        .map(|i| format!("module \\seed_{n}_{i}\nend\n"))
        .collect();
    fs::write(&file, modules.concat())?;
    Ok(Some(file))
}

/// `OpenSTA`: on the PATH, or where tools/install-opensta puts it.
pub(crate) fn find_sta() -> Result<PathBuf> {
    on_path("sta")
        .or_else(|| Some(ohm_cache::dir().join("bin/sta")).filter(|p| p.is_file()))
        .context(
            "no `sta` on the PATH: this needs OpenSTA, https://github.com/parallaxsw/OpenSTA, \
             which ohm's tools/install-opensta builds",
        )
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
            seed: None,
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
                seed: None,
            })
        })
        .collect()
}

/// Calls `f` with each of `items`, as many at once as half the processors:
/// abc's runs of large blocks take memory.
fn each<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2));
    let done = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..workers.min(items.len()) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    let result = f(item);
                    (done.lock().unwrap_or_else(PoisonError::into_inner)).push((i, result));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap_or_else(PoisonError::into_inner);
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, result)| result).collect()
}

/// Times each block, unless it is as it was, and finds its causes.
fn report_all(tools: &Tools, blocks: &[Block], settings: &str, out: &Path) -> Result<Vec<Report>> {
    let before = each(blocks, |block| {
        let dir = out.join(file_name(&block.name));
        fs::create_dir_all(&dir)?;
        let coarse = tools.coarse(block, &dir)?;
        let key = tools.key(&coarse, settings);
        let saved = (fs::read_to_string(dir.join(SAVED)).ok())
            .and_then(|s| serde_json::from_str::<Saved>(&s).ok())
            .filter(|s| s.settings == settings);
        let rtl = Rtl::new(&coarse, &block.module)?;
        anyhow::Ok((dir, rtl, key, saved))
    });
    let before = (before.into_iter().zip(blocks))
        .map(|(b, block)| b.with_context(|| block.name.clone()))
        .collect::<Result<Vec<_>>>()?;
    let jobs: Vec<_> = (blocks.iter().zip(&before))
        .enumerate()
        .filter(|(_, (_, (_, _, key, saved)))| saved.as_ref().is_none_or(|s| s.key != *key))
        .map(|(b, (block, (dir, ..)))| (b, block, dir))
        .collect();
    let mut timed: HashMap<usize, Timed> = HashMap::new();
    let results = each(&jobs, |(_, block, dir)| tools.time(block, dir));
    for ((b, block, ..), result) in jobs.iter().zip(results) {
        let result = result.with_context(|| block.name.clone())?;
        timed.insert(*b, result);
    }
    let mut reports = Vec::new();
    for (b, (block, (dir, rtl, key, saved))) in blocks.iter().zip(before).enumerate() {
        let (timed, before) = match (timed.remove(&b), saved) {
            (Some(timed), saved) => (timed, saved.map(|s| (false, s))),
            (None, Some(saved)) => (saved.timed.clone(), Some((true, saved))),
            (None, None) => bail!("{} was not timed", block.name),
        };
        reports.push(Report::new(
            &block.name,
            &timed,
            before.map(|(same, s)| Before::new(same, &s.timed, &timed)),
            tools.limit(),
            &rtl,
        ));
        let saved = Saved {
            settings: settings.to_owned(),
            key,
            timed,
        };
        fs::write(dir.join(SAVED), serde_json::to_string(&saved)?)?;
    }
    Ok(reports)
}

const SAVED: &str = "timing.json";

/// `name`, as a file's.
fn file_name(name: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "._".contains(c);
    name.replace(|c| !plain(c), "_")
}

impl Tools {
    /// The tools and the library, downloaded if they are not there, to time
    /// `project` in `out`.
    fn new(
        kit: &Kit,
        project: &Project,
        vt: Threshold,
        corner: Corner,
        out: &Path,
    ) -> Result<Self> {
        ensure!(
            !project.chip.rust(),
            "{} is written in Rust: it has no RTL to time",
            project.name()
        );
        let sta = find_sta()?;
        project::install(kit, &[Component::Cad, Component::Rdl])?;
        let (vt, buffer) = vt.names();
        let libs = (kit.toolchain)
            .asap7(vt, corner.name(), &mut |verb, what| ui::status(verb, what))
            .context("downloading ASAP7")?;
        let mut library = Library::default();
        for lib in &libs {
            library.add(&read(lib)?);
        }
        fs::create_dir_all(out)?;
        let budget = &project.chip.manifest.timing;
        Ok(Self {
            yosys: kit.tool(Tool::Yosys)?,
            sta,
            design: out.join("design.il"),
            libs,
            library,
            buffer,
            clock: budget.clock_ps.into(),
            margin: budget.margin_ps.into(),
            timeout: None,
        })
    }

    /// Runs `program`, for as long as it may take.
    fn run(&self, program: &Path, args: &[&OsStr]) -> Result<Output> {
        let Some(timeout) = self.timeout else {
            return Ok(Command::new(program).args(args).output()?);
        };
        let output = Command::new("timeout")
            .arg("--kill-after=10")
            .arg(timeout.to_string())
            .arg(program)
            .args(args)
            .output()?;
        if output.status.code() == Some(124) {
            return Err(TooLong(timeout).into());
        }
        Ok(output)
    }

    fn yosys(&self, log: &Path, script: &[String]) -> Result<()> {
        let script = script.join("; ");
        let [module, slang, quiet, to, run] = ["-m", "slang", "-q", "-l", "-p"].map(OsStr::new);
        let args = [module, slang, quiet, to, log.as_ref(), run, script.as_ref()];
        let output = self.run(&self.yosys, &args)?;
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

    /// The longest a path may be.
    fn limit(&self) -> f64 {
        self.clock - self.margin
    }

    /// The commands that read the block, and make its processes and memories
    /// of Yosys's own cells.
    fn read_block(&self, block: &Block) -> Vec<String> {
        let seed = block.seed.iter().chain([&self.design]);
        let read = seed.map(|p| format!("read_rtlil {}", p.display()));
        let within = block.within.iter().map(|m| format!("blackbox {m}"));
        read.chain(within)
            .chain([
                format!("hierarchy -top {}", block.module),
                "synth -flatten -run :fine".into(),
            ])
            .collect()
    }

    /// The block before it is mapped, in Yosys's JSON.
    fn coarse(&self, block: &Block, dir: &Path) -> Result<String> {
        let json = dir.join("coarse.json");
        let mut script = self.read_block(block);
        script.push(format!("write_json {}", json.display()));
        self.yosys(&dir.join("coarse.log"), &script)?;
        let text = fs::read_to_string(&json)?;
        fs::remove_file(&json)?;
        Ok(text)
    }

    /// The hash of a block, `coarse`, and what else its timing depends on:
    /// this code, the tools and the library. It is not of the lines its cells
    /// are at, nor the numbers in the names Yosys gives them, which change
    /// with what is before the block.
    fn key(&self, coarse: &str, settings: &str) -> String {
        let mut hasher = sha2::Sha256::new();
        let sta = fs::metadata(&self.sta).and_then(|m| m.modified()).ok();
        let tools = format!("{sta:?} {:?}", (&self.sta, &self.yosys, &self.libs));
        for part in [
            include_str!("timing.rs"),
            include_str!("netlist.rs"),
            &tools,
            settings,
        ] {
            hasher.update((part.len() as u64).to_le_bytes());
            hasher.update(part);
        }
        for line in coarse.lines().filter(|l| !l.contains("\"src\": ")) {
            let mut parts = line.split('$');
            hasher.update(parts.next().unwrap_or_default());
            for part in parts {
                hasher.update("$");
                hasher.update(part.trim_start_matches(|c: char| c.is_ascii_digit()));
            }
            hasher.update("\n");
        }
        format!("{:x?}", hasher.finalize())
    }

    fn time(&self, block: &Block, dir: &Path) -> Result<Timed> {
        let json = dir.join("mapped.json");
        self.map(block, &json, &dir.join("mapped.log"))?;
        let netlist = Netlist::new(
            &fs::read_to_string(&json)?,
            &block.module,
            &self.library,
            self.buffer,
        )?;
        fs::remove_file(&json)?;
        let (ends, report) = self.sta(&netlist, dir)?;
        let paths = self.paths(&ends, &netlist)?;
        let over = |p: &&TimingPath| p.ps > self.limit();
        Ok(Timed {
            failing_endpoints: paths.iter().filter(over).count(),
            late_ps: (paths.iter().filter(over))
                .map(|p| p.ps - self.limit())
                .sum(),
            paths: causes::pairs(paths),
            report,
            size: netlist.size,
        })
    }

    /// The block, of the library's cells, in Yosys's JSON.
    fn map(&self, block: &Block, json: &Path, log: &Path) -> Result<()> {
        let (flops, others): (Vec<_>, Vec<_>) = (self.libs.iter())
            .map(|p| p.display().to_string())
            .partition(|p| p.contains("_SEQ_"));
        let flops = flops.first().context("no flip-flops in the library")?;
        let others = others.join(" -liberty ");
        let clock = self.clock;
        let mut script = self.read_block(block);
        script.extend([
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
                 -script +{MAP};topo;upsize,-D,{clock};dnsize,-D,{clock}"
            ),
            "setundef -zero".into(),
            "opt_clean -purge".into(),
            format!("write_json {}", json.display()),
        ]);
        self.yosys(log, &script)
    }

    /// `OpenSTA`'s longest path to each end, and its report of the longest.
    ///
    /// A path is a line: its slack, start, end and pins. That of one too long
    /// goes on with each pin and when the signal comes to it.
    fn sta(&self, netlist: &Netlist, dir: &Path) -> Result<(String, String)> {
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
        let (clock, margin) = (self.clock, self.margin);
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
set late 0
foreach p [find_timing_paths -path_delay max -group_path_count 10000000 -endpoint_path_count 1] {{
  set line [list [get_property $p slack] [get_full_name [get_property $p startpoint]] \
    [get_full_name [get_property $p endpoint]] [llength [get_property $p points]]]
  if {{[get_property $p slack] < {margin} && $late < {MOST}}} {{
    incr late
    foreach q [get_property $p points] {{
      lappend line [get_full_name [get_property $q pin]] [get_property $q arrival]
    }}
  }}
  puts $f $line
}}
close $f
report_checks -path_delay max -format full -fields {{slew capacitance fanout}} > {{{longest}}}
exit
"
        );
        let run = dir.join("run.tcl");
        fs::write(&run, script)?;
        let [no_init, no_splash, exit] = ["-no_init", "-no_splash", "-exit"].map(OsStr::new);
        let output = self.run(&self.sta, &[no_init, no_splash, exit, run.as_ref()])?;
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
        let report = named(&fs::read_to_string(&longest)?, netlist);
        fs::write(&longest, &report)?;
        Ok((fs::read_to_string(&ends)?, report))
    }

    /// The paths of `ends`, as `sta` has them.
    fn paths(&self, ends: &str, netlist: &Netlist) -> Result<Vec<TimingPath>> {
        let paths = (ends.lines())
            .map(|line| {
                let words: Vec<_> = line.split(' ').collect();
                let [slack, from, to, pins, points @ ..] = words.as_slice() else {
                    bail!("OpenSTA's {line:?}");
                };
                let name = |pin: &str| {
                    (netlist.name(pin))
                        .with_context(|| format!("OpenSTA's {pin} is not in the netlist"))
                };
                let ps = self.clock - slack.parse::<f64>()?;
                let mut path = TimingPath {
                    from: name(from)?,
                    to: name(to)?,
                    ps,
                    levels: (pins.parse::<usize>()? / 2).saturating_sub(1),
                    spent: None,
                };
                if !points.is_empty() {
                    let (gates, spent) = spent(ps, points, netlist)?;
                    (path.levels, path.spent) = (gates, Some(spent));
                }
                Ok(path)
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(!paths.is_empty(), "OpenSTA found no paths");
        Ok(paths)
    }
}

/// How many of a block's paths too long are gone into, the longest.
const MOST: usize = 1000;

/// The gates of a path of `ps`, and where its time goes; `points` are its pins
/// and when the signal comes to each.
fn spent(ps: f64, points: &[&str], netlist: &Netlist) -> Result<(usize, Spent)> {
    let (mut gates, mut spent, mut last) = (0, Spent::default(), 0.0);
    // A wire takes no time, so a cell's is from its input's to its output's.
    let mut within = None;
    for (i, point) in points.chunks_exact(2).enumerate() {
        let (pin, at) = (point[0], point[1].parse::<f64>()?);
        let cell = pin.split_once('/').map(|p| p.0);
        let gate = netlist.gate_of(pin);
        let out = i == 0 || (within.is_some() && within == cell);
        within = cell;
        if let Some(gate) = gate.filter(|_| out) {
            if i == 0 {
                spent.start += at - last;
            } else if gate.buffer {
                spent.buffers += at - last;
            } else {
                spent.gates += at - last;
                gates += 1;
            }
            if !gate.buffer && gate.fanout > spent.widest.1 {
                spent.widest = (gate.name.to_owned(), gate.fanout);
            }
        }
        last = at;
    }
    // Of a port's there is none, but for the rounding.
    spent.setup = (ps - last).max(0.0);
    Ok((gates, spent))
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

impl Before {
    fn new(same: bool, before: &Timed, now: &Timed) -> Self {
        Self {
            change: if same {
                Change::None
            } else {
                Change::of(before.longest(), now.longest())
            },
            longest_ps: before.longest(),
            failing_endpoints: before.failing_endpoints,
        }
    }
}

impl Report {
    fn new(block: &str, timed: &Timed, before: Option<Before>, limit: f64, rtl: &Rtl) -> Self {
        let mut files: HashMap<String, Option<String>> = HashMap::new();
        let mut source = |file: &str| {
            (files.entry(file.to_owned()))
                .or_insert_with(|| fs::read_to_string(file).ok())
                .clone()
        };
        let mut causes = causes::causes(&timed.paths, limit);
        for cause in &mut causes {
            cause.rtl = rtl.path(&cause.longest.from, &cause.longest.to, &mut source);
        }
        let late = timed.paths.iter().take_while(|p| p.ps > limit);
        let failing_paths: Vec<_> = late.cloned().collect();
        Self {
            block: block.to_owned(),
            verdict: Verdict::of(timed.longest(), limit),
            longest_ps: timed.longest(),
            wns_ps: limit - timed.longest(),
            tns_ps: -timed.late_ps,
            failing_endpoints: timed.failing_endpoints,
            failing_pairs: failing_paths.len(),
            pairs: timed.paths.len(),
            before,
            size: timed.size.clone(),
            causes,
            failing_paths,
            text: timed.report.clone(),
        }
    }

    /// Its row of the summary: whether it is in time, its longest path, how
    /// much that has to spare, and what else there is to know.
    fn row(&self, width: usize) {
        let (mark, color) = match self.verdict {
            Verdict::Passes => ("pass", 32),
            Verdict::Borderline => ("close", 33),
            Verdict::Fails => ("fail", 31),
        };
        let mut notes = Vec::new();
        if self.failing_endpoints > 0 {
            notes.push(format!("{} endpoints", self.failing_endpoints));
        }
        if let Some(before) = &self.before {
            match before.change {
                Change::None => {}
                Change::Noise => {
                    notes.push(format!("was {:.0}, within noise", before.longest_ps));
                }
                Change::Shorter | Change::Longer => {
                    notes.push(format!("was {:.0}", before.longest_ps));
                }
            }
        }
        let line = format!(
            "  {}  {:width$}  {:>5.0} ps  {:>+5.0}   {}",
            ui::paint(&format!("{mark:<5}"), color),
            self.block,
            self.longest_ps,
            self.wns_ps,
            notes.join(", "),
        );
        println!("{}", line.trim_end());
    }

    /// Its causes, the first `most`, each with the RTL of its longest path.
    fn explain(&self, most: usize) {
        println!(
            "\n{}",
            ui::paint(
                &format!("{} is {:.0} ps too slow", self.block, -self.wns_ps),
                1
            )
        );
        for (i, cause) in self.causes.iter().take(most).enumerate() {
            cause.print(i == 0, self.failing_pairs);
        }
        let more = self.causes.len().saturating_sub(most);
        if more > 0 {
            println!("\n  {more} more to fix: --causes {}", self.causes.len());
        }
    }
}

impl Cause {
    fn print(&self, first: bool, of: usize) {
        let path = &self.longest;
        println!(
            "\n  {} -> {}   {:.0} ps, {} levels of logic",
            plain(&path.from),
            plain(&path.to),
            path.ps,
            path.levels,
        );
        let rows: Vec<_> = (self.rtl.iter())
            .map(|step| {
                let at = step.at.rsplit('/').next().unwrap_or_default();
                let text = if step.text.is_empty() {
                    &step.ops
                } else {
                    &step.text
                };
                (at, shorten(text, 52), step.signal.as_deref())
            })
            .collect();
        let at = rows.iter().map(|r| r.0.len()).max().unwrap_or(0);
        let text = (rows.iter().map(|r| r.1.chars().count()).max()).unwrap_or(0);
        println!();
        if rows.is_empty() {
            println!("    The RTL between them was not found.");
        }
        for (place, code, signal) in &rows {
            let signal = signal.map_or_else(String::new, |s| format!("  {s}"));
            let line = format!(
                "    {}  {code:text$}{signal}",
                ui::paint(&format!("{place:at$}"), 34)
            );
            println!("{}", line.trim_end());
        }
        println!();
        // A net of many pins is worth telling only if its buffers cost much.
        if let Some(s) = path.spent.as_ref().filter(|s| s.buffers > path.ps / 8.0) {
            println!(
                "    {:.0} ps of it is fanout: {} drives {} pins.",
                s.buffers,
                plain(&s.widest.0),
                s.widest.1
            );
        }
        let share = match self.pairs {
            1 => "Only this path is".to_owned(),
            n if first => format!("{n} of the {of} slow paths {}", self.shared()),
            n => format!("{n} more {}", self.shared()),
        };
        println!("    {share}; the next is {:.0} ps.", self.then_ps);
    }

    fn shared(&self) -> String {
        let verb = if self.begins { "start" } else { "end" };
        format!("{verb} at {}", plain(&self.register))
    }
}

/// A register's name for a person: without its bits, or how Yosys says that
/// it is a memory's.
fn plain(name: &str) -> String {
    let name = name.split("$rdreg[").next().unwrap_or(name);
    let name = name.split(" (RAM)").next().unwrap_or(name);
    let name = name.strip_prefix("$\\").unwrap_or(name);
    if name.starts_with("$abc$") || name.starts_with("$auto$") {
        return "one net".into();
    }
    let (name, port) = (name.strip_suffix(" (port)")).map_or((name, ""), |n| (n, " (port)"));
    let bare = (name.strip_suffix(']').and_then(|n| n.rsplit_once('['))).map_or(name, |n| n.0);
    format!("{bare}{port}")
}

/// `text`, cut to `most` characters.
fn shorten(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    let cut: String = text.chars().take(most - 3).collect();
    format!("{}...", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_median_is_one_of_an_odd_number() {
        assert!((median([3.0, 9.0, 1.0].into_iter()) - 3.0).abs() < 1e-9);
        assert!(median(std::iter::empty()).is_nan());
    }

    #[test]
    fn a_registers_name_is_the_rtls() {
        assert_eq!(plain("$\\u_a.mem_q$rdreg[0]$q[3]"), "u_a.mem_q");
        assert_eq!(plain("u_a.mem (RAM) RD_DATA[98]"), "u_a.mem");
        assert_eq!(plain("g[1].a_q[2][7]"), "g[1].a_q[2]");
        assert_eq!(plain("chain[34] (port)"), "chain (port)");
        assert_eq!(plain("$abc$12$new_n4[0]"), "one net");
    }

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
}
