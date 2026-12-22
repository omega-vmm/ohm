//! What a block's timing comes to: whether it is in time, how it was before,
//! and the few registers that most of its long paths have in common.

use crate::trace::Step;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// How far the longest path of a block may move, as a part of it, by a change
/// that is not to do with it. Those of dpu0's nine blocks, each mapped in six
/// orders by `--seed`, were within this of each other nine times in ten; the
/// most was 17%.
const NOISE: f64 = 0.12;

/// A path of a pair of registers, whatever their bits: the longest.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct Path {
    pub(crate) from: String,
    pub(crate) to: String,
    pub(crate) ps: f64,
    /// Its gates, but not the buffers of nets of many pins.
    pub(crate) levels: usize,
    /// Where its time goes, if it is too long.
    pub(crate) spent: Option<Spent>,
}

/// Where a path's time goes, in ps.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct Spent {
    /// A flip-flop's clock to its output, or a RAM's access.
    pub(crate) start: f64,
    pub(crate) gates: f64,
    /// Buffers of nets of many pins.
    pub(crate) buffers: f64,
    pub(crate) setup: f64,
    /// Its net of the most pins, and how many.
    pub(crate) widest: (String, usize),
}

/// Paths too long that begin, or end, at one register.
#[derive(Debug, Serialize)]
pub(crate) struct Cause {
    pub(crate) register: String,
    pub(crate) begins: bool,
    /// How many, of those no cause before it has.
    pub(crate) pairs: usize,
    pub(crate) longest: Path,
    /// The longest path once this and those before it are gone. Only each
    /// end's longest path is known, so there may be a longer.
    pub(crate) then_ps: f64,
    pub(crate) rtl: Vec<Step>,
}

/// The causes of `paths`, the longest first, being over `limit`. Each is of
/// the longest path left: its beginning or its end, whichever has more.
pub(crate) fn causes(paths: &[Path], limit: f64) -> Vec<Cause> {
    let mut left: Vec<_> = paths.iter().collect();
    let mut causes = Vec::new();
    while let Some(&longest) = left.first().filter(|p| p.ps > limit) {
        let (from, to) = (without_bits(&longest.from), without_bits(&longest.to));
        let count = |same: &dyn Fn(&Path) -> bool| {
            (left.iter()).filter(|p| p.ps > limit && same(p)).count()
        };
        let begin = count(&|p| without_bits(&p.from) == from);
        let end = count(&|p| without_bits(&p.to) == to);
        let begins = begin >= end;
        left.retain(|p| {
            if begins {
                without_bits(&p.from) != from
            } else {
                without_bits(&p.to) != to
            }
        });
        causes.push(Cause {
            register: if begins { from } else { to },
            begins,
            pairs: begin.max(end),
            longest: longest.clone(),
            then_ps: left.first().map_or(0.0, |p| p.ps),
            rtl: Vec::new(),
        });
    }
    causes
}

/// Whether a block is in time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Verdict {
    /// By every recipe, and by more than chance could take away.
    Passes,
    /// By the best recipe, but not to be counted on.
    Borderline,
    Fails,
}

impl Verdict {
    pub(crate) fn of(longest: &[f64], limit: f64) -> Self {
        let best = longest.iter().copied().fold(f64::INFINITY, f64::min);
        if best > limit {
            Self::Fails
        } else if best * (1.0 + NOISE) > limit || longest.iter().any(|ps| *ps > limit) {
            Self::Borderline
        } else {
            Self::Passes
        }
    }
}

/// How a block's longest path compares with its last run's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Change {
    /// The block is the same.
    None,
    Shorter,
    Longer,
    /// Too little to tell from chance.
    Noise,
}

impl Change {
    pub(crate) fn of(before: f64, now: f64) -> Self {
        if (now - before).abs() <= NOISE * before {
            Self::Noise
        } else if now < before {
            Self::Shorter
        } else {
            Self::Longer
        }
    }
}

/// The longest path of each pair of registers, of `paths`, the longest first.
pub(crate) fn pairs(mut paths: Vec<Path>) -> Vec<Path> {
    paths.sort_by(|a, b| b.ps.total_cmp(&a.ps));
    let mut seen = HashSet::new();
    paths.retain(|p| {
        let pair = (without_bits(&p.from), without_bits(&p.to));
        seen.insert(pair)
    });
    paths
}

/// `name` without the numbers in brackets.
pub(crate) fn without_bits(name: &str) -> String {
    let mut parts = name.split('[');
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        out.push('[');
        out.push_str(part.trim_start_matches(|c: char| c.is_ascii_digit()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(from: &str, to: &str, ps: f64) -> Path {
        Path {
            from: from.into(),
            to: to.into(),
            ps,
            ..Path::default()
        }
    }

    #[test]
    fn registers_are_told_apart_without_their_bits() {
        assert_eq!(without_bits("g[2].a_q[13]"), "g[].a_q[]");
        assert_eq!(without_bits("m (RAM) D[1]"), "m (RAM) D[]");
        assert_eq!(without_bits("a"), "a");
        let all = vec![path("a[0]", "b[0]", 5.0), path("a[1]", "b[7]", 9.0)];
        let pairs = pairs(all);
        assert!(pairs.len() == 1 && pairs[0].to == "b[7]");
    }

    #[test]
    fn a_cause_is_what_the_longest_paths_share() {
        let paths = pairs(vec![
            path("a[1]", "x[0]", 1300.0),
            path("a[0]", "y[0]", 1200.0),
            path("b[0]", "z[0]", 1100.0),
            path("c[0]", "z[1]", 1000.0),
            path("a[0]", "z[0]", 950.0),
            path("d[0]", "x[0]", 800.0),
        ]);
        let causes = causes(&paths, 900.0);
        let of: Vec<_> = (causes.iter())
            .map(|c| (&*c.register, c.begins, c.pairs, c.then_ps))
            .collect();
        assert_eq!(of, [("a[]", true, 3, 1100.0), ("z[]", false, 2, 800.0)]);
        assert!((causes[0].longest.ps - 1300.0).abs() < 1e-9);
    }

    #[test]
    fn a_block_that_chance_could_make_late_is_borderline() {
        assert_eq!(Verdict::of(&[700.0, 800.0], 900.0), Verdict::Passes);
        assert_eq!(Verdict::of(&[700.0, 901.0], 900.0), Verdict::Borderline);
        assert_eq!(Verdict::of(&[850.0, 860.0], 900.0), Verdict::Borderline);
        assert_eq!(Verdict::of(&[950.0, 901.0], 900.0), Verdict::Fails);
    }

    #[test]
    fn a_small_change_is_noise() {
        assert_eq!(Change::of(1000.0, 1100.0), Change::Noise);
        assert_eq!(Change::of(1000.0, 800.0), Change::Shorter);
        assert_eq!(Change::of(1000.0, 1200.0), Change::Longer);
    }
}
