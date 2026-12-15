//! An AXI bridge for `PCIe`, in Rust: the shell a `Device` sits in, on the
//! hard IP's user interface (`axis`), as AMD's AXI Bridge for `PCIe` or the
//! AWS F2 shell is.
//!
//! A `Device` sees its BARs as AXI slaves and makes DMA as an AXI master,
//! each through `Bus`, a burst's `user` its function. `AxiBridge` is the standard shell: `Completer` turns
//! CQ requests into one access a DW and completes reads on CC, each
//! completion ending at a 128-byte boundary; `Requester` turns bursts into
//! RQ requests that end at 128-byte boundaries and reads' RC completions
//! back into data. A custom shell is a `Chip` that uses either, or neither.
//!
//! `pcie_axi_bridge` is the same bridge in RTL.

use crate::Identity;
use crate::atc::{Atc, AtcRequest};
use crate::axi::{AxiError, AxiResult, Burst, Response};
use crate::axis::{self, Axis, Cc, Cq, Msg, Rc, Rq, cq_user, req, rq_user};
use crate::chip::{CfgIn, CfgOut, Chip, ChipIn, ChipOut, EthIn, EthOut};
use crate::config::MAX_FNS;
use std::collections::VecDeque;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bar {
    /// Each function's, on the AXI4-Lite slave.
    Bar0,
    /// The PF's, on the AXI4 slave.
    Bar2,
}

/// A one-DW access to a BAR.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub bar: Bar,
    pub func: u8,
    pub offset: u64,
    /// The data and strobes of a write.
    pub write: Option<(u32, u8)>,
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

/// What a device sees of its shell, and the shell of it: the device calls
/// the methods of the first block, the shell those of the second.
#[derive(Debug, Default)]
pub struct Bus {
    rst_n: bool,
    fn_active: u8,
    access: Option<Access>,
    response: Option<AxiResult<u32>>,
    bursts: VecDeque<Burst>,
    done: VecDeque<Response>,
    irq: VecDeque<(u8, u8)>,
    config: Option<ConfigAccess>,
    config_data: Option<u32>,
    /// The device has work in progress and needs its clock.
    pub busy: bool,
    /// The MSI-X Table Size each function offers, 0 for the configured one.
    pub msix_table_size: [u8; MAX_FNS],
    pub eth_in: EthIn,
    pub eth_out: EthOut,
}

impl Bus {
    pub const fn in_reset(&self) -> bool {
        !self.rst_n
    }

    /// Each function that is enabled and not in FLR.
    pub const fn fn_active(&self) -> u8 {
        self.fn_active
    }

    /// The BAR access the shell waits on, for `respond` to answer.
    pub const fn access(&mut self) -> Option<Access> {
        self.access.take()
    }

    /// Answers the last access, a read with its data.
    pub const fn respond(&mut self, response: AxiResult<u32>) {
        self.response = Some(response);
    }

    /// Makes `burst` after those before it.
    pub fn burst(&mut self, burst: Burst) {
        self.bursts.push_back(burst);
    }

    /// The response to the oldest burst not yet answered: a read's data, a
    /// write's none. A write is answered once its requests are sent, so an
    /// interrupt raised after it follows them.
    pub fn completion(&mut self) -> Option<Response> {
        self.done.pop_front()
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
    pub const fn set_state(&mut self, rst_n: bool, fn_active: u8) {
        (self.rst_n, self.fn_active) = (rst_n, fn_active);
    }

    /// Offers `access` to the device, to take with `access`.
    pub const fn offer(&mut self, access: Access) {
        self.access = Some(access);
    }

    pub const fn take_response(&mut self) -> Option<AxiResult<u32>> {
        self.response.take()
    }

    pub fn take_burst(&mut self) -> Option<Burst> {
        self.bursts.pop_front()
    }

    /// Answers the oldest burst taken.
    pub fn complete(&mut self, response: Response) {
        self.done.push_back(response);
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
        cfg.msix_table_size =
            (self.msix_table_size.iter().rev()).fold(0, |all, &v| all << 6 | u64::from(v & 0x3f));
    }

    /// The device has work in progress, or the shell work of it.
    pub fn pending(&self) -> bool {
        self.busy || !self.bursts.is_empty() || !self.done.is_empty() || !self.irq.is_empty()
    }
}

/// A device on an AXI bridge.
pub trait Device: std::fmt::Debug + Sized + 'static {
    const IDENTITY: Identity;

    const ETH: bool = false;

    /// The device, dumping a waveform to `trace` if it has one, with
    /// `plusargs` such as `+name=value`.
    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self;

    /// One clock cycle.
    fn cycle(&mut self, bus: &mut Bus);

    fn flush_trace(&mut self) {}
}

/// Beats waiting to go out on a stream.
#[derive(Debug, Default)]
struct Outbox(VecDeque<Axis>);

impl Outbox {
    fn front(&self) -> Axis {
        self.0.front().copied().unwrap_or_default()
    }

    fn take(&mut self, tready: bool) {
        if tready {
            self.0.pop_front();
        }
    }
}

/// A CQ packet as it arrives.
#[derive(Debug, Default)]
struct Inbox {
    dws: Vec<u32>,
    user: u128,
}

impl Inbox {
    /// The packet `beat` ends, with its first beat's `tuser`.
    fn receive(&mut self, beat: &Axis) -> Option<(Vec<u32>, u128)> {
        if self.dws.is_empty() {
            self.user = beat.tuser;
        }
        self.dws.extend(axis::dws(beat));
        beat.tlast
            .then(|| (std::mem::take(&mut self.dws), self.user))
    }
}

/// The first byte that `be` enables, 0 for none.
const fn first_byte(be: u8) -> u32 {
    if be == 0 { 0 } else { be.trailing_zeros() }
}

/// A memory request from CQ, one DW at a time.
#[derive(Debug)]
struct Target {
    cq: Cq,
    first_be: u8,
    last_be: u8,
    payload: Vec<u32>,
    dw: usize,
    /// The first DW of the completion being gathered.
    from: usize,
    data: Vec<u32>,
    err: bool,
    waiting: bool,
}

impl Target {
    const fn dws(&self) -> usize {
        self.cq.dwords as usize
    }

    const fn strobe(&self, dw: usize) -> u8 {
        match dw {
            0 => self.first_be,
            _ if dw == self.dws() - 1 => self.last_be,
            _ => 0xf,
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

    /// The CC packet of DWs `from..=dw`, with their data unless the read
    /// failed.
    fn completion(&self) -> Vec<Axis> {
        let first = self.from == 0;
        let skipped = first_byte(self.first_be);
        let cc = Cc {
            lower_addr: if first {
                (self.cq.addr as u8 & 0x7c) | skipped as u8
            } else {
                0
            },
            byte_count: if first {
                self.byte_count()
            } else {
                self.byte_count() + skipped - 4 * self.from as u32
            },
            dwords: if self.err { 0 } else { self.data.len() as u32 },
            status: if self.err { CPL_CA } else { CPL_SC },
            requester: self.cq.requester,
            tag: self.cq.tag,
            completer: u16::from(self.cq.target_function),
            tc: self.cq.tc,
            attr: self.cq.attr,
            ..Default::default()
        };
        let data = if self.err { &[][..] } else { &*self.data };
        let dws: Vec<u32> = cc.pack().into_iter().chain(data.iter().copied()).collect();
        axis::beats(&dws, |_, _| 0)
    }
}

const CPL_SC: u32 = 0b000;
const CPL_CA: u32 = 0b100;
const INVALIDATE_REQUEST: u8 = 0x01;
const INVALIDATE_COMPLETION: u8 = 0x02;
const ROUTE_ID: u32 = 0b010;
const AT_TRANSLATION_REQUEST: u32 = 0b01;
const AT_TRANSLATED: u32 = 0b10;
/// The tag of Translation Requests; bursts' requests take tags from 0.
const TAG_TRANSLATION: u8 = 0x80;
const ATC_ENTRIES: usize = 4;
/// DWs to a 128-byte boundary: the Read Completion Boundary, and where
/// requests end so none exceeds the Max Payload Size.
const BOUNDARY_DW: u64 = 32;

/// The completer: CQ requests as BAR accesses, one DW at a time, and reads'
/// completions on CC. A read that fails ends with a Completer Abort of the
/// rest at the next 128-byte boundary.
#[derive(Debug, Default)]
pub struct Completer {
    cq: Inbox,
    target: Option<Target>,
    cc: Outbox,
}

impl Completer {
    pub fn cq_tready(&self) -> bool {
        self.target.is_none() && self.cc.0.is_empty()
    }

    pub fn cc(&self) -> Axis {
        self.cc.front()
    }

    pub fn busy(&self) -> bool {
        self.target.is_some() || !self.cc.0.is_empty() || !self.cq.dws.is_empty()
    }

    /// One cycle's handshakes. Returns the message a CQ packet ends with,
    /// and its payload.
    pub fn take(&mut self, cq: &Axis, cc_tready: bool) -> Option<(Msg, Vec<u32>)> {
        self.cc.take(cc_tready);
        if !(cq.tvalid && self.cq_tready()) {
            return None;
        }
        let (dws, user) = self.cq.receive(cq)?;
        let d = Cq::unpack(&dws);
        if d.req_type == req::MSG_ATS {
            return Some((Msg::unpack(&dws), dws[4..].to_vec()));
        }
        let be = |at: u32| (user >> at & 0xf) as u8;
        if d.dwords > 0 && matches!(d.req_type, req::MEM_READ | req::MEM_WRITE) {
            self.target = Some(Target {
                cq: d,
                first_be: be(cq_user::FIRST_BE),
                last_be: be(cq_user::LAST_BE),
                payload: dws[4..].to_vec(),
                dw: 0,
                from: 0,
                data: Vec::new(),
                err: false,
                waiting: false,
            });
        }
        None
    }

    /// The next access to make.
    pub fn access(&mut self) -> Option<Access> {
        let t = self.target.as_mut().filter(|t| !t.waiting)?;
        t.waiting = true;
        let mask = (1_u64 << t.cq.bar_aperture) - 1;
        let write = t.cq.req_type == req::MEM_WRITE;
        Some(Access {
            bar: if t.cq.bar_id == 2 {
                Bar::Bar2
            } else {
                Bar::Bar0
            },
            func: t.cq.target_function,
            offset: (t.cq.addr & mask) + 4 * t.dw as u64,
            write: write.then(|| (t.payload.get(t.dw).copied().unwrap_or(0), t.strobe(t.dw))),
        })
    }

    /// The response to the last access.
    pub fn respond(&mut self, response: AxiResult<u32>) {
        let Some(t) = self.target.as_mut() else {
            return;
        };
        t.waiting = false;
        let last = t.dw + 1 == t.dws();
        if t.cq.req_type == req::MEM_WRITE {
            t.dw += 1;
            if last {
                self.target = None;
            }
            return;
        }
        t.err |= response.is_err();
        t.data.push(response.unwrap_or(0));
        let boundary = ((t.cq.addr >> 2) + t.dw as u64 + 1).is_multiple_of(BOUNDARY_DW);
        t.dw += 1;
        if last || boundary {
            self.cc.0.extend(t.completion());
            t.from = t.dw;
            t.data.clear();
            if last || t.err {
                self.target = None;
            }
        }
    }
}

/// A burst in flight: a read's data, which tag fills which beats.
#[derive(Debug)]
struct Flight {
    write: bool,
    data: Vec<u32>,
    /// Each tag's next beat and end, and whether it is complete.
    tags: Vec<(usize, usize, bool)>,
    err: bool,
}

/// The requester: bursts as RQ requests through the `Atc`, and the
/// completions of reads from RC. Bursts go one at a time, and fail with
/// SLVERR while their function's Bus Master Enable is clear.
#[derive(Debug)]
pub struct Requester {
    rq: Outbox,
    rc: Inbox,
    atc: Atc,
    burst: Option<Burst>,
    flight: Option<Flight>,
    done: VecDeque<Response>,
}

impl Default for Requester {
    fn default() -> Self {
        Self {
            rq: Outbox::default(),
            rc: Inbox::default(),
            atc: Atc::new(ATC_ENTRIES),
            burst: None,
            flight: None,
            done: VecDeque::new(),
        }
    }
}

impl Requester {
    pub fn rq(&self) -> Axis {
        self.rq.front()
    }

    pub const fn idle(&self) -> bool {
        self.burst.is_none() && self.flight.is_none()
    }

    pub fn busy(&self) -> bool {
        !self.idle() || !self.rq.0.is_empty() || !self.rc.dws.is_empty() || self.atc.busy()
    }

    /// The response to the oldest burst not yet answered.
    pub fn completion(&mut self) -> Option<Response> {
        self.done.pop_front()
    }

    /// Starts `burst`, when `idle`.
    pub fn start(&mut self, burst: Burst) {
        self.burst = Some(burst);
    }

    /// An Invalidate Request, from its CQ descriptor and payload.
    pub fn invalidate(&mut self, m: &Msg, payload: &[u32]) {
        let wire = |i: usize| u64::from(payload.get(i).copied().unwrap_or(0).swap_bytes());
        let func = (m.header[0] >> 16) as u8;
        self.atc
            .invalidate(func, m.requester, m.tag, wire(0) << 32 | wire(1));
    }

    /// One cycle's handshakes, with the hard IP's configuration status.
    pub fn take(&mut self, rq_tready: bool, rc: &Axis, cfg: &CfgIn) {
        self.rq.take(rq_tready);
        if rc.tvalid
            && let Some((dws, _)) = self.rc.receive(rc)
        {
            self.receive(&dws, cfg.ats_control_enable);
        }
        let bus_master = (0..MAX_FNS as u32).fold(0, |all, f| {
            all | u8::from(cfg.function_status >> (4 * f + 2) & 1 != 0) << f
        });
        self.atc.update(cfg.ats_control_enable, bus_master);
        if let Some(request) = self.atc.request(self.flight.is_some(), bus_master) {
            self.atc.sent(request);
            self.send_atc(request);
        }
        if self.flight.is_none()
            && let Some(burst) = self.burst.take()
        {
            let (user, addr, write) = match &burst {
                Burst::Read { user, addr, .. } => (*user, *addr, false),
                Burst::Write { user, addr, .. } => (*user, *addr, true),
            };
            if bus_master >> user & 1 == 0 {
                self.done.push_back(Err(AxiError::Slave));
            } else if let Some((addr, translated)) =
                self.atc
                    .translate(user, write, addr, cfg.ats_control_enable, bus_master)
            {
                self.send_burst(burst, addr, translated);
            } else {
                self.burst = Some(burst);
            }
        }
        if let Some(f) = &self.flight
            && (f.write && self.rq.0.is_empty() || !f.write && f.tags.iter().all(|t| t.2))
        {
            let f = self.flight.take().unwrap();
            self.done.push_back(if f.err {
                Err(AxiError::Slave)
            } else if f.write {
                Ok(Vec::new())
            } else {
                Ok(f.data)
            });
        }
    }

    /// `burst`'s requests, to `addr`.
    fn send_burst(&mut self, burst: Burst, addr: u64, translated: bool) {
        let (func, beats, data, strb) = match burst {
            Burst::Read { user, beats, .. } => (user, beats, None, None),
            Burst::Write {
                user, data, strb, ..
            } => (user, data.len(), Some(data), Some(strb)),
        };
        let mut tags = Vec::new();
        let mut at = 0;
        while at < beats {
            let a = (addr & !3) + 4 * at as u64;
            let n = (beats - at).min((BOUNDARY_DW - (a >> 2) % BOUNDARY_DW) as usize);
            let be = |i: usize| strb.as_ref().map_or(0xf, |s| s[i]);
            let rq = Rq {
                at: if translated { AT_TRANSLATED } else { 0 },
                addr: a,
                dwords: n as u32,
                req_type: if data.is_some() {
                    req::MEM_WRITE
                } else {
                    req::MEM_READ
                },
                requester: u16::from(func),
                tag: tags.len() as u8,
                ..Rq::default()
            };
            let payload = data.as_ref().map_or(&[][..], |d| &d[at..at + n]);
            self.send(
                &rq.pack(),
                payload,
                be(at),
                if n == 1 { 0 } else { be(at + n - 1) },
            );
            tags.push((at, at + n, false));
            at += n;
        }
        let write = data.is_some();
        self.flight = Some(Flight {
            write,
            data: vec![0; beats],
            tags,
            err: false,
        });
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
                    routing: ROUTE_ID,
                    ..Msg::default()
                };
                self.send(&m.pack(), &[], 0, 0);
            }
        }
    }

    fn send(&mut self, desc: &[u32; 4], payload: &[u32], first_be: u8, last_be: u8) {
        let dws: Vec<u32> = desc.iter().chain(payload).copied().collect();
        let user =
            u128::from(first_be) << rq_user::FIRST_BE | u128::from(last_be) << rq_user::LAST_BE;
        self.rq
            .0
            .extend(axis::beats(&dws, |at, _| if at == 0 { user } else { 0 }));
    }

    fn receive(&mut self, dws: &[u32], ats_enable: u8) {
        if dws.len() < 3 {
            return;
        }
        let d = Rc::unpack(dws);
        let data = &dws[3..dws.len().min(3 + d.dwords as usize)];
        if d.tag == TAG_TRANSLATION {
            let status = if d.status == 0 && data.len() != 2 {
                0b100
            } else {
                d.status
            };
            let wire = |i: usize| u64::from(data.get(i).copied().unwrap_or(0).swap_bytes());
            self.atc
                .complete(status, wire(0) << 32 | wire(1), ats_enable);
            return;
        }
        let Some(f) = self.flight.as_mut().filter(|f| !f.write) else {
            return;
        };
        let Some((next, end, complete)) = f.tags.get_mut(usize::from(d.tag)) else {
            return;
        };
        let n = data.len().min(*end - *next);
        f.data[*next..*next + n].copy_from_slice(&data[..n]);
        *next += n;
        f.err |= d.error_code != axis::rc_error::NORMAL;
        *complete |= d.request_completed;
    }
}

/// The standard shell: `Completer` and `Requester` between the hard IP and
/// device `D`.
///
/// `D` keeps any capabilities of its own on `cfg_ext`.
#[derive(Debug)]
pub struct AxiBridge<D> {
    pub device: D,
    bus: Bus,
    completer: Completer,
    requester: Requester,
    waiting: bool,
}

impl<D: Device> AxiBridge<D> {
    fn reset(&mut self) {
        let bus = std::mem::take(&mut self.bus);
        self.bus.eth_in = bus.eth_in;
        self.completer = Completer::default();
        self.requester = Requester::default();
        self.waiting = false;
    }
}

impl<D: Device> Chip for AxiBridge<D> {
    const IDENTITY: Identity = D::IDENTITY;
    const ETH: bool = D::ETH;

    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self {
        Self {
            device: D::new(trace, plusargs),
            bus: Bus::default(),
            completer: Completer::default(),
            requester: Requester::default(),
            waiting: false,
        }
    }

    fn cycle(&mut self, input: &ChipIn) -> ChipOut {
        if !input.rst_n {
            self.reset();
        }
        let fn_active = (input.cfg.vf_enable | 1) & !input.cfg.flr_in_process;
        self.bus
            .set_state(input.rst_n, if input.rst_n { fn_active } else { 0 });
        self.bus.eth_in = input.eth;
        self.bus.config_in(&input.cfg);
        self.device.cycle(&mut self.bus);
        if let Some(response) = self.bus.take_response() {
            self.completer.respond(response);
            self.waiting = false;
        }
        if self.requester.idle()
            && let Some(burst) = self.bus.take_burst()
        {
            self.requester.start(burst);
        }

        let irq = self.bus.take_interrupt();
        let mut out = ChipOut {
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
            eth: self.bus.eth_out,
            ..ChipOut::default()
        };
        self.bus.config_out(&mut out.cfg);

        if let Some((m, payload)) = self.completer.take(&input.cq, input.cc_tready)
            && m.code == INVALIDATE_REQUEST
        {
            self.requester.invalidate(&m, &payload);
        }
        self.requester.take(input.rq_tready, &input.rc, &input.cfg);
        while let Some(response) = self.requester.completion() {
            self.bus.complete(response);
        }
        if !self.waiting
            && let Some(access) = self.completer.access()
        {
            self.bus.offer(access);
            self.waiting = true;
        }
        out.clkreq =
            self.bus.pending() || self.completer.busy() || self.requester.busy() || irq.is_some();
        out
    }

    fn flush_trace(&mut self) {
        self.device.flush_trace();
    }
}
