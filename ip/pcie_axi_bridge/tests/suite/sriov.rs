use super::Ep;
use pci_host::{BAR0, Function, HOST, MSI_WINDOW, VF_BAR0, enable_vfs};
use pci_spec::{self as spec, Bdf, sriov};
use pcie_link::tlp::{Completion, CplStatus, Request};
use pcie_sim::config::{ACS_CAP, ARI_CAP, ATS_ARI_CAP, MSIX_CAP, PCIE_CAP, SRIOV_CAP};
use pcie_sim::rc::{EP_BDF, RootComplex};
use pcie_sim::testing::{AppReq, Dma, IDENTITY};

const SIZE: u64 = IDENTITY.bar0_size;

/// VF `n`, from 1, of the first of 2 PFs.
const fn vf(n: u8) -> Bdf {
    Bdf::new(EP_BDF.bus, 0, 1 + n)
}

fn cfg_rd(rc: &mut RootComplex<Ep>, f: Bdf, reg: u16) -> Completion {
    rc.request(&Request::CfgRd {
        bdf: f,
        reg,
        be: 0xf,
    })
    .unwrap()
}

fn cfg_wr(rc: &mut RootComplex<Ep>, f: Bdf, reg: u16, data: u32) {
    let cpl = rc
        .request(&Request::CfgWr {
            bdf: f,
            reg,
            be: 0xf,
            data,
        })
        .unwrap();
    assert_eq!(cpl.status, CplStatus::Success, "write {reg:#x} of {f}");
}

fn read(rc: &mut RootComplex<Ep>, f: Bdf, reg: u16) -> u32 {
    let cpl = cfg_rd(rc, f, reg);
    assert_eq!(cpl.status, CplStatus::Success, "read {reg:#x} of {f}");
    cpl.data[0]
}

/// The PF with BAR0 and bus mastering on, and `n` VFs enabled with their
/// memory on.
fn vfs(n: u16) -> RootComplex<Ep> {
    let mut rc = pcie_sim::testing::master();
    assert_eq!(enable_vfs(&mut rc, n), SRIOV_CAP);
    rc
}

#[test]
fn vfs_appear_when_enabled() {
    let mut rc = pcie_sim::testing::endpoint::<Ep>();
    assert_eq!(
        cfg_rd(&mut rc, vf(1), 0).status,
        CplStatus::UnsupportedRequest
    );
    cfg_wr(&mut rc, EP_BDF, SRIOV_CAP + sriov::NUM_VFS, 1);
    assert_eq!(
        cfg_rd(&mut rc, vf(1), 0).status,
        CplStatus::UnsupportedRequest,
        "VF Enable clear"
    );
    cfg_wr(&mut rc, EP_BDF, SRIOV_CAP + sriov::CTRL, sriov::VF_ENABLE);
    assert_eq!(
        read(&mut rc, vf(1), spec::ID),
        !0,
        "a VF's IDs read all ones"
    );
    assert_eq!(
        cfg_rd(&mut rc, vf(2), 0).status,
        CplStatus::UnsupportedRequest
    );
    assert_eq!(rc.chip().device.active, 0b111);

    cfg_wr(&mut rc, EP_BDF, SRIOV_CAP + sriov::NUM_VFS, 7);
    assert_eq!(read(&mut rc, vf(2), spec::ID), !0, "up to TotalVFs");
    assert_eq!(
        cfg_rd(&mut rc, vf(3), 0).status,
        CplStatus::UnsupportedRequest
    );
    let dev9 = Bdf::new(EP_BDF.bus, 1, 1);
    assert_eq!(
        cfg_rd(&mut rc, dev9, 0).status,
        CplStatus::UnsupportedRequest
    );

    cfg_wr(&mut rc, EP_BDF, SRIOV_CAP + sriov::CTRL, 0);
    assert_eq!(
        cfg_rd(&mut rc, vf(1), 0).status,
        CplStatus::UnsupportedRequest
    );
    assert_eq!(rc.chip().device.active, 0b11);
}

#[test]
fn a_vf_has_the_pfs_identity_but_no_bars_of_its_own() {
    let mut rc = vfs(2);
    let pf_class = read(&mut rc, EP_BDF, spec::CLASS);
    assert_eq!(read(&mut rc, vf(2), spec::CLASS), pf_class);
    for bar in (spec::BAR0..=spec::BAR5).step_by(4) {
        cfg_wr(&mut rc, vf(2), bar, !0);
        assert_eq!(read(&mut rc, vf(2), bar), 0, "{bar:#x}");
    }
    cfg_wr(&mut rc, vf(2), spec::COMMAND, 0xffff);
    let command = read(&mut rc, vf(2), spec::COMMAND);
    assert_eq!(
        command & 0xffff,
        spec::CMD_BUS_MASTER,
        "Bus Master Enable only"
    );
    let devcap = read(&mut rc, vf(2), PCIE_CAP + spec::pcie::DEVCAP);
    assert_ne!(devcap & 1 << 28, 0, "FLR");
    let caps: Vec<_> = spec::ext_caps(|reg| read(&mut rc, vf(2), reg)).collect();
    let want = [
        (spec::EXT_CAP_ARI, ARI_CAP),
        (spec::EXT_CAP_ATS, ATS_ARI_CAP),
        (spec::EXT_CAP_ACS, ACS_CAP),
    ];
    assert_eq!(caps, want, "ARI, ATS and ACS, no SR-IOV");
    assert_eq!(read(&mut rc, vf(2), SRIOV_CAP), 0, "no SR-IOV");
    let ats = ATS_ARI_CAP + spec::ats::CAP;
    cfg_wr(&mut rc, vf(2), ats, !0);
    let ctl = spec::ats::ENABLE | spec::ats::PAGE_ALIGNED_REQUEST;
    assert_eq!(read(&mut rc, vf(2), ats), ctl, "the PF's STU");
    let cpl = cfg_rd(&mut rc, vf(2), spec::ID);
    assert_eq!(cpl.completer, vf(2), "completes as itself");
}

#[test]
fn each_vf_decodes_its_slice_of_the_vf_bar() {
    let mut rc = vfs(2);
    rc.chip().device.mem[0x10 / 4] = 0x1234_5678;
    for (addr, func) in [
        (BAR0 + 0x10, 0),
        (VF_BAR0 + 0x10, vf(1).devfn),
        (VF_BAR0 + SIZE + 0x10, vf(2).devfn),
    ] {
        let cpl = rc.request(&Request::mem_rd(addr, 0xf)).unwrap();
        assert_eq!(cpl.data, [0x1234_5678], "{addr:#x}");
        let req = rc.chip().device.requests.pop().unwrap();
        assert_eq!(
            req,
            AppReq {
                func,
                write: false,
                addr: 0x10,
                data: 0,
                biten: 0
            }
        );
        assert_eq!(cpl.completer, Bdf::new(EP_BDF.bus, 0, func));
    }
    for addr in [VF_BAR0 + 2 * SIZE, VF_BAR0 - 4] {
        let cpl = rc.request(&Request::mem_rd(addr, 0xf)).unwrap();
        assert_eq!(cpl.status, CplStatus::UnsupportedRequest, "{addr:#x}");
    }
    cfg_wr(&mut rc, EP_BDF, SRIOV_CAP + sriov::CTRL, sriov::VF_ENABLE);
    let cpl = rc.request(&Request::mem_rd(VF_BAR0, 0xf)).unwrap();
    assert_eq!(cpl.status, CplStatus::UnsupportedRequest, "VF MSE clear");
}

#[test]
fn a_vf_masters_dma_as_itself() {
    let mut rc = vfs(2);
    rc.chip().device.func = vf(2).devfn;
    rc.upstream().memory.write(HOST, &[1, 2, 3, 4]).unwrap();
    rc.chip()
        .device
        .dma
        .push_back(Dma::Read { addr: HOST, len: 1 });
    rc.run();
    assert_eq!(rc.chip().device.reads, [None], "Bus Master Enable clear");

    cfg_wr(&mut rc, vf(2), spec::COMMAND, spec::CMD_BUS_MASTER);
    rc.chip()
        .device
        .dma
        .push_back(Dma::Read { addr: HOST, len: 1 });
    rc.run();
    let completed = rc.chip().device.reads.pop().unwrap();
    assert_eq!(
        completed,
        Some(vec![0x0403_0201]),
        "the completion finds VF 2"
    );
}

#[test]
fn each_function_has_its_own_msix_table() {
    let mut rc = vfs(2);
    cfg_wr(&mut rc, vf(1), spec::COMMAND, spec::CMD_BUS_MASTER);
    let table = VF_BAR0 + IDENTITY.msix_offset;
    pci_host::set_msix_entry(&mut rc, table, 0, MSI_WINDOW.start, 0x51, false);
    pci_host::set_msix_entry(
        &mut rc,
        BAR0 + IDENTITY.msix_offset,
        0,
        MSI_WINDOW.start,
        0x50,
        false,
    );
    cfg_wr(&mut rc, vf(1), MSIX_CAP, spec::msix::ENABLE);
    rc.cfg_write(MSIX_CAP, 0x8, spec::msix::ENABLE);

    rc.chip().device.func = vf(1).devfn;
    rc.chip().device.msix.push_back(0);
    rc.run();
    assert_eq!(rc.take_msis(), [0x51]);
    rc.chip().device.func = 0;
    rc.chip().device.msix.push_back(0);
    rc.run();
    assert_eq!(rc.take_msis(), [0x50]);
}

#[test]
fn flr_resets_only_that_vf() {
    let mut rc = vfs(2);
    for f in [vf(1), vf(2)] {
        cfg_wr(&mut rc, f, spec::COMMAND, spec::CMD_BUS_MASTER);
        cfg_wr(&mut rc, f, MSIX_CAP, spec::msix::ENABLE);
    }
    let devctl = PCIE_CAP + spec::pcie::DEVCTL;
    cfg_wr(&mut rc, vf(1), devctl, 1 << 15);
    assert_eq!(read(&mut rc, vf(1), devctl), 0, "Initiate FLR reads 0");
    assert_eq!(read(&mut rc, vf(1), spec::COMMAND) & 0xffff, 0);
    assert_eq!(read(&mut rc, vf(1), MSIX_CAP) & spec::msix::ENABLE, 0);
    assert_eq!(
        read(&mut rc, vf(2), spec::COMMAND) & 0xffff,
        spec::CMD_BUS_MASTER
    );
    assert_eq!(rc.chip().device.active, 0b1111, "back from reset");
}

#[test]
fn the_app_sets_each_functions_msix_table_size() {
    let mut rc = vfs(2);
    rc.chip().device.vectors[usize::from(vf(2).devfn)] = 1;
    rc.run();
    let size = |rc: &mut RootComplex<Ep>, f| spec::msix::table_size(read(rc, f, MSIX_CAP));
    assert_eq!(
        size(&mut rc, EP_BDF),
        u32::from(IDENTITY.msix_vectors as u8)
    );
    assert_eq!(size(&mut rc, vf(2)), 1);
}
