use nvme0::Nvme0Top;
use nvme0::regs::*;
use omega_host::{BAR0, Function};
use pcie_sim::rc::RootComplex;

pcie_ep::endpoint_conformance!(Nvme0Top);
vfio_user_chip::vfio_user_conformance!(Nvme0Top);

#[test]
fn registers() {
    let mut rc = pcie_sim::testing::endpoint::<Nvme0Top>();
    let read = |rc: &mut RootComplex<Nvme0Top>, reg| rc.mem_read(BAR0 + reg, 0xf);
    for (reg, value) in [
        (CAP_LO, CAP_LO_RESET),
        (CAP_HI, CAP_HI_RESET),
        (VS, VS_RESET),
        (CC, 0),
        (CSTS, 0),
        (AQA, 0),
    ] {
        assert_eq!(read(&mut rc, reg), value, "{reg:#x}");
    }
    assert_eq!(CAP_LO_RESET & CAP_LO_MQES_MASK, 255);
    assert_eq!(
        CAP_HI_RESET,
        1 << CAP_HI_CSS_SHIFT,
        "NVM command set, 4 KiB pages"
    );
    assert_eq!(VS_RESET, 0x0001_0200);

    rc.mem_write(BAR0 + CAP_LO, 0xf, 0);
    assert_eq!(read(&mut rc, CAP_LO), CAP_LO_RESET);
    rc.mem_write(BAR0 + AQA, 0xf, 0xffff_ffff);
    assert_eq!(read(&mut rc, AQA), 0x0fff_0fff);
    rc.mem_write(BAR0 + ASQ_LO, 0xf, 0xffff_ffff);
    assert_eq!(read(&mut rc, ASQ_LO), 0xffff_f000, "page aligned");
    rc.mem_write(BAR0 + CC, 0xf, 0x00ff_fff0);
    assert_eq!(read(&mut rc, CC), 0x00ff_fff0);
    assert_eq!(
        read(&mut rc, CSTS),
        0b1000,
        "shutdown complete while CC.SHN is set"
    );

    rc.mem_write(BAR0 + DB_SQTDBL, 0xf, 5);
    assert_eq!(read(&mut rc, DB_SQTDBL), 0, "doorbells are write-only");
}
