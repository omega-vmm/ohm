use super::Ep;
use pci_host::{BAR0, Function, HOST, MSI_WINDOW, NOWHERE, set_msix_entry};
use pci_spec::{self as spec, Bdf};
use pci_spec::{ats, sriov};
use pcie_link::ROOT;
use pcie_link::tlp::{Completion, CplStatus, Request};
use pcie_sim::chip::Chip;
use pcie_sim::config::{
    ARI_CAP, ATS_SRIOV_CAP, CAPS, MSIX_CAP, MSIX_PBA_OFFSET, PCIE_CAP, SRIOV_CAP,
};
use pcie_sim::rc::{EP_BDF, RootComplex};
use pcie_sim::testing::{AppReq, Dma, IDENTITY};

pcie_sim::endpoint_conformance!(Ep);

const COMMAND_WRITABLE: u32 = 0x0000_0546;

fn rc() -> RootComplex<Ep> {
    pcie_sim::testing::endpoint()
}

fn mem_rd(rc: &mut RootComplex<Ep>, offset: u64, be: u8) -> Completion {
    rc.request(&Request::mem_rd(BAR0 + offset, be)).unwrap()
}

const fn read_id(bdf: Bdf) -> Request {
    Request::CfgRd {
        bdf,
        reg: spec::ID,
        be: 0xf,
    }
}

fn assert_alive(rc: &mut RootComplex<Ep>) {
    let cpl = rc.request(&read_id(EP_BDF)).unwrap();
    assert_eq!(cpl.status, CplStatus::Success);
}

#[test]
fn mwr_reaches_the_app_port() {
    let mut rc = rc();
    rc.mem_write(BAR0 + 0xfffc, 0b0110, 0x1234_5678);
    mem_rd(&mut rc, 0, 0xf);
    let app = &rc.chip().device;
    assert_eq!(
        app.requests[0],
        AppReq {
            func: 0,
            write: true,
            addr: 0xfffc,
            data: 0x1234_5678,
            biten: 0x00ff_ff00,
        }
    );
    assert_eq!(app.mem[0xfffc / 4], 0x0034_5600);
}

#[test]
fn mrd_completes_with_app_rdata() {
    let mut rc = rc();
    rc.chip().device.mem[0x10 / 4] = 0xdead_beef;
    let cpl = mem_rd(&mut rc, 0x10, 0xf);
    assert_eq!(cpl.status, CplStatus::Success);
    assert_eq!(cpl.data, [0xdead_beef]);
    assert_eq!((cpl.byte_count, cpl.lower_addr), (4, 0x10));
    assert_eq!(
        rc.chip().device.requests,
        [AppReq {
            func: 0,
            write: false,
            addr: 0x10,
            data: 0,
            biten: 0,
        }]
    );
}

#[test]
fn completion_fields_follow_byte_enables() {
    let mut rc = rc();
    // (be, Byte Count, Lower Address[1:0])
    for (be, byte_count, first) in [
        (0b0001, 1, 0),
        (0b0010, 1, 1),
        (0b0100, 1, 2),
        (0b1000, 1, 3),
        (0b0011, 2, 0),
        (0b0110, 2, 1),
        (0b1100, 2, 2),
        (0b0111, 3, 0),
        (0b1110, 3, 1),
        (0b1001, 4, 0),
        (0b1111, 4, 0),
        (0b0000, 1, 0),
    ] {
        let cpl = mem_rd(&mut rc, 0x7c, be);
        assert_eq!(cpl.byte_count, byte_count, "be {be:04b}");
        assert_eq!(cpl.lower_addr, 0x7c | first, "be {be:04b}");
    }
    let cpl = rc
        .request(&Request::CfgRd {
            bdf: EP_BDF,
            reg: spec::ID,
            be: 0b0010,
        })
        .unwrap();
    assert_eq!((cpl.byte_count, cpl.lower_addr), (4, 0));
}

#[test]
fn slow_app_is_waited_for_and_asked_once() {
    let mut rc = rc();
    rc.chip().device.latency = 20;
    rc.mem_write(BAR0 + 8, 0xf, 7);
    assert_eq!(mem_rd(&mut rc, 8, 0xf).data, [7]);
    assert_eq!(rc.chip().device.requests.len(), 2);
}

#[test]
fn app_err_completes_reads_with_completer_abort() {
    let mut rc = rc();
    rc.chip().device.err = true;
    let cpl = mem_rd(&mut rc, 0, 0xf);
    assert_eq!(cpl.status, CplStatus::CompleterAbort);
    assert!(cpl.data.is_empty());

    let write = Request::mem_wr(BAR0, 0xf, 1);
    assert_eq!(rc.send_tlp(&write.encode(ROOT, 0)), None);
    assert_alive(&mut rc);
}

/// An app access, as `AppReq` records it.
const fn app(write: bool, addr: u16, data: u32, biten: u32) -> AppReq {
    AppReq {
        func: 0,
        write,
        addr,
        data,
        biten,
    }
}

#[test]
fn a_longer_write_is_an_app_write_for_each_dw() {
    let mut rc = rc();
    rc.mmio_write(BAR0 + 0x22, &[1, 2, 3, 4, 5, 6, 7, 8]);
    assert_alive(&mut rc);
    assert_eq!(
        rc.chip().device.requests[..3],
        [
            app(true, 0x20, 0x0201_0000, 0xffff_0000),
            app(true, 0x24, 0x0605_0403, !0),
            app(true, 0x28, 0x0000_0807, 0x0000_ffff),
        ]
    );
}

#[test]
fn a_longer_read_is_one_completion() {
    let mut rc = rc();
    for (i, v) in [0x1111_1111, 0x2222_2222, 0x3333_3333]
        .into_iter()
        .enumerate()
    {
        rc.chip().device.mem[0x40 / 4 + i] = v;
    }
    let cpl = rc.request(&Request::read(BAR0 + 0x41, 10)).unwrap();
    assert_eq!(cpl.status, CplStatus::Success);
    assert_eq!(cpl.data, [0x1111_1111, 0x2222_2222, 0x3333_3333]);
    assert_eq!((cpl.byte_count, cpl.lower_addr), (10, 0x41));
    let read = |addr| app(false, addr, 0, 0);
    assert_eq!(
        rc.chip().device.requests,
        [read(0x40), read(0x44), read(0x48)]
    );

    let mut b = [0; 32];
    rc.mmio_read(BAR0 + 0x40, &mut b);
    assert_eq!(
        b[..12],
        [
            0x11, 0x11, 0x11, 0x11, 0x22, 0x22, 0x22, 0x22, 0x33, 0x33, 0x33, 0x33
        ]
    );
}

#[test]
fn a_write_of_max_payload_is_one_tlp() {
    let mut rc = rc();
    let data: Vec<u8> = (0..128).collect();
    rc.mmio_write(BAR0 + 0x100, &data);
    assert_alive(&mut rc);
    let writes = rc.chip().device.requests.iter().filter(|r| r.write).count();
    assert_eq!(writes, 32);
    let mem = &rc.chip().device.mem[0x40..0x60];
    let want: Vec<u32> = (data.chunks_exact(4))
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .collect();
    assert_eq!(mem, want);
}

#[test]
fn a_long_read_completes_at_each_128_byte_boundary() {
    let mut rc = rc();
    for (i, dw) in rc.chip().device.mem[0x400..0x800].iter_mut().enumerate() {
        *dw = i as u32;
    }
    let tlp = Request::read(BAR0 + 0x1042, 300).encode(ROOT, 3);
    let rx = rc.send_tlps(&[tlp], 3).unwrap();
    let cpls: Vec<_> = rx.iter().map(|t| Completion::decode(t).unwrap()).collect();
    let shape: Vec<_> = cpls
        .iter()
        .map(|c| (c.byte_count, c.lower_addr, c.data.len()))
        .collect();
    assert_eq!(shape, [(300, 0x42, 16), (238, 0, 32), (110, 0, 28)]);
    let data: Vec<u32> = cpls.into_iter().flat_map(|c| c.data).collect();
    assert_eq!(data, (0x10..0x5c).collect::<Vec<u32>>());

    let page = rc.request(&Request::read(BAR0 + 0x1000, 4096)).unwrap();
    assert_eq!(
        (page.status, page.byte_count),
        (CplStatus::Success, 0),
        "4096"
    );
    assert_eq!(page.data, (0..0x400).collect::<Vec<u32>>());
}

#[test]
fn bar2_is_memory_above_4_gib() {
    let mut rc = rc();
    rc.cfg_write(spec::BAR0 + 8, 0xf, HIGH as u32);
    rc.cfg_write(spec::BAR0 + 12, 0xf, (HIGH >> 32) as u32);
    let data: Vec<u8> = (0..128).map(|b| b ^ 0x5a).collect();
    rc.mmio_write(HIGH + 0x80, &data);
    let mut back = [0; 130];
    rc.mmio_read(HIGH + 0x7f, &mut back);
    assert_eq!(back[1..129], data);
    let first = u32::from_le_bytes(data[..4].try_into().unwrap());
    assert_eq!(rc.chip().device.bar2[0x80 / 4], first);
    assert!(rc.chip().device.requests.is_empty(), "nothing of BAR0's");
    let below = rc.request(&Request::read(HIGH - 0x1000, 4)).unwrap();
    assert_eq!(below.status, CplStatus::UnsupportedRequest);
}

#[test]
fn a_failed_dw_aborts_the_whole_read() {
    let mut rc = rc();
    rc.chip().device.err = true;
    let cpl = rc.request(&Request::read(BAR0, 8)).unwrap();
    assert_eq!(cpl.status, CplStatus::CompleterAbort);
    assert!(cpl.data.is_empty());
    assert_eq!(rc.chip().device.requests.len(), 2, "each DW asked");

    let tlp = Request::read(BAR0, 4096).encode(ROOT, 0);
    let rx = rc.send_tlps(&[tlp], 1).unwrap();
    let cpl = Completion::decode(&rx[0]).unwrap();
    assert_eq!((rx.len(), cpl.status), (1, CplStatus::CompleterAbort));
    assert_eq!(
        rc.chip().device.requests.len(),
        2 + 32,
        "to the first boundary"
    );
    assert_alive(&mut rc);
}

#[test]
fn requests_past_their_bounds_are_unsupported() {
    let mut rc = rc();
    let read = |addr, len, first_be| Request::MemRd {
        addr,
        len,
        first_be,
        last_be: 0xf,
    };
    for (req, what) in [
        (read(BAR0 + 0xfffc, 2, 0xf), "past the end of BAR0"),
        (read(BAR0 + 0xffc, 2, 0xf), "across a 4 KiB page"),
        (read(BAR0, 2, 0), "no first DW byte enables"),
    ] {
        let cpl = rc.request(&req).unwrap();
        assert_eq!(cpl.status, CplStatus::UnsupportedRequest, "{what}");
        assert_alive(&mut rc);
    }
    assert!(rc.chip().device.requests.is_empty());
}

#[test]
fn completions_copy_traffic_class_and_attributes() {
    let mut rc = rc();
    let mut tlp = Request::mem_rd(BAR0, 0xf).encode(ROOT, 0x5a);
    tlp[0] |= 0b101 << 20 | 0b11 << 12; // TC 5, Attr: relaxed ordering, no snoop
    let rx = rc.send_tlp(&tlp).unwrap();
    assert_eq!(rx[0] >> 20 & 0x7, 0b101, "TC");
    assert_eq!(rx[0] >> 12 & 0x3, 0b11, "Attr");
    let cpl = Completion::decode(&rx).unwrap();
    assert_eq!((cpl.requester, cpl.tag), (ROOT, 0x5a));
}

#[test]
fn completer_id_comes_from_config_writes_only() {
    let mut rc = rc();
    let elsewhere = Bdf { bus: 5, ..EP_BDF };
    for _ in 0..2 {
        let cpl = rc.request(&read_id(elsewhere)).unwrap();
        assert_eq!(cpl.completer, EP_BDF);
    }
}

#[test]
fn malformed_requests_are_unsupported() {
    let mut rc = rc();
    let read = Request::mem_rd(BAR0, 0xf).encode(ROOT, 0);
    let with = |f: fn(&mut Vec<u32>)| {
        let mut tlp = read.clone();
        f(&mut tlp);
        tlp
    };
    let mut cfg_4dw = read_id(EP_BDF).encode(ROOT, 0);
    cfg_4dw[0] |= 0b001 << 29;
    cfg_4dw.push(0);
    for (tlp, what) in [
        (with(|t| t[0] = t[0] & !0x3ff | 2), "length 2"),
        (with(|t| t[1] |= 0b0001 << 4), "Last DW BE"),
        (with(|t| t.push(0)), "one DW too many"),
        (with(|t| t.extend([0; 3])), "more DWs than fit"),
        (with(|t| _ = t.pop()), "truncated header"),
        (cfg_4dw, "4-DW config request"),
    ] {
        let rx = rc.send_tlp(&tlp).expect(what);
        let cpl = Completion::decode(&rx).unwrap();
        assert_eq!(cpl.status, CplStatus::UnsupportedRequest, "{what}");
        assert_alive(&mut rc);
    }
    assert!(rc.chip().device.requests.is_empty());
}

#[test]
fn malformed_writes_are_dropped() {
    let mut rc = rc();
    let write = Request::mem_wr(BAR0, 0xf, 1).encode(ROOT, 0);
    let mut two_dw = write.clone();
    two_dw[0] = two_dw[0] & !0x3ff | 2;
    two_dw.push(2);
    let mut no_payload = write;
    no_payload.pop();
    let past_max_payload = Request::write(BAR0, &[0; 132]).encode(ROOT, 0);
    for tlp in [two_dw, no_payload, past_max_payload] {
        assert_eq!(rc.send_tlp(&tlp), None);
        assert_alive(&mut rc);
    }
    assert!(rc.chip().device.requests.is_empty());
}

#[test]
fn messages_completions_and_prefixed_tlps_are_dropped() {
    let mut rc = rc();
    let requester = u32::from(ROOT.id()) << 16;
    let msg = |routing: u32| [0b001 << 29 | (0b10000 | routing) << 24, requester, 0, 0];
    let cpl = [0b01010 << 24, requester | 4, u32::from(EP_BDF.id()) << 16];
    let read = Request::mem_rd(BAR0, 0xf).encode(ROOT, 0);
    let prefixed = [&[0b100 << 29][..], &read].concat();
    // Messages routed to the root complex, broadcast and local.
    for tlp in [&msg(0b000)[..], &msg(0b011), &msg(0b100), &cpl, &prefixed] {
        assert_eq!(rc.send_tlp(tlp), None, "{tlp:08x?}");
        assert_alive(&mut rc);
    }
    assert!(rc.chip().device.requests.is_empty());
}

#[test]
fn back_to_back_requests_each_complete() {
    let mut rc = rc();
    let reads: Vec<_> = (0..3)
        .map(|tag| read_id(EP_BDF).encode(ROOT, tag))
        .collect();
    let rx = rc.send_tlps(&reads, 3).expect("three completions");
    let tags: Vec<_> = rx
        .iter()
        .map(|c| Completion::decode(c).unwrap().tag)
        .collect();
    assert_eq!(tags, [0, 1, 2]);
}

#[test]
fn stream_stalls_lose_nothing() {
    let write = Request::mem_wr(BAR0 + 8, 0xf, 0x1234_5678).encode(ROOT, 0);
    let read = Request::mem_rd(BAR0 + 8, 0xf).encode(ROOT, 1);
    let run = |stalls: fn(u64) -> bool| {
        let mut rc = rc();
        rc.chip().device.latency = 5;
        rc.set_stalls(stalls);
        rc.send_tlps(&[&write, &read], 1).expect("a completion")
    };
    let steady = run(|_| false);
    let cpl = Completion::decode(&steady[0]).unwrap();
    assert_eq!(cpl.data, [0x1234_5678]);
    assert_eq!(run(|cycle| cycle % 3 != 0), steady);
}

#[test]
fn bar0_moves_with_its_register() {
    let mut rc = rc();
    let moved = BAR0 + IDENTITY.bar0_size;
    rc.cfg_write(spec::BAR0, 0xf, moved as u32);
    let mut at = |addr| rc.request(&Request::mem_rd(addr, 0xf)).unwrap();
    assert_eq!(at(BAR0).status, CplStatus::UnsupportedRequest);
    assert_eq!(at(moved + 4).status, CplStatus::Success);
    assert_eq!(rc.chip().device.requests[0].addr, 4);
}

#[test]
fn only_memory_space_enable_opens_bar0() {
    let mut rc = rc();
    rc.cfg_write(spec::COMMAND, 0xf, COMMAND_WRITABLE & !spec::CMD_MEM);
    assert_eq!(
        mem_rd(&mut rc, 0, 0xf).status,
        CplStatus::UnsupportedRequest
    );
}

#[test]
fn config_registers_keep_only_writable_bits() {
    let id = IDENTITY;
    // (register, value out of reset, writable bits)
    let registers = [
        (
            spec::ID,
            u32::from(id.device_id) << 16 | u32::from(id.vendor_id),
            0,
        ),
        (spec::COMMAND, spec::STATUS_CAP_LIST, COMMAND_WRITABLE),
        (spec::CLASS, id.class_code << 8 | u32::from(id.revision), 0),
        (spec::HEADER, 0, 0x0000_00ff),
        (spec::BAR0, 0, !(id.bar0_size as u32 - 1)),
        (spec::BAR0 + 8, 0xc, !(id.bar2_size as u32 - 1)),
        (spec::BAR0 + 12, 0, !0),
        (
            spec::SUBSYSTEM,
            u32::from(id.subsys_id) << 16 | u32::from(id.subsys_vendor_id),
            0,
        ),
        (spec::CAP_PTR, u32::from(PCIE_CAP), 0),
        (spec::INTERRUPT, 0, 0x0000_00ff),
        (PCIE_CAP, 0x0002_8010, 0),
        (PCIE_CAP + spec::pcie::DEVCAP, 0x0000_8002, 0),
        (PCIE_CAP + spec::pcie::DEVCTL, 0x0000_2810, 0x0000_79ff),
        (PCIE_CAP + spec::pcie::LINKCAP, 0x0000_0011, 0),
        (PCIE_CAP + spec::pcie::LINKCTL, 0x0011_0000, 0x0000_00cb),
        (PCIE_CAP + spec::pcie::LINKCAP2, 0x0000_0002, 0),
        (PCIE_CAP + spec::pcie::LINKCTL2, 0x0000_0001, 0),
        (MSIX_CAP, 0x0003_9011, 0xc000_0000),
        (MSIX_CAP + spec::msix::TABLE, 0x0000_e000, 0),
        (MSIX_CAP + spec::msix::PBA, 0x0000_e800, 0),
        (CAPS, id.caps[0], 0),
        (CAPS + 4, id.caps[1], 0),
        (CAPS + 8, id.caps[2], 0),
        (CAPS + 12, id.caps[3], 0),
        (ARI_CAP, 0x1101_000e, 0),
        (ARI_CAP + 4, 0, 0),
        (SRIOV_CAP, 0x1501_0010, 0),
        (SRIOV_CAP + sriov::CAPS, 0, 0),
        (SRIOV_CAP + sriov::CTRL, 0, 0x19),
        (SRIOV_CAP + sriov::VFS, 0x0002_0002, 0),
        (SRIOV_CAP + sriov::NUM_VFS, 0, 0xffff),
        (SRIOV_CAP + sriov::ROUTING, 0x0001_0001, 0),
        (SRIOV_CAP + sriov::VF_DEVICE, 0x0e91_0000, 0),
        (SRIOV_CAP + sriov::PAGE_SIZES, 1, 0),
        (SRIOV_CAP + sriov::PAGE_SIZE, 1, 1),
        (SRIOV_CAP + sriov::VF_BAR0, 0, 0xffff_0000),
        (ATS_SRIOV_CAP, 0x0001_000f, 0),
        (
            ATS_SRIOV_CAP + ats::CAP,
            ats::PAGE_ALIGNED_REQUEST,
            ats::STU | ats::ENABLE,
        ),
    ];
    let mut rc = RootComplex::new(Ep::new(None, &[]));
    for (reg, reset, writable) in registers {
        let at = format!("{reg:#05x}");
        let fixed = reset & !writable;
        assert_eq!(rc.cfg_read(reg), reset, "reset {at}");
        for lane in 0..4 {
            rc.cfg_write(reg, 0xf, 0);
            rc.cfg_write(reg, 1 << lane, !0);
            let lane_bits = writable & 0xff << (8 * lane);
            assert_eq!(rc.cfg_read(reg), fixed | lane_bits, "byte {lane} of {at}");
        }
        rc.cfg_write(reg, 0xf, !0);
        assert_eq!(rc.cfg_read(reg), fixed | writable, "ones {at}");
    }
    for reg in (0..0x1000).step_by(4) {
        if registers.iter().all(|&(r, ..)| r != reg) {
            rc.cfg_write(reg, 0xf, !0);
            assert_eq!(rc.cfg_read(reg), 0, "{reg:#05x}");
        }
    }
}

const HIGH: u64 = 0x1_0000_0000;
const TABLE: u64 = BAR0 + IDENTITY.msix_offset;
const NO_MSIS: [u32; 0] = [];

/// A bus master, with host RAM at `HOST` and above 4 GiB at `HIGH`.
fn master() -> RootComplex<Ep> {
    let mut rc = pcie_sim::testing::master();
    rc.upstream().memory.map_ram(HIGH, 0x1000);
    rc
}

fn pattern(seed: u32, n: usize) -> Vec<u32> {
    (0..n as u32)
        .map(|i| seed.wrapping_mul(i + 1) ^ i << 24)
        .collect()
}

fn host_dws(rc: &mut RootComplex<Ep>, addr: u64, n: usize) -> Vec<u32> {
    let mut b = vec![0; 4 * n];
    rc.upstream().memory.read(addr, &mut b).unwrap();
    b.chunks(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .collect()
}

fn set_host_dws(rc: &mut RootComplex<Ep>, addr: u64, dws: &[u32]) {
    let b: Vec<u8> = dws.iter().flat_map(|d| d.to_le_bytes()).collect();
    rc.upstream().memory.write(addr, &b).unwrap();
}

fn dma(rc: &mut RootComplex<Ep>, requests: impl IntoIterator<Item = Dma>) {
    rc.chip().device.dma.extend(requests);
    rc.run();
    assert!(rc.chip().device.dma.is_empty(), "every request taken");
}

#[test]
fn dma_reads_return_host_memory_across_completion_boundaries() {
    let mut rc = master();
    let data = pattern(0x9e37_79b9, 32);
    set_host_dws(&mut rc, HOST + 0x7c4, &data);
    set_host_dws(&mut rc, HIGH + 0x10, &data[..1]);
    dma(
        &mut rc,
        [
            Dma::Read {
                addr: HOST + 0x7c4,
                len: 32,
            },
            Dma::Read {
                addr: HIGH + 0x10,
                len: 1,
            },
        ],
    );
    assert_eq!(
        rc.chip().device.reads,
        [Some(data.clone()), Some(data[..1].to_vec())]
    );
}

#[test]
fn dma_writes_land_in_host_memory() {
    let mut rc = master();
    let data = pattern(0x85eb_ca6b, 32);
    dma(
        &mut rc,
        [
            Dma::Write {
                addr: HOST + 0x80,
                data: data.clone(),
                be: [0xf; 2],
            },
            Dma::Write {
                addr: HIGH + 0xffc,
                data: vec![0xfeed_f00d],
                be: [0xf; 2],
            },
        ],
    );
    assert_eq!(host_dws(&mut rc, HOST + 0x80, 32), data);
    assert_eq!(host_dws(&mut rc, HOST + 0x7c, 1), [0], "nothing before");
    assert_eq!(host_dws(&mut rc, HOST + 0x100, 1), [0], "nothing after");
    assert_eq!(host_dws(&mut rc, HIGH + 0xffc, 1), [0xfeed_f00d]);
}

#[test]
fn dma_writes_change_only_enabled_bytes() {
    let mut rc = master();
    set_host_dws(&mut rc, HOST, &[!0; 6]);
    dma(
        &mut rc,
        [
            Dma::Write {
                addr: HOST,
                data: vec![0x1122_3344],
                be: [0b0110, 0],
            },
            Dma::Write {
                addr: HOST + 8,
                data: vec![0x1122_3344, 0x5566_7788, 0x99aa_bbcc],
                be: [0b1100, 0b0001],
            },
        ],
    );
    assert_eq!(
        host_dws(&mut rc, HOST, 6),
        [0xff22_33ff, !0, 0x1122_ffff, 0x5566_7788, 0xffff_ffcc, !0]
    );
}

#[test]
fn a_failed_dma_read_ends_in_an_error() {
    let mut rc = master();
    dma(
        &mut rc,
        [
            Dma::Read {
                addr: NOWHERE,
                len: 4,
            },
            Dma::Read { addr: HOST, len: 1 },
        ],
    );
    assert_eq!(rc.chip().device.reads, [None, Some(vec![0])]);
}

#[test]
fn without_bus_master_enable_dma_goes_nowhere() {
    let mut rc = master();
    rc.cfg_write(spec::COMMAND, 0x3, spec::CMD_MEM);
    set_host_dws(&mut rc, HOST, &[7]);
    dma(
        &mut rc,
        [
            Dma::Write {
                addr: HOST,
                data: vec![1, 2],
                be: [0xf; 2],
            },
            Dma::Read { addr: HOST, len: 1 },
        ],
    );
    assert_eq!(rc.chip().device.reads, [None]);
    assert_eq!(host_dws(&mut rc, HOST, 2), [7, 0]);
}

#[test]
fn completions_and_dma_share_the_link() {
    let run = |stalls: fn(u64) -> bool| {
        let mut rc = master();
        rc.set_stalls(stalls);
        rc.chip().device.mem[2] = 0x1234_5678;
        let writes = (0..8).map(|i| Dma::Write {
            addr: HOST + 0x80 * i,
            data: pattern(i as u32 + 1, 32),
            be: [0xf; 2],
        });
        rc.chip().device.dma.extend(writes);
        rc.chip().device.dma.push_back(Dma::Read {
            addr: HOST,
            len: 32,
        });
        for _ in 0..4 {
            assert_eq!(mem_rd(&mut rc, 8, 0xf).data, [0x1234_5678]);
        }
        rc.run();
        let reads = std::mem::take(&mut rc.chip().device.reads);
        (reads, host_dws(&mut rc, HOST, 8 * 32))
    };
    let (reads, host) = run(|_| false);
    let want: Vec<u32> = (0..8).flat_map(|i| pattern(i + 1, 32)).collect();
    assert_eq!(host, want);
    assert_eq!(reads, [Some(want[..32].to_vec())]);
    assert_eq!(run(|cycle| cycle % 3 != 0), (reads, host));
}

fn enable_msix(rc: &mut RootComplex<Ep>, ctl: u32) {
    rc.cfg_write(MSIX_CAP, 0xc, ctl);
}

fn raise(rc: &mut RootComplex<Ep>, vectors: &[u8]) -> Vec<u32> {
    rc.chip().device.msix.extend(vectors);
    rc.run();
    rc.take_msis()
}

fn pba(rc: &mut RootComplex<Ep>) -> u32 {
    rc.mem_read(TABLE + MSIX_PBA_OFFSET, 0xf)
}

#[test]
fn msix_table_holds_only_its_bits() {
    let mut rc = rc();
    for v in 0..4 {
        assert_eq!(
            rc.mem_read(TABLE + 16 * v + 12, 0xf),
            1,
            "vector {v} masked at reset"
        );
    }
    rc.mem_write(TABLE + 16, 0xf, 0xffff_ffff);
    rc.mem_write(TABLE + 16 + 4, 0b0010, 0xffff_ffff);
    rc.mem_write(TABLE + 16 + 8, 0xf, 0xdead_beef);
    rc.mem_write(TABLE + 16 + 12, 0xf, 0xffff_fffe);
    let entry: Vec<u32> = (0..4)
        .map(|w| rc.mem_read(TABLE + 16 + 4 * w, 0xf))
        .collect();
    assert_eq!(entry, [0xffff_fffc, 0x0000_ff00, 0xdead_beef, 0]);
    rc.mem_write(TABLE + 64, 0xf, 0xffff_ffff);
    assert_eq!(rc.mem_read(TABLE + 64, 0xf), 0, "past the table");
    assert!(
        rc.chip().device.requests.is_empty(),
        "the app never sees the page"
    );
}

#[test]
fn an_msix_entry_is_one_access() {
    let mut rc = master();
    let entry: Vec<u8> = [0xfee0_1000_u32, 1, 0x42, 1]
        .iter()
        .flat_map(|d| d.to_le_bytes())
        .collect();
    rc.mmio_write(TABLE + 16, &entry);
    let mut b = [0; 16];
    rc.mmio_read(TABLE + 16, &mut b);
    assert_eq!(b[..], entry);
}

#[test]
fn msix_messages_go_where_the_table_says() {
    let mut rc = master();
    enable_msix(&mut rc, spec::msix::ENABLE);
    let msi = MSI_WINDOW.start;
    for v in 0..4 {
        set_msix_entry(&mut rc, TABLE, v, msi, 0x40 + v, false);
    }
    assert_eq!(raise(&mut rc, &[2, 0, 3]), [0x42, 0x40, 0x43]);
    assert_eq!(raise(&mut rc, &[9]), NO_MSIS, "no such vector");

    set_msix_entry(&mut rc, TABLE, 1, HIGH + 0x20, 0x1234_5678, false);
    assert_eq!(raise(&mut rc, &[1]), NO_MSIS);
    assert_eq!(host_dws(&mut rc, HIGH + 0x20, 1), [0x1234_5678]);
}

#[test]
fn masked_vectors_wait_in_the_pba() {
    let mut rc = master();
    enable_msix(&mut rc, spec::msix::ENABLE);
    let msi = MSI_WINDOW.start;
    for v in 0..4 {
        set_msix_entry(&mut rc, TABLE, v, msi, v, true);
    }
    assert_eq!(raise(&mut rc, &[1, 3, 3]), NO_MSIS);
    assert_eq!(pba(&mut rc), 0b1010);
    rc.mem_write(TABLE + 16 * 3 + 12, 0xf, 0);
    assert_eq!(rc.take_msis(), [3], "sent once, when unmasked");
    assert_eq!(pba(&mut rc), 0b0010);

    rc.mem_write(TABLE + 16 + 12, 0xf, 0);
    enable_msix(&mut rc, spec::msix::ENABLE | spec::msix::FUNCTION_MASK);
    assert_eq!(rc.take_msis(), [1], "unmasked before the function was");
    assert_eq!(raise(&mut rc, &[0, 2]), NO_MSIS);
    assert_eq!(pba(&mut rc), 0b0101, "function mask");
    enable_msix(&mut rc, spec::msix::ENABLE);
    rc.run();
    assert_eq!(rc.take_msis(), NO_MSIS, "vectors still masked");
    rc.mem_write(TABLE + 12, 0xf, 0);
    rc.mem_write(TABLE + 32 + 12, 0xf, 0);
    assert_eq!(rc.take_msis(), [0, 2]);
}

#[test]
fn msix_disabled_or_without_bus_master_sends_nothing() {
    let mut rc = master();
    let msi = MSI_WINDOW.start;
    set_msix_entry(&mut rc, TABLE, 0, msi, 7, false);
    assert_eq!(raise(&mut rc, &[0]), NO_MSIS);
    assert_eq!(pba(&mut rc), 0, "not even pending");
    enable_msix(&mut rc, spec::msix::ENABLE);
    rc.cfg_write(spec::COMMAND, 0x3, spec::CMD_MEM);
    assert_eq!(raise(&mut rc, &[0]), NO_MSIS);
    rc.cfg_write(spec::COMMAND, 0x3, spec::CMD_MEM | spec::CMD_BUS_MASTER);
    assert_eq!(raise(&mut rc, &[0]), [7]);
}
