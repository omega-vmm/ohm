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

use crate::Identity;
use crate::axis::{self, Cc, Cq, CqBeats, Inbox, Msg, Outbox, Packet, Rc, RcBeats, Rq, req};
use crate::chip::{CfgIn, CfgOut, LinkIn, LinkOut};
use crate::config::{Config, MAX_FNS};
use pci_spec::Bdf;
use pcie_link::tlp::{
    self, Completion, CplStatus, Dw0, FMT_4DW, FMT_DATA, FMT_PREFIX, Header, INVALIDATE_REQUEST,
    Request, TYPE_CFG0, TYPE_CPL, TYPE_MEM, TYPE_MSG, TYPE_MSG_ID,
};
use std::collections::VecDeque;

/// The byte enables of payload DW `i` of the request whose header is `h`.
const fn be(h: &Header, i: usize) -> u8 {
    if i == 0 {
        h.first_be()
    } else if i == h.dw0.dws() - 1 {
        h.last_be()
    } else {
        0xf
    }
}

/// The Byte Count of a completion of the read whose header is `h`, its data
/// from DW `at`.
fn byte_count(h: &Header, at: usize) -> u32 {
    tlp::remaining_byte_count(h.dw0.dws(), h.first_be(), h.last_be(), at)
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
pub struct HardIp {
    config: Config,
    /// `cfg_in`, until `config` changes; and whether it has since it was
    /// last updated.
    cfg: Option<CfgIn>,
    changed: bool,
    inbound: VecDeque<Vec<u32>>,
    outbound: VecDeque<Vec<u32>>,
    cq: Outbox<CqBeats>,
    rc: Outbox<RcBeats>,
    cc: Inbox,
    rq: Inbox,
    ext_read: Option<ExtRead>,
    ext_write: Option<ExtWrite>,
    /// The function and tag of each non-posted request on RQ.
    outstanding: Vec<(u8, u8)>,
}

impl HardIp {
    /// The hard IP of a link of `pfs`.
    pub fn new(pfs: &'static [Identity]) -> Self {
        Self {
            config: Config::new(pfs),
            cfg: None,
            changed: true,
            inbound: VecDeque::new(),
            outbound: VecDeque::new(),
            cq: Outbox::default(),
            rc: Outbox::default(),
            cc: Inbox::default(),
            rq: Inbox::default(),
            ext_read: None,
            ext_write: None,
            outstanding: Vec::new(),
        }
    }

    /// Back to its state at power-on, losing the TLPs on the link.
    pub fn reset(&mut self) {
        *self = Self::new(self.config.pfs());
    }

    pub fn send(&mut self, tlp: Vec<u32>) {
        if !tlp.is_empty() {
            self.inbound.push_back(tlp);
        }
    }

    /// Whether the chip needs its clock for the link: a TLP, beat,
    /// configuration access or FLR is on its way.
    pub fn busy(&self) -> bool {
        !self.inbound.is_empty()
            || !self.outbound.is_empty()
            || !self.cq.is_empty()
            || !self.rc.is_empty()
            || !self.cc.is_empty()
            || !self.rq.is_empty()
            || self.ext_read.is_some()
            || self.ext_write.is_some()
            || (0..MAX_FNS).any(|f| self.config.flr(f))
    }

    /// The chip's inputs for a cycle in which `stall` holds the link both
    /// ways and the chip's CC and RQ.
    pub fn input(&mut self, stall: bool) -> LinkIn {
        self.arrive(stall);
        let cfg = self.cfg_request();
        LinkIn {
            rst_n: true,
            cq: self.cq.front(),
            cc_tready: !stall,
            rq_tready: !stall,
            rc: self.rc.front(),
            cfg,
        }
    }

    /// Takes the next TLP of the link's, unless `stall`, once the packets of
    /// the last are gone.
    pub(crate) fn arrive(&mut self, stall: bool) {
        let idle = self.cq.is_empty() && self.rc.is_empty() && self.ext_read.is_none();
        if !stall
            && idle
            && self.ext_write.is_none()
            && let Some(tlp) = self.inbound.pop_front()
        {
            self.receive(&tlp);
        }
    }

    /// `cfg_in`, with the `cfg_ext` request there is.
    pub(crate) fn cfg_request(&mut self) -> CfgIn {
        let mut cfg = self.cfg.unwrap_or_else(|| self.cfg_in());
        self.cfg = Some(cfg);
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
        cfg
    }

    /// The chip's outputs in the cycle of `input`; returns the TLP the hard
    /// IP sent in it.
    pub fn output(&mut self, input: &LinkIn, out: &LinkOut, stall: bool) -> Option<Vec<u32>> {
        self.cq.take(out.cq_tready);
        self.rc.take(out.rc_tready);
        if out.cc.tvalid
            && input.cc_tready
            && let Some(cc) = self.cc.receive(&out.cc)
        {
            self.complete(&cc);
        }
        if out.rq.tvalid
            && input.rq_tready
            && let Some(rq) = self.rq.receive(&out.rq)
        {
            self.request(&rq);
        }
        self.configure(&out.cfg);
        if stall {
            return None;
        }
        self.outbound.pop_front()
    }

    /// A cycle, in whole packets, of CQ and RC, the first if the user is
    /// `ready` for it.
    pub(crate) fn pass(&mut self, ready: bool) -> (Option<Packet>, Option<Packet>) {
        (self.cq.pass(ready), self.rc.pass(true))
    }

    /// The other half of that cycle: the packets CC and RQ ended, and the
    /// chip's outputs on the sideband. Returns the TLP sent.
    pub(crate) fn finish(
        &mut self,
        cc: Option<Packet>,
        rq: Option<Packet>,
        cfg: &CfgOut,
        stall: bool,
    ) -> Option<Vec<u32>> {
        if let Some(cc) = cc {
            self.complete(&cc);
        }
        if let Some(rq) = rq {
            self.request(&rq);
        }
        self.configure(cfg);
        if stall {
            return None;
        }
        self.outbound.pop_front()
    }

    /// The cycles of `pass`, the user `ready` or not, before one in which
    /// it does more than pass a beat.
    pub(crate) fn wait(&self, ready: bool) -> u64 {
        let passing = !(self.cq.is_empty() && self.rc.is_empty());
        if !self.outbound.is_empty()
            || !self.inbound.is_empty() && !passing
            || self.ext_read.is_some()
            || self.ext_write.is_some()
            || (0..MAX_FNS).any(|f| self.config.flr(f))
        {
            return 0;
        }
        let cq = if ready { self.cq.wait() } else { u64::MAX };
        cq.min(self.rc.wait())
    }

    /// `cycles` cycles, of those of `wait`.
    pub(crate) fn skip(&mut self, ready: bool, cycles: u64) {
        if ready {
            self.cq.skip(cycles);
        }
        self.rc.skip(cycles);
    }

    /// The chip's outputs on the configuration sideband.
    fn configure(&mut self, cfg: &CfgOut) {
        if cfg.ext_read_data_valid
            && let Some(read) = self.ext_read.take()
        {
            let data = vec![cfg.ext_read_data];
            self.complete_request(read.func, &read.header, CplStatus::Success, 4, 0, data);
        }
        self.update_config(cfg);
    }

    /// The chip's FLR, MSI-X and Table Size outputs, and the MSI-X messages
    /// they send.
    fn update_config(&mut self, cfg: &CfgOut) {
        self.changed |= cfg.flr_done != 0
            || cfg.interrupt_msix_int
            || cfg.msix_table_size != self.config.msix_table_size;
        if !self.changed {
            return;
        }
        (self.cfg, self.changed) = (None, false);
        for f in 0..MAX_FNS {
            if cfg.flr_done >> f & 1 != 0 {
                self.config.flr_done(f);
            }
        }
        self.config.msix_table_size = cfg.msix_table_size;
        if cfg.interrupt_msix_int {
            let f = usize::from(cfg.interrupt_msi_function_number) % MAX_FNS;
            self.config.interrupt(f, cfg.interrupt_msix_data as usize);
        }
        self.config.update();
        while let Some((msg, bus_master)) = self.config.take_message() {
            if bus_master {
                let mwr = Request::mem_wr(msg.addr, 0xf, msg.data);
                self.outbound.push_back(mwr.encode(self.id(msg.func), 0));
            }
        }
    }

    fn cfg_in(&self) -> CfgIn {
        let bits = |f: fn(&Config, usize) -> bool| {
            (0..MAX_FNS).fold(0, |all, n| all | u8::from(f(&self.config, n)) << n)
        };
        CfgIn {
            function_status: self.config.function_status(),
            vf_enable: bits(Config::is_vf),
            flr_in_process: bits(Config::flr),
            ats_control_enable: bits(Config::ats_enable),
            max_payload: self.config.max_payload(),
            max_read_req: self.config.max_read_req(),
            ..CfgIn::default()
        }
    }

    /// The ID of function `f`, on the bus the configuration writes gave.
    const fn id(&self, f: u8) -> Bdf {
        Bdf {
            bus: self.config.bus,
            devfn: f,
        }
    }

    /// The function an ID on the link names, if it is one of ours.
    fn function(&self, id: u32) -> Option<u8> {
        let f = id as u8;
        (id >> 8 & 0xff == u32::from(self.config.bus) && self.config.is_present(usize::from(f)))
            .then_some(f)
    }

    /// Sends function `f`'s completion of the request whose header is `h`.
    fn complete_request(
        &mut self,
        f: u8,
        h: &Header,
        status: CplStatus,
        byte_count: u32,
        lower_addr: u8,
        data: Vec<u32>,
    ) {
        let cpl = Completion {
            completer: self.id(f),
            status,
            byte_count: byte_count as u16,
            requester: h.requester,
            tag: h.tag,
            lower_addr,
            tc: h.dw0.tc,
            attr: h.dw0.attr,
            poisoned: false,
            data,
        };
        self.outbound.push_back(cpl.encode());
    }

    fn receive(&mut self, tlp: &[u32]) {
        (self.cfg, self.changed) = (None, true);
        let dw = |i: usize| tlp.get(i).copied().unwrap_or(0);
        let h = Header::decode(dw(0), dw(1));
        let prefix = h.dw0.fmt & FMT_PREFIX != 0;
        let is_msg = h.dw0.ty & !7 == TYPE_MSG;
        let is_cpl = h.dw0.ty == TYPE_CPL;
        let is_mem = h.dw0.ty == TYPE_MEM;
        let hdr = h.dw0.header_dws();
        let mps = 32 << self.config.max_payload();
        let overflow = tlp.len() > 4 + mps;
        if prefix {
            return;
        }
        if is_cpl {
            return self.receive_completion(tlp);
        }
        if is_msg {
            return self.receive_message(tlp, &h, overflow);
        }
        let (addr_hi, addr_lo) = if hdr == 4 { (dw(2), dw(3)) } else { (0, dw(2)) };
        let addr = u64::from(addr_hi) << 32 | u64::from(addr_lo & !3);
        let n = h.dw0.dws();
        let data_dws = if h.dw0.has_data() { n } else { 0 };
        let mem_len_ok = (!h.dw0.has_data() || n <= mps)
            && (n == 1) == (h.last_be() == 0)
            && (n == 1 || h.first_be() != 0)
            && (addr_lo >> 2 & 0x3ff) as usize + n <= 1024;
        let well_formed = !overflow
            && if is_mem {
                mem_len_ok
            } else {
                h.dw0.length == 1 && h.last_be() == 0
            }
            && tlp.len() == hdr + data_dws;
        let posted = is_mem && h.dw0.has_data();
        let payload: Vec<u32> = tlp
            .get(hdr..)
            .unwrap_or_default()
            .iter()
            .map(|d| d.swap_bytes())
            .collect();

        let cfg_fn = (dw(2) >> 16) as u8;
        if h.dw0.ty == TYPE_CFG0
            && hdr == 3
            && well_formed
            && self.config.is_present(usize::from(cfg_fn))
        {
            self.receive_config(&h, dw(2), &payload);
            return;
        }

        let hit = self.config.decode(addr);
        let (f, bar2_hit) = hit.unwrap_or_default();
        if !(is_mem && well_formed && hit.is_some()) {
            if !posted {
                let (bc, lower) = if is_mem {
                    (byte_count(&h, 0), tlp::lower_addr(addr, h.first_be()))
                } else {
                    (4, 0)
                };
                let func = if h.dw0.ty == TYPE_CFG0 { cfg_fn } else { 0 };
                let ur = CplStatus::UnsupportedRequest;
                self.complete_request(func, &h, ur, bc, lower, Vec::new());
            }
            return;
        }

        let id = self.config.identity(usize::from(f));
        let msix_page = (id.bar0_size - 1) & !0xfff;
        let msix_hit = id.msix_vectors != 0
            && !bar2_hit
            && (u64::from(addr_lo) ^ id.msix_offset) & msix_page == 0;
        if msix_hit {
            return self.msix_access(f, &h, addr_lo, &payload);
        }

        let (bar_id, bar_aperture) = if bar2_hit {
            (2, id.bar2_size.trailing_zeros())
        } else {
            (0, id.bar0_size.trailing_zeros())
        };
        let desc = Cq {
            at: h.dw0.at,
            addr,
            dwords: n as u32,
            req_type: if h.dw0.has_data() {
                req::MEM_WRITE
            } else {
                req::MEM_READ
            },
            requester: h.requester.id(),
            tag: h.tag,
            target_function: f,
            bar_id,
            bar_aperture,
            tc: u32::from(h.dw0.tc),
            attr: u32::from(h.dw0.attr),
        };
        let cq = Packet::request(&desc.pack(), &payload, h.first_be(), h.last_be());
        self.cq.push(cq);
    }

    /// A well-formed configuration request to a present function, whose
    /// DW 2 is `dw2`.
    fn receive_config(&mut self, h: &Header, dw2: u32, payload: &[u32]) {
        let cfg_fn = (dw2 >> 16) as u8;
        let reg = (dw2 & 0xffc) as u16;
        let extended = self.config.is_extended(usize::from(cfg_fn), reg);
        if h.dw0.has_data() {
            self.config.bus = (dw2 >> 24) as u8;
            if extended {
                self.ext_write = Some(ExtWrite {
                    func: cfg_fn,
                    reg,
                    be: h.first_be(),
                    data: payload[0],
                });
            } else {
                self.config
                    .write(usize::from(cfg_fn), reg, h.first_be(), payload[0]);
            }
            self.complete_request(cfg_fn, h, CplStatus::Success, 4, 0, Vec::new());
        } else if extended {
            self.ext_read = Some(ExtRead {
                func: cfg_fn,
                reg,
                header: *h,
                asked: false,
            });
        } else {
            let data = vec![self.config.read(usize::from(cfg_fn), reg)];
            self.complete_request(cfg_fn, h, CplStatus::Success, 4, 0, data);
        }
    }

    /// A request in the MSI-X page of function `f`.
    fn msix_access(&mut self, f: u8, h: &Header, addr_lo: u32, payload: &[u32]) {
        let first = (addr_lo >> 2 & 0x3ff) as usize;
        if h.dw0.has_data() {
            for (i, &d) in payload.iter().enumerate() {
                self.config
                    .msix_write(usize::from(f), first + i, be(h, i), d);
            }
        } else {
            let data: Vec<u32> = (0..h.dw0.dws())
                .map(|i| self.config.msix_read(usize::from(f), first + i))
                .collect();
            self.complete_read(f, h, addr_lo, &data);
        }
    }

    /// Completes a read of `data` from `addr_lo` in parts, each but the
    /// last ending at a 128-byte boundary.
    fn complete_read(&mut self, f: u8, h: &Header, addr_lo: u32, data: &[u32]) {
        let mut at = 0;
        while at < data.len() {
            let dw_addr = (addr_lo >> 2) as usize + at;
            let n = (32 - dw_addr % 32).min(data.len() - at);
            let lower = if at == 0 {
                tlp::lower_addr(u64::from(addr_lo), h.first_be())
            } else {
                0
            };
            let (bc, data) = (byte_count(h, at), data[at..at + n].to_vec());
            self.complete_request(f, h, CplStatus::Success, bc, lower, data);
            at += n;
        }
    }

    fn receive_message(&mut self, tlp: &[u32], h: &Header, overflow: bool) {
        let code = h.code();
        let target = tlp.get(2).map_or(0, |d| d >> 16);
        let invalidate = h.dw0.fmt == FMT_4DW | FMT_DATA
            && h.dw0.ty == TYPE_MSG_ID
            && code == INVALIDATE_REQUEST
            && h.dw0.length == 2
            && tlp.len() == 6
            && !overflow
            && (self.function(target)).is_some_and(|f| self.config.identity(usize::from(f)).ats);
        if !invalidate {
            return;
        }
        let desc = Msg {
            header: [tlp[2], tlp[3]],
            dwords: 2,
            req_type: req::MSG_ATS,
            requester: h.requester.id(),
            tag: h.tag,
            code,
            routing: h.dw0.ty & 7,
        };
        let payload = [tlp[4].swap_bytes(), tlp[5].swap_bytes()];
        self.cq.push(Packet::new(&desc.pack(), &payload));
    }

    fn receive_completion(&mut self, tlp: &[u32]) {
        let Ok(cpl) = Completion::decode(tlp) else {
            return;
        };
        let Some(f) = self.function(u32::from(cpl.requester.id())) else {
            return;
        };
        let Some(at) = self.outstanding.iter().position(|&o| o == (f, cpl.tag)) else {
            return;
        };
        let byte_count = match cpl.byte_count {
            0 => 4096,
            n => u32::from(n),
        };
        let lower_addr = u32::from(cpl.lower_addr);
        let dwords = cpl.data.len() as u32;
        let success = cpl.status == CplStatus::Success;
        let request_completed = !success || byte_count + (lower_addr & 3) <= 4 * dwords;
        if request_completed {
            self.outstanding.remove(at);
        }
        let desc = Rc {
            lower_addr,
            error_code: if success {
                axis::rc_error::NORMAL
            } else {
                axis::rc_error::BAD_STATUS
            },
            byte_count,
            request_completed,
            dwords,
            status: cpl.status.bits(),
            poisoned: cpl.poisoned,
            requester: cpl.requester.id(),
            tag: cpl.tag,
            completer: cpl.completer.id(),
            tc: u32::from(cpl.tc),
            attr: u32::from(cpl.attr),
        };
        self.rc.push(Packet::new(&desc.pack(), &cpl.data));
    }

    /// A completion from CC.
    fn complete(&mut self, packet: &Packet) {
        let dws = &packet.dws;
        if dws.len() < 3 {
            return;
        }
        let d = Cc::unpack(dws);
        let completer = if d.completer_id_enable {
            Bdf::from_id(d.completer)
        } else {
            self.id(d.completer as u8)
        };
        let cpl = Completion {
            completer,
            status: CplStatus::from(d.status),
            byte_count: d.byte_count as u16,
            requester: Bdf::from_id(d.requester),
            tag: d.tag,
            lower_addr: d.lower_addr,
            tc: d.tc as u8,
            attr: d.attr as u8,
            poisoned: d.poisoned,
            data: dws[3..dws.len().min(3 + d.dwords as usize)].to_vec(),
        };
        self.outbound.push_back(cpl.encode());
    }

    /// A request from RQ.
    fn request(&mut self, packet: &Packet) {
        let dws = &packet.dws;
        if dws.len() < 4 {
            return;
        }
        let d = Rq::unpack(dws);
        let requester = if d.requester_id_enable {
            d.requester
        } else {
            self.id(d.requester as u8).id()
        };
        let data = &dws[4..dws.len().min(4 + d.dwords as usize)];
        let fmt_data = if data.is_empty() { 0 } else { FMT_DATA };
        let requester = Bdf::from_id(requester);
        let mut tlp = match d.req_type {
            req::MEM_READ | req::MEM_WRITE => {
                let wide = d.addr >> 32 != 0;
                let header = Header {
                    dw0: Dw0 {
                        fmt: fmt_data | if wide { FMT_4DW } else { 0 },
                        ty: TYPE_MEM,
                        tc: d.tc as u8,
                        attr: d.attr as u8,
                        poisoned: d.poisoned,
                        at: d.at,
                        length: d.dwords as u16,
                    },
                    requester,
                    tag: d.tag,
                    be: packet.last_be << 4 | packet.first_be,
                };
                let mut tlp = header.encode().to_vec();
                if wide {
                    tlp.push((d.addr >> 32) as u32);
                }
                tlp.push(d.addr as u32 & !3);
                if d.req_type == req::MEM_READ {
                    self.outstanding.push((requester.id() as u8, d.tag));
                }
                tlp
            }
            req::MSG_ATS => {
                let m = Msg::unpack(dws);
                let header = Header {
                    dw0: Dw0 {
                        fmt: fmt_data | FMT_4DW,
                        ty: TYPE_MSG | m.routing,
                        length: m.dwords as u16,
                        ..Dw0::default()
                    },
                    requester,
                    tag: m.tag,
                    be: m.code,
                };
                let [dw0, dw1] = header.encode();
                vec![dw0, dw1, m.header[0], m.header[1]]
            }
            _ => return,
        };
        tlp.extend(data.iter().map(|d| d.swap_bytes()));
        self.outbound.push_back(tlp);
    }
}
