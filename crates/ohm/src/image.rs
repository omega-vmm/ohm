//! A chip's image, built from its `Dockerfile` with Docker, and ohm's
//! registry, a Docker container on the host that k3s in a guest pulls the
//! image from as `ohm.local/NAME`; and the chip's Helm chart, packaged.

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
    /// The chip's chart, packaged as `NAME.tgz`.
    pub(crate) chart: Option<PathBuf>,
}

impl Kubernetes {
    /// Builds the image of `chip`'s `dockerfile`, if it has one, and pushes
    /// it, with the images of k3s's own pods, to the registry, which it
    /// starts unless it is running; makes the disk of images, `images`,
    /// unless it is there; and packages the chip's chart, if it has one, in
    /// `out`.
    pub(crate) fn prepare(
        kit: &Kit,
        chip: &Chip,
        dockerfile: Option<&Path>,
        out: &Path,
        images: &Path,
    ) -> Result<Self> {
        let k3s = &kit.toolchain.spec.k3s;
        let registry = registry(&k3s.registry)?;
        if let Some(dockerfile) = dockerfile {
            let image = format!("{registry}/{}", chip.name);
            ui::status("Building", &format!("image {}", chip.name));
            run(docker(&["build", "--quiet", "--tag", &image, "--file"])
                .arg(dockerfile)
                .arg(&chip.dir))?;
            run(&mut docker(&["push", "--quiet", &image]))?;
        }
        for system in &k3s.images {
            let name = system.strip_prefix("docker.io/").unwrap_or(system);
            let name = name.split('@').next().unwrap_or(name);
            if run(&mut docker(&["image", "inspect", system])).is_err() {
                run(&mut docker(&["pull", "--quiet", system]))?;
            }
            let pushed = format!("{registry}/{name}");
            run(&mut docker(&["tag", system, &pushed]))?;
            run(&mut docker(&["push", "--quiet", &pushed]))?;
        }
        if !images.exists() {
            run(Command::new("mke2fs")
                .args(["-q", "-t", "ext4", "-L", "ohm-images"])
                .arg(images)
                .arg("64G"))?;
        }
        let chart = match chip.chart() {
            Some(dir) => Some(package(kit, chip, &dir, out)?),
            None => None,
        };
        Ok(Self {
            registry,
            images: images.to_owned(),
            chart,
        })
    }
}

/// The chart in `dir`, packaged in `out` as `NAME.tgz`, for the release
/// the chip's name names.
fn package(kit: &Kit, chip: &Chip, dir: &Path, out: &Path) -> Result<PathBuf> {
    let scratch = out.join("chart");
    drop(std::fs::remove_dir_all(&scratch));
    run(Command::new(kit.toolchain.helm())
        .args(["package", "--destination"])
        .arg(&scratch)
        .arg(dir))?;
    let packaged = std::fs::read_dir(&scratch)?
        .next()
        .context("helm package wrote nothing")??
        .path();
    let chart = out.join(format!("{}.tgz", chip.name));
    std::fs::rename(packaged, &chart)?;
    Ok(chart)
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
