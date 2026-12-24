//! Records the commit ohm is built from, for the kit a release binary
//! clones and for `ohm --version`: `$OHM_COMMIT`, or the checkout's.

use std::process::Command;

fn main() {
    let git = |args: &[&str]| {
        let out = Command::new("git").args(args).output().ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    println!("cargo::rerun-if-env-changed=OHM_COMMIT");
    if let Some(dir) = git(&["rev-parse", "--git-dir"]) {
        println!("cargo::rerun-if-changed={dir}/HEAD");
        if let Some(head) = git(&["symbolic-ref", "-q", "HEAD"]) {
            println!("cargo::rerun-if-changed={dir}/{head}");
        }
    }
    let mut version = env!("CARGO_PKG_VERSION").to_owned();
    let commit = std::env::var("OHM_COMMIT").ok();
    if let Some(commit) = commit.or_else(|| git(&["rev-parse", "HEAD"])) {
        println!("cargo::rustc-env=OHM_COMMIT={commit}");
        version = format!("{version} ({})", commit.get(..12).unwrap_or(&commit));
    }
    println!("cargo::rustc-env=OHM_VERSION={version}");
}
