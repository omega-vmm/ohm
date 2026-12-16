//! dpu0 from each side.
//!
//! The DPU's OS, Ubuntu on link ecpf, has the eSwitch manager's driver,
//! dpu, make a representor of each vport, names them as NVIDIA's DPU OS
//! does and bridges them, as its default OVS bridge does. A tc flower rule,
//! in hardware alone, sends the host PF's frames out the uplink; what comes
//! back takes the slow path, through the bridge. Once the host is done, its
//! echo requests must have been counted by the rule and their replies sent
//! on the PF's representor.
//!
//! The host's PF reaches the machine's tap through it, and its VFs come up.

use crate::check::{expect, ok, step, until};
use crate::pci;
use crate::sys::{attr, link, names, set_attr};
use crate::virtio_net::{self, PINGS};
use anyhow::{Context, Result, bail, ensure};
use e2e_protocol::step::{DONE, READY};
use serde_json::Value;
use std::io::BufRead;
use std::path::Path;
use std::process::Command;

#[derive(clap::ValueEnum, Clone, Copy, Debug)]
pub(crate) enum Function {
    /// The host's.
    Host,
    /// The eSwitch manager's, on the DPU's own side.
    Ecpf,
}

pub(crate) fn run(function: Function) -> Result<()> {
    match function {
        Function::Host => host(),
        Function::Ecpf => ecpf(),
    }
}

/// The PF's network interface, then each VF's.
fn host() -> Result<()> {
    let pf = pci::find("0x1af4", "0x1041")?;
    virtio_net::run()?;
    let n: u16 = attr(&pf, "sriov_totalvfs")?.parse()?;
    set_attr(&pf, "sriov_numvfs", &n.to_string()).context("enabling VFs")?;
    for i in 0..n {
        let vf = link(&pf, &format!("virtfn{i}")).context("a VF missing")?;
        let vf = pci::at(&vf);
        until("virtio-pci on each VF", || pci::driver(&vf) == "virtio-pci")?;
        let mut ifc = None;
        until("a network interface", || {
            ifc = pci::virtio_child(&vf, "net");
            ifc.is_some()
        })?;
        ok(format_args!("{} on VF {i}", ifc.unwrap_or_default()));
    }
    Ok(())
}

/// The representors, by the names devlink gives their ports: the uplink's
/// p0, then the host's PF's and VFs', on controller 1.
fn ecpf() -> Result<()> {
    let dev = pci::find("0x1234", "0x0d01")?;
    expect("driver", &pci::driver(&dev), "dpu")?;
    // Once more, from its removal.
    pci::rebind(&dev, Some("dpu"))?;
    expect("driver once more", &pci::driver(&dev), "dpu")?;

    let mut switch = None;
    let mut reps = Vec::new();
    run_cmd("ip", &["link", "add", "br0", "type", "bridge"])?;
    for ifc in names(&dev.join("net")) {
        let at = Path::new("/sys/class/net").join(&ifc);
        let port = attr(&at, "phys_port_name")?;
        let id = attr(&at, "phys_switch_id")?;
        expect(
            &format!("{ifc}'s switch"),
            &id,
            switch.get_or_insert_with(|| id.clone()),
        )?;
        let name = bluefield_name(&port).with_context(|| format!("{ifc} is port {port}"))?;
        run_cmd("ip", &["link", "set", &ifc, "name", &name])?;
        run_cmd("ip", &["link", "set", &name, "master", "br0", "up"])?;
        ok(format_args!("{name} = representor of {port}, in br0"));
        reps.push(name);
    }
    for rep in ["p0", "pf0hpf"] {
        ensure!(reps.iter().any(|r| r == rep), "no {rep} in {reps:?}");
    }
    run_cmd("ip", &["link", "set", "br0", "up"])?;

    run_cmd("tc", &["qdisc", "add", "dev", "pf0hpf", "ingress"])?;
    run_cmd(
        "tc",
        &[
            "filter", "add", "dev", "pf0hpf", "ingress", "protocol", "all", "flower", "skip_sw",
            "action", "mirred", "egress", "redirect", "dev", "p0",
        ],
    )?;
    expect("pf0hpf's rule in hardware", &rule("pf0hpf")?.0, &true)?;

    step(READY);
    wait_for(DONE)?;
    let (_, packets) = rule("pf0hpf")?;
    ensure!(
        packets >= PINGS,
        "the rule counted {packets} frames, not {PINGS} pings"
    );
    ok(format_args!(
        "the rule counted {packets} frames from the host's PF"
    ));
    let sent: u64 = attr(Path::new("/sys/class/net/pf0hpf/statistics"), "tx_packets")?.parse()?;
    ensure!(
        sent >= PINGS,
        "pf0hpf sent {sent} frames, not {PINGS} replies"
    );
    ok(format_args!("pf0hpf sent the host {sent} frames"));
    Ok(())
}

/// The name NVIDIA's DPU OS gives the representor of devlink port `port`.
fn bluefield_name(port: &str) -> Option<String> {
    if port == "p0" {
        return Some(port.to_owned());
    }
    let function = port.strip_prefix("c1pf0")?;
    match function {
        "" => Some("pf0hpf".to_owned()),
        vf if vf.starts_with("vf") => Some(format!("pf0{vf}")),
        _ => None,
    }
}

/// Whether `ifc`'s ingress rule is in hardware, and the frames it counted.
fn rule(ifc: &str) -> Result<(bool, u64)> {
    let out = Command::new("tc")
        .args(["-s", "-j", "filter", "show", "dev", ifc, "ingress"])
        .output()?;
    ensure!(out.status.success(), "tc filter show dev {ifc}");
    let filters: Value = serde_json::from_slice(&out.stdout)?;
    let options = (filters.as_array().into_iter().flatten())
        .find_map(|f| f.get("options"))
        .with_context(|| format!("no rule on {ifc}: {filters}"))?;
    let in_hw = options["in_hw"].as_bool() == Some(true);
    let packets = options["actions"][0]["stats"]["packets"]
        .as_u64()
        .unwrap_or(0);
    Ok((in_hw, packets))
}

/// Reads the console until the host writes `line`.
fn wait_for(line: &str) -> Result<()> {
    for l in std::io::stdin().lock().lines() {
        if l?.trim() == line {
            return Ok(());
        }
    }
    bail!("the console closed before {line}")
}

fn run_cmd(program: &str, args: &[&str]) -> Result<()> {
    let status = Command::new(program).args(args).status()?;
    ensure!(status.success(), "{program} {}", args.join(" "));
    Ok(())
}
