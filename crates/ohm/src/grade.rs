//! `ohm grade`: scores a candidate, a changed copy of a chip, by the
//! chip's `[grade]`. It is for a grader of models or agents that optimize
//! chips: what it runs, and what it believes, is the chip's and not the
//! candidate's.
//!
//! 1. `files`: the candidate's `edit` paths, and nothing else of it, go
//!    over a copy of the chip in `target/grade/chip/`.
//! 2. `synth`: Yosys makes a netlist of it, whose size it measures.
//! 3. `sim`: the chip's tests run on that netlist, not on the RTL. So what
//!    is measured is what is tested: RTL that is one thing to a simulator
//!    and another to synthesis gains nothing. Nor does a candidate's
//!    `$system` or DPI import run, as Yosys keeps only gates.
//! 4. `timing`, if a metric is of it: `OpenSTA`'s clock period and the area,
//!    of the same RTL mapped to a library's cells, as `ohm timing --whole`
//!    does, the median of many maps.
//! 5. `metrics`: each metric has a value, within its limit.
//! 6. `lab`, with `--lab`: the chip's checks, in a lab of its own, with the
//!    netlist for its hardware and the candidate's driver.
//!
//! Each is a gate, and a candidate that fails one scores 0. The reward of
//! one that passes is the product of its metrics' gains over the baseline,
//! each to the power of its weight: 1 is the chip as it was, and with
//! `cycles`, `period_ps` and `area_um2` of weight 1 it is the gain in time to
//! run by area.
//!
//! A grade that could not be given, as when a tool is missing, is an error
//! and writes no score, and the exit status is 2 and not the 1 of a candidate
//! that scored 0: it says nothing of the candidate.

use crate::project::Project;
use crate::synth::{self, Synth};
use crate::timing::{self, Measured, TooLong};
use crate::{new, server_args, ui, up};
use anyhow::{Context, Result, anyhow, bail, ensure};
use ohm_build::{Chip, Grade, Kit, SYNTH_METRICS, TIMING_METRICS};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

/// The gates, in order.
fn names(grade: &Grade, lab: bool) -> Vec<&'static str> {
    let timing = grade.timed().then_some("timing");
    let lab = lab.then_some("lab");
    (["files", "synth", "sim"].into_iter().chain(timing))
        .chain(["metrics"])
        .chain(lab)
        .collect()
}

/// The most a candidate's files may be, in bytes.
const MAX_BYTES: u64 = 64 << 20;

#[derive(clap::Args)]
pub(crate) struct Args {
    /// The candidate: a changed copy of the chip. The chip itself if unset
    #[arg(long, value_name = "DIR")]
    from: Option<PathBuf>,
    /// What tests make their data from
    #[arg(long, env = "OHM_SEED", default_value_t = 1)]
    seed: u64,
    /// Run the chip's checks in a lab too
    #[arg(long)]
    lab: bool,
    /// The tap the lab's chip connects to, if it has an Ethernet port
    #[arg(long, env = "OHM_TAP", default_value = crate::TAP)]
    tap: String,
    /// Build here, and not in the chip's target/grade, which one grade at a
    /// time has: a directory to each that is to run beside others
    #[arg(long, value_name = "DIR")]
    work: Option<PathBuf>,
    /// Write the score here, a JSON object of numbers, `reward` among them
    #[arg(long, value_name = "FILE")]
    json: Option<PathBuf>,
}

/// Why a candidate failed a gate.
struct Failed(String);

/// How a gate went: an error is the grader's own.
type Gate<T> = Result<std::result::Result<T, Failed>>;

/// Grades, and says whether every gate passed.
pub(crate) fn run(kit: &Kit, chip: &Chip, args: &Args) -> Result<bool> {
    let grade = (chip.resources.grade.as_ref())
        .with_context(|| format!("{} has no [grade] in its ohm.toml", chip.name))?;
    ensure!(!chip.rust(), "{} has no RTL to grade", chip.name);
    if grade.timed() {
        // Before a minute of what comes first.
        timing::find_sta()?;
    }
    if let Some(json) = &args.json {
        // No score of an earlier run's, should this one fail.
        drop(fs::remove_file(json));
    }
    let out = args
        .work
        .clone()
        .unwrap_or_else(|| chip.out().join("grade"));
    fs::create_dir_all(&out)?;
    let out = out.canonicalize()?;
    let lock = fs::File::create(out.join(".lock"))?;
    lock.lock()?;

    let mut score = Score::default();
    let failed = gates(kit, chip, grade, args, &out, &mut score)?;
    let gates = names(grade, args.lab);
    eprintln!();
    for (i, gate) in gates.iter().enumerate() {
        let (mark, color, note) = match &failed {
            _ if i < score.passed => ("ok", 32, ""),
            Some(Failed(why)) if i == score.passed => ("FAIL", 31, why.as_str()),
            _ => ("skipped", 2, ""),
        };
        ui::row(mark, color, gate, note);
    }
    for (name, value) in &score.metrics {
        let note = grade.metric.get(name).map_or_else(String::new, |m| {
            let gain = m.gain(*value);
            format!("{gain:.3}x of {}, weight {}", m.baseline, m.weight)
        });
        ui::row("", 0, name, &format!("{value:<12} {note}"));
    }
    let reward = if failed.is_none() {
        reward(grade, &score.metrics)
    } else {
        0.0
    };
    ui::status("Graded", &format!("{}: reward {reward:.4}", chip.name));
    if let Some(json) = &args.json {
        let object = json_of(grade, &score, &gates, reward);
        fs::write(json, format!("{:#}\n", Value::Object(object)))
            .with_context(|| json.display().to_string())?;
    }
    Ok(failed.is_none())
}

/// What a candidate has shown so far.
#[derive(Default)]
struct Score {
    /// How many gates it passed.
    passed: usize,
    metrics: BTreeMap<String, f64>,
}

/// Takes the candidate through the gates, up to the first it fails.
fn gates(
    kit: &Kit,
    chip: &Chip,
    grade: &Grade,
    args: &Args,
    out: &Path,
    score: &mut Score,
) -> Result<Option<Failed>> {
    macro_rules! gate {
        ($went:expr) => {
            match $went? {
                Ok(went) => {
                    score.passed += 1;
                    went
                }
                Err(failed) => return Ok(Some(failed)),
            }
        };
    }
    let work = out.join("chip");
    let from = args.from.as_deref().unwrap_or(&chip.dir);
    gate!(assemble(chip, grade, from, &work));

    let project = Project::open(kit, &work, chip.config.as_deref())?;
    let synth = gate!(synthesize(kit, &project, grade.timeout));
    let measured = [
        synth.area,
        synth.cells,
        synth.flops,
        synth.ram_bits,
        synth.depth,
    ];
    for (name, value) in SYNTH_METRICS.iter().zip(measured) {
        // Each is far below 2^52.
        #[expect(clippy::cast_precision_loss, reason = "a count of gates")]
        score.metrics.insert((*name).to_owned(), value as f64);
    }

    let mapped = grade
        .timed()
        .then(|| Project::open(kit, &work, chip.config.as_deref()));
    let project = project.of_netlist(kit, &synth.netlist)?;
    let metrics = out.join("metrics.txt");
    drop(fs::remove_file(&metrics));
    let reported = gate!(simulate(kit, &project, grade.timeout, args.seed, &metrics));
    score.metrics.extend(reported);

    if let Some(mapped) = mapped {
        let Measured { period, area } = gate!(time(kit, &mapped?, grade));
        for (name, value) in TIMING_METRICS.iter().zip([period, area]) {
            // To a part in ten thousand, which is far less than its noise.
            let value = (value * 10.0).round() / 10.0;
            score.metrics.insert((*name).to_owned(), value);
        }
    }

    gate!(limits(grade, &score.metrics));

    if args.lab {
        crate::check_tap(&project, &args.tap)?;
        let server = server_args(&project, &args.tap, Vec::new());
        if !up::ci(kit, &project, &server, None)? {
            return Ok(Some(Failed("a check failed: see above".to_owned())));
        }
        score.passed += 1;
    }
    Ok(None)
}

/// Puts the chip in `work`, with the candidate `from`'s own of what `[grade]`
/// lets it edit. What a build there made stays, to build on.
fn assemble(chip: &Chip, grade: &Grade, from: &Path, work: &Path) -> Gate<()> {
    ui::status("Grading", &from.display().to_string());
    ensure!(from.is_dir(), "{} is not a directory", from.display());
    if work.is_dir() {
        for entry in fs::read_dir(work)? {
            let entry = entry?;
            if entry.file_name() == "target" {
                continue;
            }
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
    }
    new::copy_chip(&chip.dir, work)?;
    let mut bytes = 0;
    for edit in &grade.edit {
        let theirs = match files(from, edit) {
            Ok(theirs) => theirs,
            Err(e) => return Ok(Err(Failed(format!("{e:#}")))),
        };
        // Theirs in place of the chip's, those they deleted gone.
        for old in files(work, edit)? {
            if !ohm_build::runs(&old) {
                fs::remove_file(work.join(old))?;
            }
        }
        for file in theirs {
            // The chip's own, whatever the candidate has.
            if ohm_build::runs(&file) || new::built(&file) {
                continue;
            }
            bytes += fs::metadata(from.join(&file))?.len();
            if bytes > MAX_BYTES {
                return Ok(Err(Failed(format!("more than {MAX_BYTES} bytes of files"))));
            }
            let to = work.join(&file);
            fs::create_dir_all(to.parent().unwrap_or(work))?;
            // Its contents alone, and not its mode.
            fs::write(&to, fs::read(from.join(&file))?)?;
        }
    }
    Ok(Ok(()))
}

/// The files of `edit`, a file or a directory of `root`, by their paths in
/// it. Fails on what is no plain file, as a link that leads out of it is
/// not, and on a name that a tool's command line could take for more.
fn files(root: &Path, edit: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    // A link anywhere on the way there too.
    let mut path = PathBuf::new();
    for part in edit.components() {
        path.push(part);
        match fs::symlink_metadata(root.join(&path)) {
            Ok(meta) if meta.is_symlink() => bail!("{} is a link", path.display()),
            Ok(_) => {}
            Err(_) => return Ok(found),
        }
    }
    let mut paths = vec![path];
    while let Some(path) = paths.pop() {
        let name = path.to_str().context("a file's name is not UTF-8")?;
        let plain = |c: char| c.is_ascii_alphanumeric() || "_-./".contains(c);
        ensure!(
            name.chars().all(plain) && !name.contains("/-"),
            "{name:?}: a file's name is letters, digits, _, - and ."
        );
        let kind = fs::symlink_metadata(root.join(&path))?.file_type();
        if kind.is_dir() {
            for entry in fs::read_dir(root.join(&path))? {
                let name = entry?.file_name();
                // What an editor or a cache left.
                if !name.to_string_lossy().starts_with('.') && name != "__pycache__" {
                    paths.push(path.join(name));
                }
            }
        } else {
            let special = kind.is_symlink() || !root.join(&path).is_file();
            ensure!(!special, "{name} is not a plain file");
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

/// Synthesizes the candidate.
fn synthesize(kit: &Kit, project: &Project, timeout: u64) -> Gate<Synth> {
    let began = Instant::now();
    ui::status("Synthesizing", project.name());
    let (yosys, log) = synth::command(kit, project)?;
    if let Err(Failed(why)) = limited(&yosys, timeout, &[])? {
        let why = format!("synthesis {why}; its log is {}", log.display());
        return Ok(Err(Failed(why)));
    }
    let went = match synth::read(project) {
        // A macro has its delay from the clock, and logic within hides there.
        Ok(synth) if synth.unclocked => Err(Failed("a ram_block is read with no clock".to_owned())),
        went => went.map_err(|e| Failed(format!("{e:#}"))),
    };
    ui::status("Synthesized", &format!("in {}", ui::since(began)));
    Ok(went)
}

/// Runs the chip's tests on the candidate's netlist, and returns the
/// metrics they reported.
fn simulate(
    kit: &Kit,
    project: &Project,
    timeout: u64,
    seed: u64,
    metrics: &Path,
) -> Gate<BTreeMap<String, f64>> {
    let began = Instant::now();
    ui::status("Testing", &format!("{}'s netlist", project.name()));
    let cargo = project.cargo(kit, &["test", "--quiet"]);
    let env = [
        ("OHM_METRICS", metrics.as_os_str().to_owned()),
        ("OHM_SEED", seed.to_string().into()),
    ];
    if let Err(Failed(why)) = limited(&cargo, timeout, &env)? {
        return Ok(Err(Failed(format!("the tests {why}"))));
    }
    ui::status("Tested", &format!("in {}", ui::since(began)));
    if metrics.is_file() {
        parse(&fs::read_to_string(metrics)?).map(Ok)
    } else {
        Ok(Ok(BTreeMap::new()))
    }
}

/// Times the candidate's RTL, as cells of a library.
fn time(kit: &Kit, project: &Project, grade: &Grade) -> Gate<Measured> {
    let began = Instant::now();
    ui::status("Timing", project.name());
    let went = match timing::measure(kit, project, grade.timing_runs, grade.timeout) {
        Ok(measured) => Ok(measured),
        Err(e) if e.is::<TooLong>() => Err(Failed(e.to_string())),
        Err(e) => return Err(e),
    };
    ui::status("Timed", &format!("in {}", ui::since(began)));
    Ok(went)
}

/// The metrics tests reported, a line each: `NAME VALUE`.
fn parse(text: &str) -> Result<BTreeMap<String, f64>> {
    let mut metrics = BTreeMap::new();
    for line in text.lines() {
        let (name, value) = (line.split_once(' '))
            .and_then(|(name, value)| Some((name, value.parse::<f64>().ok()?)))
            .ok_or_else(|| anyhow!("a test reported {line:?}"))?;
        ensure!(
            !(SYNTH_METRICS.contains(&name) || TIMING_METRICS.contains(&name)),
            "a test reported {name}, which synthesis measures"
        );
        ensure!(
            metrics.insert(name.to_owned(), value).is_none(),
            "two tests reported {name}"
        );
    }
    Ok(metrics)
}

/// Checks that each metric of `grade` has a value that can be scored, within
/// its limit.
fn limits(grade: &Grade, metrics: &BTreeMap<String, f64>) -> Gate<()> {
    for (name, metric) in &grade.metric {
        let value = *(metrics.get(name))
            .with_context(|| format!("no test reported {name}, which [grade] scores"))?;
        if !(value.is_finite() && value > 0.0) {
            return Ok(Err(Failed(format!("{name} is {value}"))));
        }
        if !metric.within(value) {
            let limit = metric.limit.unwrap_or(f64::NAN);
            return Ok(Err(Failed(format!("{name} is {value}, past {limit}"))));
        }
    }
    Ok(Ok(()))
}

/// The product of each metric's gain to the power of its weight.
fn reward(grade: &Grade, metrics: &BTreeMap<String, f64>) -> f64 {
    let gain = |(name, m): (&String, &ohm_build::Metric)| {
        metrics.get(name).map(|v| m.gain(*v).powf(m.weight))
    };
    grade.metric.iter().filter_map(gain).product()
}

/// The score as Harbor and others read it: an object of numbers alone. Its
/// `reward`; how many gates passed, and whether each did; each metric, and
/// each one's gain, `<metric>_gain`.
fn json_of(grade: &Grade, score: &Score, gates: &[&str], reward: f64) -> Map<String, Value> {
    let mut object = Map::new();
    object.insert("reward".to_owned(), reward.into());
    object.insert("gates_passed".to_owned(), score.passed.into());
    for (i, gate) in gates.iter().enumerate() {
        object.insert(format!("gate_{gate}"), u8::from(i < score.passed).into());
    }
    for (name, value) in &score.metrics {
        object.insert(name.clone(), (*value).into());
        if let Some(metric) = grade.metric.get(name) {
            object.insert(format!("{name}_gain"), metric.gain(*value).into());
        }
    }
    // No JSON number is infinite or not a number.
    object.retain(|_, v| v.is_number());
    object
}

/// Runs `command` for up to `timeout` seconds, with `env` besides its own.
/// It is the candidate's failure if it fails or takes too long, and the
/// grader's if it could not run or was killed, as when memory runs out.
fn limited(command: &Command, timeout: u64, env: &[(&str, std::ffi::OsString)]) -> Gate<()> {
    let mut limited = Command::new("timeout");
    limited
        .arg("--kill-after=10")
        .arg(timeout.to_string())
        .arg(command.get_program())
        .args(command.get_args());
    for (name, value) in command.get_envs() {
        if let Some(value) = value {
            limited.env(name, value);
        }
    }
    for (name, value) in env {
        limited.env(name, value);
    }
    if let Some(dir) = command.get_current_dir() {
        limited.current_dir(dir);
    }
    let program = command.get_program().to_string_lossy();
    let status = limited
        .status()
        .with_context(|| program.clone().into_owned())?;
    Ok(match status.code() {
        Some(0) => Ok(()),
        Some(124) => Err(Failed(format!("took more than {timeout} s"))),
        // timeout's own, and a shell's of a signal.
        None | Some(125..=127 | 128..) => bail!("{program}: {status}"),
        Some(_) => Err(Failed("failed".to_owned())),
    })
}

#[cfg(test)]
mod tests {
    use super::{files, parse, reward};
    use ohm_build::Grade;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ohm-grade-{name}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(dir.join("rtl/sub")).unwrap();
        fs::write(dir.join("rtl/a.sv"), "a").unwrap();
        fs::write(dir.join("rtl/sub/b.sv"), "b").unwrap();
        dir
    }

    #[test]
    fn a_candidates_files_are_plain_ones() {
        let dir = temp("plain");
        let rtl = Path::new("rtl/");
        let found = files(&dir, rtl).unwrap();
        assert_eq!(found, [Path::new("rtl/a.sv"), Path::new("rtl/sub/b.sv")]);
        assert!(files(&dir, Path::new("sw")).unwrap().is_empty());

        let bad = dir.join("rtl/x;exec y.sv");
        fs::write(&bad, "").unwrap();
        assert!(files(&dir, rtl).is_err(), "a name Yosys would run");
        fs::remove_file(bad).unwrap();

        std::os::unix::fs::symlink("/etc/passwd", dir.join("rtl/l.sv")).unwrap();
        assert!(files(&dir, rtl).is_err(), "a link");
        fs::remove_file(dir.join("rtl/l.sv")).unwrap();

        std::os::unix::fs::symlink("rtl", dir.join("sw")).unwrap();
        assert!(files(&dir, Path::new("sw/")).is_err(), "a linked directory");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_reward_is_the_product_of_weighted_gains() {
        let grade: Grade = toml::from_str(
            "edit = [\"rtl/\"]\n[metric.cycles]\nbaseline = 100\n\
             [metric.area]\nbaseline = 10\nweight = 0.5\n[metric.depth]\nbaseline = 9\nweight = 0",
        )
        .unwrap();
        let of = |cycles, area, depth| {
            let metrics = [("cycles", cycles), ("area", area), ("depth", depth)];
            reward(&grade, &metrics.map(|(n, v)| (n.to_owned(), v)).into())
        };
        assert!((of(100.0, 10.0, 9.0) - 1.0).abs() < 1e-9);
        assert!((of(50.0, 40.0, 90.0) - 1.0).abs() < 1e-9);
        assert!((of(25.0, 10.0, 1.0) - 4.0).abs() < 1e-9);
    }

    #[test]
    fn a_metric_is_reported_once() {
        let one = BTreeMap::from([("cycles".to_owned(), 12.0)]);
        assert_eq!(parse("cycles 12\n").unwrap(), one);
        assert!(parse("cycles 12\ncycles 9\n").is_err());
        assert!(parse("area 1\n").is_err());
        assert!(parse("cycles\n").is_err());
    }
}
