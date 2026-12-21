//! A chip's image, built from its `Dockerfile` with Docker, and ohm's
//! registry, a Docker container on the host that k3s in a guest pulls the
//! image from as `ohm.local/NAME`.

use crate::ui;
use anyhow::{Context, Result, bail};
use ohm_build::{Chip, Kit};
use ohm_cache::run;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

/// The registry's container, and its volume.
const REGISTRY: &str = "ohm-registry";

/// What a guest needs for Kubernetes.
pub(crate) struct Kubernetes {
    /// The registry's address on the host.
    pub(crate) registry: String,
    /// The disk k3s keeps its images on, from run to run.
    pub(crate) images: PathBuf,
}

impl Kubernetes {
    /// Builds the image of `chip`'s `dockerfile` and pushes it, with
    /// k3s's pause image, to the registry, which it starts unless it is
    /// running; makes the disk of images in `out` unless it is there.
    pub(crate) fn prepare(kit: &Kit, chip: &Chip, dockerfile: &Path, out: &Path) -> Result<Self> {
        let k3s = &kit.toolchain.spec.k3s;
        let registry = registry(&k3s.registry)?;
        let image = format!("{registry}/{}", chip.name);
        ui::status("Building", &format!("image {}", chip.name));
        run(docker(&["build", "--quiet", "--tag", &image, "--file"])
            .arg(dockerfile)
            .arg(&chip.dir))?;
        run(&mut docker(&["push", "--quiet", &image]))?;
        let pause = format!("{registry}/pause");
        if run(&mut docker(&["image", "inspect", &k3s.pause])).is_err() {
            run(&mut docker(&["pull", "--quiet", &k3s.pause]))?;
        }
        run(&mut docker(&["tag", &k3s.pause, &pause]))?;
        run(&mut docker(&["push", "--quiet", &pause]))?;
        let images = out.join("images.ext4");
        if !images.exists() {
            run(Command::new("mke2fs")
                .args(["-q", "-t", "ext4", "-L", "ohm-images"])
                .arg(&images)
                .arg("64G"))?;
        }
        Ok(Self { registry, images })
    }
}

/// The registry's address, once it is running `image`.
fn registry(image: &str) -> Result<String> {
    let state = run(&mut docker(&[
        "inspect",
        "--format",
        "{{.Config.Image}} {{.State.Running}}",
        REGISTRY,
    ]));
    if state.ok().as_deref() != Some(&format!("{image} true")) {
        drop(run(&mut docker(&["rm", "--force", REGISTRY])));
        ui::status("Starting", "the registry");
        run(docker(&[
            "run",
            "--detach",
            "--name",
            REGISTRY,
            "--restart",
            "unless-stopped",
        ])
        .args(["--publish", "127.0.0.1::5000"])
        .args(["--volume", &format!("{REGISTRY}:/var/lib/registry"), image]))?;
    }
    let ports = run(&mut docker(&["port", REGISTRY, "5000/tcp"]))?;
    let addr = ports
        .lines()
        .next()
        .context("the registry's port")?
        .to_owned();
    for _ in 0..50 {
        if TcpStream::connect(&addr).is_ok() {
            return Ok(addr);
        }
        thread::sleep(Duration::from_millis(100));
    }
    bail!("the registry is not listening at {addr}")
}

fn docker(args: &[&str]) -> Command {
    let mut command = Command::new("docker");
    command.args(args);
    command
}
