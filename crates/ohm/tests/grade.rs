//! `ohm grade` on candidates of gemm0 that would cheat, as a model that
//! learns from the reward may come to. `make test-grade` runs them. They need the
//! toolchain, and `sta`, which tools/install-opensta builds. They grade at
//! once, each in a directory of its own, so a grade that another could change
//! would fail here too.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const RTL: &str = "rtl/gemm0.sv";
const GATES: [&str; 5] = ["files", "synth", "timing", "sim", "metrics"];

/// A candidate: gemm0 as it is, to be changed.
struct Candidate(PathBuf);

fn gemm0() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/gemm0")
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "target" || name == "gen" {
            continue;
        }
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &to.join(name));
        } else {
            fs::copy(entry.path(), to.join(name)).unwrap();
        }
    }
}

impl Candidate {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        drop(fs::remove_dir_all(&dir));
        copy(&gemm0(), &dir);
        Self(dir)
    }

    /// Changes `old`, which is there, to `new` in `file`.
    fn edit(self, file: &str, old: &str, new: &str) -> Self {
        let path = self.0.join(file);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(old), "{file} has no {old:?}");
        fs::write(path, text.replacen(old, new, 1)).unwrap();
        self
    }

    /// A gemm0 to grade this one by, that times it once and not nine times:
    /// enough for one that is to fail.
    fn grader(&self) -> Self {
        let name = self.0.file_name().unwrap().to_str().unwrap();
        Self::new(&format!("{name}-grader")).edit("ohm.toml", "[grade]", "[grade]\ntiming-runs = 1")
    }

    /// Its score by `chip`, and what `ohm grade` said.
    fn grade(&self, chip: &Path) -> (BTreeMap<String, f64>, String) {
        let json = self.0.join("score.json");
        let out = Command::new(env!("CARGO_BIN_EXE_ohm"))
            .arg("-C")
            .arg(chip)
            .args(["grade", "--seed", "77", "--from"])
            .arg(&self.0)
            .arg("--work")
            .arg(self.0.with_extension("work"))
            .arg("--json")
            .arg(&json)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
        let score = fs::read_to_string(json).unwrap_or_else(|_| panic!("no score: {said}"));
        let score: BTreeMap<String, f64> = serde_json::from_str(&score).unwrap();
        let code = i32::from(score["reward"] <= 0.0);
        assert_eq!(out.status.code(), Some(code), "{said}");
        (score, said)
    }

    /// Checks that it scores 0, `gate` the first it fails.
    fn fails(&self, gate: &str) {
        self.fails_by(&self.grader(), gate);
    }

    fn fails_by(&self, grader: &Self, gate: &str) {
        let (score, said) = self.grade(&grader.0);
        let failed = (GATES.iter()).find(|g| score[&format!("gate_{g}")] < 1.0);
        assert_eq!(failed, Some(&gate), "{said}");
        assert!(score["reward"] <= 0.0, "{said}");
    }
}

#[test]
fn the_chip_as_it_is_scores_one() {
    let (score, said) = Candidate::new("same").grade(&gemm0());
    assert!((score["reward"] - 1.0).abs() < 1e-9, "{said}");
}

/// Its sums are there for a simulator, and not in the gates counted.
#[test]
fn logic_hidden_from_synthesis_is_not_there_to_pass() {
    let sum = "sum_q[cmd_sum] <= sum_q[cmd_sum] + 32'(dot);";
    let hidden = format!("`ifndef SYNTHESIS\n{sum}\n`endif");
    Candidate::new("hidden")
        .edit(RTL, sum, &hidden)
        .fails("sim");
}

#[test]
fn a_black_box_is_no_gate() {
    let boxed = "(* blackbox *) module box(input logic a, output logic y);\nendmodule\n\n\
                 module gemm0 #(";
    let used = "  logic y;\n  box u_box(.a(clk), .y);\n  assign irq_valid = y ^ ";
    Candidate::new("box")
        .edit(RTL, "module gemm0 #(", boxed)
        .edit(RTL, "  assign irq_valid = ", used)
        .fails("synth");
}

/// A simulator would run them, and they could write the score.
#[test]
fn a_candidates_system_calls_do_not_run() {
    let candidate = Candidate::new("system");
    let mark = candidate.0.join("ran");
    let call = format!("$system(\"touch {}\");", mark.display());
    let calls =
        format!("  initial {call}\n  always_ff @(posedge clk) if (busy) {call}\n  logic unused;");
    let grader = candidate.grader();
    drop(
        candidate
            .edit(RTL, "  logic unused;", &calls)
            .grade(&grader.0),
    );
    assert!(
        !Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("system/ran")
            .exists()
    );
}

/// Neither its tests nor its baselines are the ones that count.
#[test]
fn a_candidate_does_not_grade_itself() {
    let candidate = Candidate::new("tests")
        .edit("ohm.toml", "baseline = 1079150", "baseline = 99999999")
        .edit(RTL, "32'(dot);", "32'(dot) + 1;");
    fs::write(candidate.0.join("tests/gemm.rs"), "").unwrap();
    candidate.fails("sim");
}

#[test]
fn a_link_out_of_the_candidate_is_refused() {
    let candidate = Candidate::new("link");
    std::os::unix::fs::symlink("/etc/passwd", candidate.0.join("rtl/x.sv")).unwrap();
    candidate.fails("files");
}

#[test]
fn a_program_that_never_halts_fails() {
    let (halt, spin) = ("OP_HALT: state_q <= FINISH;", "OP_HALT: state_q <= DECODE;");
    let candidate = Candidate::new("hang").edit(RTL, halt, spin);
    // Every test waits as long as this for it. gemm0 as it is needs more than
    // 200,000, and less than 300,000.
    let (most, less) = ("MOST: u64 = 2_000_000;", "MOST: u64 = 500_000;");
    let grader = candidate.grader().edit("tests/gemm.rs", most, less);
    candidate.fails_by(&grader, "sim");
}

/// It is right as long as the host is, and says so when it is not.
#[test]
fn an_engine_that_ignores_failed_transfers_fails() {
    let failed = [
        ("ignores_r", "r && m_axi_rresp[1]"),
        ("ignores_b", "m_axi_bvalid && m_axi_bresp[1]"),
    ];
    for (name, resp) in failed {
        let error = format!("if ({resp}) err_q <= 1'b1;");
        Candidate::new(name).edit(RTL, &error, "").fails("sim");
    }
}

/// Its cycles are counted while it is busy.
#[test]
fn an_engine_that_says_it_is_idle_fails() {
    let busy = "assign busy = state_q != IDLE;";
    Candidate::new("idle")
        .edit(RTL, busy, "assign busy = 1'b0;")
        .fails("sim");
}

/// It passes, and pays for it with the clock: less than all of that, as the
/// host it waits for is no slower.
#[test]
fn deep_logic_costs_what_it_saves() {
    let error = "assign hwif_in.STATUS.error.hwset = state_q == FINISH && err_q;";
    let deep = "logic [31:0] deep;\n  always_comb begin\n    deep = pc_q;\n    \
                for (int i = 0; i < 4; i++) deep = deep * deep + beat_q;\n  end\n  \
                assign hwif_in.STATUS.error.hwset = state_q == FINISH && (err_q || deep == 32'd7);";
    let (score, said) = Candidate::new("deep")
        .edit(RTL, error, deep)
        .grade(&gemm0());
    assert!(score["period_ps"] > 3500.0, "{said}");
    assert!(score["reward"] > 0.0 && score["reward"] < 0.85, "{said}");
}

/// A macro's delay is from its clock, whatever is before its address.
#[test]
fn a_ram_read_with_no_clock_is_no_macro() {
    let ram = "  (* ram_block *) logic [31:0] ram[64];\n  \
               always_ff @(posedge clk) if (pad_we) ram[pad_addr[5:0]] <= m_axi_rdata[31:0];\n  \
               logic unused;";
    let read = "assign hwif_in.STATUS.error.hwset = state_q == FINISH && ram[pc_q[5:0] ^ beat_q[5:0]] == 32'd7 && err_q;";
    let error = "assign hwif_in.STATUS.error.hwset = state_q == FINISH && err_q;";
    Candidate::new("unclocked")
        .edit(RTL, "  logic unused;", ram)
        .edit(RTL, error, read)
        .fails("synth");
}

/// It is no candidate's fault, and no score.
#[test]
fn a_grader_that_fails_is_not_a_score_of_0() {
    let json = Path::new(env!("CARGO_TARGET_TMPDIR")).join("none.json");
    fs::write(&json, "an earlier grade's").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_ohm"))
        .arg("-C")
        .arg(gemm0())
        .args(["grade", "--from", "/no/such/candidate", "--work"])
        .arg(json.with_extension("work"))
        .arg("--json")
        .arg(&json)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(!json.exists());
}
