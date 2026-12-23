//! `[grade]` of a chip's `ohm.toml`: how `ohm grade` scores a candidate, a
//! copy of the chip that someone, or some model, has changed.
//!
//! ```toml
//! [grade]
//! edit = ["rtl/", "sw/"]          # what of a candidate is graded
//!
//! [grade.metric.cycles]           # as a test reports it
//! baseline = 51200
//!
//! [grade.metric.area]             # as synthesis does
//! baseline = 21900
//! limit = 40000                   # more fails, however fast it is
//! weight = 0.5
//! ```

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

/// The metrics synthesis gives; a test may report any other.
pub const SYNTH_METRICS: [&str; 5] = ["area", "cells", "flops", "ram_bits", "depth"];

/// Those `OpenSTA` and its library give, which are measured if `[grade]` has
/// one of them.
pub const TIMING_METRICS: [&str; 2] = ["period_ps", "area_um2"];

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Grade {
    /// The files and directories taken from a candidate. All else is the
    /// chip's own: its tests, its checks and this table among it.
    pub edit: Vec<PathBuf>,
    /// How long each stage has, in seconds: 1800 unless set.
    #[serde(default = "Grade::default_timeout")]
    pub timeout: u64,
    /// How many times the chip is mapped to be timed, for the median: 9 unless
    /// set.
    #[serde(default = "Grade::default_timing_runs")]
    pub timing_runs: u32,
    /// What is measured, by name.
    #[serde(default)]
    pub metric: BTreeMap<String, Metric>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Metric {
    /// Which way is better.
    #[serde(default)]
    pub goal: Goal,
    /// The chip's own, which scores 1.
    pub baseline: f64,
    /// The power its gain has in the reward: 1 unless set, and 0 for one
    /// that is only reported, or only limited.
    #[serde(default = "Metric::default_weight")]
    pub weight: f64,
    /// The worst that passes.
    pub limit: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Goal {
    #[default]
    Lower,
    Higher,
}

impl Metric {
    const fn default_weight() -> f64 {
        1.0
    }

    /// How many times better than the baseline `value` is.
    #[must_use]
    pub fn gain(&self, value: f64) -> f64 {
        match self.goal {
            Goal::Lower => self.baseline / value,
            Goal::Higher => value / self.baseline,
        }
    }

    /// Whether `value` is within the limit, if there is one.
    #[must_use]
    pub fn within(&self, value: f64) -> bool {
        self.limit.is_none_or(|limit| match self.goal {
            Goal::Lower => value <= limit,
            Goal::Higher => value >= limit,
        })
    }
}

impl Grade {
    const fn default_timeout() -> u64 {
        1800
    }

    const fn default_timing_runs() -> u32 {
        9
    }

    /// Whether a metric is one of `TIMING_METRICS`.
    #[must_use]
    pub fn timed(&self) -> bool {
        TIMING_METRICS.iter().any(|m| self.metric.contains_key(*m))
    }

    /// Checks that a candidate cannot change what grades it, nor what runs
    /// on the grader's host, and that each metric can be scored.
    pub(crate) fn check(&self) -> Result<(), String> {
        if self.edit.is_empty() {
            return Err("edit names nothing a candidate may change".to_owned());
        }
        if self.timing_runs == 0 {
            return Err("timing-runs is 0".to_owned());
        }
        for path in &self.edit {
            let shown = path.display();
            let Some(Component::Normal(first)) = path.components().next() else {
                return Err(format!("edit: {shown} is not a path in the chip"));
            };
            if !path.components().all(|c| matches!(c, Component::Normal(_))) {
                return Err(format!("edit: {shown} is not a path in the chip"));
            }
            let first = first.to_string_lossy();
            let grades = ["tests", "guest", "target", "ohm.toml", "ohm.lock"];
            if grades.contains(&&*first) {
                return Err(format!("edit: {shown} is what a candidate is graded by"));
            }
            if first == "src" || first == "Dockerfile" || runs(path) {
                return Err(format!("edit: {shown} would run on the grader's host"));
            }
        }
        for (name, metric) in &self.metric {
            let valid = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
            if name.is_empty() || !name.chars().all(valid) {
                return Err(format!(
                    "metric.{name}: a name is lower case letters, digits and _"
                ));
            }
            if !(metric.baseline.is_finite() && metric.baseline > 0.0) {
                return Err(format!("metric.{name}: the baseline is not above 0"));
            }
            if !(metric.weight.is_finite() && metric.weight >= 0.0) {
                return Err(format!("metric.{name}: the weight is below 0"));
            }
            if !metric.within(metric.baseline) {
                return Err(format!("metric.{name}: the baseline is past the limit"));
            }
        }
        Ok(())
    }
}

/// Whether `path`, a file of a chip's, is run by its build on the host: a
/// makefile, or `SystemRDL`, which may have Perl in it.
#[must_use]
pub fn runs(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default();
    ["Kbuild", "Makefile", "makefile", "GNUmakefile"].contains(&&*name.to_string_lossy())
        || path.extension().is_some_and(|e| e == "rdl")
}

#[cfg(test)]
mod tests {
    use super::{Goal, Grade};

    fn grade(toml: &str) -> Result<Grade, String> {
        let grade: Grade = toml::from_str(toml).map_err(|e| e.to_string())?;
        grade.check().map(|()| grade)
    }

    #[test]
    fn a_candidate_cannot_edit_what_grades_it() {
        assert!(grade(r#"edit = ["rtl/", "sw/", "driver/dpu.c"]"#).is_ok());
        for bad in [
            "tests/",
            "guest/x",
            "ohm.toml",
            "regs.rdl",
            "driver/Kbuild",
            "src/lib.rs",
            "../rtl",
            "/etc",
            "rtl/../tests",
            ".",
        ] {
            assert!(grade(&format!("edit = [{bad:?}]")).is_err(), "{bad}");
        }
        assert!(grade("edit = []").is_err());
    }

    #[test]
    fn a_gain_is_over_the_baseline_whichever_way_is_better() {
        let g = grade(
            "edit = [\"rtl/\"]\n[metric.cycles]\nbaseline = 100\nlimit = 150\n\
             [metric.gbps]\nbaseline = 100\ngoal = \"higher\"",
        )
        .unwrap();
        let (cycles, gbps) = (g.metric["cycles"], g.metric["gbps"]);
        assert_eq!(gbps.goal, Goal::Higher);
        assert!((cycles.gain(50.0) - 2.0).abs() < 1e-9);
        assert!((gbps.gain(50.0) - 0.5).abs() < 1e-9);
        assert!(cycles.within(150.0) && !cycles.within(151.0));
    }

    #[test]
    fn a_metric_that_cannot_be_scored_is_refused() {
        for bad in [
            "baseline = 0",
            "baseline = 2\nlimit = 1",
            "baseline = 1\nweight = -1",
        ] {
            let toml = format!("edit = [\"rtl/\"]\n[metric.x]\n{bad}");
            assert!(grade(&toml).is_err(), "{bad}");
        }
    }
}
