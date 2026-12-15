//! The `PCIe` hard IP: a chip's endpoint on its link, a clock cycle at a
//! time, which gives the chip the PG213 user interface of `axis`.
//!
//! It keeps configuration space (see `config`) and its MSI-X tables, and
//! takes one TLP at a time from the link:
//!
//! - A 1-DW `CfgRd0` or `CfgWr0` to a present function it completes, from
//!   configuration space or, for the chip's own capabilities, through
//!   `cfg_ext`. A Configuration Write captures the bus number.
//! - A `MRd` or `MWr` in a BAR of a function goes on CQ, unless in the MSI-X
//!   page, which it serves itself. A `MWr` holds up to the Max Payload Size, a
//!   request stays within a 4 KiB page, and a read of more than one DW
//!   is completed in parts that end at 128-byte boundaries.
//! - With ATS, an Invalidate Request to a present function goes on CQ.
//! - A completion of a request the chip has outstanding on RQ goes on RC.
//! - Other non-posted requests get Unsupported Request; other posted
//!   TLPs, and any with a prefix, are dropped.
//!
//! Packets from CC and RQ go on the link as their last beat arrives, then
//! MSI-X messages, which wait in the PBA while masked; without Bus Master
//! Enable they are dropped.

use crate::axis::{self, Axis, Cc, Cq, Msg, Rc, Rq, cq_user, rc_user, req, rq_user};
use crate::chip::{CfgIn, CfgOut, Chip, ChipIn};
use crate::config::{Config, MAX_FNS};
use crate::eth;
use std::collections::VecDeque;

const TYPE_MEM: u32 = 0b00000;
const TYPE_CFG0: u32 = 0b00100;
const TYPE_CPL: u32 = 0b01010;
const TYPE_MSG_ID: u32 = 0b10010;
const INVALIDATE_REQUEST: u8 = 0x01;
const CPL_SC: u32 = 0b000;
const CPL_UR: u32 = 0b001;

/// The header fields of a TLP from the link.
#[derive(Clone, Copy, Debug)]
struct Header {
    fmt: u32,
    ty: u32,
    length: u32,
    tc: u32,
    attr: u32,
    requester: u16,
    tag: u8,
    first_be: u8,
    last_be: u8,
}

impl Header {
    const fn parse(dw0: u32, dw1: u32) -> Self {
        Self {
            fmt: dw0 >> 29,
            ty: dw0 >> 24 & 0x1f,
            length: dw0 & 0x3ff,
            tc: dw0 >> 20 & 7,
            attr: dw0 >> 12 & 3 | (dw0 >> 18 & 1) << 2,
            requester: (dw1 >> 16) as u16,
            tag: (dw1 >> 8) as u8,
            first_be: (dw1 & 0xf) as u8,
            last_be: (dw1 >> 4 & 0xf) as u8,
        }
    }

    const fn dws(&self) -> usize {
        if self.length == 0 {
            1024
        } else {
            self.length as usize
        }
    }

    const fn has_data(&self) -> bool {
        self.fmt & 0b010 != 0
    }

    const fn header_dws(&self) -> usize {
        if self.fmt & 0b001 != 0 { 4 } else { 3 }
    }

    /// The byte enables of payload DW `i`.
    const fn be(&self, i: usize) -> u8 {
        if i == 0 {
            self.first_be
        } else if i == self.dws() - 1 {
            self.last_be
        } else {
            0xf
        }
    }

    /// Spec Table 2-38 "Calculating Byte Count from Length and Byte
    /// Enables".
    fn byte_count(&self) -> u32 {
        match (self.dws(), self.first_be) {
            (1, 0) => 1,
            (1, be) => 8 - be.leading_zeros() - be.trailing_zeros(),
            (n, be) => 4 * n as u32 - first_byte(be) - (self.last_be << 4).leading_zeros().min(3),
        }
    }
}

/// The first byte that `be` enables, 0 for none.
const fn first_byte(be: u8) -> u32 {
    if be == 0 { 0 } else { be.trailing_zeros() }
}

/// A TLP's DW0 bits for Attr, from its 3 bits.
const fn attr_bits(attr: u32) -> u32 {
    (attr & 3) << 12 | (attr >> 2 & 1) << 18
}

/// A `CfgRd0` waiting for the chip's `cfg_ext_read_data_valid`.
#[derive(Clone, Copy, Debug)]
struct ExtRead {
    func: u8,
    reg: u16,
    header: Header,
    asked: bool,
}

/// A `CfgWr0` for the chip, on `cfg_ext` in the next cycle.
#[derive(Clone, Copy, Debug)]
struct ExtWrite {
    func: u8,
    reg: u16,
    be: u8,
    data: u32,
}

#[derive(Debug)]
pub struct Endpoint<C> {
    chip: C,
    pub eth: eth::Link,
    config: Config,
    inbound: VecDeque<Vec<u32>>,
    outbound: VecDeque<Vec<u32>>,
    cq: VecDeque<Axis>,
    rc: VecDeque<Axis>,
    cc: Vec<u32>,
    rq: Vec<u32>,
    rq_be: (u8, u8),
    ext_read: Option<ExtRead>,
    ext_write: Option<ExtWrite>,
    /// The function and tag of each non-posted request on RQ.
    outstanding: Vec<(u8, u8)>,
    clkreq: bool,
}

impl<C: Chip> Endpoint<C> {
    pub fn new(chip: C) -> Self {
        let mut ep = Self {
            chip,
            eth: eth::Link::default(),
            config: Config::new(C::IDENTITY),
            inbound: VecDeque::new(),
            outbound: VecDeque::new(),
            cq: VecDeque::new(),
            rc: VecDeque::new(),
            cc: Vec::new(),
            rq: Vec::new(),
            rq_be: (0, 0),
            ext_read: None,
            ext_write: None,
            outstanding: Vec::new(),
            clkreq: false,
        };
        ep.reset();
        ep
    }

    pub const fn chip(&mut self) -> &mut C {
        &mut self.chip
    }

    /// Four cycles of reset, which lose the TLPs on the link.
    pub fn reset(&mut self) {
        for _ in 0..4 {
            self.chip.cycle(&ChipIn::default());
        }
        self.config = Config::new(C::IDENTITY);
        self.inbound.clear();
        self.outbound.clear();
        self.cq.clear();
        self.rc.clear();
        self.cc.clear();
        self.rq.clear();
        self.ext_read = None;
        self.ext_write = None;
        self.outstanding.clear();
        self.clkreq = false;
        self.eth.reset();
    }

    pub fn send(&mut self, tlp: Vec<u32>) {
        if !tlp.is_empty() {
            self.inbound.push_back(tlp);
        }
    }

    /// Whether the chip needs its clock: it asks for it, or a TLP, beat,
    /// configuration access, FLR or frame is on its way.
    pub fn busy(&self) -> bool {
        self.clkreq
            || !self.inbound.is_empty()
            || !self.outbound.is_empty()
            || !self.cq.is_empty()
            || !self.rc.is_empty()
            || !self.cc.is_empty()
            || !self.rq.is_empty()
            || self.ext_read.is_some()
            || self.ext_write.is_some()
            || (0..MAX_FNS).any(|f| self.config.flr(f))
            || self.eth.busy()
    }

    /// One cycle, in which `stall` holds the link both ways and the chip's
    /// CC and RQ; returns the TLP the endpoint sent in it.
    pub fn cycle(&mut self, stall: bool) -> Option<Vec<u32>> {
        let idle = self.cq.is_empty() && self.rc.is_empty() && self.ext_read.is_none();
        if !stall
            && idle
            && self.ext_write.is_none()
            && let Some(tlp) = self.inbound.pop_front()
        {
            self.receive(&tlp);
        }
        let mut cfg = self.cfg_in();
        if let Some(read) = &mut self.ext_read
            && !read.asked
        {
            read.asked = true;
            cfg.ext_read_received = true;
            cfg.ext_register_number = read.reg / 4;
            cfg.ext_function_number = read.func;
        }
        if let Some(w) = self.ext_write.take() {
            cfg.ext_write_received = true;
            cfg.ext_register_number = w.reg / 4;
            cfg.ext_function_number = w.func;
            cfg.ext_write_byte_enable = w.be;
            cfg.ext_write_data = w.data;
        }
        let input = ChipIn {
            rst_n: true,
            cq: self.cq.front().copied().unwrap_or_default(),
            cc_tready: !stall,
            rq_tready: !stall,
            rc: self.rc.front().copied().unwrap_or_default(),
            cfg,
            eth: self.eth.input(),
        };
        let out = self.chip.cycle(&input);
        self.clkreq = out.clkreq;
        self.eth.output(input.eth, out.eth, out.clkreq);
        if input.cq.tvalid && out.cq_tready {
            self.cq.pop_front();
        }
        if input.rc.tvalid && out.rc_tready {
            self.rc.pop_front();
        }
        if out.cc.tvalid && input.cc_tready {
            self.cc.extend(axis::dws(&out.cc));
            if out.cc.tlast {
                let cc = std::mem::take(&mut self.cc);
                self.complete(&cc);
            }
        }
        if out.rq.tvalid && input.rq_tready {
            if self.rq.is_empty() {
                let be = |at: u32| (out.rq.tuser >> at & 0xf) as u8;
                self.rq_be = (be(rq_user::FIRST_BE), be(rq_user::LAST_BE));
            }
            self.rq.extend(axis::dws(&out.rq));
            if out.rq.tlast {
                let rq = std::mem::take(&mut self.rq);
                self.request(&rq);
            }
        }
        if out.cfg.ext_read_data_valid
            && let Some(read) = self.ext_read.take()
        {
            let cpl = self.completion(
                read.func,
                &read.header,
                CPL_SC,
                4,
                0,
                &[out.cfg.ext_read_data],
            );
            self.outbound.push_back(cpl);
        }
        self.update_config(&out.cfg);
        if stall {
            return None;
        }
        self.outbound.pop_front()
    }

    pub fn flush_trace(&mut self) {
        self.chip.flush_trace();
    }

    /// The chip's FLR, MSI-X and Table Size outputs, and the MSI-X messages
    /// they send.
    fn update_config(&mut self, cfg: &CfgOut) {
        for f in 0..MAX_FNS {
            if cfg.flr_done >> f & 1 != 0 {
                self.config.flr_done(f);
            }
        }
        self.config.table_size = cfg.msix_table_size;
        if cfg.interrupt_msix_int {
            let f = usize::from(cfg.interrupt_msi_function_number) % MAX_FNS;
            self.config.interrupt(f, cfg.interrupt_msix_data as usize);
        }
        self.config.update();
        while let Some((msg, bus_master)) = self.config.take_message() {
            if bus_master {
                let requester = self.id(msg.func);
                let hi = (msg.addr >> 32) as u32;
                let mut tlp = vec![
                    if hi == 0 { 0x4000_0001 } else { 0x6000_0001 },
                    u32::from(requester) << 16 | 0xf,
                ];
                if hi != 0 {
                    tlp.push(hi);
                }
                tlp.extend([msg.addr as u32, msg.data.swap_bytes()]);
                self.outbound.push_back(tlp);
            }
        }
    }

    fn cfg_in(&self) -> CfgIn {
        let bits = |f: fn(&Config, usize) -> bool| {
            (0..MAX_FNS).fold(0, |all, n| all | u8::from(f(&self.config, n)) << n)
        };
        CfgIn {
            function_status: self.config.function_status(),
            vf_enable: bits(|c, f| f != 0 && c.is_present(f)),
            flr_in_process: bits(Config::flr),
            ats_control_enable: bits(Config::ats_enable),
            max_payload: self.config.max_payload(),
            max_read_req: self.config.max_read_req(),
            ..CfgIn::default()
        }
    }

    /// The ID of function `f`, on the bus the configuration writes gave.
    fn id(&self, f: u8) -> u16 {
        u16::from(self.config.bus) << 8 | u16::from(f)
    }

    /// The function an ID on the link names, if it is one of ours.
    fn function(&self, id: u32) -> Option<u8> {
        let f = id as u8;
        (id >> 8 & 0xff == u32::from(self.config.bus) && self.config.is_present(usize::from(f)))
            .then_some(f)
    }

    fn completion(
        &self,
        f: u8,
        h: &Header,
        status: u32,
        byte_count: u32,
        lower: u32,
        data: &[u32],
    ) -> Vec<u32> {
        let fmt = if data.is_empty() { 0b000 } else { 0b010 };
        let mut tlp = vec![
            fmt << 29 | TYPE_CPL << 24 | h.tc << 20 | attr_bits(h.attr) | data.len() as u32 & 0x3ff,
            u32::from(self.id(f)) << 16 | status << 13 | byte_count & 0xfff,
            u32::from(h.requester) << 16 | u32::from(h.tag) << 8 | lower & 0x7f,
        ];
        tlp.extend(data.iter().map(|d| d.swap_bytes()));
        tlp
    }

    fn receive(&mut self, tlp: &[u32]) {
        let dw = |i: usize| tlp.get(i).copied().unwrap_or(0);
        let h = Header::parse(dw(0), dw(1));
        let prefix = h.fmt & 0b100 != 0;
        let is_msg = h.ty >> 3 == 0b10;
        let is_cpl = h.ty == TYPE_CPL;
        let is_mem = h.ty == TYPE_MEM;
        let hdr = h.header_dws();
        let mps = 32 << self.config.max_payload();
        let overflow = tlp.len() > 4 + mps;
        if prefix {
            return;
        }
        if is_cpl {
            return self.receive_completion(tlp, &h);
        }
        if is_msg {
            return self.receive_message(tlp, &h, overflow);
        }
        let (addr_hi, addr_lo) = if hdr == 4 { (dw(2), dw(3)) } else { (0, dw(2)) };
        let addr = u64::from(addr_hi) << 32 | u64::from(addr_lo & !3);
        let n = h.dws();
        let data_dws = if h.has_data() { n } else { 0 };
        let mem_len_ok = (!h.has_data() || n <= mps)
            && (n == 1) == (h.last_be == 0)
            && (n == 1 || h.first_be != 0)
            && (addr_lo >> 2 & 0x3ff) as usize + n <= 1024;
        let well_formed = !overflow
            && if is_mem {
                mem_len_ok
            } else {
                h.length == 1 && h.last_be == 0
            }
            && tlp.len() == hdr + data_dws;
        let posted = is_mem && h.has_data();
        let payload: Vec<u32> = tlp
            .get(hdr..)
            .unwrap_or_default()
            .iter()
            .map(|d| d.swap_bytes())
            .collect();

        let id = self.config.identity();
        let (bar0_size, bar2_size) = (id.bar0_size, id.bar2_size);
        let bar0_w = bar0_size.trailing_zeros();
        let cfg_fn = (dw(2) >> 16) as u8;
        if h.ty == TYPE_CFG0
            && hdr == 3
            && well_formed
            && self.config.is_present(usize::from(cfg_fn))
        {
            self.receive_config(&h, dw(2), &payload);
            return;
        }

        let hit = self.decode(addr);
        let (f, bar2_hit) = hit.unwrap_or_default();
        if !(is_mem && well_formed && hit.is_some()) {
            if !posted {
                let (bc, lower) = if is_mem {
                    (h.byte_count(), Self::lower_addr(addr_lo, h.first_be))
                } else {
                    (4, 0)
                };
                let func = if h.ty == TYPE_CFG0 { cfg_fn } else { 0 };
                let cpl = self.completion(func, &h, CPL_UR, bc, lower, &[]);
                self.outbound.push_back(cpl);
            }
            return;
        }

        let msix_page = (bar0_size - 1) & !0xfff;
        let msix_hit = id.msix_vectors != 0
            && !bar2_hit
            && (u64::from(addr_lo) ^ id.msix_offset) & msix_page == 0;
        if msix_hit {
            return self.msix_access(f, &h, addr_lo, &payload);
        }

        let (bar_id, bar_aperture) = if bar2_hit {
            (2, bar2_size.trailing_zeros())
        } else {
            (0, bar0_w)
        };
        let desc = Cq {
            at: dw(0) >> 10 & 3,
            addr,
            dwords: n as u32,
            req_type: if h.has_data() {
                req::MEM_WRITE
            } else {
                req::MEM_READ
            },
            requester: h.requester,
            tag: h.tag,
            target_function: f,
            bar_id,
            bar_aperture,
            tc: h.tc,
            attr: h.attr,
        };
        self.push_cq(&desc.pack(), &payload, &h);
    }

    /// A well-formed configuration request to a present function, whose
    /// DW 2 is `dw2`.
    fn receive_config(&mut self, h: &Header, dw2: u32, payload: &[u32]) {
        let cfg_fn = (dw2 >> 16) as u8;
        let reg = (dw2 & 0xffc) as u16;
        let extended = self.config.is_extended(reg);
        if h.has_data() {
            self.config.bus = (dw2 >> 24) as u8;
            if extended {
                self.ext_write = Some(ExtWrite {
                    func: cfg_fn,
                    reg,
                    be: h.first_be,
                    data: payload[0],
                });
            } else {
                self.config
                    .write(usize::from(cfg_fn), reg, h.first_be, payload[0]);
            }
            let cpl = self.completion(cfg_fn, h, CPL_SC, 4, 0, &[]);
            self.outbound.push_back(cpl);
        } else if extended {
            self.ext_read = Some(ExtRead {
                func: cfg_fn,
                reg,
                header: *h,
                asked: false,
            });
        } else {
            let data = self.config.read(usize::from(cfg_fn), reg);
            let cpl = self.completion(cfg_fn, h, CPL_SC, 4, 0, &[data]);
            self.outbound.push_back(cpl);
        }
    }

    /// The function whose BAR `addr` is in, and whether it is BAR2.
    fn decode(&self, addr: u64) -> Option<(u8, bool)> {
        let c = &self.config;
        let (bar0_w, bar2_size) = (
            c.identity().bar0_size.trailing_zeros(),
            c.identity().bar2_size,
        );
        if c.memory_enable() && addr >> bar0_w == u64::from(c.bar0()) >> bar0_w {
            return Some((0, false));
        }
        if bar2_size != 0 && c.memory_enable() && (addr ^ c.bar2()) & !(bar2_size - 1) == 0 {
            return Some((0, true));
        }
        let vf = addr.wrapping_sub(u64::from(c.vf_bar0())) >> bar0_w;
        (c.vf_memory_enable() && addr >= u64::from(c.vf_bar0()) && vf < c.num_vfs() as u64)
            .then(|| (vf as u8 + 1, false))
    }

    /// A request in the MSI-X page of function `f`.
    fn msix_access(&mut self, f: u8, h: &Header, addr_lo: u32, payload: &[u32]) {
        let first = (addr_lo >> 2 & 0x3ff) as usize;
        if h.has_data() {
            for (i, &d) in payload.iter().enumerate() {
                self.config
                    .msix_write(usize::from(f), first + i, h.be(i), d);
            }
        } else {
            let data: Vec<u32> = (0..h.dws())
                .map(|i| self.config.msix_read(usize::from(f), first + i))
                .collect();
            self.complete_read(f, h, addr_lo, &data);
        }
    }

    /// The Lower Address of a read's first completion.
    const fn lower_addr(addr_lo: u32, first_be: u8) -> u32 {
        addr_lo & 0x7c | first_byte(first_be)
    }

    /// Completes a read of `data` from `addr_lo` in parts, each but the
    /// last ending at a 128-byte boundary.
    fn complete_read(&mut self, f: u8, h: &Header, addr_lo: u32, data: &[u32]) {
        let total = h.byte_count();
        let skipped = first_byte(h.first_be);
        let mut at = 0;
        while at < data.len() {
            let dw_addr = (addr_lo >> 2) as usize + at;
            let n = (32 - dw_addr % 32).min(data.len() - at);
            let (bc, lower) = if at == 0 {
                (total, Self::lower_addr(addr_lo, h.first_be))
            } else {
                (total + skipped - 4 * at as u32, 0)
            };
            let cpl = self.completion(f, h, CPL_SC, bc, lower, &data[at..at + n]);
            self.outbound.push_back(cpl);
            at += n;
        }
    }

    fn push_cq(&mut self, desc: &[u32; 4], payload: &[u32], h: &Header) {
        let dws: Vec<u32> = desc.iter().chain(payload).copied().collect();
        let user = |at: usize, lanes: usize| {
            let mut u = 0;
            if at == 0 {
                u |= u128::from(h.first_be) << cq_user::FIRST_BE
                    | u128::from(h.last_be) << cq_user::LAST_BE
                    | 1 << cq_user::SOP;
            }
            for lane in 0..lanes {
                let Some(i) = (at + lane).checked_sub(4) else {
                    continue;
                };
                u |= u128::from(h.be(i)) << (cq_user::BYTE_EN as usize + 4 * lane);
            }
            u
        };
        self.cq.extend(axis::beats(&dws, user));
    }

    fn receive_message(&mut self, tlp: &[u32], h: &Header, overflow: bool) {
        let code = tlp[1] as u8;
        let target = tlp.get(2).map_or(0, |d| d >> 16);
        let invalidate = self.config.identity().ats
            && h.fmt == 0b011
            && h.ty == TYPE_MSG_ID
            && code == INVALIDATE_REQUEST
            && h.length == 2
            && tlp.len() == 6
            && !overflow
            && self.function(target).is_some();
        if !invalidate {
            return;
        }
        let desc = Msg {
            header: [tlp[2], tlp[3]],
            dwords: 2,
            req_type: req::MSG_ATS,
            requester: h.requester,
            tag: h.tag,
            code,
            routing: h.ty & 7,
        };
        let payload = [tlp[4].swap_bytes(), tlp[5].swap_bytes()];
        let unmasked = Header {
            first_be: 0,
            last_be: 0,
            ..*h
        };
        self.push_cq(&desc.pack(), &payload, &unmasked);
    }

    fn receive_completion(&mut self, tlp: &[u32], h: &Header) {
        if h.header_dws() != 3 || tlp.len() != 3 + if h.has_data() { h.dws() } else { 0 } {
            return;
        }
        let Some(f) = self.function(tlp[2] >> 16) else {
            return;
        };
        let tag = (tlp[2] >> 8) as u8;
        let Some(at) = self.outstanding.iter().position(|&o| o == (f, tag)) else {
            return;
        };
        let status = tlp[1] >> 13 & 7;
        let byte_count = match tlp[1] & 0xfff {
            0 => 4096,
            n => n,
        };
        let lower_addr = tlp[2] & 0x7f;
        let dwords = if h.has_data() { h.dws() as u32 } else { 0 };
        let request_completed = status != CPL_SC || byte_count + (lower_addr & 3) <= 4 * dwords;
        if request_completed {
            self.outstanding.remove(at);
        }
        let desc = Rc {
            lower_addr,
            error_code: if status == CPL_SC {
                axis::rc_error::NORMAL
            } else {
                axis::rc_error::BAD_STATUS
            },
            byte_count,
            request_completed,
            dwords,
            status,
            poisoned: tlp[0] >> 14 & 1 != 0,
            requester: (tlp[2] >> 16) as u16,
            tag,
            completer: (tlp[1] >> 16) as u16,
            tc: h.tc,
            attr: h.attr,
        };
        let dws: Vec<u32> = desc
            .pack()
            .into_iter()
            .chain(tlp[3..].iter().map(|d| d.swap_bytes()))
            .collect();
        let last = dws.len() - 1;
        let user = |at: usize, lanes: usize| {
            let mut u = if at == 0 { 1 << rc_user::IS_SOP } else { 0 };
            for lane in 0..lanes {
                if at + lane >= 3 {
                    u |= 0xf << (rc_user::BYTE_EN as usize + 4 * lane);
                }
                if at + lane == last {
                    u |= 1 << rc_user::IS_EOP | (lane as u128) << rc_user::EOP_PTR;
                }
            }
            u
        };
        self.rc.extend(axis::beats(&dws, user));
    }

    /// A completion from CC.
    fn complete(&mut self, dws: &[u32]) {
        if dws.len() < 3 {
            return;
        }
        let d = Cc::unpack(dws);
        let data = &dws[3..dws.len().min(3 + d.dwords as usize)];
        let completer = if d.completer_id_enable {
            d.completer
        } else {
            self.id(d.completer as u8)
        };
        let fmt = if data.is_empty() { 0b000 } else { 0b010 };
        let mut tlp = vec![
            fmt << 29
                | TYPE_CPL << 24
                | d.tc << 20
                | attr_bits(d.attr)
                | u32::from(d.poisoned) << 14
                | data.len() as u32 & 0x3ff,
            u32::from(completer) << 16 | d.status << 13 | d.byte_count & 0xfff,
            u32::from(d.requester) << 16 | u32::from(d.tag) << 8 | u32::from(d.lower_addr),
        ];
        tlp.extend(data.iter().map(|d| d.swap_bytes()));
        self.outbound.push_back(tlp);
    }

    /// A request from RQ.
    fn request(&mut self, dws: &[u32]) {
        if dws.len() < 4 {
            return;
        }
        let d = Rq::unpack(dws);
        let requester = if d.requester_id_enable {
            d.requester
        } else {
            self.id(d.requester as u8)
        };
        let data = &dws[4..dws.len().min(4 + d.dwords as usize)];
        let fmt_data = if data.is_empty() { 0 } else { 0b010 };
        let mut tlp = match d.req_type {
            req::MEM_READ | req::MEM_WRITE => {
                let wide = d.addr >> 32 != 0;
                let (first_be, last_be) = self.rq_be;
                let mut tlp = vec![
                    (fmt_data | u32::from(wide)) << 29
                        | TYPE_MEM << 24
                        | d.tc << 20
                        | attr_bits(d.attr)
                        | u32::from(d.poisoned) << 14
                        | d.at << 10
                        | d.dwords & 0x3ff,
                    u32::from(requester) << 16
                        | u32::from(d.tag) << 8
                        | u32::from(last_be) << 4
                        | u32::from(first_be),
                ];
                if wide {
                    tlp.push((d.addr >> 32) as u32);
                }
                tlp.push(d.addr as u32 & !3);
                if d.req_type == req::MEM_READ {
                    self.outstanding.push((requester as u8, d.tag));
                }
                tlp
            }
            req::MSG_ATS => {
                let m = Msg::unpack(dws);
                vec![
                    (fmt_data | 1) << 29 | (0b10 << 3 | m.routing) << 24 | m.dwords & 0x3ff,
                    u32::from(requester) << 16 | u32::from(m.tag) << 8 | u32::from(m.code),
                    m.header[0],
                    m.header[1],
                ]
            }
            _ => return,
        };
        tlp.extend(data.iter().map(|d| d.swap_bytes()));
        self.outbound.push_back(tlp);
    }
}
