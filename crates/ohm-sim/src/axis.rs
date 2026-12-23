//! The user interface of AMD's `UltraScale+` `PCIe` integrated block (PG213):
//! four AXI4-Stream interfaces, 64 bits wide, DWORD-aligned, without
//! straddling.
//!
//! - CQ, Completer reQuest: requests from the link to the user, a 4-DW
//!   descriptor and their payload.
//! - CC, Completer Completion: the user's completions of them, a 3-DW
//!   descriptor and their payload.
//! - RQ, Requester reQuest: the user's own requests, a 4-DW descriptor and
//!   their payload.
//! - RC, Requester Completion: their completions, a 3-DW descriptor and
//!   their payload.
//!
//! A beat carries two DWs, `tkeep` a bit for each; payload DWs are little
//! endian, byte 0 in bits 7:0. Parity is not generated.

use std::collections::VecDeque;
use std::marker::PhantomData;

/// One beat of an AXI4-Stream interface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Axis {
    pub tvalid: bool,
    pub tdata: u64,
    pub tkeep: u8,
    pub tlast: bool,
    pub tuser: u128,
}

/// Request Type, in CQ and RQ descriptors.
pub mod req {
    pub const MEM_READ: u32 = 0b0000;
    pub const MEM_WRITE: u32 = 0b0001;
    /// An ATS message: Invalidate Request or Completion, Page Request.
    pub const MSG_ATS: u32 = 0b1110;
}

/// Error Code, in RC descriptors.
pub mod rc_error {
    pub const NORMAL: u32 = 0b0000;
    pub const BAD_STATUS: u32 = 0b0010;
}

/// `tuser` bits of the CQ interface.
pub mod cq_user {
    pub const FIRST_BE: u32 = 0;
    pub const LAST_BE: u32 = 4;
    pub const BYTE_EN: u32 = 8;
    pub const SOP: u32 = 40;
}

/// `tuser` bits of the RC interface.
pub mod rc_user {
    pub const BYTE_EN: u32 = 0;
    pub const IS_SOP: u32 = 32;
    pub const IS_EOP: u32 = 34;
    pub const EOP_PTR: u32 = 35;
}

/// `tuser` bits of the RQ interface.
pub mod rq_user {
    pub const FIRST_BE: u32 = 0;
    pub const LAST_BE: u32 = 4;
}

/// The beats a packet of `dws` takes.
const fn beat_count(dws: &[u32]) -> usize {
    dws.len().div_ceil(2)
}

/// The beats of a packet, `user` giving each one's `tuser` from its first
/// DW's index and the number of DWs it carries.
pub fn beats<F: Fn(usize, usize) -> u128>(dws: &[u32], user: F) -> Vec<Axis> {
    let n = beat_count(dws);
    (0..n)
        .map(|i| {
            let lanes = &dws[2 * i..dws.len().min(2 * i + 2)];
            Axis {
                tvalid: true,
                tdata: lanes.iter().rev().fold(0, |d, &dw| d << 32 | u64::from(dw)),
                tkeep: (1 << lanes.len()) - 1,
                tlast: i == n - 1,
                tuser: user(2 * i, lanes.len()),
            }
        })
        .collect()
}

/// The DWs a beat carries.
pub fn dws(beat: &Axis) -> impl Iterator<Item = u32> + '_ {
    (0..2)
        .filter(|lane| beat.tkeep >> lane & 1 != 0)
        .map(|lane| (beat.tdata >> (32 * lane)) as u32)
}

/// A packet of an interface: its descriptor and payload, and, of a request,
/// the byte enables of the first and last DWs of its payload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Packet {
    pub dws: Vec<u32>,
    pub first_be: u8,
    pub last_be: u8,
}

impl Packet {
    /// `desc` and `payload`, a completion.
    pub fn new(desc: &[u32], payload: &[u32]) -> Self {
        Self::request(desc, payload, 0, 0)
    }

    pub fn request(desc: &[u32], payload: &[u32], first_be: u8, last_be: u8) -> Self {
        Self {
            dws: [desc, payload].concat(),
            first_be,
            last_be,
        }
    }
}

/// An interface, by the `tuser` of its beats.
pub trait Interface {
    /// `tuser` of the beat of `packet` that carries `lanes` DWs from DW `at`.
    fn user(packet: &Packet, at: usize, lanes: usize) -> u128;
}

/// The CQ interface.
#[derive(Debug)]
pub enum CqBeats {}
/// The CC interface.
#[derive(Debug)]
pub enum CcBeats {}
/// The RQ interface.
#[derive(Debug)]
pub enum RqBeats {}
/// The RC interface.
#[derive(Debug)]
pub enum RcBeats {}

impl Interface for CqBeats {
    fn user(packet: &Packet, at: usize, lanes: usize) -> u128 {
        let (first_be, last_be) = (u128::from(packet.first_be), u128::from(packet.last_be));
        let mut u = 0;
        if at == 0 {
            u |= first_be << cq_user::FIRST_BE | last_be << cq_user::LAST_BE | 1 << cq_user::SOP;
        }
        for lane in 0..lanes {
            let be = match at + lane {
                0..4 => continue,
                4 => first_be,
                dw if dw == packet.dws.len() - 1 => last_be,
                _ => 0xf,
            };
            u |= be << (cq_user::BYTE_EN as usize + 4 * lane);
        }
        u
    }
}

impl Interface for CcBeats {
    fn user(_: &Packet, _: usize, _: usize) -> u128 {
        0
    }
}

impl Interface for RqBeats {
    fn user(packet: &Packet, at: usize, _: usize) -> u128 {
        if at == 0 {
            u128::from(packet.first_be) << rq_user::FIRST_BE
                | u128::from(packet.last_be) << rq_user::LAST_BE
        } else {
            0
        }
    }
}

impl Interface for RcBeats {
    fn user(packet: &Packet, at: usize, lanes: usize) -> u128 {
        let mut u = if at == 0 { 1 << rc_user::IS_SOP } else { 0 };
        for lane in 0..lanes {
            if at + lane >= 3 {
                u |= 0xf << (rc_user::BYTE_EN as usize + 4 * lane);
            }
            if at + lane == packet.dws.len() - 1 {
                u |= 1 << rc_user::IS_EOP | (lane as u128) << rc_user::EOP_PTR;
            }
        }
        u
    }
}

/// Packets waiting to go out on interface `I`, and how many have gone: a
/// beat at a time, by `front` and `take`, or whole in as many cycles, by
/// `pass`.
#[derive(Debug)]
pub struct Outbox<I> {
    packets: VecDeque<Packet>,
    /// The beats of the first packet still to go.
    beats: VecDeque<Axis>,
    /// Those that `pass` has counted.
    passed: usize,
    sent: u64,
    interface: PhantomData<I>,
}

impl<I> Default for Outbox<I> {
    fn default() -> Self {
        Self {
            packets: VecDeque::new(),
            beats: VecDeque::new(),
            passed: 0,
            sent: 0,
            interface: PhantomData,
        }
    }
}

impl<I: Interface> Outbox<I> {
    pub fn push(&mut self, packet: Packet) {
        self.packets.push_back(packet);
    }

    pub fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }

    /// The packets gone.
    pub const fn sent(&self) -> u64 {
        self.sent
    }

    /// The packets pushed.
    pub fn pushed(&self) -> u64 {
        self.sent + self.packets.len() as u64
    }

    /// The beat to offer, with `tvalid` clear if there is none.
    pub fn front(&mut self) -> Axis {
        if self.beats.is_empty()
            && let Some(p) = self.packets.front()
        {
            self.beats = beats(&p.dws, |at, lanes| I::user(p, at, lanes)).into();
        }
        self.beats.front().copied().unwrap_or_default()
    }

    /// Takes the beat `front` gave, if `tready`.
    pub fn take(&mut self, tready: bool) {
        if tready && self.beats.pop_front().is_some_and(|beat| beat.tlast) {
            self.packets.pop_front();
            self.sent += 1;
        }
    }

    /// A cycle, in which a beat of the first packet goes if `tready`: the
    /// packet, if that was its last.
    pub fn pass(&mut self, tready: bool) -> Option<Packet> {
        let beats = beat_count(&self.packets.front()?.dws);
        self.passed += usize::from(tready);
        if self.passed < beats {
            return None;
        }
        self.passed = 0;
        self.sent += 1;
        self.packets.pop_front()
    }

    /// The cycles of `pass` before the one that gives a packet.
    pub fn wait(&self) -> u64 {
        (self.packets.front()).map_or(u64::MAX, |p| (beat_count(&p.dws) - self.passed - 1) as u64)
    }

    /// `cycles` cycles of `pass`, of those of `wait`.
    pub fn skip(&mut self, cycles: u64) {
        if !self.is_empty() {
            self.passed += cycles as usize;
        }
    }
}

/// A packet as its beats arrive.
#[derive(Debug, Default)]
pub struct Inbox(Packet);

impl Inbox {
    pub const fn is_empty(&self) -> bool {
        self.0.dws.is_empty()
    }

    /// The packet `beat` ends, its byte enables those its first beat has
    /// where CQ and RQ do.
    pub fn receive(&mut self, beat: &Axis) -> Option<Packet> {
        if self.is_empty() {
            let be = |at: u32| (beat.tuser >> at & 0xf) as u8;
            self.0.first_be = be(rq_user::FIRST_BE);
            self.0.last_be = be(rq_user::LAST_BE);
        }
        self.0.dws.extend(dws(beat));
        beat.tlast.then(|| std::mem::take(&mut self.0))
    }
}

// CQ and RQ have the byte enables at the same bits.
const _: () = assert!(cq_user::FIRST_BE == rq_user::FIRST_BE);
const _: () = assert!(cq_user::LAST_BE == rq_user::LAST_BE);

/// A CQ descriptor of a memory request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cq {
    pub at: u32,
    pub addr: u64,
    pub dwords: u32,
    pub req_type: u32,
    pub requester: u16,
    pub tag: u8,
    pub target_function: u8,
    pub bar_id: u32,
    pub bar_aperture: u32,
    pub tc: u32,
    pub attr: u32,
}

impl Cq {
    pub fn pack(&self) -> [u32; 4] {
        [
            self.addr as u32 & !3 | self.at & 3,
            (self.addr >> 32) as u32,
            self.dwords & 0x7ff | self.req_type << 11 | u32::from(self.requester) << 16,
            u32::from(self.tag)
                | u32::from(self.target_function) << 8
                | self.bar_id << 16
                | self.bar_aperture << 19
                | self.tc << 25
                | self.attr << 28,
        ]
    }

    pub fn unpack(d: &[u32]) -> Self {
        Self {
            at: d[0] & 3,
            addr: u64::from(d[1]) << 32 | u64::from(d[0] & !3),
            dwords: d[2] & 0x7ff,
            req_type: d[2] >> 11 & 0xf,
            requester: (d[2] >> 16) as u16,
            tag: d[3] as u8,
            target_function: (d[3] >> 8) as u8,
            bar_id: d[3] >> 16 & 7,
            bar_aperture: d[3] >> 19 & 0x3f,
            tc: d[3] >> 25 & 7,
            attr: d[3] >> 28 & 7,
        }
    }
}

/// A CQ or RQ descriptor of a message: bytes 8 to 15 of its header, then
/// its Message Code and routing in place of a memory request's target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Msg {
    pub header: [u32; 2],
    pub dwords: u32,
    pub req_type: u32,
    pub requester: u16,
    pub tag: u8,
    pub code: u8,
    pub routing: u32,
}

impl Msg {
    pub fn pack(&self) -> [u32; 4] {
        [
            self.header[0].swap_bytes(),
            self.header[1].swap_bytes(),
            self.dwords & 0x7ff | self.req_type << 11 | u32::from(self.requester) << 16,
            u32::from(self.tag) | u32::from(self.code) << 8 | (self.routing & 7) << 16,
        ]
    }

    pub fn unpack(d: &[u32]) -> Self {
        Self {
            header: [d[0].swap_bytes(), d[1].swap_bytes()],
            dwords: d[2] & 0x7ff,
            req_type: d[2] >> 11 & 0xf,
            requester: (d[2] >> 16) as u16,
            tag: d[3] as u8,
            code: (d[3] >> 8) as u8,
            routing: d[3] >> 16 & 7,
        }
    }
}

/// A CC descriptor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cc {
    pub lower_addr: u8,
    pub byte_count: u32,
    pub dwords: u32,
    pub status: u32,
    pub poisoned: bool,
    pub requester: u16,
    pub tag: u8,
    pub completer: u16,
    pub completer_id_enable: bool,
    pub tc: u32,
    pub attr: u32,
}

impl Cc {
    pub fn pack(&self) -> [u32; 3] {
        [
            u32::from(self.lower_addr & 0x7f) | (self.byte_count & 0x1fff) << 16,
            self.dwords & 0x7ff
                | self.status << 11
                | u32::from(self.poisoned) << 14
                | u32::from(self.requester) << 16,
            u32::from(self.tag)
                | u32::from(self.completer) << 8
                | u32::from(self.completer_id_enable) << 24
                | self.tc << 25
                | self.attr << 28,
        ]
    }

    pub fn unpack(d: &[u32]) -> Self {
        Self {
            lower_addr: (d[0] & 0x7f) as u8,
            byte_count: d[0] >> 16 & 0x1fff,
            dwords: d[1] & 0x7ff,
            status: d[1] >> 11 & 7,
            poisoned: d[1] >> 14 & 1 != 0,
            requester: (d[1] >> 16) as u16,
            tag: d[2] as u8,
            completer: (d[2] >> 8) as u16,
            completer_id_enable: d[2] >> 24 & 1 != 0,
            tc: d[2] >> 25 & 7,
            attr: d[2] >> 28 & 7,
        }
    }
}

/// An RQ descriptor of a memory request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rq {
    pub at: u32,
    pub addr: u64,
    pub dwords: u32,
    pub req_type: u32,
    pub poisoned: bool,
    pub requester: u16,
    pub tag: u8,
    pub completer: u16,
    pub requester_id_enable: bool,
    pub tc: u32,
    pub attr: u32,
}

impl Rq {
    pub fn pack(&self) -> [u32; 4] {
        [
            self.addr as u32 & !3 | self.at & 3,
            (self.addr >> 32) as u32,
            self.dwords & 0x7ff
                | self.req_type << 11
                | u32::from(self.poisoned) << 15
                | u32::from(self.requester) << 16,
            u32::from(self.tag)
                | u32::from(self.completer) << 8
                | u32::from(self.requester_id_enable) << 24
                | self.tc << 25
                | self.attr << 28,
        ]
    }

    pub fn unpack(d: &[u32]) -> Self {
        Self {
            at: d[0] & 3,
            addr: u64::from(d[1]) << 32 | u64::from(d[0] & !3),
            dwords: d[2] & 0x7ff,
            req_type: d[2] >> 11 & 0xf,
            poisoned: d[2] >> 15 & 1 != 0,
            requester: (d[2] >> 16) as u16,
            tag: d[3] as u8,
            completer: (d[3] >> 8) as u16,
            requester_id_enable: d[3] >> 24 & 1 != 0,
            tc: d[3] >> 25 & 7,
            attr: d[3] >> 28 & 7,
        }
    }
}

/// An RC descriptor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rc {
    pub lower_addr: u32,
    pub error_code: u32,
    pub byte_count: u32,
    pub request_completed: bool,
    pub dwords: u32,
    pub status: u32,
    pub poisoned: bool,
    pub requester: u16,
    pub tag: u8,
    pub completer: u16,
    pub tc: u32,
    pub attr: u32,
}

impl Rc {
    pub fn pack(&self) -> [u32; 3] {
        [
            self.lower_addr & 0xfff
                | self.error_code << 12
                | (self.byte_count & 0x1fff) << 16
                | u32::from(self.request_completed) << 30,
            self.dwords & 0x7ff
                | self.status << 11
                | u32::from(self.poisoned) << 14
                | u32::from(self.requester) << 16,
            u32::from(self.tag) | u32::from(self.completer) << 8 | self.tc << 25 | self.attr << 28,
        ]
    }

    pub fn unpack(d: &[u32]) -> Self {
        Self {
            lower_addr: d[0] & 0xfff,
            error_code: d[0] >> 12 & 0xf,
            byte_count: d[0] >> 16 & 0x1fff,
            request_completed: d[0] >> 30 & 1 != 0,
            dwords: d[1] & 0x7ff,
            status: d[1] >> 11 & 7,
            poisoned: d[1] >> 14 & 1 != 0,
            requester: (d[1] >> 16) as u16,
            tag: d[2] as u8,
            completer: (d[2] >> 8) as u16,
            tc: d[2] >> 25 & 7,
            attr: d[2] >> 28 & 7,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptors_round_trip() {
        let cq = Cq {
            at: 2,
            addr: 0x1234_5678_9abc_def0,
            dwords: 0x7ff,
            req_type: 1,
            requester: 0xbeef,
            tag: 7,
            target_function: 3,
            bar_id: 2,
            bar_aperture: 20,
            tc: 5,
            attr: 6,
        };
        assert_eq!(Cq::unpack(&cq.pack()), cq);
        let cc = Cc {
            lower_addr: 0x7f,
            byte_count: 0x1fff,
            dwords: 3,
            status: 4,
            poisoned: true,
            requester: 0x1234,
            tag: 9,
            completer: 0x0102,
            completer_id_enable: true,
            tc: 1,
            attr: 2,
        };
        assert_eq!(Cc::unpack(&cc.pack()), cc);
        let rq = Rq {
            at: 1,
            addr: 0xffff_0000_0000_1000,
            dwords: 32,
            req_type: 0,
            poisoned: true,
            requester: 2,
            tag: 31,
            completer: 0x0300,
            requester_id_enable: true,
            tc: 7,
            attr: 4,
        };
        assert_eq!(Rq::unpack(&rq.pack()), rq);
        let rc = Rc {
            lower_addr: 0xffc,
            error_code: 2,
            byte_count: 4096 & 0x1fff,
            request_completed: true,
            dwords: 1,
            status: 1,
            poisoned: false,
            requester: 5,
            tag: 6,
            completer: 0x0100,
            tc: 3,
            attr: 1,
        };
        assert_eq!(Rc::unpack(&rc.pack()), rc);
    }
}
