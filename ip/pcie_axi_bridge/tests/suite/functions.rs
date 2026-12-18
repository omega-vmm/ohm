use super::Ep;
use pci_host::{BAR0, Function, HOST, MSI_WINDOW, VF_BAR0, enable_vfs};
use pci_spec::{self as spec, CMD_BUS_MASTER, CMD_MEM, sriov};
use pcie_link::tlp::{CplStatus, Request};
use pcie_sim::config::{MSIX_CAP, SRIOV_CAP};
use pcie_sim::rc::RootComplex;
use pcie_sim::testing::{Dma, SECOND};

const SIZE: u64 = SECOND.bar0_size;
/// Where the second PF's BAR0 and its VF's are.
const BAR: u64 = BAR0 + SIZE;
const VF_BAR: u64 = VF_BAR0 + 0x10_0000;
/// The second PF and its VF, after the first PF's two.
const PF: u8 = 1;
const VF: u8 = 4;

/// The first PF a bus master, the second with only its BAR0 placed.
fn endpoint() -> RootComplex<Ep> {
    let mut rc = pcie_sim::testing::master();
    rc.cfg_write_of(PF, spec::BAR0, 0xf, BAR as u32);
    rc
}

/// The function that completes a read of `addr`, and that the device was
/// asked as, or None if it is unsupported.
fn decodes(rc: &mut RootComplex<Ep>, addr: u64) -> Option<(u8, u8)> {
    let cpl = rc.request(&Request::mem_rd(addr, 0xf)).unwrap();
    let asked = rc.chip().device.requests.pop();
    (cpl.status == CplStatus::Success).then(|| (cpl.completer.devfn, asked.unwrap().func))
}

/// `fn_active`, as the device has it once the clock has run since the last
/// change.
fn active(rc: &mut RootComplex<Ep>) -> u8 {
    rc.cfg_read(spec::ID);
    rc.chip().device.active
}

#[test]
fn each_pf_decodes_its_own_bar0_by_its_own_enable() {
    let mut rc = endpoint();
    assert_eq!(decodes(&mut rc, BAR), None, "Memory Space Enable clear");
    rc.cfg_write_of(PF, spec::COMMAND, 0x3, CMD_MEM);
    assert_eq!(decodes(&mut rc, BAR), Some((PF, PF)));
    assert_eq!(decodes(&mut rc, BAR0), Some((0, 0)));
    rc.cfg_write_of(0, spec::COMMAND, 0x3, 0);
    assert_eq!(decodes(&mut rc, BAR0), None);
    assert_eq!(decodes(&mut rc, BAR), Some((PF, PF)));
}

#[test]
fn a_pf_masters_dma_and_interrupts_as_itself() {
    let mut rc = endpoint();
    let table = BAR + SECOND.msix_offset;
    rc.cfg_write_of(PF, spec::COMMAND, 0x3, CMD_MEM);
    pci_host::set_msix_entry(&mut rc, table, 1, MSI_WINDOW.start, 0x61, false);
    rc.cfg_write_of(PF, MSIX_CAP, 0x8, spec::msix::ENABLE);
    rc.upstream().memory.write(HOST, &[1, 2, 3, 4]).unwrap();

    rc.chip().device.func = PF;
    let go = |rc: &mut RootComplex<Ep>| {
        let device = &mut rc.chip().device;
        device.dma.push_back(Dma::Read { addr: HOST, len: 1 });
        device.msix.push_back(1);
        rc.run();
        (rc.chip().device.reads.pop().unwrap(), rc.take_msis())
    };
    assert_eq!(go(&mut rc), (None, vec![]), "only the first PF is a master");
    rc.cfg_write_of(PF, spec::COMMAND, 0x3, CMD_MEM | CMD_BUS_MASTER);
    assert_eq!(go(&mut rc), (Some(vec![0x0403_0201]), vec![0x61]));
}

#[test]
fn each_pf_has_its_own_vfs() {
    let mut rc = endpoint();
    enable_vfs(&mut rc, 1);
    assert_eq!(active(&mut rc), 0b0_0111, "the first PF's VF 1");
    let routing = rc.cfg_read_of(PF, SRIOV_CAP + sriov::ROUTING);
    assert_eq!(routing, 1 << 16 | u32::from(VF - PF), "First VF Offset");

    rc.cfg_write_of(PF, SRIOV_CAP + sriov::VF_BAR0, 0xf, VF_BAR as u32);
    rc.cfg_write_of(PF, SRIOV_CAP + sriov::NUM_VFS, 0x3, 1);
    let on = sriov::VF_ENABLE | sriov::VF_MEM;
    rc.cfg_write_of(PF, SRIOV_CAP + sriov::CTRL, 0x1, on);
    assert_eq!(active(&mut rc), 0b1_0111);
    assert_eq!(rc.cfg_read_of(VF, spec::CLASS), SECOND.class());
    assert_eq!(decodes(&mut rc, VF_BAR), Some((VF, VF)));
    assert_eq!(decodes(&mut rc, VF_BAR + SIZE), None, "past TotalVFs");

    rc.cfg_write_of(0, SRIOV_CAP + sriov::CTRL, 0x1, 0);
    assert_eq!(active(&mut rc), 0b1_0011, "the second PF's VF stays");
}
