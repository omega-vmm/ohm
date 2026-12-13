use nvme0::Nvme0Top;
use nvme0::regs::*;
use pcie_bridge::backend::BAR0_REGION;
use pcie_bridge::rc::RootComplex;
use pcie_bridge::testing::{self, BAR0, HOST, HOST_SIZE, PAGE, TestServer, pattern};
use std::os::unix::fs::FileExt;

const BLOCK: usize = 512;
const NS_BLOCKS: u64 = 2048;
const NQ: u16 = DB_COUNT as u16;

const DELETE_SQ: u8 = 0x00;
const CREATE_SQ: u8 = 0x01;
const GET_LOG_PAGE: u8 = 0x02;
const DELETE_CQ: u8 = 0x04;
const CREATE_CQ: u8 = 0x05;
const IDENTIFY: u8 = 0x06;
const SET_FEATURES: u8 = 0x09;
const GET_FEATURES: u8 = 0x0a;
const ASYNC_EVENT: u8 = 0x0c;
const FLUSH: u8 = 0x00;
const WRITE: u8 = 0x01;
const READ: u8 = 0x02;

const SUCCESS: u16 = 0x000;
const INVALID_OPCODE: u16 = 0x001;
const INVALID_FIELD: u16 = 0x002;
const DATA_TRANSFER: u16 = 0x004;
const INVALID_NS: u16 = 0x00b;
const LBA_RANGE: u16 = 0x080;
const INVALID_CQ: u16 = 0x100;
const INVALID_QID: u16 = 0x101;
const INVALID_QSIZE: u16 = 0x102;
const INVALID_VECTOR: u16 = 0x108;
const INVALID_LOG_PAGE: u16 = 0x109;
const QUEUE_DELETION: u16 = 0x10c;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cqe {
    result: u32,
    sq_head: u16,
    sq_id: u16,
    cid: u16,
    status: u16,
}

#[derive(Clone, Copy, Debug)]
struct Queue {
    sq: u64,
    cq: u64,
    entries: u16,
    tail: u16,
    head: u16,
    phase: bool,
}

/// Host memory for one transfer: `len` bytes from `offset` into the first
/// page, then on through the rest.
struct Buffer {
    pages: Vec<u64>,
    offset: u64,
    len: usize,
}

impl Buffer {
    fn pieces(&self) -> impl Iterator<Item = (u64, usize)> + '_ {
        let mut left = self.len;
        let mut offset = self.offset;
        self.pages.iter().map_while(move |&page| {
            if left == 0 {
                return None;
            }
            let n = left.min((PAGE - offset) as usize);
            let piece = (page + offset, n);
            (left, offset) = (left - n, 0);
            Some(piece)
        })
    }
}

fn command(opcode: u8) -> [u32; 16] {
    let mut c = [0; 16];
    c[0] = u32::from(opcode);
    c
}

struct Host {
    rc: RootComplex<Nvme0Top>,
    next: u64,
    queues: [Option<Queue>; NQ as usize],
    cid: u16,
}

impl Host {
    fn new() -> Self {
        let mut rc = testing::master();
        testing::enable_msix(&mut rc);
        Self {
            rc,
            next: HOST,
            queues: [None; NQ as usize],
            cid: 0,
        }
    }

    fn enabled() -> Self {
        let mut host = Self::new();
        host.enable(8);
        host
    }

    fn alloc(&mut self, pages: u64) -> u64 {
        let page = self.next;
        self.next += pages * PAGE;
        assert!(self.next <= HOST + HOST_SIZE, "out of host memory");
        page
    }

    fn reg(&mut self, offset: u64) -> u32 {
        self.rc.mem_read(BAR0 + offset, 0xf)
    }

    fn set_reg(&mut self, offset: u64, value: u32) {
        self.rc.mem_write(BAR0 + offset, 0xf, value);
    }

    fn set_reg64(&mut self, offset: u64, value: u64) {
        self.set_reg(offset, value as u32);
        self.set_reg(offset + 4, (value >> 32) as u32);
    }

    fn dw(&mut self, addr: u64) -> u32 {
        let mut b = [0; 4];
        self.rc.memory.read(addr, &mut b).unwrap();
        u32::from_le_bytes(b)
    }

    fn set_dw(&mut self, addr: u64, value: u32) {
        self.rc.memory.write(addr, &value.to_le_bytes()).unwrap();
    }

    fn set_qw(&mut self, addr: u64, value: u64) {
        self.rc.memory.write(addr, &value.to_le_bytes()).unwrap();
    }

    fn queue(&mut self, entries: u16) -> Queue {
        Queue {
            sq: self.alloc(1),
            cq: self.alloc(1),
            entries,
            tail: 0,
            head: 0,
            phase: true,
        }
    }

    fn enable(&mut self, entries: u16) {
        let q = self.queue(entries);
        let size = u32::from(entries - 1);
        self.set_reg(AQA, size << AQA_ACQS_SHIFT | size);
        self.set_reg64(ASQ_LO, q.sq);
        self.set_reg64(ACQ_LO, q.cq);
        self.set_reg(CC, 4 << CC_IOCQES_SHIFT | 6 << CC_IOSQES_SHIFT | CC_EN_MASK);
        assert_eq!(self.reg(CSTS), CSTS_RDY_MASK, "ready");
        self.queues[0] = Some(q);
        self.rc.take_msis();
    }

    fn disable(&mut self) {
        self.set_reg(CC, 0);
        assert_eq!(self.reg(CSTS), 0, "not ready");
        self.queues = [None; NQ as usize];
    }

    fn queue_command(&mut self, qid: u16, mut cmd: [u32; 16]) -> u16 {
        self.cid = self.cid.wrapping_add(1);
        cmd[0] |= u32::from(self.cid) << 16;
        let q = self.queues[qid as usize].as_mut().unwrap();
        let sqe = q.sq + 64 * u64::from(q.tail);
        q.tail = (q.tail + 1) % q.entries;
        for (i, dw) in cmd.into_iter().enumerate() {
            self.set_dw(sqe + 4 * i as u64, dw);
        }
        self.cid
    }

    fn ring(&mut self, qid: u16) {
        let tail = self.queues[qid as usize].unwrap().tail;
        self.set_reg(DB_SQTDBL + DB_STRIDE * u64::from(qid), u32::from(tail));
    }

    fn submit(&mut self, qid: u16, cmd: [u32; 16]) -> u16 {
        let cid = self.queue_command(qid, cmd);
        self.ring(qid);
        cid
    }

    fn take_completion(&mut self, qid: u16) -> Option<Cqe> {
        let q = self.queues[qid as usize].unwrap();
        let at = q.cq + 16 * u64::from(q.head);
        let dw: Vec<u32> = (0..4).map(|i| self.dw(at + 4 * i)).collect();
        if (dw[3] >> 16 & 1 != 0) != q.phase {
            return None;
        }
        let q = self.queues[qid as usize].as_mut().unwrap();
        q.head = (q.head + 1) % q.entries;
        q.phase ^= q.head == 0;
        Some(Cqe {
            result: dw[0],
            sq_head: dw[2] as u16,
            sq_id: (dw[2] >> 16) as u16,
            cid: dw[3] as u16,
            status: (dw[3] >> 17 & 0x7ff) as u16,
        })
    }

    fn ring_head(&mut self, qid: u16) {
        let head = self.queues[qid as usize].unwrap().head;
        self.set_reg(DB_CQHDBL + DB_STRIDE * u64::from(qid), u32::from(head));
    }

    fn completion(&mut self, qid: u16) -> Option<Cqe> {
        let cqe = self.take_completion(qid)?;
        self.ring_head(qid);
        Some(cqe)
    }

    fn command(&mut self, qid: u16, cmd: [u32; 16]) -> Cqe {
        let cid = self.submit(qid, cmd);
        let cqe = self.completion(qid).expect("a completion");
        assert_eq!((cqe.cid, cqe.sq_id), (cid, qid));
        cqe
    }

    fn admin(&mut self, cmd: [u32; 16]) -> Cqe {
        self.command(0, cmd)
    }

    fn create_queues(&mut self, qid: u16, entries: u16, vector: Option<u16>) {
        let q = self.queue(entries);
        let mut cq = command(CREATE_CQ);
        cq[6] = q.cq as u32;
        cq[7] = (q.cq >> 32) as u32;
        cq[10] = u32::from(entries - 1) << 16 | u32::from(qid);
        cq[11] = vector.map_or(1, |v| u32::from(v) << 16 | 0b11);
        assert_eq!(self.admin(cq).status, SUCCESS, "create CQ {qid}");
        let mut sq = command(CREATE_SQ);
        sq[6] = q.sq as u32;
        sq[7] = (q.sq >> 32) as u32;
        sq[10] = u32::from(entries - 1) << 16 | u32::from(qid);
        sq[11] = u32::from(qid) << 16 | 1;
        assert_eq!(self.admin(sq).status, SUCCESS, "create SQ {qid}");
        self.queues[qid as usize] = Some(q);
    }

    /// A PRP list, if needed, goes at `list` and chains when it fills a page.
    fn prps(&mut self, buf: &Buffer, list: u64) -> (u64, u64) {
        let pages: Vec<u64> = buf.pieces().map(|(addr, _)| addr).collect();
        let (&first, rest) = pages.split_first().expect("a buffer has a page");
        match *rest {
            [] => (first, 0),
            [second] => (first, second),
            _ => {
                let mut at = list;
                for (i, &page) in rest.iter().enumerate() {
                    if at % PAGE == PAGE - 8 && i + 1 < rest.len() {
                        let next = self.alloc(1);
                        self.set_qw(at, next);
                        at = next;
                    }
                    self.set_qw(at, page);
                    at += 8;
                }
                (first, list)
            }
        }
    }

    fn buffer(&mut self, offset: u64, len: usize) -> Buffer {
        let pages = (offset + len as u64).div_ceil(PAGE);
        // Every other page, so that the pages are not contiguous.
        let base = self.alloc(2 * pages);
        Buffer {
            pages: (0..pages).map(|i| base + 2 * PAGE * i).collect(),
            offset,
            len,
        }
    }

    fn fill(&mut self, buf: &Buffer, data: &[u8]) {
        let mut at = 0;
        for (addr, n) in buf.pieces() {
            self.rc.memory.write(addr, &data[at..at + n]).unwrap();
            at += n;
        }
    }

    fn contents(&mut self, buf: &Buffer) -> Vec<u8> {
        let mut data = vec![0; buf.len];
        let mut at = 0;
        for (addr, n) in buf.pieces() {
            self.rc.memory.read(addr, &mut data[at..at + n]).unwrap();
            at += n;
        }
        data
    }

    fn with_buffer(&mut self, mut cmd: [u32; 16], buf: &Buffer) -> [u32; 16] {
        let list = self.alloc(1);
        let (prp1, prp2) = self.prps(buf, list);
        cmd[6] = prp1 as u32;
        cmd[7] = (prp1 >> 32) as u32;
        cmd[8] = prp2 as u32;
        cmd[9] = (prp2 >> 32) as u32;
        cmd
    }

    fn identify(&mut self, cns: u32, nsid: u32) -> (Cqe, Vec<u8>) {
        let buf = self.buffer(0x800, 4096);
        let mut cmd = command(IDENTIFY);
        cmd[1] = nsid;
        cmd[10] = cns;
        let cmd = self.with_buffer(cmd, &buf);
        let cqe = self.admin(cmd);
        (cqe, self.contents(&buf))
    }

    fn rw(&mut self, opcode: u8, slba: u64, buf: &Buffer) -> Cqe {
        let mut cmd = command(opcode);
        cmd[1] = 1;
        cmd[10] = slba as u32;
        cmd[11] = (slba >> 32) as u32;
        cmd[12] = (buf.len / BLOCK - 1) as u32;
        let cmd = self.with_buffer(cmd, buf);
        self.command(1, cmd)
    }
}

fn text(b: &[u8]) -> &str {
    std::str::from_utf8(b).unwrap().trim_end()
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(b[at..at + 2].try_into().unwrap())
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

#[test]
fn identify_controller() {
    let mut host = Host::enabled();
    let (cqe, id) = host.identify(1, 0);
    assert_eq!(cqe.status, SUCCESS);
    assert_eq!(le16(&id, 0), IDENTITY.vendor_id, "VID");
    assert_eq!(le16(&id, 2), IDENTITY.subsys_vendor_id, "SSVID");
    assert_eq!(text(&id[4..24]), "0001", "SN");
    assert_eq!(text(&id[24..64]), "pcie nvme0", "MN");
    assert_eq!(text(&id[64..72]), "1.0", "FR");
    assert_eq!(id[77], 5, "MDTS");
    assert_eq!(le32(&id, 80), 0x0001_0200, "VER");
    assert_eq!(id[259], 3, "AERL");
    assert_eq!((id[512], id[513]), (0x66, 0x44), "SQES, CQES");
    assert_eq!(le32(&id, 516), 1, "NN");
    let fields = [
        0..2,
        2..4,
        4..72,
        77..78,
        80..84,
        258..260,
        512..514,
        516..520,
    ];
    let rest = (0..4096).filter(|i| fields.iter().all(|f| !f.contains(i)));
    assert!(rest.into_iter().all(|i| id[i] == 0), "everything else zero");
}

#[test]
fn identify_namespaces() {
    let mut host = Host::enabled();
    let (cqe, ns) = host.identify(0, 1);
    assert_eq!(cqe.status, SUCCESS);
    for (at, what) in [(0, "NSZE"), (8, "NCAP"), (16, "NUSE")] {
        assert_eq!(le64(&ns, at), NS_BLOCKS, "{what}");
    }
    assert_eq!((ns[25], ns[26]), (0, 0), "NLBAF, FLBAS: one format");
    assert_eq!(
        le32(&ns, 128),
        9 << 16,
        "LBAF0: 512-byte blocks, no metadata"
    );

    let (_, list) = host.identify(2, 0);
    assert_eq!(le32(&list, 0), 1);
    assert!(list[4..].iter().all(|&b| b == 0));
    let (_, list) = host.identify(2, 1);
    assert!(list.iter().all(|&b| b == 0), "none above namespace 1");
    let (_, ns) = host.identify(0, 2);
    assert!(ns.iter().all(|&b| b == 0), "namespace 2 is inactive");
    assert_eq!(host.identify(3, 1).0.status, INVALID_FIELD);
}

#[test]
fn features() {
    let mut host = Host::enabled();
    let queues = u32::from(NQ - 2) << 16 | u32::from(NQ - 2);
    for opcode in [SET_FEATURES, GET_FEATURES] {
        let mut cmd = command(opcode);
        cmd[10] = 0x07;
        cmd[11] = 0x00ff_00ff;
        let cqe = host.admin(cmd);
        assert_eq!(
            (cqe.status, cqe.result),
            (SUCCESS, queues),
            "opcode {opcode}"
        );
    }
    let mut cmd = command(SET_FEATURES);
    cmd[10] = 0x0b;
    assert_eq!(host.admin(cmd).status, SUCCESS, "async event configuration");
    cmd[0] = u32::from(GET_FEATURES);
    assert_eq!(host.admin(cmd).status, INVALID_FIELD);
    cmd[10] = 0x02;
    assert_eq!(host.admin(cmd).status, INVALID_FIELD, "power management");
}

#[test]
fn mandatory_log_pages_are_empty() {
    let mut host = Host::enabled();
    let log = |host: &mut Host, lid: u32, dws: u32| {
        let buf = host.buffer(0xf00, 4 * dws as usize);
        host.fill(&buf, &vec![0xa5; buf.len]);
        let mut cmd = command(GET_LOG_PAGE);
        cmd[10] = (dws - 1) << 16 | lid;
        let cmd = host.with_buffer(cmd, &buf);
        (host.admin(cmd).status, host.contents(&buf))
    };
    for (lid, dws) in [(1, 16), (2, 128), (3, 128), (2, 1024)] {
        let (status, data) = log(&mut host, lid, dws);
        assert_eq!(status, SUCCESS, "log {lid}");
        assert!(data.iter().all(|&b| b == 0), "log {lid} is zero");
    }
    assert_eq!(log(&mut host, 2, 1025).0, INVALID_FIELD, "more than a page");
    assert_eq!(log(&mut host, 4, 1).0, INVALID_LOG_PAGE);
}

#[test]
fn queue_commands_check_their_arguments() {
    let mut host = Host::enabled();
    let page = host.alloc(1);
    let create = |opcode: u8, qid: u32, size: u32, dw11: u32| {
        let mut cmd = command(opcode);
        cmd[6] = page as u32;
        cmd[10] = size << 16 | qid;
        cmd[11] = dw11;
        cmd
    };
    let mqes = CAP_LO_RESET & CAP_LO_MQES_MASK;
    for (cmd, status, what) in [
        (create(CREATE_CQ, 0, 3, 1), INVALID_QID, "CQ 0"),
        (create(CREATE_CQ, 4, 3, 1), INVALID_QID, "CQ 4"),
        (create(CREATE_CQ, 1, 0, 1), INVALID_QSIZE, "one entry"),
        (
            create(CREATE_CQ, 1, mqes + 1, 1),
            INVALID_QSIZE,
            "past MQES",
        ),
        (create(CREATE_CQ, 1, 3, 0), INVALID_FIELD, "not contiguous"),
        (
            create(CREATE_CQ, 1, 3, 4 << 16 | 3),
            INVALID_VECTOR,
            "vector 4",
        ),
        (
            create(CREATE_SQ, 1, 3, 1 << 16 | 1),
            INVALID_CQ,
            "no CQ 1 yet",
        ),
        (create(CREATE_CQ, 1, mqes, 3 << 16 | 3), SUCCESS, "CQ 1"),
        (create(CREATE_CQ, 1, 3, 1), INVALID_QID, "CQ 1 again"),
        (create(CREATE_SQ, 1, 3, 1), INVALID_CQ, "CQ 0"),
        (
            create(CREATE_SQ, 1, 3, 1 << 16),
            INVALID_FIELD,
            "not contiguous",
        ),
        (create(CREATE_SQ, 1, 3, 1 << 16 | 1), SUCCESS, "SQ 1"),
        (
            create(CREATE_SQ, 2, 3, 1 << 16 | 1),
            SUCCESS,
            "SQ 2 on CQ 1",
        ),
        (create(DELETE_CQ, 1, 0, 0), QUEUE_DELETION, "CQ 1 in use"),
        (create(DELETE_SQ, 0, 0, 0), INVALID_QID, "SQ 0"),
        (create(DELETE_SQ, 1, 0, 0), SUCCESS, "SQ 1"),
        (create(DELETE_SQ, 1, 0, 0), INVALID_QID, "SQ 1 again"),
        (create(DELETE_SQ, 2, 0, 0), SUCCESS, "SQ 2"),
        (create(DELETE_CQ, 1, 0, 0), SUCCESS, "CQ 1"),
        (create(DELETE_CQ, 1, 0, 0), INVALID_QID, "CQ 1 again"),
        (command(0x7f), INVALID_OPCODE, "opcode 0x7f"),
    ] {
        assert_eq!(host.admin(cmd).status, status, "{what}");
    }
    host.create_queues(1, 4, Some(0));
}

#[test]
fn writes_read_back_for_every_prp_shape() {
    let mut host = Host::enabled();
    host.create_queues(1, 16, Some(1));
    // (first block, blocks, offset into the first page)
    let shapes = [
        (0, 1, 0),             // PRP1
        (1, 8, 0),             // a page
        (9, 8, 0x200),         // PRP1 and PRP2
        (17, 3, 0xffc),        // DWs on the end of a page
        (20, 256, 0),          // the largest, with a PRP list
        (276, 255, 0x1f4),     // a list, from an offset
        (NS_BLOCKS - 1, 1, 0), // the last block
    ];
    let mut written = Vec::new();
    for (i, &(slba, blocks, offset)) in shapes.iter().enumerate() {
        let data = pattern(i as u64, blocks * BLOCK);
        let buf = host.buffer(offset, data.len());
        host.fill(&buf, &data);
        assert_eq!(host.rw(WRITE, slba, &buf).status, SUCCESS, "write {i}");
        written.push(data);
    }
    for (i, &(slba, blocks, offset)) in shapes.iter().enumerate().rev() {
        let buf = host.buffer(offset ^ 0x100, blocks * BLOCK);
        assert_eq!(host.rw(READ, slba, &buf).status, SUCCESS, "read {i}");
        assert!(host.contents(&buf) == written[i], "data of {i}");
    }
}

#[test]
fn prp_lists_chain_across_pages() {
    let mut host = Host::enabled();
    host.create_queues(1, 4, None);
    let data = pattern(7, 256 * BLOCK);
    let buf = host.buffer(0, data.len());
    host.fill(&buf, &data);
    let list = host.alloc(1) + PAGE - 16;
    let mut cmd = command(WRITE);
    cmd[1] = 1;
    cmd[12] = 255;
    let (prp1, prp2) = host.prps(&buf, list);
    assert_eq!(prp2, list);
    cmd[6] = prp1 as u32;
    cmd[8] = prp2 as u32;
    assert_eq!(host.command(1, cmd).status, SUCCESS);

    let back = host.buffer(0, data.len());
    assert_eq!(host.rw(READ, 0, &back).status, SUCCESS);
    assert_eq!(host.contents(&back), data);
}

#[test]
fn io_commands_check_their_arguments() {
    let mut host = Host::enabled();
    host.create_queues(1, 16, None);
    let buf = host.buffer(0, 2 * BLOCK);
    let rw = |slba: u64, blocks: u32, nsid: u32| {
        let mut cmd = command(READ);
        cmd[1] = nsid;
        cmd[6] = buf.pages[0] as u32;
        cmd[10] = slba as u32;
        cmd[11] = (slba >> 32) as u32;
        cmd[12] = blocks - 1;
        cmd
    };
    let mut flush = command(FLUSH);
    for (cmd, status, what) in [
        (rw(NS_BLOCKS - 2, 2, 1), SUCCESS, "the last two blocks"),
        (rw(NS_BLOCKS - 1, 2, 1), LBA_RANGE, "past the end"),
        (rw(1 << 40, 1, 1), LBA_RANGE, "far past the end"),
        (rw(0, 1, 2), INVALID_NS, "namespace 2"),
        (rw(0, 257, 1), INVALID_FIELD, "more than MDTS"),
        (flush, INVALID_NS, "flush namespace 0"),
        (command(0x7f), INVALID_OPCODE, "opcode 0x7f"),
    ] {
        assert_eq!(host.command(1, cmd).status, status, "{what}");
    }
    for nsid in [1, 0xffff_ffff] {
        flush[1] = nsid;
        assert_eq!(host.command(1, flush).status, SUCCESS, "flush {nsid:#x}");
    }
}

#[test]
fn unreadable_data_fails_the_command() {
    let mut host = Host::enabled();
    host.create_queues(1, 4, None);
    let mut cmd = command(WRITE);
    cmd[1] = 1;
    cmd[6] = 0x8000_0000;
    assert_eq!(host.command(1, cmd).status, DATA_TRANSFER);
    let page = host.alloc(1);
    let mut cmd = command(IDENTIFY);
    cmd[10] = 1;
    cmd[6] = page as u32 + 0x800;
    cmd[8] = 0x8000_0000;
    assert_eq!(
        host.admin(cmd).status,
        SUCCESS,
        "writes to nowhere are posted"
    );
}

#[test]
fn completions_raise_their_queues_vector() {
    let mut host = Host::enabled();
    host.admin(command(GET_FEATURES));
    assert_eq!(host.rc.take_msis(), [0], "admin");
    host.create_queues(1, 4, Some(2));
    host.create_queues(2, 4, None);
    host.rc.take_msis();
    host.command(1, command(FLUSH));
    assert_eq!(host.rc.take_msis(), [2]);
    host.command(2, command(FLUSH));
    assert_eq!(host.rc.take_msis(), [0_u32; 0], "interrupts disabled");
}

#[test]
fn completion_queue_phase_flips_on_each_pass() {
    let mut host = Host::enabled();
    host.create_queues(1, 3, None);
    for i in 0..10 {
        let mut flush = command(FLUSH);
        flush[1] = 1;
        let cqe = host.command(1, flush);
        assert_eq!(cqe.status, SUCCESS, "command {i}");
        assert_eq!(cqe.sq_head, (i + 1) % 3);
    }
}

#[test]
fn a_full_completion_queue_waits_for_its_head_doorbell() {
    let mut host = Host::enabled();
    host.create_queues(1, 3, None);
    let mut flush = command(FLUSH);
    flush[1] = 1;
    let cids: Vec<u16> = (0..2).map(|_| host.queue_command(1, flush)).collect();
    host.ring(1);
    let first = host.take_completion(1).unwrap();
    let second = host.take_completion(1).unwrap();
    assert_eq!([first.cid, second.cid], cids[..]);
    let third = host.submit(1, flush);
    assert_eq!(host.take_completion(1), None, "no room");
    host.ring_head(1);
    assert_eq!(host.take_completion(1).unwrap().cid, third);
}

#[test]
fn async_event_requests_are_held() {
    let mut host = Host::enabled();
    host.submit(0, command(ASYNC_EVENT));
    assert_eq!(host.completion(0), None);
    let cqe = host.admin(command(GET_FEATURES));
    assert_eq!(cqe.sq_head, 2, "both taken");
}

#[test]
fn disabling_clears_the_queues() {
    let mut host = Host::enabled();
    host.create_queues(1, 4, None);
    let data = pattern(3, BLOCK);
    let buf = host.buffer(0, BLOCK);
    host.fill(&buf, &data);
    host.rw(WRITE, 5, &buf);
    host.disable();
    host.enable(4);
    assert_eq!(
        host.admin(command(GET_FEATURES)).sq_head,
        1,
        "a fresh admin queue"
    );
    let q = host.queue(4);
    host.queues[1] = Some(q);
    host.submit(1, command(FLUSH));
    assert_eq!(host.completion(1), None, "queue 1 is gone");

    host.create_queues(2, 4, None);
    let back = host.buffer(0, BLOCK);
    let mut read = command(READ);
    read[1] = 1;
    read[10] = 5;
    let read = host.with_buffer(read, &back);
    assert_eq!(host.command(2, read).status, SUCCESS);
    assert!(host.contents(&back) == data, "the namespace keeps its data");
}

#[test]
fn an_unreadable_submission_queue_is_fatal_until_reset() {
    let mut host = Host::new();
    host.set_reg(AQA, 0x0003_0003);
    host.set_reg64(ASQ_LO, 0x8000_0000);
    let cq = host.alloc(1);
    host.set_reg64(ACQ_LO, cq);
    host.set_reg(CC, CC_EN_MASK);
    host.set_reg(DB_SQTDBL, 1);
    assert_eq!(host.reg(CSTS), CSTS_RDY_MASK | CSTS_CFS_MASK);
    host.disable();
    host.enable(4);
    assert_eq!(host.admin(command(GET_FEATURES)).status, INVALID_FIELD);
}

#[test]
fn shutdown_reports_complete() {
    let mut host = Host::enabled();
    let cc = host.reg(CC);
    host.set_reg(CC, cc | 1 << CC_SHN_SHIFT);
    assert_eq!(host.reg(CSTS), CSTS_RDY_MASK | 2 << CSTS_SHST_SHIFT);
}

#[test]
fn over_vfio_user() {
    let mut s = TestServer::new::<Nvme0Top>();
    s.enable();
    let mem = s.map_memory(HOST, 3 * PAGE);
    s.enable_msix();

    s.write32(BAR0_REGION, AQA, 0x0003_0003);
    s.write32(BAR0_REGION, ASQ_LO, HOST as u32);
    s.write32(BAR0_REGION, ACQ_LO, (HOST + PAGE) as u32);
    s.write32(BAR0_REGION, CC, CC_EN_MASK);
    assert_eq!(s.read32(BAR0_REGION, CSTS), CSTS_RDY_MASK);
    let mut identify = command(IDENTIFY);
    identify[0] |= 0x42 << 16;
    identify[6] = (HOST + 2 * PAGE) as u32;
    identify[10] = 1;
    let sqe: Vec<u8> = identify.iter().flat_map(|d| d.to_le_bytes()).collect();
    mem.write_all_at(&sqe, 0).unwrap();
    s.write32(BAR0_REGION, DB_SQTDBL, 1);

    let mut cqe = [0; 16];
    mem.read_exact_at(&mut cqe, PAGE).unwrap();
    assert_eq!(le32(&cqe, 12), 1 << 16 | 0x42, "success, phase 1, CID");
    let mut vid = [0; 2];
    mem.read_exact_at(&mut vid, 2 * PAGE).unwrap();
    assert_eq!(u16::from_le_bytes(vid), IDENTITY.vendor_id);

    assert_eq!(s.finish(), [1, 0, 0, 0], "vector 0, once");
}
