use mychip::Top;
use mychip::regs::*;
use pci_testing::{BAR0, Function};

#[test]
fn sums() {
    let mut rc = ohm_test::endpoint::<Top>();
    rc.mem_write(BAR0 + OP_A, 0xf, 40);
    rc.mem_write(BAR0 + OP_B, 0xf, 2);
    assert_eq!(rc.mem_read(BAR0 + SUM, 0xf), 42);
}
