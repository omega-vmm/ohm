//! omega-vmm's PCI Express hierarchy with accel0 chips, both root ports
//! behind the IOMMU:
//!
//! ```text
//! rp0 - sw0 -.0- PF with 2 VFs
//!            '.1  (empty)
//! rp1           (empty)
//! ```
//!
//! It injects errors, hot-plugs and unplugs, and waits for the guest to see
//! each: Advanced Error Reporting of a correctable error each from rp0 and
//! from sw0.0 behind it, a chip into sw0.1, then into rp1 a switch with a
//! chip in sw1.0, then another chip into sw1.1, whose server it then kills:
//! a surprise removal, and a Surprise Down error.

use crate::rig::{Guest, Rig};
use anyhow::{Context, Result, bail, ensure};
use std::fmt::Display;
use std::net::TcpListener;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

const RP0: &str = "/sys/devices/pci0000:00/0000:00:01.0";
const RP1: &str = "/sys/devices/pci0000:00/0000:00:02.0";

/// What omega-vmm has for an IOMMU on this machine: VT-d is of x86-64 alone.
const IOMMU: &str = if cfg!(target_arch = "x86_64") {
    "intel"
} else {
    "virtio"
};

/// For what the guest does by itself: hot-plug takes 5 s.
const EVENTUALLY: Duration = Duration::from_secs(20);

pub(crate) fn run(mut rig: Rig, accel0: &Path, overlay: &Path) -> Result<()> {
    let [sw0_0, hot0, hot1] = ["sw0.0", "hot0", "hot1"].map(|name| (name, rig.link(name)));
    let hot2 = ("hot2", format!("tcp:127.0.0.1:{}", free_port()?));
    for (name, link) in [&sw0_0, &hot0, &hot1, &hot2] {
        rig.serve(name, accel0, link, &[])?;
    }
    let (sw0_0, hot0, hot1, hot2) = (sw0_0.1, hot0.1, hot1.1, hot2.1);
    let guest = rig.boot(
        overlay,
        &format!(
            "--iommu {IOMMU} --root-port id=rp0,iommu=on --switch id=sw0,bus=rp0,ports=2 \
             --pcie-link addr={sw0_0},bus=sw0.0 --root-port id=rp1,iommu=on"
        ),
    )?;

    expect("accel functions at boot", &guest.accels()?, &1)?;
    let up = guest.below(RP0)?;
    expect(
        "upstream port",
        &*guest.read(&format!("{up}/device"))?,
        "0x0e02",
    )?;
    let ports = guest.functions(&up)?;
    expect("downstream ports", &ports.len(), &2)?;
    let device = guest.read(&format!("{}/device", ports[1]))?;
    expect("downstream port", &*device, "0x0e03")?;
    let pf = guest.below(&ports[0])?;
    let driver = guest.link(&format!("{pf}/driver"))?;
    expect("PF driver", &*driver, "accel")?;
    guest.scratch(&pf, "0x11111111")?;

    let vfs = guest.read(&format!("{pf}/sriov_totalvfs"))?;
    expect("total VFs", &*vfs, "2")?;
    guest.write(&format!("{pf}/sriov_numvfs"), "2")?;
    guest.has_accels(3)?;
    let vf1 = guest.link(&format!("{pf}/virtfn1"))?;
    let want = format!("{}.2", bdf(&pf).trim_end_matches(".0"));
    expect("VF 1", &vf1, &want)?;
    let vf1 = format!("/sys/bus/pci/devices/{vf1}");
    guest.scratch(&vf1, "0x22222222")?;
    guest.scratch(&pf, "0x33333333")?;
    let group = |function: &str| guest.link(&format!("{function}/iommu_group"));
    let (vf_group, pf_group) = (group(&vf1)?, group(&pf)?);
    ensure!(vf_group != pf_group, "VF 1 shares the PF's IOMMU group");
    ok(format_args!("VF 1 in IOMMU group {vf_group} of its own"));
    guest.write(&format!("{pf}/sriov_numvfs"), "0")?;
    guest.has_accels(1)?;

    guest.remote("inject-error rp0 receiver-error")?;
    guest.remote("inject-error sw0.0 bad-tlp")?;
    guest.reported(RP0, "aer_dev_correctable", "RxErr")?;
    guest.reported(&ports[0], "aer_dev_correctable", "BadTLP")?;

    guest.remote(&format!("plug sw0.1 --pcie-link addr={hot0}"))?;
    guest.has_accels(2)?;
    guest.scratch(&guest.below(&ports[1])?, "0x44444444")?;
    guest.remote("unplug sw0.1")?;
    guest.has_accels(1)?;

    guest.remote(&format!(
        "plug rp1 --switch id=sw1,ports=2 --pcie-link addr={hot1},bus=sw1.0"
    ))?;
    guest.has_accels(2)?;
    let up1 = guest.below(RP1)?;
    let [sw1_0, sw1_1] = <[String; 2]>::try_from(guest.functions(&up1)?)
        .ok()
        .context("sw1 has other than 2 downstream ports")?;
    guest.scratch(&guest.below(&sw1_0)?, "0x55555555")?;
    guest.remote(&format!("plug sw1.1 --pcie-link addr={hot2}"))?;
    guest.has_accels(3)?;
    guest.scratch(&guest.below(&sw1_1)?, "0x66666666")?;

    rig.kill("hot2");
    guest.has_accels(2)?;
    until("sw1.1 to empty", || Ok(guest.functions(&sw1_1)?.is_empty()))?;
    ok("surprise removal from sw1.1");
    guest.reported(&sw1_1, "aer_dev_fatal", "SDES")?;

    guest.remote("ports")?;
    guest.remote("unplug rp1")?;
    guest.has_accels(1)?;
    until("the switch to go", || Ok(guest.functions(RP1)?.is_empty()))?;
    ok("switch removed");
    guest.power_off()
}

/// The guest's PCI functions, each by its directory in sysfs.
impl Guest {
    /// The functions in `dir`, a port's or a driver's, by address.
    fn functions(&self, dir: &str) -> Result<Vec<String>> {
        let is_bdf = |n: &String| n.len() == "0000:00:00.0".len() && n.starts_with("0000:");
        let bdfs = self.names(dir)?.into_iter().filter(is_bdf);
        Ok(bdfs.map(|n| format!("{dir}/{n}")).collect())
    }

    /// The function below port `port`.
    fn below(&self, port: &str) -> Result<String> {
        let function = self.functions(port)?.into_iter().next();
        function.with_context(|| format!("nothing below {}", bdf(port)))
    }

    /// How many functions the accel driver has.
    fn accels(&self) -> Result<usize> {
        Ok(self.functions("/sys/bus/pci/drivers/accel")?.len())
    }

    fn has_accels(&self, n: usize) -> Result<()> {
        until(&format!("{n} accel functions"), || Ok(self.accels()? == n))
    }

    /// Writes `value` to the scratch register of `accel`, and reads it back.
    fn scratch(&self, accel: &str, value: &str) -> Result<()> {
        let path = format!("{accel}/scratch");
        self.write(&path, value)?;
        let name = format!("scratch of {}", bdf(accel));
        expect(&name, &*self.read(&path)?, value)
    }

    /// Waits for the AER driver to count one error `name` of port `port`'s,
    /// in its attribute `counts`.
    fn reported(&self, port: &str, counts: &str, name: &str) -> Result<()> {
        until(&format!("{} to report {name}", bdf(port)), || {
            let counts = self.read(&format!("{port}/{counts}"))?;
            Ok(counts.lines().any(|l| l.split_whitespace().eq([name, "1"])))
        })?;
        ok(format_args!("{} reported {name}", bdf(port)));
        Ok(())
    }
}

fn bdf(function: &str) -> &str {
    function.rsplit('/').next().unwrap_or(function)
}

/// A TCP port on the loopback interface that nothing listens on.
fn free_port() -> Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

fn ok<T: Display>(what: T) {
    println!("ok   {what}");
}

fn expect<G, W>(name: &str, got: &G, want: &W) -> Result<()>
where
    G: PartialEq<W> + Display + ?Sized,
    W: Display + ?Sized,
{
    ensure!(got == want, "{name}: got {got}, want {want}");
    ok(format_args!("{name} = {got}"));
    Ok(())
}

/// Waits for `done`.
fn until<F: FnMut() -> Result<bool>>(what: &str, mut done: F) -> Result<()> {
    let deadline = Instant::now() + EVENTUALLY;
    while !done()? {
        if Instant::now() > deadline {
            bail!("timed out waiting for {what}");
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}
