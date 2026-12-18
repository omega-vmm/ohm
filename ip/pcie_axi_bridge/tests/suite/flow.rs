//! How requests flow through the bridge: many in flight each way, in the
//! order AXI and `PCIe` keep, and of the sizes Device Control sets.

use super::Ep;
use pci_host::{BAR0, Function, HOST};
use pci_spec as spec;
use pcie_link::ROOT;
use pcie_link::tlp::Request;
use pcie_sim::config::PCIE_CAP;
use pcie_sim::rc::RootComplex;
use pcie_sim::testing::Dma;

const BAR2: u64 = 0x1_0000_0000;
const MRD: u32 = 0b000;
const MWR: u32 = 0b010;

fn endpoint() -> RootComplex<Ep> {
    pcie_sim::testing::endpoint()
}

/// An endpoint with BAR0 on and BAR2 at `BAR2`.
fn bar2() -> RootComplex<Ep> {
    let mut rc = endpoint();
    rc.cfg_write(spec::BAR0 + 8, 0xf, BAR2 as u32);
    rc.cfg_write(spec::BAR0 + 12, 0xf, (BAR2 >> 32) as u32);
    rc
}

fn master() -> RootComplex<Ep> {
    pcie_sim::testing::master()
}

/// Sets each PF's Device Control's Max Payload Size and Max Read Request Size.
fn sizes(rc: &mut RootComplex<Ep>, mps: u32, mrrs: u32) {
    let devctl = PCIE_CAP + spec::pcie::DEVCTL;
    for pf in 0..2 {
        let old = rc.cfg_read_of(pf, devctl);
        rc.cfg_write_of(pf, devctl, 0xf, old & !0x70e0 | mrrs << 12 | mps << 5);
    }
}

/// The length and tag of each request the device sent of type `fmt`.
fn sent(rc: &mut RootComplex<Ep>, fmt: u32) -> Vec<(u32, u8)> {
    (rc.upstream()
        .requests
        .drain(..)
        .filter(|h| h[0] >> 29 & 0b110 == fmt))
    .map(|h| (h[0] & 0x3ff, (h[1] >> 8) as u8))
    .collect()
}

fn lengths(rc: &mut RootComplex<Ep>, fmt: u32) -> Vec<u32> {
    sent(rc, fmt).into_iter().map(|(n, _)| n).collect()
}

fn dma(rc: &mut RootComplex<Ep>, bursts: impl IntoIterator<Item = Dma>) {
    rc.chip().device.dma.extend(bursts);
    rc.run();
}

#[test]
fn reads_are_in_flight_together() {
    let mut rc = master();
    let reads = (0..4).map(|i| Dma::Read {
        addr: HOST + 0x100 * i,
        len: 32,
    });
    dma(&mut rc, reads);
    let mut tags: Vec<u8> = sent(&mut rc, MRD).into_iter().map(|(_, t)| t).collect();
    tags.sort_unstable();
    tags.dedup();
    assert_eq!(tags.len(), 4, "a tag each");
    assert_eq!(rc.chip().device.reads.len(), 4);
}

#[test]
fn a_write_is_answered_before_an_earlier_read() {
    for ids in [1, 2] {
        let mut rc = master();
        rc.chip().device.ids = ids;
        let read = Dma::Read {
            addr: HOST + 0x1000,
            len: 256,
        };
        let write = Dma::Write {
            addr: HOST,
            data: vec![1],
            be: [0xf, 0],
        };
        dma(&mut rc, [read, write]);
        let write_id = ids - 1;
        assert_eq!(
            rc.chip().device.responses,
            [(write_id, true), (0, false)],
            "B and R are apart, whatever the IDs"
        );
    }
}

#[test]
fn writes_end_at_the_max_payload_size() {
    let mut rc = master();
    let data: Vec<u32> = (0..128).collect();
    let write = || Dma::Write {
        addr: HOST,
        data: data.clone(),
        be: [0xf; 2],
    };
    dma(&mut rc, [write()]);
    assert_eq!(lengths(&mut rc, MWR), [32; 4], "128 bytes at reset");
    sizes(&mut rc, 0b001, 0b010);
    dma(&mut rc, [write()]);
    assert_eq!(lengths(&mut rc, MWR), [64; 2]);
    sizes(&mut rc, 0b111, 0b010);
    dma(&mut rc, [write()]);
    assert_eq!(
        lengths(&mut rc, MWR),
        [128],
        "up to the 512 bytes supported"
    );
}

#[test]
fn reads_end_at_the_max_read_request_size() {
    let mut rc = master();
    let read = || Dma::Read {
        addr: HOST + 0x200,
        len: 256,
    };
    dma(&mut rc, [read()]);
    assert_eq!(lengths(&mut rc, MRD), [128; 2], "512 bytes at reset");
    sizes(&mut rc, 0b000, 0b000);
    dma(&mut rc, [read()]);
    assert_eq!(lengths(&mut rc, MRD), [32; 8]);
    sizes(&mut rc, 0b000, 0b101);
    dma(
        &mut rc,
        [
            read(),
            Dma::Read {
                addr: HOST + 0x400,
                len: 768,
            },
        ],
    );
    assert_eq!(lengths(&mut rc, MRD), [256, 768]);
    assert_eq!(rc.chip().device.reads.len(), 4);
}

#[test]
fn writes_go_around_the_bytes_they_leave_out() {
    let mut rc = master();
    let mut b = vec![0xff; 16];
    rc.upstream().memory.write(HOST, &b).unwrap();
    dma(
        &mut rc,
        [Dma::Write {
            addr: HOST,
            data: vec![0x1122_3344, 0x5566_7788, 0x99aa_bbcc],
            be: [0b0011, 0b0111],
        }],
    );
    assert_eq!(lengths(&mut rc, MWR), [1, 2], "byte 2 of DW 0 left out");
    rc.upstream().memory.read(HOST, &mut b).unwrap();
    assert_eq!(
        b,
        [
            0x44, 0x33, 0xff, 0xff, 0x88, 0x77, 0x66, 0x55, 0xcc, 0xbb, 0xaa, 0xff, 0xff, 0xff,
            0xff, 0xff
        ]
    );
}

#[test]
fn bar2_requests_are_bursts() {
    let mut rc = bar2();
    let data: Vec<u8> = (0..128).collect();
    rc.mmio_write(BAR2 + 0x84, &data);
    let mut back = [0; 128];
    rc.mmio_read(BAR2 + 0x84, &mut back);
    assert_eq!(back, data[..]);
    let accesses = &rc.chip().device.bar2_accesses;
    assert_eq!(accesses[..1], [(0x84, 32, true)]);
    let &[(0x84, n, false)] = &accesses[1..] else {
        panic!("one read: {accesses:x?}");
    };
    assert!(n >= 32, "the beats of the 32 DWs, on a bus wider than a DW");
}

#[test]
fn bar0_requests_are_taken_before_earlier_ones_are_answered() {
    let mut rc = endpoint();
    rc.chip().device.latency = 4;
    let write = |i: u64| Request::mem_wr(BAR0 + 4 * i, 0xf, i as u32).encode(ROOT, 0);
    let read = Request::mem_rd(BAR0 + 4, 0xf).encode(ROOT, 1);
    let rx = rc
        .send_tlps(&[write(0), write(1), write(2), read], 1)
        .unwrap();
    let depths = &rc.chip().device.depths;
    assert!(
        depths[..3].iter().any(|&d| d > 0),
        "writes overlap: {depths:?}"
    );
    assert_eq!(depths[3], 0, "the read waits for the writes before it");
    assert_eq!(rx[0][3].swap_bytes(), 1);
}

#[test]
fn writes_past_the_max_payload_size_are_dropped() {
    let mut rc = bar2();
    let write = |at: u64| Request::write(BAR2 + at, &[0x5a; 256]).encode(ROOT, 0);
    rc.send_tlps(&[write(0)], 0).unwrap();
    assert!(rc.chip().device.bar2_accesses.is_empty());
    sizes(&mut rc, 0b001, 0b010);
    rc.send_tlps(&[write(0x100)], 0).unwrap();
    assert_eq!(rc.chip().device.bar2_accesses, [(0x100, 64, true)]);
}
