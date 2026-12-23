//! What a test has to do with `ohm grade`: it reports what it measures, and
//! draws its data from the grader's seed.

use std::io::Write as _;

/// The file `ohm grade` reads metrics from.
const METRICS: &str = "OHM_METRICS";
const SEED: &str = "OHM_SEED";
const PERIOD: &str = "OHM_PERIOD_PS";

/// Reports that metric `name` of `[grade]` is `value`, to `ohm grade` if it
/// runs the test, and on stdout, which `ohm test -- --nocapture` shows.
///
/// Measure in simulated cycles, or time by `period_ps`, by the test's own
/// count of them and not a register of the chip's, which a candidate may have
/// say anything.
pub fn metric(name: &str, value: u64) {
    println!("metric {name} = {value}");
    let Some(path) = std::env::var_os(METRICS) else {
        return;
    };
    // One write, whole, beside those of other tests.
    let line = format!("{name} {value}\n");
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&path)
        .and_then(|mut file| file.write_all(line.as_bytes()))
        .unwrap_or_else(|e| panic!("{METRICS}: {e}"));
}

/// The seed to make a test's data from: `ohm grade --seed`'s, else 1.
pub fn seed() -> u64 {
    std::env::var(SEED).map_or(1, |seed| {
        seed.parse().unwrap_or_else(|e| panic!("{SEED}: {e}"))
    })
}

/// The clock's period, in ps: what `ohm grade` found the chip can have, if
/// `[grade]` has it timed, and else that of 1 GHz. A chip's speed is its
/// cycles by this.
pub fn period_ps() -> u64 {
    std::env::var(PERIOD).map_or(1000, |ps| {
        ps.parse().unwrap_or_else(|e| panic!("{PERIOD}: {e}"))
    })
}
