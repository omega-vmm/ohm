//! Programs of a candidate's that a test runs, as a compiler for the chip's
//! programs is. They are not to be trusted with the grade: one could write
//! the score, or read what the test is about to ask of the chip.

use crate::grade;
use landlock::{
    ABI, Access as _, AccessFs, AccessNet, CompatLevel, Compatible as _, Ruleset, RulesetAttr as _,
    RulesetCreated, RulesetCreatedAttr as _, Scope, path_beneath_rules,
};
use std::path::Path;
use std::process::{Command, Stdio};

/// What a program needs to start: an interpreter and its libraries.
const SYSTEM: [&str; 6] = [
    "/usr",
    "/bin",
    "/lib",
    "/lib64",
    "/etc/ld.so.cache",
    "/dev/null",
];
/// The seconds it may take, and the bytes of memory.
const SECONDS: &str = "20";
const MEMORY: &str = "--as=2147483648";

/// Runs `command`, a program and its arguments, in `dir`, and returns what it
/// writes to stdout, or why it failed.
///
/// It can read `dir` and the system's programs, and nothing else: no other
/// file, and so no process's `/proc`. It writes no file, reaches no network,
/// and is given none of the environment, where the grader's seed is.
///
/// Landlock does that, which needs no privilege and so works in a container.
/// Panics if the kernel has none, and `ohm grade` then gives no score.
pub fn sandboxed(dir: &Path, command: &[&str]) -> Result<String, String> {
    let run = || {
        // It holds for this thread, and all it starts.
        if let Err(e) = restrict(dir) {
            grade::broken(&format!("no sandbox to run {command:?} in: {e}"));
        }
        Command::new("/usr/bin/timeout")
            .args(["--signal=KILL", SECONDS, "/usr/bin/prlimit", MEMORY])
            .args(["--nproc=4096", "--fsize=0", "--core=0", "--"])
            .args(command)
            .current_dir(dir)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .output()
    };
    let out = std::thread::scope(|s| s.spawn(run).join());
    let out = match out {
        Ok(out) => out.map_err(|e| format!("{command:?}: {e}"))?,
        Err(panic) => std::panic::resume_unwind(panic),
    };
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        return Err(format!("{command:?}: {}: {said}", out.status));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("{command:?}: {e}"))
}

fn restrict(dir: &Path) -> Result<(), landlock::RulesetError> {
    let read = AccessFs::from_read(ABI::V1);
    let rules = SYSTEM.iter().map(Path::new).chain([dir]);
    let ruleset: RulesetCreated = Ruleset::default()
        // Files are what it must have. The rest is of later kernels.
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(ABI::V1))?
        .set_compatibility(CompatLevel::BestEffort)
        .handle_access(AccessFs::from_all(ABI::V5))?
        .handle_access(AccessNet::from_all(ABI::V4))?
        .scope(Scope::from_all(ABI::V6))?
        .create()?;
    ruleset
        .add_rules(path_beneath_rules(rules, read))?
        .restrict_self()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::sandboxed;
    use std::path::{Path, PathBuf};

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ohm-sandbox-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("here"), "read").unwrap();
        dir
    }

    fn sh(dir: &Path, script: &str) -> Result<String, String> {
        sandboxed(dir, &["sh", "-c", script])
    }

    #[test]
    fn a_program_has_its_directory_and_what_it_says_is_returned() {
        let dir = dir("own");
        assert_eq!(sh(&dir, "cat here").unwrap(), "read");
        assert_eq!(
            sandboxed(&dir, &["python3", "-c", "print(6 * 7)"]).unwrap(),
            "42\n"
        );
        assert!(
            sh(&dir, "echo why >&2; exit 3")
                .unwrap_err()
                .contains("why")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn it_has_nothing_of_the_graders() {
        let (dir, other) = (dir("mine"), dir("graders"));
        let at = other.display();
        for script in [
            format!("cat {at}/here"),
            format!("echo 1 > {at}/here"),
            format!("rm {at}/here"),
            "echo 1 > new".to_owned(),
            "cat /etc/passwd".to_owned(),
            format!("cat /proc/{}/environ", std::process::id()),
            "ls /proc".to_owned(),
        ] {
            assert!(sh(&dir, &script).is_err(), "{script}");
        }
        assert_eq!(sh(&dir, "env | grep -c CARGO || true").unwrap(), "0\n");
        assert_eq!(std::fs::read(other.join("here")).unwrap(), b"read");
        // Nor is the test itself held to any of it.
        for dir in [dir, other] {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
