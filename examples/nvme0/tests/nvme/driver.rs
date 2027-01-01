//! The host's side of the controllers, just enough to test them with:
//! admin and I/O queues in the root complex's RAM, commands and PRPs.
//! Controller n is function n: the PF's, then a VF's each.

pub(crate) use nvme_spec::{admin::*, io::*, status::*, virt::*};
use nvme0::regs::*;
use nvme0::{IDENTITY, Top};
use ohm_test::rc::RootComplex;
use pci_testing::{
    BAR0, Function, HOST, HOST_SIZE, MSI_WINDOW, Msix, PAGE, VF_BAR0, enable_master, enable_msix,
    enable_vfs, set_msix_entry,
};
use pci_spec as spec;

pub(crate) const BLOCK: usize = 512;
pub(crate) const NQ: u16 = DB_COUNT as u16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cqe {
    pub(crate) result: u32,
    pub(crate) sq_head: u16,
    pub(crate) sq_id: u16,
    pub(crate) cid: u16,
    pub(crate) status: u16,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Queue {
    pub(crate) sq: u64,
    pub(crate) cq: u64,
    pub(crate) entries: u16,
    pub(crate) tail: u16,
    pub(crate) head: u16,
    pub(crate) phase: bool,
}

/// Host memory for one transfer: `len` bytes from `offset` into the first
/// page, then on through the rest.
pub(crate) struct Buffer {
    pub(crate) pages: Vec<u64>,
    pub(crate) offset: u64,
    pub(crate) len: usize,
}

impl Buffer {
    pub(crate) fn pieces(&self) -> impl Iterator<Item = (u64, usize)> + '_ {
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

pub(crate) fn command(opcode: u8) -> [u32; 16] {
    let mut c = [0; 16];
    c[0] = u32::from(opcode);
    c
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Controller {
    pub(crate) bar: u64,
    pub(crate) queues: [Option<Queue>; NQ as usize],
    pub(crate) cid: u16,
}

impl Controller {
    const fn at(bar: u64) -> Self {
        Self {
            bar,
            queues: [None; NQ as usize],
            cid: 0,
        }
    }
}

/// The methods drive controller `at`.
pub(crate) struct Host {
    pub(crate) rc: RootComplex<Top>,
    pub(crate) next: u64,
    pub(crate) ctrls: Vec<Controller>,
    pub(crate) at: usize,
}

impl Host {
    pub(crate) fn new() -> Self {
        let mut rc = ohm_test::endpoint();
        enable_master(&mut rc);
        rc.upstream().memory.map_ram(HOST, HOST_SIZE);
        enable_msix(&mut rc);
        Self {
            rc,
            next: HOST,
            ctrls: vec![Controller::at(BAR0)],
            at: 0,
        }
    }

    /// Enables `n` VFs, each a bus master with MSI-X on, vector v sending
    /// data `f << 8 | v` for VF f.
    pub(crate) fn vfs(&mut self, n: u16) {
        let msix = Msix::of(&mut self.rc).cap;
        enable_vfs(&mut self.rc, n);
        for f in 1..=n as u8 {
            self.rc
                .cfg_write_of(f, spec::COMMAND, 0x3, spec::CMD_BUS_MASTER);
            let bar = VF_BAR0 + u64::from(f - 1) * IDENTITY.bar0_size;
            let table = bar + IDENTITY.msix_offset;
            for v in 0..IDENTITY.msix_vectors {
                let data = u32::from(f) << 8 | v;
                set_msix_entry(&mut self.rc, table, v, MSI_WINDOW.start, data, false);
            }
            self.rc.cfg_write_of(f, msix, 0x8, spec::msix::ENABLE);
            self.ctrls.push(Controller::at(bar));
        }
    }

    pub(crate) const fn select(&mut self, cntlid: usize) {
        self.at = cntlid;
    }

    pub(crate) fn ctrl(&mut self) -> &mut Controller {
        &mut self.ctrls[self.at]
    }

    /// Virtualization Management from the primary.
    pub(crate) fn virt(&mut self, act: u32, rt: u32, cntlid: u16, nr: u16) -> Cqe {
        let at = self.at;
        self.select(0);
        let mut cmd = command(VIRT_MGMT);
        cmd[10] = u32::from(cntlid) << 16 | rt << 8 | act;
        cmd[11] = nr.into();
        let cqe = self.admin(cmd);
        self.select(at);
        cqe
    }

    /// Gives secondary `cntlid` `vq` queue pairs and `vi` vectors, and
    /// brings it online.
    pub(crate) fn online(&mut self, cntlid: u16, vq: u16, vi: u16) {
        assert_eq!(self.virt(ASSIGN, VQ, cntlid, vq).status, SUCCESS);
        assert_eq!(self.virt(ASSIGN, VI, cntlid, vi).status, SUCCESS);
        assert_eq!(self.virt(ONLINE, VQ, cntlid, 0).status, SUCCESS);
    }

    pub(crate) fn enabled() -> Self {
        let mut host = Self::new();
        host.enable(8);
        host
    }

    pub(crate) fn alloc(&mut self, pages: u64) -> u64 {
        let page = self.next;
        self.next += pages * PAGE;
        assert!(self.next <= HOST + HOST_SIZE, "out of host memory");
        page
    }

    pub(crate) fn reg(&mut self, offset: u64) -> u32 {
        let bar = self.ctrl().bar;
        self.rc.mem_read(bar + offset, 0xf)
    }

    pub(crate) fn set_reg(&mut self, offset: u64, value: u32) {
        let bar = self.ctrl().bar;
        self.rc.mem_write(bar + offset, 0xf, value);
    }

    pub(crate) fn set_reg64(&mut self, offset: u64, value: u64) {
        self.set_reg(offset, value as u32);
        self.set_reg(offset + 4, (value >> 32) as u32);
    }

    pub(crate) fn dw(&mut self, addr: u64) -> u32 {
        let mut b = [0; 4];
        self.rc.upstream().memory.read(addr, &mut b).unwrap();
        u32::from_le_bytes(b)
    }

    pub(crate) fn set_dw(&mut self, addr: u64, value: u32) {
        self.rc
            .upstream()
            .memory
            .write(addr, &value.to_le_bytes())
            .unwrap();
    }

    pub(crate) fn set_qw(&mut self, addr: u64, value: u64) {
        self.rc
            .upstream()
            .memory
            .write(addr, &value.to_le_bytes())
            .unwrap();
    }

    pub(crate) fn queue(&mut self, entries: u16) -> Queue {
        Queue {
            sq: self.alloc(1),
            cq: self.alloc(1),
            entries,
            tail: 0,
            head: 0,
            phase: true,
        }
    }

    pub(crate) fn enable(&mut self, entries: u16) {
        let q = self.queue(entries);
        let size = u32::from(entries - 1);
        self.set_reg(AQA, size << AQA_ACQS_SHIFT | size);
        self.set_reg64(ASQ_LO, q.sq);
        self.set_reg64(ACQ_LO, q.cq);
        self.set_reg(CC, 4 << CC_IOCQES_SHIFT | 6 << CC_IOSQES_SHIFT | CC_EN_MASK);
        assert_eq!(self.reg(CSTS), CSTS_RDY_MASK, "ready");
        self.ctrl().queues[0] = Some(q);
        self.rc.take_msis();
    }

    pub(crate) fn disable(&mut self) {
        self.set_reg(CC, 0);
        assert_eq!(self.reg(CSTS), 0, "not ready");
        self.ctrl().queues = [None; NQ as usize];
    }

    pub(crate) fn queue_command(&mut self, qid: u16, mut cmd: [u32; 16]) -> u16 {
        let c = self.ctrl();
        c.cid = c.cid.wrapping_add(1);
        let cid = c.cid;
        cmd[0] |= u32::from(cid) << 16;
        let q = c.queues[qid as usize].as_mut().unwrap();
        let sqe = q.sq + 64 * u64::from(q.tail);
        q.tail = (q.tail + 1) % q.entries;
        for (i, dw) in cmd.into_iter().enumerate() {
            self.set_dw(sqe + 4 * i as u64, dw);
        }
        cid
    }

    pub(crate) fn ring(&mut self, qid: u16) {
        let tail = self.ctrl().queues[qid as usize].unwrap().tail;
        self.set_reg(DB_SQTDBL + DB_STRIDE * u64::from(qid), u32::from(tail));
    }

    pub(crate) fn submit(&mut self, qid: u16, cmd: [u32; 16]) -> u16 {
        let cid = self.queue_command(qid, cmd);
        self.ring(qid);
        cid
    }

    pub(crate) fn take_completion(&mut self, qid: u16) -> Option<Cqe> {
        let q = self.ctrl().queues[qid as usize].unwrap();
        let at = q.cq + 16 * u64::from(q.head);
        let dw: Vec<u32> = (0..4).map(|i| self.dw(at + 4 * i)).collect();
        if (dw[3] >> 16 & 1 != 0) != q.phase {
            return None;
        }
        let q = self.ctrl().queues[qid as usize].as_mut().unwrap();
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

    pub(crate) fn ring_head(&mut self, qid: u16) {
        let head = self.ctrl().queues[qid as usize].unwrap().head;
        self.set_reg(DB_CQHDBL + DB_STRIDE * u64::from(qid), u32::from(head));
    }

    pub(crate) fn completion(&mut self, qid: u16) -> Option<Cqe> {
        let cqe = self.take_completion(qid)?;
        self.ring_head(qid);
        Some(cqe)
    }

    pub(crate) fn command(&mut self, qid: u16, cmd: [u32; 16]) -> Cqe {
        let cid = self.submit(qid, cmd);
        let cqe = self.completion(qid).expect("a completion");
        assert_eq!((cqe.cid, cqe.sq_id), (cid, qid));
        cqe
    }

    pub(crate) fn admin(&mut self, cmd: [u32; 16]) -> Cqe {
        self.command(0, cmd)
    }

    pub(crate) fn create_queues(&mut self, qid: u16, entries: u16, vector: Option<u16>) {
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
        self.ctrl().queues[qid as usize] = Some(q);
    }

    /// A PRP list, if needed, goes at `list` and chains when it fills a page.
    pub(crate) fn prps(&mut self, buf: &Buffer, list: u64) -> (u64, u64) {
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

    pub(crate) fn buffer(&mut self, offset: u64, len: usize) -> Buffer {
        let pages = (offset + len as u64).div_ceil(PAGE);
        // Every other page, so that the pages are not contiguous.
        let base = self.alloc(2 * pages);
        Buffer {
            pages: (0..pages).map(|i| base + 2 * PAGE * i).collect(),
            offset,
            len,
        }
    }

    pub(crate) fn fill(&mut self, buf: &Buffer, data: &[u8]) {
        let mut at = 0;
        for (addr, n) in buf.pieces() {
            self.rc
                .upstream()
                .memory
                .write(addr, &data[at..at + n])
                .unwrap();
            at += n;
        }
    }

    pub(crate) fn contents(&mut self, buf: &Buffer) -> Vec<u8> {
        let mut data = vec![0; buf.len];
        let mut at = 0;
        for (addr, n) in buf.pieces() {
            self.rc
                .upstream()
                .memory
                .read(addr, &mut data[at..at + n])
                .unwrap();
            at += n;
        }
        data
    }

    pub(crate) fn with_buffer(&mut self, mut cmd: [u32; 16], buf: &Buffer) -> [u32; 16] {
        let list = self.alloc(1);
        let (prp1, prp2) = self.prps(buf, list);
        cmd[6] = prp1 as u32;
        cmd[7] = (prp1 >> 32) as u32;
        cmd[8] = prp2 as u32;
        cmd[9] = (prp2 >> 32) as u32;
        cmd
    }

    pub(crate) fn identify(&mut self, cns: u32, nsid: u32) -> (Cqe, Vec<u8>) {
        let buf = self.buffer(0x800, 4096);
        let mut cmd = command(IDENTIFY);
        cmd[1] = nsid;
        cmd[10] = cns;
        let cmd = self.with_buffer(cmd, &buf);
        let cqe = self.admin(cmd);
        (cqe, self.contents(&buf))
    }

    pub(crate) fn rw(&mut self, opcode: u8, slba: u64, buf: &Buffer) -> Cqe {
        let mut cmd = command(opcode);
        cmd[1] = self.nsid();
        cmd[10] = slba as u32;
        cmd[11] = (slba >> 32) as u32;
        cmd[12] = (buf.len / BLOCK - 1) as u32;
        let cmd = self.with_buffer(cmd, buf);
        self.command(1, cmd)
    }

    pub(crate) const fn nsid(&self) -> u32 {
        self.at as u32 + 1
    }
}
