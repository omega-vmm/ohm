//! dpu0 from each side.
//!
//! The DPU's OS, Ubuntu on link ecpf, has the eSwitch manager's driver,
//! dpu, make a representor of each vport, names them as NVIDIA's DPU OS
//! does, and bridges them with Open vSwitch, hardware offload on, as its
//! default OVS bridge does. A frame missing in the eSwitch's flow table
//! takes the slow path to OVS, which offloads a flow for those after it.
//! Once the host is done, the flows offloaded each way between the host's
//! PF and the uplink must have counted its pings, and OVS must have
//! offloaded its flood of the host's ARP request.
//!
//! The host's PF reaches the machine's tap through it, and its VFs come up.

use crate::check::{expect, ok, step, until};
use crate::pci;
use crate::sys::{self, attr, link, names, set_attr};
use crate::virtio_net::{self, PINGS};
use anyhow::{Context, Result, bail, ensure};
use e2e_protocol::step::{DONE, READY};
use std::io::BufRead;
use std::path::Path;
use virtio_bindings::virtio_ids::VIRTIO_ID_NET;

/// Of the host's pings, those a flow must have carried in hardware each way:
/// all but the first, which takes the slow path to OVS before it offloads a
/// flow, and the next, which may come before the flow is in hardware.
const MIN_OFFLOADED: u64 = PINGS - 2;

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
    let pf = pci::virtio(VIRTIO_ID_NET)?;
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
    // Once udev has named the new representors.
    sys::run("udevadm", &["settle"])?;

    let mut switch = None;
    let mut reps = Vec::new();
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
        sys::run("ip", &["link", "set", &ifc, "name", &name])?;
        sys::run("ip", &["link", "set", &name, "up"])?;
        ok(format_args!("{name} = representor of {port}"));
        reps.push(name);
    }
    for rep in ["p0", "pf0hpf"] {
        ensure!(reps.iter().any(|r| r == rep), "no {rep} in {reps:?}");
    }

    // A flow idle for max-idle is removed, its counts with it.
    sys::run(
        "ovs-vsctl",
        &[
            "set",
            "Open_vSwitch",
            ".",
            "other_config:hw-offload=true",
            "other_config:max-idle=600000",
        ],
    )?;
    sys::run("systemctl", &["restart", "ovs-vswitchd"])?;
    let mut bridge = vec!["add-br", "br0"];
    for rep in &reps {
        bridge.extend(["--", "add-port", "br0", rep]);
    }
    sys::run("ovs-vsctl", &bridge)?;
    // The bridge's own port takes no floods: the eSwitch reaches the DPU's
    // own stack only by its slow path, so a flood to it stays in software.
    sys::run("ovs-ofctl", &["mod-port", "br0", "br0", "no-flood"])?;
    ok(format_args!("OVS bridge br0 of {}", reps.join(", ")));

    step(READY);
    wait_for(DONE)?;
    let flows = sys::output(
        "ovs-appctl",
        &["dpctl/dump-flows", "--names", "type=offloaded"],
    )?;
    for (from, to) in [("pf0hpf", "p0"), ("p0", "pf0hpf")] {
        let packets = offloaded(&flows, from, to);
        ensure!(
            packets >= MIN_OFFLOADED,
            "IPv4 flows offloaded from {from} to {to} counted {packets} frames, not {MIN_OFFLOADED}"
        );
        ok(format_args!(
            "IPv4 flows offloaded from {from} to {to} counted {packets} frames"
        ));
    }
    let floods = (flows.lines())
        .filter(|f| f.contains("in_port(pf0hpf)"))
        .filter(|f| f.split("actions:").nth(1).is_some_and(|a| a.contains(',')))
        .count();
    ensure!(floods > 0, "no flood from pf0hpf offloaded in\n{flows}");
    ok(format_args!("floods offloaded from pf0hpf = {floods}"));
    let slow: u64 = attr(Path::new("/sys/class/net/pf0hpf/statistics"), "rx_packets")?.parse()?;
    // Each ping would without offload; with it, those before a flow.
    ensure!(
        slow < PINGS,
        "{slow} of the host PF's frames took the slow path, not fewer than its {PINGS} pings"
    );
    ok(format_args!(
        "{slow} of the host PF's frames took the slow path"
    ));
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

/// The frames that IPv4 flows offloaded from `from` to `to` counted, in
/// `ovs-appctl dpctl/dump-flows --names` output `flows`.
fn offloaded(flows: &str, from: &str, to: &str) -> u64 {
    let (from, to) = (format!("in_port({from})"), format!("actions:{to}"));
    (flows.lines())
        .filter(|f| f.contains(&from) && f.contains("eth_type(0x0800)") && f.ends_with(&to))
        .filter_map(|f| {
            f.split("packets:")
                .nth(1)?
                .split(',')
                .next()?
                .parse::<u64>()
                .ok()
        })
        .sum()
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
