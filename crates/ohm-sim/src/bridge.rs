//! An AXI bridge for `PCIe`, in Rust: the shell a `Device` sits in, on the
//! hard IP's user interface (`axis`), as AMD's AXI Bridge for `PCIe` or the
//! AWS F2 shell is.
//!
//! A `Device` sees its BARs as AXI slaves and makes DMA as an AXI master,
//! each through `Bus`. `AxiBridge` is the standard shell:
//!
//! - `Completer` takes requests from CQ while earlier ones are in progress,
//!   and makes their accesses in order, a read's once the writes before it
//!   are answered, as `PCIe` orders them: a DW at a time to BAR0, an
//!   AXI4-Lite slave, and as bursts to BAR2, an AXI4 one. It completes
//!   reads on CC in parts that end at Max Payload Size boundaries.
//! - `Requester` keeps many bursts in flight, each read request with a tag
//!   of its own, and answers bursts with the same ID in order. A burst's
//!   requests end at boundaries of the Max Payload Size for writes, of the
//!   Max Read Request Size for reads, and around bytes a write leaves out.
//!
//! A custom shell is a `Chip` that uses either, or neither.
//! `pcie_axi_bridge` is the same bridge in RTL.

use crate::atc::{Atc, AtcRequest};
use crate::axi::{AxiError, AxiResult, Burst, MAX_DWS, Op, Response};
use crate::axis::{self, Axis, Cc, CcBeats, Cq, Inbox, Msg, Outbox, Packet, Rc, Rq, RqBeats, req};
use crate::chip::{
    CfgIn, CfgOut, Chip, ChipIn, ChipOut, EthIn, EthOut, LinkIn, LinkOut, MAX_LINKS,
};
use crate::config::MAX_FNS;
use crate::hard_ip::HardIp;
use crate::{Identity, Links};
use pcie_link::tlp::{
    self, AT_TRANSLATED, AT_TRANSLATION_REQUEST, CplStatus, INVALIDATE_COMPLETION,
    INVALIDATE_REQUEST, ROUTE_BY_ID,
};
use std::collections::VecDeque;
use std::ops::Range;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bar {
    /// Each function's, on the AXI4-Lite slave.
    Bar0,
    /// The PF's, on the AXI4 slave.
    Bar2,
    /// A model's, as bursts like BAR2.
    Bar1,
    Bar3,
}

/// An access to a BAR: of one DW to BAR0, of a burst within a 1 KiB
/// boundary to the others.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Access {
    pub bar: Bar,
    pub func: u8,
    pub offset: u64,
    pub op: Op,
}

/// An access to configuration DW `reg` of `func` that the device keeps
/// (`cfg_ext`); a read waits for `Bus::config_read_data`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfigAccess {
    pub func: u8,
    pub reg: u16,
    /// The data and byte enables of a write.
    pub write: Option<(u32, u8)>,
}

/// What a device sees of its shell on a link, and the shell of it: the
/// device calls the methods of the first block, the shell those of the
/// second.
#[derive(Debug, Default)]
pub struct Bus {
    rst_n: bool,
    fn_active: u8,
    masters: u8,
    accesses: VecDeque<Access>,
    results: VecDeque<AxiResult<Vec<u32>>>,
    bursts: VecDeque<Burst>,
    responses: VecDeque<Response>,
    irq: VecDeque<(u8, u8)>,
    config: Option<ConfigAccess>,
    config_data: Option<u32>,
    /// The device has work in progress and needs its clock. It does not to
    /// wait for a burst's response, which the shell keeps it clocked for.
    pub busy: bool,
    /// The host has as many writes as it can hold: the device's wait.
    pub hold_writes: bool,
    /// The MSI-X Table Size each function offers, 0 for the configured one.
    pub msix_table_size: [u8; MAX_FNS],
}

impl Bus {
    pub const fn in_reset(&self) -> bool {
        !self.rst_n
    }

    /// Each function that is enabled and not in FLR.
    pub const fn fn_active(&self) -> u8 {
        self.fn_active
    }

    /// Each function with Bus Master Enable, without which its bursts fail.
    pub const fn bus_master(&self) -> u8 {
        self.masters
    }

    /// The oldest BAR access not yet taken. Accesses are answered with
    /// `respond` in the order they are taken.
    pub fn access(&mut self) -> Option<Access> {
        self.accesses.pop_front()
    }

    /// Answers the oldest access unanswered: a read with its data.
    pub fn respond(&mut self, result: AxiResult<Vec<u32>>) {
        self.results.push_back(result);
    }

    /// Makes `burst`. It stays within a 4 KiB page, or fails with SLVERR.
    pub fn burst(&mut self, burst: Burst) {
        self.bursts.push_back(burst);
    }

    /// A burst's response. A write is answered once its requests are sent,
    /// so an interrupt raised after it follows them.
    pub fn completion(&mut self) -> Option<Response> {
        self.responses.pop_front()
    }

    /// Raises MSI-X `vector` of `func`.
    pub fn interrupt(&mut self, func: u8, vector: u8) {
        self.irq.push_back((func, vector));
    }

    pub const fn config(&mut self) -> Option<ConfigAccess> {
        self.config.take()
    }

    pub const fn config_read_data(&mut self, data: u32) {
        self.config_data = Some(data);
    }
}

impl Bus {
    pub const fn set_state(&mut self, rst_n: bool, fn_active: u8, bus_master: u8) {
        (self.rst_n, self.fn_active, self.masters) = (rst_n, fn_active, bus_master);
    }

    /// Has the device see link `pfs` out of reset, as `cfg` has its functions.
    pub(crate) fn configure(&mut self, pfs: &[Identity], cfg: &CfgIn) {
        let fn_active = (cfg.vf_enable | pf_mask(pfs)) & !cfg.flr_in_process;
        self.set_state(true, fn_active, bus_master(cfg));
    }

    /// Offers `access` to the device, to take with `access`.
    pub fn offer(&mut self, access: Access) {
        self.accesses.push_back(access);
    }

    pub fn take_result(&mut self) -> Option<AxiResult<Vec<u32>>> {
        self.results.pop_front()
    }

    pub fn take_burst(&mut self) -> Option<Burst> {
        self.bursts.pop_front()
    }

    pub fn complete(&mut self, response: Response) {
        self.responses.push_back(response);
    }

    /// A function and vector to raise.
    pub fn take_interrupt(&mut self) -> Option<(u8, u8)> {
        self.irq.pop_front()
    }

    /// Takes `cfg_ext` from the hard IP.
    pub const fn config_in(&mut self, cfg: &CfgIn) {
        if cfg.ext_read_received || cfg.ext_write_received {
            let write = if cfg.ext_write_received {
                Some((cfg.ext_write_data, cfg.ext_write_byte_enable))
            } else {
                None
            };
            self.config = Some(ConfigAccess {
                func: cfg.ext_function_number,
                reg: cfg.ext_register_number,
                write,
            });
        }
    }

    /// Gives the hard IP the device's `cfg_ext` read data and MSI-X Table
    /// Sizes.
    pub fn config_out(&mut self, cfg: &mut CfgOut) {
        cfg.ext_read_data = self.config_data.unwrap_or(0);
        cfg.ext_read_data_valid = self.config_data.take().is_some();
        cfg.msix_table_size = self.msix_table_size;
    }

    /// Whether anything is on it, either way.
    fn traffic(&self) -> bool {
        !(self.accesses.is_empty()
            && self.results.is_empty()
            && self.bursts.is_empty()
            && self.responses.is_empty()
            && self.irq.is_empty()
            && self.config.is_none()
            && self.config_data.is_none())
    }

    /// The device has work in progress, or the shell work of it.
    pub fn pending(&self) -> bool {
        self.busy
            || !self.accesses.is_empty()
            || !self.bursts.is_empty()
            || !self.responses.is_empty()
            || !self.irq.is_empty()
    }
}

/// A device on an AXI bridge.
pub trait Device: std::fmt::Debug + Sized + 'static {
    /// The PFs on each link.
    const LINKS: Links;

    const ETH: bool = false;

    /// The device, dumping a waveform to `trace` if it has one, with
    /// `plusargs` such as `+name=value`.
    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self;

    /// One clock cycle, on the bus of each link and the Ethernet port.
    fn cycle(&mut self, links: &mut [Bus], eth: EthIn) -> EthOut;

    /// The DWs of a beat on the bus it masters.
    fn width(&self) -> usize {
        MAX_DWS
    }

    /// While it is busy, the cycles before the next in which it does
    /// something, if nothing comes on a bus. `TransactionBridge` skips them,
    /// and any in which it is not busy.
    fn wait(&self) -> u64 {
        0
    }

    /// `cycles` cycles go by that are skipped.
    fn skip(&mut self, _cycles: u64) {}

    fn flush_trace(&mut self) {}
}

/// The 64-bit field that leads `dws`, in the byte order of the wire.
fn wire_u64(dws: &[u32]) -> u64 {
    let dw = |i: usize| u64::from(dws.get(i).copied().unwrap_or(0).swap_bytes());
    dw(0) << 32 | dw(1)
}

/// The DWs of a Max Payload Size or Max Read Request Size field.
const fn size_dws(field: u8) -> usize {
    32 << if field > 5 { 5 } else { field }
}

/// The part of DWs `at..end` of a request from DW `first` that ends at the
/// next multiple of `size`.
const fn part(first: u64, at: usize, end: usize, size: usize) -> Range<usize> {
    let skew = ((first + at as u64) % size as u64) as usize;
    let stop = at + size - skew;
    at..if stop < end { stop } else { end }
}

/// The parts of `dws` DWs from DW `first` that end at multiples of `size`.
fn parts(first: u64, dws: usize, size: usize) -> impl Iterator<Item = Range<usize>> {
    let mut at = 0;
    std::iter::from_fn(move || {
        (at < dws).then(|| {
            let p = part(first, at, dws, size);
            at = p.end;
            p
        })
    })
}

/// The requests a write with strobes `strb` from DW `first` makes, of at
/// most `size` DWs that end at its multiples: runs of DWs that a request's
/// byte enables can take, whole but for a first that ends at byte 3 and a
/// last that starts at byte 0. Bytes left out go in no request.
fn writes(first: u64, strb: &[u8], size: usize) -> Vec<Range<usize>> {
    const TO_TOP: [u8; 4] = [0x8, 0xc, 0xe, 0xf];
    const FROM_BOTTOM: [u8; 4] = [0x1, 0x3, 0x7, 0xf];
    let mut runs: Vec<Range<usize>> = Vec::new();
    for (i, &s) in strb.iter().enumerate().filter(|&(_, &s)| s & 0xf != 0) {
        let joins = runs.last().is_some_and(|r| {
            let last = strb[r.end - 1];
            r.end == i
                && !(first + i as u64).is_multiple_of(size as u64)
                && (last == 0xf || r.len() == 1 && TO_TOP.contains(&last))
                && FROM_BOTTOM.contains(&s)
        });
        if joins {
            runs.last_mut().unwrap().end += 1;
        } else {
            runs.push(i..i + 1);
        }
    }
    runs
}

/// A memory request from CQ.
#[derive(Debug, Default)]
struct Target {
    cq: Cq,
    first_be: u8,
    last_be: u8,
    payload: Vec<u32>,
    /// DWs an access takes, to a multiple of which it ends.
    step: usize,
    /// The first DW of the next access to make, and of the next to answer.
    made: usize,
    answered: usize,
    /// The first DW of the completion being gathered, and the data from it.
    from: usize,
    data: Vec<u32>,
    err: bool,
    /// Its last completion is sent.
    done: bool,
}

impl Target {
    const fn dws(&self) -> usize {
        self.cq.dwords as usize
    }

    const fn write(&self) -> bool {
        self.cq.req_type == req::MEM_WRITE
    }

    /// The access from DW `at`.
    const fn access(&self, at: usize) -> Range<usize> {
        part(self.cq.addr >> 2, at, self.dws(), self.step)
    }

    /// The end of the completion being gathered.
    const fn completion_end(&self, mps: usize) -> usize {
        part(self.cq.addr >> 2, self.from, self.dws(), mps).end
    }

    /// Whether an access is still to make: not past the completion a
    /// failure ends.
    const fn wants(&self, mps: usize) -> bool {
        self.made < self.dws() && !self.done && !(self.err && self.made >= self.completion_end(mps))
    }

    /// Whether every access it makes is answered.
    const fn finished(&self) -> bool {
        self.answered == self.made && (self.done || self.write() && self.made == self.dws())
    }

    const fn strobe(&self, dw: usize) -> u8 {
        match dw {
            0 => self.first_be,
            _ if dw == self.dws() - 1 => self.last_be,
            _ => 0xf,
        }
    }

    /// The CC packet of the `n` DWs from `from`, with their data unless
    /// the read failed.
    fn completion(&self, n: usize) -> Packet {
        let status = if self.err {
            CplStatus::CompleterAbort
        } else {
            CplStatus::Success
        };
        let cc = Cc {
            lower_addr: if self.from == 0 {
                tlp::lower_addr(self.cq.addr, self.first_be)
            } else {
                0
            },
            byte_count: tlp::remaining_byte_count(
                self.dws(),
                self.first_be,
                self.last_be,
                self.from,
            ),
            dwords: if self.err { 0 } else { n as u32 },
            status: status.bits(),
            requester: self.cq.requester,
            tag: self.cq.tag,
            completer: u16::from(self.cq.target_function),
            tc: self.cq.tc,
            attr: self.cq.attr,
            ..Default::default()
        };
        let data = if self.err { &[][..] } else { &self.data[..n] };
        Packet::new(&cc.pack(), data)
    }

    /// Takes the data of an access, and the completions it ends.
    fn gather(&mut self, n: usize, result: AxiResult<Vec<u32>>, mps: usize) -> Vec<Packet> {
        self.err |= result.is_err();
        let mut data = result.unwrap_or_default();
        data.resize(n, 0);
        self.data.extend(data);
        let mut cc = Vec::new();
        while !self.done {
            let n = self.completion_end(mps) - self.from;
            if self.data.len() < n {
                break;
            }
            cc.push(self.completion(n));
            self.data.drain(..n);
            self.from += n;
            self.done = self.err || self.from == self.dws();
        }
        cc
    }
}

/// Requests the completer takes before it has answered the first, and
/// accesses it makes before the first is answered.
const CQ_DEPTH: usize = 8;
const ACCESSES: usize = 8;
/// DWs of a BAR2 access at most: 256 beats of a 32-bit bus.
const BURST_DWS: usize = 256;
/// Tags of read requests; the Translation Request's is apart.
const TAGS: usize = 32;
const TAG_TRANSLATION: u8 = 0x80;
/// Bursts the requester keeps in flight.
const FLIGHTS: usize = 16;
const ATC_ENTRIES: usize = 4;

/// The completer: CQ requests as BAR accesses, and reads' completions on
/// CC. A read that fails ends with a Completer Abort of the rest at the
/// next Max Payload Size boundary.
#[derive(Debug, Default)]
pub struct Completer {
    cq: Inbox,
    targets: VecDeque<Target>,
    /// Accesses made and not answered, and the writes of them.
    open: usize,
    writes: usize,
    cc: Outbox<CcBeats>,
    mps: usize,
}

impl Completer {
    pub fn cq_tready(&self) -> bool {
        self.targets.len() < CQ_DEPTH
    }

    pub fn cc(&mut self) -> Axis {
        self.cc.front()
    }

    pub fn busy(&self) -> bool {
        !(self.targets.is_empty() && self.cc.is_empty() && self.cq.is_empty())
    }

    /// One cycle's handshakes, with the hard IP's configuration. Returns
    /// the message a CQ packet ends with, and its payload.
    pub fn take(&mut self, cq: &Axis, cc_tready: bool, cfg: &CfgIn) -> Option<(Msg, Vec<u32>)> {
        self.mps = size_dws(cfg.max_payload);
        self.cc.take(cc_tready);
        if !(cq.tvalid && self.cq_tready()) {
            return None;
        }
        let packet = self.cq.receive(cq)?;
        self.receive(&packet)
    }

    /// Takes a CQ packet; returns it if it is a message, and its payload.
    fn receive(&mut self, packet: &Packet) -> Option<(Msg, Vec<u32>)> {
        let dws = &packet.dws;
        let d = Cq::unpack(dws);
        if d.req_type == req::MSG_ATS {
            return Some((Msg::unpack(dws), dws[4..].to_vec()));
        }
        if d.dwords > 0 && matches!(d.req_type, req::MEM_READ | req::MEM_WRITE) {
            self.targets.push_back(Target {
                cq: d,
                first_be: packet.first_be,
                last_be: packet.last_be,
                payload: dws[4..].to_vec(),
                step: if d.bar_id == 0 { 1 } else { BURST_DWS },
                ..Target::default()
            });
        }
        None
    }

    /// The next access to make.
    pub fn access(&mut self) -> Option<Access> {
        if self.open == ACCESSES {
            return None;
        }
        let mps = self.mps;
        let t = self.targets.iter_mut().find(|t| t.wants(mps))?;
        if !t.write() && self.writes > 0 {
            return None;
        }
        let r = t.access(t.made);
        t.made = r.end;
        self.open += 1;
        let op = if t.write() {
            self.writes += 1;
            let data = r.clone().map(|i| t.payload.get(i).copied().unwrap_or(0));
            Op::Write {
                data: data.collect(),
                strb: r.clone().map(|i| t.strobe(i)).collect(),
            }
        } else {
            Op::Read(r.len())
        };
        let (bar, mask) = (t.cq.bar_id, (1_u64 << t.cq.bar_aperture) - 1);
        Some(Access {
            bar: match bar {
                1 => Bar::Bar1,
                2 => Bar::Bar2,
                3 => Bar::Bar3,
                _ => Bar::Bar0,
            },
            func: t.cq.target_function,
            offset: (t.cq.addr & mask) + 4 * r.start as u64,
            op,
        })
    }

    /// The result of the oldest access unanswered.
    pub fn respond(&mut self, result: AxiResult<Vec<u32>>) {
        let mps = self.mps;
        let Some(t) = self.targets.iter_mut().find(|t| t.answered < t.made) else {
            return;
        };
        let n = t.access(t.answered).len();
        t.answered += n;
        self.open -= 1;
        if t.write() {
            self.writes -= 1;
        } else if !t.done {
            for cc in t.gather(n, result, mps) {
                self.cc.push(cc);
            }
        }
        while self.targets.front().is_some_and(Target::finished) {
            self.targets.pop_front();
        }
    }
}

/// A burst in flight, answered once it is done, and every earlier one in
/// flight of its kind and ID answered.
#[derive(Debug)]
struct Flight {
    seq: u64,
    id: u16,
    wait: Wait,
    err: bool,
}

/// What a burst in flight waits for.
#[derive(Debug)]
enum Wait {
    /// A write: RQ to have sent this many packets, its requests among them.
    Sent(u64),
    /// A read: its requests still open to complete, which fill `data`.
    Reads { open: usize, data: Vec<u32> },
}

impl Flight {
    const fn write(&self) -> bool {
        matches!(self.wait, Wait::Sent(_))
    }

    const fn done(&self, sent: u64) -> bool {
        match self.wait {
            Wait::Sent(end) => sent >= end,
            Wait::Reads { open, .. } => open == 0,
        }
    }

    fn response(self) -> Response {
        let (id, write) = (self.id, self.write());
        let result = match self.wait {
            _ if self.err => Err(AxiError::Slave),
            Wait::Sent(_) => Ok(Vec::new()),
            Wait::Reads { data, .. } => Ok(data),
        };
        Response { id, write, result }
    }
}

/// A read request: the DWs of its burst it fills.
#[derive(Clone, Copy, Debug)]
struct Tag {
    flight: u64,
    next: usize,
    end: usize,
}

/// The requester: bursts as RQ requests through the `Atc`, and the
/// completions of reads from RC. A burst of a function whose Bus Master
/// Enable is clear, or across a 4 KiB page, fails with SLVERR.
#[derive(Debug)]
pub struct Requester {
    rq: Outbox<RqBeats>,
    rc: Inbox,
    atc: Atc,
    queue: VecDeque<Burst>,
    flights: VecDeque<Flight>,
    tags: [Option<Tag>; TAGS],
    seq: u64,
    done: VecDeque<Response>,
}

impl Default for Requester {
    fn default() -> Self {
        Self {
            rq: Outbox::default(),
            rc: Inbox::default(),
            atc: Atc::new(ATC_ENTRIES),
            queue: VecDeque::new(),
            flights: VecDeque::new(),
            tags: [None; TAGS],
            seq: 0,
            done: VecDeque::new(),
        }
    }
}

impl Requester {
    pub fn rq(&mut self) -> Axis {
        self.rq.front()
    }

    pub fn busy(&self) -> bool {
        !(self.queue.is_empty()
            && self.flights.is_empty()
            && self.rq.is_empty()
            && self.rc.is_empty())
            || self.atc.busy()
    }

    /// How far it is with its bursts and requests.
    fn at(&self) -> (usize, usize, u64) {
        (self.queue.len(), self.flights.len(), self.rq.pushed())
    }

    /// A burst's response.
    pub fn completion(&mut self) -> Option<Response> {
        self.done.pop_front()
    }

    /// Makes `burst`, after those before it.
    pub fn start(&mut self, burst: Burst) {
        self.queue.push_back(burst);
    }

    /// An Invalidate Request, from its CQ descriptor and payload.
    pub fn invalidate(&mut self, m: &Msg, payload: &[u32]) {
        let func = (m.header[0] >> 16) as u8;
        (self.atc).invalidate(func, m.requester, m.tag, wire_u64(payload));
    }

    /// One cycle's handshakes, with the hard IP's configuration.
    pub fn take(&mut self, rq_tready: bool, rc: &Axis, cfg: &CfgIn) {
        self.rq.take(rq_tready);
        if rc.tvalid
            && let Some(packet) = self.rc.receive(rc)
        {
            self.receive(&packet.dws, cfg.ats_control_enable);
        }
        self.advance(cfg);
    }

    /// Makes the requests it can, and answers the bursts that are done.
    fn advance(&mut self, cfg: &CfgIn) {
        let bus_master = bus_master(cfg);
        self.atc.update(cfg.ats_control_enable, bus_master);
        if let Some(request) = self.atc.request(!self.flights.is_empty(), bus_master) {
            self.atc.sent(request);
            self.send_atc(request);
        }
        let (mps, mrrs) = (size_dws(cfg.max_payload), size_dws(cfg.max_read_req));
        while self.flights.len() < FLIGHTS
            && let Some(b) = self.queue.front()
        {
            let in_page = (b.addr & 0xfff) as usize + 4 * b.op.dws() <= 0x1000;
            if bus_master >> b.user & 1 == 0 || !in_page {
                let b = self.queue.pop_front().unwrap();
                self.fail(&b);
                continue;
            }
            let write = b.op.is_write();
            let free = || self.tags.iter().filter(|t| t.is_none()).count();
            if !write && parts(b.addr >> 2, b.op.dws(), mrrs).count() > free() {
                break;
            }
            let ats = cfg.ats_control_enable;
            let Some((addr, translated)) =
                self.atc.translate(b.user, write, b.addr, ats, bus_master)
            else {
                break;
            };
            let b = self.queue.pop_front().unwrap();
            self.send_burst(&b, addr, translated, if write { mps } else { mrrs });
        }
        self.answer();
    }

    fn fly(&mut self, id: u16, wait: Wait, err: bool) {
        let seq = self.seq;
        self.seq += 1;
        self.flights.push_back(Flight { seq, id, wait, err });
    }

    /// Fails `burst` without a request.
    fn fail(&mut self, burst: &Burst) {
        let wait = if burst.op.is_write() {
            Wait::Sent(0)
        } else {
            Wait::Reads {
                open: 0,
                data: Vec::new(),
            }
        };
        self.fly(burst.id, wait, true);
    }

    /// Answers the bursts done that no earlier burst of the same kind and
    /// ID in flight holds back.
    fn answer(&mut self) {
        let sent = self.rq.sent();
        let mut held = Vec::new();
        let mut i = 0;
        while let Some(f) = self.flights.get(i) {
            let key = (f.write(), f.id);
            if f.done(sent) && !held.contains(&key) {
                let f = self.flights.remove(i).unwrap();
                self.done.push_back(f.response());
            } else {
                held.push(key);
                i += 1;
            }
        }
    }

    /// `burst`'s requests, to `addr`, each of at most `size` DWs.
    fn send_burst(&mut self, burst: &Burst, addr: u64, translated: bool, size: usize) {
        let first = addr >> 2;
        let rq = |n: usize, at: usize, req_type, tag| Rq {
            at: if translated { AT_TRANSLATED } else { 0 },
            addr: (addr & !3) + 4 * at as u64,
            dwords: n as u32,
            req_type,
            requester: u16::from(burst.user),
            tag,
            ..Rq::default()
        };
        let wait = match &burst.op {
            Op::Read(dws) => {
                let mut open = 0;
                for part in parts(first, *dws, size) {
                    let tag = self.tags.iter().position(Option::is_none).unwrap();
                    self.tags[tag] = Some(Tag {
                        flight: self.seq,
                        next: part.start,
                        end: part.end,
                    });
                    let n = part.len();
                    let desc = rq(n, part.start, req::MEM_READ, tag as u8).pack();
                    self.send(&desc, &[], 0xf, if n == 1 { 0 } else { 0xf });
                    open += 1;
                }
                let data = vec![0; *dws];
                Wait::Reads { open, data }
            }
            Op::Write { data, strb } => {
                for r in writes(first, strb, size) {
                    let last = if r.len() == 1 { 0 } else { strb[r.end - 1] };
                    let desc = rq(r.len(), r.start, req::MEM_WRITE, 0).pack();
                    self.send(&desc, &data[r.clone()], strb[r.start], last);
                }
                Wait::Sent(self.rq.pushed())
            }
        };
        self.fly(burst.id, wait, false);
    }

    fn send_atc(&mut self, request: AtcRequest) {
        match request {
            AtcRequest::Translation { func, page } => {
                let rq = Rq {
                    at: AT_TRANSLATION_REQUEST,
                    addr: page << 12,
                    dwords: 2,
                    req_type: req::MEM_READ,
                    requester: u16::from(func),
                    tag: TAG_TRANSLATION,
                    ..Rq::default()
                };
                self.send(&rq.pack(), &[], 0xf, 0xf);
            }
            AtcRequest::Completion { func, ta, itags } => {
                let m = Msg {
                    header: [u32::from(ta) << 16 | 1, itags],
                    req_type: req::MSG_ATS,
                    requester: u16::from(func),
                    code: INVALIDATE_COMPLETION,
                    routing: ROUTE_BY_ID,
                    ..Msg::default()
                };
                self.send(&m.pack(), &[], 0, 0);
            }
        }
    }

    fn send(&mut self, desc: &[u32; 4], payload: &[u32], first_be: u8, last_be: u8) {
        self.rq
            .push(Packet::request(desc, payload, first_be, last_be));
    }

    fn receive(&mut self, dws: &[u32], ats_enable: u8) {
        if dws.len() < 3 {
            return;
        }
        let d = Rc::unpack(dws);
        let data = &dws[3..dws.len().min(3 + d.dwords as usize)];
        if d.tag == TAG_TRANSLATION {
            let mut status = CplStatus::from(d.status);
            if status == CplStatus::Success && data.len() != 2 {
                status = CplStatus::CompleterAbort;
            }
            self.atc.complete(status, wire_u64(data), ats_enable);
            return;
        }
        let tag = usize::from(d.tag);
        let Some(t) = self.tags.get_mut(tag).and_then(Option::as_mut) else {
            return;
        };
        let Some(f) = self.flights.iter_mut().find(|f| f.seq == t.flight) else {
            return;
        };
        let Wait::Reads { open, data: into } = &mut f.wait else {
            return;
        };
        let n = data.len().min(t.end - t.next);
        into[t.next..t.next + n].copy_from_slice(&data[..n]);
        t.next += n;
        f.err |= d.error_code != axis::rc_error::NORMAL;
        if d.request_completed {
            self.tags[tag] = None;
            *open -= 1;
        }
    }
}

/// A bit for each of `pfs`, the link's functions from 0.
pub const fn pf_mask(pfs: &[Identity]) -> u8 {
    u8::MAX >> (MAX_FNS - pfs.len())
}

/// Each function with Bus Master Enable.
fn bus_master(cfg: &CfgIn) -> u8 {
    (0..MAX_FNS as u32).fold(0, |all, f| {
        all | u8::from(cfg.function_status >> (4 * f + 2) & 1 != 0) << f
    })
}

/// The standard shell: on each link, `Completer` and `Requester` between
/// the hard IP and device `D`.
///
/// `D` keeps any capabilities of its own on `cfg_ext`.
#[derive(Debug)]
pub struct AxiBridge<D> {
    pub device: D,
    buses: [Bus; MAX_LINKS],
    bridges: [Bridge; MAX_LINKS],
}

/// What a cycle of `Bridge::pass` did.
#[derive(Debug)]
pub(crate) struct Passed {
    /// The TLP the hard IP sent.
    pub(crate) sent: Option<Vec<u32>>,
    /// The shell or device has work in progress.
    pub(crate) busy: bool,
    /// The cycles before the next in which the shell does something, if the
    /// device and the link do not.
    pub(crate) wait: u64,
}

/// A link's half of the shell.
#[derive(Debug, Default)]
pub(crate) struct Bridge {
    completer: Completer,
    requester: Requester,
}

impl Bridge {
    /// The link's outputs, given the device's cycle on `bus`, and whether
    /// the shell or device has work in progress on it.
    fn cycle(&mut self, bus: &mut Bus, input: &LinkIn) -> (LinkOut, bool) {
        self.take(bus);

        let irq = bus.take_interrupt();
        let mut out = LinkOut {
            cq_tready: self.completer.cq_tready(),
            cc: self.completer.cc(),
            rq: self.requester.rq(),
            rc_tready: true,
            cfg: CfgOut {
                flr_done: input.cfg.flr_in_process,
                interrupt_msix_int: irq.is_some(),
                interrupt_msi_function_number: irq.map_or(0, |(f, _)| f),
                interrupt_msix_data: irq.map_or(0, |(_, v)| u32::from(v)),
                ..CfgOut::default()
            },
        };
        bus.config_out(&mut out.cfg);

        if let Some((m, payload)) = self.completer.take(&input.cq, input.cc_tready, &input.cfg)
            && m.code == INVALIDATE_REQUEST
        {
            self.requester.invalidate(&m, &payload);
        }
        self.requester.take(input.rq_tready, &input.rc, &input.cfg);
        self.give(bus);
        let busy = self.busy(bus) || irq.is_some();
        (out, busy)
    }
}

impl Bridge {
    /// Takes the device's results and bursts from `bus`.
    fn take(&mut self, bus: &mut Bus) {
        while let Some(result) = bus.take_result() {
            self.completer.respond(result);
        }
        while let Some(burst) = bus.take_burst() {
            self.requester.start(burst);
        }
    }

    /// Gives the device its bursts' responses and its accesses on `bus`.
    fn give(&mut self, bus: &mut Bus) {
        while let Some(response) = self.requester.completion() {
            bus.complete(response);
        }
        while let Some(access) = self.completer.access() {
            bus.offer(access);
        }
    }

    /// `cycle` in whole packets, between the hard IP, which gave `cfg`, and
    /// `bus`: each takes the cycles its beats do.
    pub(crate) fn pass(
        &mut self,
        bus: &mut Bus,
        hard_ip: &mut HardIp,
        cfg: &CfgIn,
        stall: bool,
    ) -> Passed {
        let before = self.requester.at();
        let mut moved = bus.traffic();
        self.take(bus);
        let irq = bus.take_interrupt();
        let mut out = CfgOut {
            flr_done: cfg.flr_in_process,
            interrupt_msix_int: irq.is_some(),
            interrupt_msi_function_number: irq.map_or(0, |(f, _)| f),
            interrupt_msix_data: irq.map_or(0, |(_, v)| u32::from(v)),
            ..CfgOut::default()
        };
        bus.config_out(&mut out);

        self.completer.mps = size_dws(cfg.max_payload);
        let (cq, rc) = hard_ip.pass(self.completer.cq_tready());
        let cc = self.completer.cc.pass(!stall);
        let rq = self.requester.rq.pass(!stall);
        moved |= [&cq, &rc, &cc, &rq].iter().any(|p| p.is_some());
        if let Some((m, payload)) = cq.and_then(|cq| self.completer.receive(&cq))
            && m.code == INVALIDATE_REQUEST
        {
            self.requester.invalidate(&m, &payload);
        }
        if let Some(rc) = rc {
            (self.requester).receive(&rc.dws, cfg.ats_control_enable);
        }
        self.requester.advance(cfg);
        self.give(bus);
        let busy = self.busy(bus) || irq.is_some();
        let sent = hard_ip.finish(cc, rq, &out, stall);

        // The next cycle does as this one did, unless something moved in it
        // or will in that.
        moved |= stall || sent.is_some() || bus.traffic() || self.requester.at() != before;
        let wait = if moved {
            0
        } else {
            (hard_ip.wait(self.completer.cq_tready()))
                .min(self.completer.cc.wait())
                .min(self.requester.rq.wait())
        };
        Passed { sent, busy, wait }
    }

    /// `cycles` cycles, of those `pass` said to wait.
    pub(crate) fn skip(&mut self, hard_ip: &mut HardIp, cycles: u64) {
        hard_ip.skip(self.completer.cq_tready(), cycles);
        self.completer.cc.skip(cycles);
        self.requester.rq.skip(cycles);
    }

    /// Whether the shell or device has work in progress on the link.
    fn busy(&self, bus: &Bus) -> bool {
        bus.pending() || self.completer.busy() || self.requester.busy()
    }
}

impl<D: Device> Chip for AxiBridge<D> {
    const LINKS: Links = D::LINKS;
    const ETH: bool = D::ETH;

    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self {
        const { assert!(D::LINKS.len() <= MAX_LINKS) };
        Self {
            device: D::new(trace, plusargs),
            buses: Default::default(),
            bridges: Default::default(),
        }
    }

    fn cycle(&mut self, input: &ChipIn) -> ChipOut {
        let links = D::LINKS.len();
        for (((bus, bridge), l), pfs) in (self.buses.iter_mut().zip(&mut self.bridges))
            .zip(&input.links)
            .zip(D::LINKS)
        {
            if l.rst_n {
                bus.configure(pfs, &l.cfg);
            } else {
                (*bus, *bridge) = Default::default();
            }
            bus.config_in(&l.cfg);
        }
        let mut out = ChipOut {
            eth: self.device.cycle(&mut self.buses[..links], input.eth),
            ..ChipOut::default()
        };
        for i in 0..links {
            let (link, busy) = self.bridges[i].cycle(&mut self.buses[i], &input.links[i]);
            out.links[i] = link;
            out.clkreq |= busy;
        }
        out
    }

    fn flush_trace(&mut self) {
        self.device.flush_trace();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_end_at_multiples_of_their_size() {
        let p: Vec<_> = parts(30, 40, 32).collect();
        assert_eq!(p, [0..2, 2..34, 34..40]);
        assert_eq!(parts(0, 0, 32).count(), 0);
    }

    #[test]
    fn writes_go_around_bytes_left_out() {
        assert_eq!(writes(0, &[0xf; 4], 32), vec![0..4]);
        assert_eq!(
            writes(0, &[0xc, 0xf, 0x1], 32),
            vec![0..3],
            "ends byte enables take"
        );
        assert_eq!(
            writes(0, &[0xf, 0x6, 0xf], 32),
            [0..1, 1..2, 2..3],
            "a hole"
        );
        assert_eq!(writes(0, &[0, 0xf, 0xf, 0], 32), vec![1..3], "DWs left out");
        assert_eq!(
            writes(0, &[0x3, 0xf], 32),
            [0..1, 1..2],
            "a first that ends below byte 3"
        );
        assert_eq!(
            writes(30, &[0xf; 4], 32),
            [0..2, 2..4],
            "at the size's multiples"
        );
    }
}
