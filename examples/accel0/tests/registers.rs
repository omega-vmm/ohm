use accel0::Accel0Top;
use accel0::regs::*;
use omega_host::{BAR0, Function};
use pcie_sim::rc::RootComplex;
use pcie_sim::tlp::{CplStatus, Request};

pcie_ep::endpoint_conformance!(Accel0Top);
vfio_user_chip::vfio_user_conformance!(Accel0Top);

fn rc() -> RootComplex<Accel0Top> {
    pcie_sim::testing::endpoint()
}

#[test]
fn registers() {
    let mut rc = rc();

    assert_eq!(rc.mem_read(BAR0 + MAGIC, 0xf), MAGIC_RESET);
    let version = rc.mem_read(BAR0 + VERSION, 0xf);
    assert_eq!(version, VERSION_RESET);
    assert_eq!((version & VERSION_MAJOR_MASK) >> VERSION_MAJOR_SHIFT, 1);

    rc.mem_write(BAR0 + SCRATCH, 0xf, 0xdead_beef);
    assert_eq!(rc.mem_read(BAR0 + SCRATCH, 0xf), 0xdead_beef);
    rc.mem_write(BAR0 + SCRATCH, 0b0100, 0x0055_0000);
    assert_eq!(rc.mem_read(BAR0 + SCRATCH, 0xf), 0xde55_beef);

    rc.mem_write(BAR0 + OP_A, 0xf, 40);
    rc.mem_write(BAR0 + OP_B, 0xf, 2);
    assert_eq!(rc.mem_read(BAR0 + SUM, 0xf), 42);

    let c0 = rc.mem_read(BAR0 + CYCLES, 0xf);
    let c1 = rc.mem_read(BAR0 + CYCLES, 0xf);
    assert!(c1 > c0, "CYCLES advances");

    rc.mem_write(BAR0 + MAGIC, 0xf, 0);
    assert_eq!(rc.mem_read(BAR0 + MAGIC, 0xf), MAGIC_RESET);
}

#[test]
fn unmapped_bar0_offsets_read_zero() {
    let mut rc = rc();
    rc.mem_write(BAR0 + 0x800, 0xf, 0xffff_ffff);
    let cpl = rc
        .request(Request::MemRd {
            addr: BAR0 + 0x800,
            be: 0xf,
        })
        .unwrap();
    assert_eq!(cpl.status, CplStatus::Success);
    assert_eq!(cpl.data, Some(0));
    assert_eq!(rc.mem_read(BAR0 + SIZE.next_power_of_two(), 0xf), 0);
}
