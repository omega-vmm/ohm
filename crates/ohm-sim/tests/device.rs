//! A device in Rust on the shells in Rust, with a clock and without: a DMA engine that copies `LEN`
//! DWs from `SRC` to `DST` when `CTRL` is written, then raises MSI-X vector
//! 0. No RTL is involved.

use ohm_sim::axi::{Burst, Op};
use ohm_sim::bridge::{AxiBridge, Bus, Device};
use ohm_sim::chip::{EthIn, EthOut};
use ohm_sim::endpoint::Simulated;
use ohm_sim::transaction::TransactionBridge;
use ohm_sim::{Identity, Links};
use ohm_test::rc::RootComplex;
use pci_testing::{BAR0, Function, HOST, enable_msix, iova};
use std::path::Path;

const SRC: u64 = 0x00;
const DST: u64 = 0x08;
const LEN: u64 = 0x10;
const CTRL: u64 = 0x14;
const STATUS_BUSY: u32 = 1;
const STATUS_ERR: u32 = 2;

#[derive(Debug, Default)]
struct Copier {
    /// SRC, DST, LEN and CTRL, the last of which reads as the status.
    regs: [u32; 6],
    status: u32,
}

impl Copier {
    fn addr(&self, reg: u64) -> u64 {
        let r = (reg / 4) as usize;
        u64::from(self.regs[r + 1]) << 32 | u64::from(self.regs[r])
    }
}

const ID: Identity = Identity {
    vendor_id: 0x1234,
    device_id: 0x0ec0,
    revision: 0,
    class_code: 0x00ff_0000,
    subsys_vendor_id: 0x1234,
    subsys_id: 0,
    bar0_size: 0x2000,
    bar2_size: 0,
    bar1_size: 0,
    bar3_size: 0,
    msix_vectors: 1,
    msix_offset: 0x1000,
    total_vfs: 0,
    vf_device_id: 0,
    ats: false,
    pcie_cap: ohm_sim::config::PCIE_CAP,
    caps: &[],
};

impl Device for Copier {
    const LINKS: Links = &[&[ID]];

    fn new(_trace: Option<&Path>, _plusargs: &[&str]) -> Self {
        Self::default()
    }

    fn cycle(&mut self, links: &mut [Bus], _eth: EthIn) -> EthOut {
        let bus = &mut links[0];
        if bus.in_reset() {
            *self = Self::default();
            return EthOut::default();
        }
        while let Some(a) = bus.access() {
            let r = (a.offset / 4) as usize;
            match &a.op {
                Op::Write { data, .. } if a.offset == CTRL && self.status & STATUS_BUSY == 0 => {
                    let (addr, dws) = (self.addr(SRC), self.regs[4] as usize);
                    bus.burst(Burst {
                        id: 0,
                        user: 0,
                        addr,
                        op: Op::Read(dws),
                    });
                    self.status = STATUS_BUSY;
                    self.regs[r] = data[0];
                }
                Op::Write { data, strb } if r < 5 && strb[0] == 0xf => self.regs[r] = data[0],
                Op::Read(_) | Op::Write { .. } => {}
            }
            let read = if a.offset == CTRL {
                self.status
            } else {
                self.regs.get(r).copied().unwrap_or(0)
            };
            bus.respond(Ok(vec![read]));
        }
        while let Some(response) = bus.completion() {
            match response.result {
                Ok(data) if !response.write => bus.burst(Burst {
                    id: 0,
                    user: 0,
                    addr: self.addr(DST),
                    op: Op::write(data),
                }),
                Ok(_) => {
                    self.status = 0;
                    bus.interrupt(0, 0);
                }
                Err(_) => self.status = STATUS_ERR,
            }
        }
        bus.busy = self.status & STATUS_BUSY != 0;
        EthOut::default()
    }
}

type Clocked = AxiBridge<Copier>;
type Transaction = TransactionBridge<Copier>;

mod clocked {
    use super::*;
    ohm_test::conformance!(Clocked);
}

mod transaction {
    use super::*;
    ohm_test::conformance!(Transaction);
}

fn copy<C: Simulated>(rc: &mut RootComplex<C>, src: u64, dst: u64, len: u32) -> u32 {
    for (reg, value) in [(SRC, src), (DST, dst)] {
        rc.mem_write(BAR0 + reg, 0xf, value as u32);
        rc.mem_write(BAR0 + reg + 4, 0xf, (value >> 32) as u32);
    }
    rc.mem_write(BAR0 + LEN, 0xf, len);
    rc.mem_write(BAR0 + CTRL, 0xf, 1);
    rc.run();
    rc.mem_read(BAR0 + CTRL, 0xf)
}

#[test]
fn copies_then_interrupts() {
    copies::<Clocked>();
    copies::<Transaction>();
}

fn copies<C: Simulated>() {
    let mut rc = ohm_test::master::<C>();
    enable_msix(&mut rc);
    let data: Vec<u8> = (0..=255).collect();
    rc.ram_write(HOST, &data);

    assert_eq!(copy(&mut rc, iova(HOST), iova(HOST + 0x1000), 64), 0);
    let mut copied = [0; 256];
    rc.ram_read(HOST + 0x1000, &mut copied);
    assert_eq!(copied[..], data[..]);
    assert_eq!(rc.take_msis(), [0]);
}

#[test]
fn without_bus_mastering_the_copy_fails() {
    fails::<Clocked>();
    fails::<Transaction>();
}

fn fails<C: Simulated>() {
    let mut rc = ohm_test::endpoint::<C>();
    assert_eq!(copy(&mut rc, HOST, HOST + 0x1000, 1), STATUS_ERR);
    assert!(rc.take_msis().is_empty());
}
