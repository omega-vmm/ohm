use mychip::Top;
use mychip::regs::*;
use pci_host::{BAR0, Function};

#[test]
fn sums() {
    let mut rc = pcie_sim::testing::endpoint::<Top>();
    rc.mem_write(BAR0 + OP_A, 0xf, 40);
    rc.mem_write(BAR0 + OP_B, 0xf, 2);
    assert_eq!(rc.mem_read(BAR0 + SUM, 0xf), 42);
}
