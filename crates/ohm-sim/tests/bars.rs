//! A device with a GPU's BARs: 64-bit BAR1 and BAR3, each a memory of its
//! own, beside its registers in BAR0, and with its capabilities further on.

use ohm_sim::axi::Op;
use ohm_sim::bridge::{AxiBridge, Bar, Bus, Device};
use ohm_sim::chip::{EthIn, EthOut};
use ohm_sim::{Identity, Links};
use ohm_test::rc::Port;
use pci_spec as spec;
use pci_testing::{BAR0, Function};
use std::path::Path;

const IDENTITY: Identity = Identity {
    vendor_id: 0x1234,
    device_id: 0x0b00,
    revision: 0,
    class_code: 0x0003_0000,
    subsys_vendor_id: 0x1234,
    subsys_id: 0,
    bar0_size: 0x2000,
    bar2_size: 0,
    bar1_size: 16 << 30,
    bar3_size: 32 << 20,
    msix_vectors: 1,
    msix_offset: 0x1000,
    total_vfs: 0,
    vf_device_id: 0,
    ats: false,
    pcie_cap: 0x60,
    caps: &[],
};

const BAR1: u64 = 0x40_0000_0000;
const BAR3: u64 = 0x44_0000_0000;

/// The last DW written to each BAR, and its offset.
#[derive(Debug, Default)]
struct Gpu {
    last: [(u64, u32); 4],
}

impl Device for Gpu {
    const LINKS: Links = &[&[IDENTITY]];

    fn new(_trace: Option<&Path>, _plusargs: &[&str]) -> Self {
        Self::default()
    }

    fn cycle(&mut self, links: &mut [Bus], _eth: EthIn) -> EthOut {
        while let Some(a) = links[0].access() {
            let bar = match a.bar {
                Bar::Bar0 => 0,
                Bar::Bar1 => 1,
                Bar::Bar2 => 2,
                Bar::Bar3 => 3,
            };
            let last = &mut self.last[bar];
            if let Op::Write { data, .. } = &a.op {
                *last = (a.offset, data[0]);
            }
            let data = if last.0 == a.offset { last.1 } else { 0 };
            links[0].respond(Ok(vec![data]));
        }
        EthOut::default()
    }
}

type Chip = AxiBridge<Gpu>;

ohm_test::conformance!(Chip);

#[test]
fn each_64_bit_bar_is_its_own() {
    let mut p: Port<Chip> = ohm_test::ports().pop().unwrap();
    pci_testing::enable_bar0(&mut p);
    for (n, at) in [(1, BAR1), (3, BAR3)] {
        let reg = spec::BAR0 + 4 * n;
        p.cfg_write(reg, 0xf, at as u32);
        p.cfg_write(reg + 4, 0xf, (at >> 32) as u32);
        assert_eq!(p.cfg_read(reg), at as u32 | 0xc);
        assert_eq!(p.cfg_read(reg + 4), (at >> 32) as u32);
    }
    // Past 4 GiB in BAR1, and the last DW of BAR3.
    let at = [
        BAR0 + 0x10,
        BAR1 + 0x3_1234_5678,
        BAR3 + IDENTITY.bar3_size - 4,
    ];
    for (n, addr) in at.into_iter().enumerate() {
        p.mem_write(addr, 0xf, 0xcafe_0000 + n as u32);
    }
    for (n, addr) in at.into_iter().enumerate() {
        assert_eq!(p.mem_read(addr, 0xf), 0xcafe_0000 + n as u32, "{addr:#x}");
    }
    assert_eq!(p.mem_read(BAR3 + IDENTITY.bar3_size, 0xf), !0, "past BAR3");
}
