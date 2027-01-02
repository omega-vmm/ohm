//! A device on two links, in Rust: a write of `DOORBELL` on one link
//! writes `DATA`, by DMA, at `ADDR` on the other, then raises MSI-X vector
//! 0 there. Each link's registers reset with it.

use ohm_sim::axi::{Burst, Op};
use ohm_sim::bridge::{AxiBridge, Bus, Device};
use ohm_sim::chip::{EthIn, EthOut};
use ohm_sim::endpoint::Link;
use ohm_sim::transaction::TransactionBridge;
use ohm_sim::{Identity, Links};
use ohm_test::rc::Port;
use pci_testing::{BAR0, Function, HOST, enable_master, enable_msix, iova};
use std::path::Path;

const ADDR: u64 = 0x00;
const DATA: u64 = 0x08;
const DOORBELL: u64 = 0x0c;

const fn identity(device_id: u16) -> Identity {
    Identity {
        vendor_id: 0x1234,
        device_id,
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
    }
}

const LINK0: Identity = identity(0x0a00);
const LINK1: Identity = identity(0x0a01);

/// `ADDR`, `DATA` and `DOORBELL` of each link.
#[derive(Debug, Default)]
struct Relay {
    regs: [[u32; 4]; 2],
}

impl Device for Relay {
    const LINKS: Links = &[&[LINK0], &[LINK1]];

    fn new(_trace: Option<&Path>, _plusargs: &[&str]) -> Self {
        Self::default()
    }

    fn cycle(&mut self, links: &mut [Bus], _eth: EthIn) -> EthOut {
        let mut relays = Vec::new();
        for (link, bus) in links.iter_mut().enumerate() {
            let regs = &mut self.regs[link];
            if bus.in_reset() {
                *regs = [0; 4];
                continue;
            }
            while let Some(a) = bus.access() {
                let r = (a.offset / 4) as usize % regs.len();
                if let Op::Write { data, .. } = &a.op {
                    if a.offset == DOORBELL {
                        let addr = u64::from(regs[1]) << 32 | u64::from(regs[0]);
                        relays.push((1 - link, addr, regs[2]));
                    } else {
                        regs[r] = data[0];
                    }
                }
                bus.respond(Ok(vec![regs[r]]));
            }
            while let Some(r) = bus.completion() {
                if r.result.is_ok() {
                    bus.interrupt(0, 0);
                }
            }
        }
        for (link, addr, data) in relays {
            links[link].burst(Burst {
                id: 0,
                user: 0,
                addr,
                op: Op::write(vec![data]),
            });
        }
        EthOut::default()
    }
}

type Chip = AxiBridge<Relay>;

ohm_test::conformance!(Chip);

/// Link 1 as a chip of its own, as the tests of a chip's other links have it.
mod link1 {
    use super::*;
    ohm_test::conformance!(Link<Chip, 1>);
}

mod link1_at_transaction_level {
    use super::*;
    ohm_test::conformance!(Link<TransactionBridge<Relay>, 1>);
}

/// A port on each link, BAR0, bus mastering and MSI-X on.
fn ports() -> [Port<Chip>; 2] {
    let mut ports: [Port<Chip>; 2] = ohm_test::ports().try_into().unwrap();
    for p in &mut ports {
        enable_master(p);
        enable_msix(p);
    }
    ports
}

fn set<F: Function>(f: &mut F, offset: u64, data: u32) {
    let addr = HOST + offset;
    f.mem_write(BAR0 + ADDR, 0xf, iova(addr) as u32);
    f.mem_write(BAR0 + ADDR + 4, 0xf, (iova(addr) >> 32) as u32);
    f.mem_write(BAR0 + DATA, 0xf, data);
}

fn ring<F: Function>(f: &mut F, offset: u64, data: u32) {
    set(f, offset, data);
    f.mem_write(BAR0 + DOORBELL, 0xf, 1);
}

fn ram<F: Function>(f: &mut F, offset: u64) -> u32 {
    let mut b = [0; 4];
    f.ram_read(HOST + offset, &mut b);
    u32::from_le_bytes(b)
}

#[test]
fn each_link_presents_its_function() {
    for (mut p, id) in ohm_test::ports::<Chip>().into_iter().zip([LINK0, LINK1]) {
        assert_eq!(p.cfg_read(0), id.id());
    }
}

#[test]
fn a_doorbell_on_one_link_writes_to_the_other() {
    let [mut host, mut arm] = ports();
    ring(&mut host, 0x100, 0xcafe);
    assert_eq!(ram(&mut arm, 0x100), 0xcafe);
    assert_eq!(ram(&mut host, 0x100), 0, "the host's own RAM");
    assert_eq!(arm.take_msis(), [0]);
    assert!(host.take_msis().is_empty());

    ring(&mut arm, 0x200, 0xf00d);
    assert_eq!(ram(&mut host, 0x200), 0xf00d);
    assert_eq!(host.take_msis(), [0]);
}

#[test]
fn a_link_held_in_reset_leaves_the_others_running() {
    let [mut host, mut arm] = ports();
    set(&mut host, 0x100, 0xcafe);
    arm.rc().hold_link();
    arm.rc().run_for(100);
    assert_eq!(arm.cfg_read(0), !0, "no completion in reset");
    assert_eq!(host.mem_read(BAR0 + DATA, 0xf), 0xcafe);
    arm.rc().release_link();
    assert_eq!(arm.cfg_read(0), LINK1.id());
    assert_eq!(arm.cfg_read(4) & 0x6, 0, "its Command, reset");
}

#[test]
fn a_link_reset_leaves_the_others() {
    let [mut host, mut arm] = ports();
    set(&mut host, 0x100, 0xcafe);
    set(&mut arm, 0x200, 0xf00d);
    arm.rc().reset_link();
    assert_eq!(arm.cfg_read(4) & 0x6, 0, "the reset link's Command");
    assert_eq!(arm.mem_read(BAR0 + DATA, 0xf), !0, "its BAR0, off");
    assert_eq!(host.mem_read(BAR0 + DATA, 0xf), 0xcafe);

    enable_master(&mut arm);
    enable_msix(&mut arm);
    assert_eq!(arm.mem_read(BAR0 + DATA, 0xf), 0, "its registers, reset");
    host.mem_write(BAR0 + DOORBELL, 0xf, 1);
    assert_eq!(ram(&mut arm, 0x100), 0xcafe);
    assert_eq!(arm.take_msis(), [0]);
}
