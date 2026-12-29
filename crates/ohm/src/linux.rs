//! What takes Linux, done in Docker where the host has not what it takes: a
//! module of the guest's kernel, whose headers have programs for Linux, and
//! which omega-vmm fetches for x86-64 alone; and a disk's ext4.

use anyhow::{Context, Result};
use ohm_build::Kit;
use ohm_cache::run;
use std::path::Path;
use std::process::Command;

/// Ubuntu, of the guest's release.
const UBUNTU: &str = "docker.io/library/ubuntu:24.04@sha256:541f4bc68ba6724c7bbf055e3f8e9fd1be134f690a5521a22e7904249ed82f09";

/// Whether the host builds modules for the guest's kernel itself.
pub(crate) const BUILDS_MODULES: bool = cfg!(all(target_os = "linux", target_arch = "x86_64"));

/// The compiler the guest's kernel is built with.
pub(crate) const CC: &str = if cfg!(target_arch = "aarch64") {
    "aarch64-linux-gnu-gcc-13"
} else {
    "x86_64-linux-gnu-gcc-13"
};

/// `make`, with a kernel `kver`'s build directory to follow `-C`, in a
/// container that has `dir` where the host does, and the headers at
/// `headers(kver)`.
pub(crate) fn make(kit: &Kit, kver: &str, dir: &Path) -> Result<Command> {
    let pool = &kit.toolchain.spec.ubuntu.pool;
    // https://snapshot.ubuntu.com/ubuntu/SNAPSHOT/pool/main
    let snapshot = (pool.split('/').nth(4)).with_context(|| format!("{pool}: no snapshot"))?;
    let context = kit.root.join("crates/ohm/linux");
    let image = run(Command::new("docker")
        .args(["build", "--quiet", "--build-arg"])
        .arg(format!("BASE={UBUNTU}"))
        .arg("--build-arg")
        .arg(format!("KVER={kver}"))
        .arg("--build-arg")
        .arg(format!("SNAPSHOT={snapshot}"))
        .arg(context))?;
    let mut make = container(dir)?;
    make.args([image.trim(), "make"]);
    Ok(make)
}

/// Kernel `kver`'s build directory, in `make`'s container.
pub(crate) fn headers(kver: &str) -> String {
    format!("/usr/src/linux-headers-{kver}")
}

/// `mke2fs`, to make a disk in `dir`.
pub(crate) fn mke2fs(dir: &Path) -> Result<Command> {
    if cfg!(target_os = "linux") {
        return Ok(Command::new("mke2fs"));
    }
    let mut mke2fs = container(dir)?;
    mke2fs.args([UBUNTU, "mke2fs"]);
    Ok(mke2fs)
}

/// `docker run` as this user, with `dir` where the host has it; an image and
/// its command are to follow.
fn container(dir: &Path) -> Result<Command> {
    let user = format!(
        "{}:{}",
        run(Command::new("id").arg("-u"))?,
        run(Command::new("id").arg("-g"))?
    );
    let mut docker = Command::new("docker");
    docker
        .args(["run", "--rm", "--user", &user, "--volume"])
        .arg(format!("{0}:{0}", dir.display()));
    Ok(docker)
}
