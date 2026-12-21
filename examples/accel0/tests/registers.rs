use accel0::Top;
use accel0::regs::*;
use ohm_sim::rc::RootComplex;
use pci_host::{BAR0, Function};
use pcie_link::tlp::{CplStatus, Request};

fn rc() -> RootComplex<Top> {
    ohm_sim::testing::endpoint()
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
    let cpl = rc.request(&Request::mem_rd(BAR0 + 0x800, 0xf)).unwrap();
    assert_eq!(cpl.status, CplStatus::Success);
    assert_eq!(cpl.data, [0]);
    assert_eq!(rc.mem_read(BAR0 + SIZE.next_power_of_two(), 0xf), 0);
}

#[test]
fn each_function_has_its_own_registers() {
    let ports = ohm_sim::testing::vfs::<Top>();
    let [pf, vf0, vf1] = [0, 1, 2].map(|f| ports[0].function(f));
    for (n, mut f) in [pf, vf0, vf1].into_iter().enumerate() {
        pci_host::enable_bar0(&mut f);
        assert_eq!(f.mem_read(BAR0 + MAGIC, 0xf), MAGIC_RESET, "function {n}");
        f.mem_write(BAR0 + SCRATCH, 0xf, n as u32);
    }
    for n in 0..3 {
        let mut f = ports[0].function(n);
        pci_host::enable_bar0(&mut f);
        assert_eq!(f.mem_read(BAR0 + SCRATCH, 0xf), n.into(), "function {n}");
    }
}
