//! `ohm-guest agent`: omega-vmm's `guest-agent`, which is beside it, with
//! what a command of ohm's has for its environment: `kubectl` and `helm` in
//! reach, and root's home.

use anyhow::{Context, Result};
use std::os::unix::process::CommandExt;
use std::process::Command;

/// The system's; `/opt/ohm/bin`, where ohm puts a chip's guest files; and
/// `/run/ohm`, ohm's own programs.
const PATH: &str =
    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/opt/ohm/bin:/run/ohm";

/// k3s's kubeconfig, for `kubectl` and `helm`.
const KUBECONFIG: &str = "/etc/rancher/k3s/k3s.yaml";

pub(crate) fn run() -> Result<()> {
    let agent = std::env::current_exe()?.with_file_name("guest-agent");
    let failed = Command::new(&agent)
        .env("PATH", PATH)
        .env("KUBECONFIG", KUBECONFIG)
        .env("HOME", "/root")
        .current_dir("/root")
        .exec();
    Err(failed).with_context(|| agent.display().to_string())
}
