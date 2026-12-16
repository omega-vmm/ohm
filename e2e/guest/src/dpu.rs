//! dpu0 from each side. The DPU's OS, on link ecpf, has the eSwitch
//! manager's driver, dpu, make a representor of each vport, names them as
//! NVIDIA's DPU OS does, bridges them as its default OVS bridge does, asks
//! for step `ready`, and forwards from then on. The host's PF then reaches
//! the machine's tap through it, and its VFs come up.

use crate::check::{expect, ok, step, until};
use crate::pci;
use crate::sys::{attr, link, names, set_attr};
use crate::virtio_net;
use anyhow::{Context, Result, ensure};
use e2e_protocol::step::READY;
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
    let netdevs = names(&dev.join("net"));
    let mut switch = None;
    let mut reps = Vec::new();
    run_cmd("brctl", &["addbr", "br0"])?;
    for ifc in &netdevs {
        let at = Path::new("/sys/class/net").join(ifc);
        let port = attr(&at, "phys_port_name")?;
        let id = attr(&at, "phys_switch_id")?;
        expect(
            &format!("{ifc}'s switch"),
            &id,
            switch.get_or_insert_with(|| id.clone()),
        )?;
        let name = bluefield_name(&port).with_context(|| format!("{ifc} is port {port}"))?;
        run_cmd("ip", &["link", "set", ifc, "name", &name])?;
        run_cmd("ip", &["link", "set", &name, "up"])?;
        run_cmd("brctl", &["addif", "br0", &name])?;
        ok(format_args!("{name} = representor of {port}, in br0"));
        reps.push(name);
    }
    for rep in ["p0", "pf0hpf"] {
        ensure!(reps.iter().any(|r| r == rep), "no {rep} in {reps:?}");
    }
    run_cmd("ip", &["link", "set", "br0", "up"])?;
    step(READY);
    forward()
}

/// The name NVIDIA's DPU OS gives the representor of devlink port
/// `port`.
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

/// The bridge forwards until the runner stops the guest.
fn forward() -> ! {
    loop {
        std::thread::park();
    }
}

fn run_cmd(program: &str, args: &[&str]) -> Result<()> {
    let status = Command::new(program).args(args).status()?;
    ensure!(status.success(), "{program} {}", args.join(" "));
    Ok(())
}
