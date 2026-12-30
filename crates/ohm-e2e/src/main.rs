//! `ohm-e2e TEST`: an end-to-end test of chips behind switches under
//! omega-vmm. Logs go to target/e2e/TEST/.

mod fabric;
mod rig;

use anyhow::Result;
use clap::{Parser, Subcommand};
use ohm_toolchain::{GUEST_TARGET, Toolchain};
use rig::Rig;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const TOP: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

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
    /// links over Unix sockets and TCP, behind an IOMMU: VT-d on x86-64.
    Fabric,
    /// Two nvme0 chips under a switch, each moving data between its
    /// namespace and the other's Controller Memory Buffer: peer to peer
    /// through the switch; then behind VT-d, with ATS, where ACS redirects
    /// them through the Root Complex. On x86-64 alone.
    P2p,
}

fn main() -> ExitCode {
    let args = Args::parse();
    let result = match args.test {
        Test::Fabric => fabric(&args.modules),
        Test::P2p => p2p(&args.modules),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            println!("FAIL: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn top() -> &'static Path {
    Path::new(TOP)
}

/// The rig of test `name`, and what its guest has over omega-vmm's image:
/// `ohm-guest` and `modules`.
fn rig(name: &str, modules: &[PathBuf]) -> Result<(Rig, PathBuf)> {
    let out = top().join("target/e2e").join(name);
    let overlay = out.join("chips.cpio");
    let ohm_guest = top().join(format!("target/{GUEST_TARGET}/release/ohm-guest"));
    ohm_toolchain::overlay(&overlay, &ohm_guest, modules)?;
    Ok((Rig::new(&Toolchain::load(top())?, &out)?, overlay))
}

fn fabric(modules: &[PathBuf]) -> Result<()> {
    let (rig, overlay) = rig("fabric", modules)?;
    fabric::run(rig, &top().join("target/release/accel0"), &overlay)
}

fn p2p(modules: &[PathBuf]) -> Result<()> {
    if !cfg!(target_arch = "x86_64") {
        // The VMM is not told what some of arm64's stores have, as those of
        // a loop that fills memory, and a chip's memory is the VMM's to serve.
        println!("p2p: skipped: its guest is for x86-64 alone");
        return Ok(());
    }
    p2p_behind(modules, false)?;
    p2p_behind(modules, true)
}

/// `p2p`, behind VT-d if `vtd`.
fn p2p_behind(modules: &[PathBuf], vtd: bool) -> Result<()> {
    let (name, args, test) = if vtd {
        (
            "p2p-vt-d",
            "--iommu intel --root-port id=rp0,iommu=on",
            "ohm-guest p2p --ats",
        )
    } else {
        ("p2p", "--root-port id=rp0", "ohm-guest p2p")
    };
    let (mut rig, overlay) = rig(name, modules)?;
    let mut args = format!("{args} --switch id=sw0,bus=rp0,ports=2");
    for port in 0..2 {
        let name = format!("nvme{port}");
        let link = rig.link(&name);
        let serial = format!("+serial={:04}", port + 1);
        rig.serve(
            &name,
            &top().join("target/release/nvme0"),
            &link,
            &[&serial],
        )?;
        args = format!("{args} --pcie-link addr={link},bus=sw0.{port}");
    }
    let guest = rig.boot(&overlay, &args)?;
    guest.run(test)?;
    guest.power_off()
}
