//! `ohm-e2e TEST`: boots guests for an end-to-end test of chips under
//! omega-vmm, each running a check, and exits with its status. Logs go to
//! target/e2e/TEST/.

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use e2e_protocol::step::{
    INJECT_ERRORS, KILL_SW1_1, PLUG_RP1, PLUG_SW0_1, PLUG_SW1_1, UNPLUG_RP1, UNPLUG_SW0_1,
};
use e2e_runner::{Image, Run, free_port, run_ok};
use ohm_toolchain::Toolchain;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::OnceLock;

const TOP: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const MUSL: &str = "x86_64-unknown-linux-musl";

#[derive(Parser, Debug)]
struct Args {
    /// A kernel module for the guests to load, as a chip's driver.
    #[arg(long = "module", value_name = "KO", global = true)]
    modules: Vec<PathBuf>,
    #[command(subcommand)]
    test: Test,
}

#[derive(Subcommand, Debug)]
enum Test {
    /// SR-IOV and hot-plug on accel0 chips behind switches, on PCI Express
    /// links over Unix sockets and TCP, behind VT-d.
    Fabric,
    /// Two nvme0 chips under a switch, each moving data between its
    /// namespace and the other's Controller Memory Buffer: peer to peer
    /// through the switch; then behind VT-d, with ATS, where ACS redirects
    /// them through the Root Complex.
    P2p,
}

/// The modules of `--module`.
static MODULES: OnceLock<Vec<PathBuf>> = OnceLock::new();

fn main() -> ExitCode {
    let args = Args::parse();
    MODULES.get_or_init(|| args.modules);
    let status = match args.test {
        Test::Fabric => fabric(),
        Test::P2p => p2p(),
    };
    match status {
        Ok(status) => ExitCode::from(status),
        Err(e) => {
            eprintln!("ohm-e2e: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn top() -> &'static Path {
    Path::new(TOP)
}

fn toolchain() -> Result<Toolchain> {
    Ok(Toolchain::load(top())?)
}

/// The omega-vmm the kit's toolchain builds.
fn omega_vmm() -> Result<PathBuf> {
    Ok(toolchain()?.omega_vmm()?)
}

/// omega-vmm's guest image, with the chips' overlay over it: `ohm-guest`
/// and the modules of `--module`.
fn run(name: &str) -> Result<Run> {
    let omega_vmm = omega_vmm()?;
    let build = omega_vmm.join("build");
    let out = top().join("target/e2e").join(name);
    let overlay = out.join("chips.cpio");
    ohm_toolchain::overlay(&overlay, &ohm_guest(), modules())?;
    let image = Image {
        vmm: omega_vmm.join("target/release/omega-vmm"),
        kernel: build.join("vmlinuz"),
        initramfs: vec![build.join("guest.cpio"), overlay],
        cloudimg: build.join("cloudimg"),
    };
    Run::new(image, &out)
}

fn modules() -> &'static [PathBuf] {
    MODULES.get().map_or(&[], Vec::as_slice)
}

fn ohm_guest() -> PathBuf {
    top().join(format!("target/{MUSL}/release/ohm-guest"))
}

/// The hierarchy `ohm-guest fabric` describes, hot-plugging at each step it
/// asks for.
fn fabric() -> Result<u8> {
    let mut run = run("fabric")?;
    let accel0 = top().join("target/release/accel0");
    let mut unix = |name| -> Result<String> {
        let addr = format!("unix:{}", run.socket(name)?);
        run.server(&accel0, name, &["--pcie-link", &addr])?;
        Ok(addr)
    };
    let (sw0_0, hot0, hot1) = (unix("sw0.0")?, unix("hot0")?, unix("hot1")?);
    let hot2 = format!("tcp:127.0.0.1:{}", free_port()?);
    run.server(&accel0, "hot2", &["--pcie-link", &hot2])?;
    let api = run.tmp.join("vmm.sock");
    let api = api.to_str().context("a UTF-8 path")?;
    let mut vm = run.boot(
        "ohm-guest fabric",
        &[
            "--api-socket",
            api,
            "--iommu",
            "intel",
            "--root-port",
            "id=rp0,iommu=on",
            "--switch",
            "id=sw0,bus=rp0,ports=2",
            "--pcie-link",
            &format!("addr={sw0_0},bus=sw0.0"),
            "--root-port",
            "id=rp1,iommu=on",
        ],
    )?;
    let steps = [
        (
            INJECT_ERRORS,
            vec![
                "inject-error rp0 receiver-error".to_owned(),
                "inject-error sw0.0 bad-tlp".to_owned(),
            ],
        ),
        (
            PLUG_SW0_1,
            vec![format!("plug sw0.1 --pcie-link addr={hot0}")],
        ),
        (UNPLUG_SW0_1, vec!["unplug sw0.1".to_owned()]),
        (
            PLUG_RP1,
            vec![format!(
                "plug rp1 --switch id=sw1,ports=2 --pcie-link addr={hot1},bus=sw1.0"
            )],
        ),
        (
            PLUG_SW1_1,
            vec![format!("plug sw1.1 --pcie-link addr={hot2}")],
        ),
        // The runner kills hot2's server.
        (KILL_SW1_1, Vec::new()),
        // The guest checks the unplug, then powers off.
        (
            UNPLUG_RP1,
            vec!["ports".to_owned(), "unplug --no-wait rp1".to_owned()],
        ),
    ];
    for (step, commands) in steps {
        if !vm.step(Some(step)) {
            break;
        }
        if step == KILL_SW1_1 {
            run.kill("hot2")?;
        }
        for command in commands {
            run_ok(
                Command::new(omega_vmm()?.join("target/release/omega-remote"))
                    .args(["--api-socket", api])
                    .args(command.split(' ')),
            )?;
        }
    }
    vm.wait()
}

fn p2p() -> Result<u8> {
    let nvme0 = top().join("target/release/nvme0");
    for iommu in [None, Some("intel")] {
        let mut run = run(if iommu.is_some() { "p2p-vt-d" } else { "p2p" })?;
        let root_port = if iommu.is_some() {
            "id=rp0,iommu=on"
        } else {
            "id=rp0"
        };
        let mut args = vec![
            "--root-port".to_owned(),
            root_port.to_owned(),
            "--switch".to_owned(),
            "id=sw0,bus=rp0,ports=2".to_owned(),
        ];
        for port in 0..2 {
            let name = format!("nvme{port}");
            let addr = format!("unix:{}", run.socket(&name)?);
            let serial = format!("+serial={:04}", port + 1);
            run.server(&nvme0, &name, &["--pcie-link", &addr, &serial])?;
            args.extend([
                "--pcie-link".to_owned(),
                format!("addr={addr},bus=sw0.{port}"),
            ]);
        }
        if let Some(iommu) = iommu {
            args.extend(["--iommu".to_owned(), iommu.to_owned()]);
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let test = if iommu.is_some() {
            "ohm-guest p2p --ats"
        } else {
            "ohm-guest p2p"
        };
        let status = run.boot(test, &args)?.wait()?;
        if status != 0 {
            return Ok(status);
        }
    }
    Ok(0)
}
