//! Peer-to-peer DMA between two NVM Express controllers. Each publishes its
//! Controller Memory Buffer as p2pmem, and each moves data between its
//! namespace and the other's p2pmem by `O_DIRECT` I/O: the controller reads
//! and writes its peer's memory. Behind an IOMMU, with addresses it
//! translated by ATS, and through the root complex, where ACS redirects
//! peers' requests: Linux takes that path only on a CPU it trusts to route
//! them, and on another refuses the I/O.

use anyhow::{Context, Result, ensure};
use e2e_guest::check::{expect, ok, until};
use e2e_guest::mem::{PAGE, Pages};
use e2e_guest::pci;
use e2e_guest::sys::{attr, names};
use pci_testing::pattern;
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// More than one command's worth: MDTS is 128 KiB.
const LEN: usize = 256 << 10;

pub(crate) fn run(ats: bool) -> Result<()> {
    until("2 nvme controllers", || pci::bound("nvme").len() == 2)?;
    let ctrls = pci::bound("nvme");
    for dev in &ctrls {
        let bdf = pci::bdf(dev);
        let on = pci::ats(dev)? == Some(true);
        ensure!(
            on == ats,
            "ATS is {} in {bdf}",
            if on { "on" } else { "off" }
        );
        expect(
            &format!("p2pmem published by {bdf}"),
            &attr(&dev.join("p2pmem"), "published")?,
            "1",
        )?;
    }
    let routed = !ats || root_complex_routes()?;
    for (seed, (ctrl, peer)) in [(&ctrls[0], &ctrls[1]), (&ctrls[1], &ctrls[0])]
        .into_iter()
        .enumerate()
    {
        transfer(ctrl, peer, seed as u64, routed)?;
    }
    Ok(())
}

/// Whether Linux lets peer-to-peer DMA through the root complex: on AMD's
/// Zen and later, and on others only through host bridges it lists by ID,
/// which omega-vmm's is not (`cpu_supports_p2pdma` in drivers/pci/p2pdma.c).
fn root_complex_routes() -> Result<bool> {
    let cpuinfo = fs::read_to_string("/proc/cpuinfo")?;
    let field = |name: &str| {
        cpuinfo.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key.trim() == name).then(|| value.trim())
        })
    };
    let family = field("cpu family").and_then(|f| f.parse::<u32>().ok());
    Ok(field("vendor_id") == Some("AuthenticAMD") && family.is_some_and(|f| f >= 0x17))
}

/// `ctrl` writes its namespace from `peer`'s p2pmem, then reads it back
/// into the p2pmem; unless the path is not `routed`, where Linux must
/// refuse the write.
fn transfer(ctrl: &Path, peer: &Path, seed: u64, routed: bool) -> Result<()> {
    let (bdf, from) = (pci::bdf(ctrl), pci::bdf(peer));
    until(&format!("{bdf}'s namespace"), || {
        namespace(ctrl).is_ok_and(|disk| disk.exists())
    })?;
    let disk = namespace(ctrl)?;
    let allocate = peer.join("p2pmem/allocate");
    let p2pmem = OpenOptions::new().read(true).write(true).open(&allocate);
    let p2pmem = p2pmem.with_context(|| allocate.display().to_string())?;
    let mut buf = Pages::of(&p2pmem, LEN / PAGE)?;
    let direct = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT)
        .open(&disk)
        .with_context(|| disk.display().to_string())?;

    let data = pattern(seed, LEN);
    buf.write(0, &data);
    let written = direct.write_all_at(buf.io_buf(), 0);
    if !routed {
        let refused = written.is_err_and(|e| e.raw_os_error() == Some(libc::EREMOTEIO));
        ensure!(
            refused,
            "Linux let {bdf} write from {from}'s p2pmem through the root complex"
        );
        ok(format_args!(
            "Linux refused {bdf} {from}'s p2pmem, through a root complex of this CPU"
        ));
        return Ok(());
    }
    written.context("write from p2pmem")?;
    fs::write("/proc/sys/vm/drop_caches", "3")?;
    let mut back = vec![0; LEN];
    File::open(&disk)?.read_exact_at(&mut back, 0)?;
    ensure!(back == data, "{bdf} wrote other than {from}'s p2pmem held");
    ok(format_args!(
        "{bdf} wrote its namespace from {from}'s p2pmem"
    ));

    buf.zero();
    direct
        .read_exact_at(buf.io_buf(), 0)
        .context("read into p2pmem")?;
    ensure!(buf.read(0, LEN) == data, "{from}'s p2pmem differs");
    ok(format_args!(
        "{bdf} read its namespace into {from}'s p2pmem"
    ));
    Ok(())
}

/// The block device of `ctrl`'s namespace, a child of its controller.
fn namespace(ctrl: &Path) -> Result<PathBuf> {
    let nvme = names(&ctrl.join("nvme")).into_iter().next();
    let children = names(&ctrl.join("nvme").join(nvme.context("no nvme controller")?));
    let blocks = Path::new("/sys/block");
    let disk = children.into_iter().find(|n| blocks.join(n).exists());
    let disk = disk.with_context(|| format!("no namespace of {}", pci::bdf(ctrl)))?;
    Ok(Path::new("/dev").join(disk))
}
