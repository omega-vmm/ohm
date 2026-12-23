//! AXI4 bursts, and the agents that make and take them on a model's pins.
//!
//! A burst is INCR, of beats as wide as its bus, from an address aligned
//! only to a DW, within a 4 KiB page: its data are the DWs from that
//! address, which the agents put in their byte lanes, those below it
//! inactive. A read so takes whole beats, and a write the bytes its
//! strobes enable: `Slave` gives a write without the DWs at its ends that
//! none enables. Bursts with the same ID are answered in order, on B for
//! writes and R for reads. AXI4-Lite is a bus one DW wide, of single beats
//! without IDs.

use pcie_link::tlp::byte_mask;
use std::collections::VecDeque;

/// DWs in the widest beat: 512 bits.
pub const MAX_DWS: usize = 16;

/// A beat's data, a DW in each lane.
pub type Beat = [u32; MAX_DWS];

/// An AXI response other than OKAY.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AxiError {
    /// SLVERR
    Slave,
    /// DECERR
    Decode,
}

impl AxiError {
    /// The `xRESP` encoding.
    pub const fn resp(self) -> u8 {
        match self {
            Self::Slave => 0b10,
            Self::Decode => 0b11,
        }
    }

    /// `resp`, encoded.
    pub const fn encode<T>(resp: &AxiResult<T>) -> u8 {
        match resp {
            Ok(_) => 0b00,
            Err(e) => e.resp(),
        }
    }

    /// The error an `xRESP` encodes, if any.
    pub const fn decode(resp: u8) -> AxiResult<()> {
        match resp {
            0b10 => Err(Self::Slave),
            0b11 => Err(Self::Decode),
            _ => Ok(()),
        }
    }
}

/// The result of an AXI transaction.
pub type AxiResult<T> = Result<T, AxiError>;

/// What a burst does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Reads this many DWs.
    Read(usize),
    /// Writes `data`, each DW's bytes those its 4 bits of `strb` enable.
    Write { data: Vec<u32>, strb: Vec<u8> },
}

impl Op {
    /// A write of every byte of `data`.
    pub fn write(data: Vec<u32>) -> Self {
        let strb = vec![0xf; data.len()];
        Self::Write { data, strb }
    }

    /// What it leaves of a register of a DW, `value`: a read, that.
    pub fn on(&self, value: u32) -> u32 {
        let Self::Write { data, strb } = self else {
            return value;
        };
        let mask = byte_mask(strb[0]);
        value & !mask | data[0] & mask
    }

    /// The DWs it reads or writes.
    pub const fn dws(&self) -> usize {
        match self {
            Self::Read(n) => *n,
            Self::Write { data, .. } => data.len(),
        }
    }

    /// Whether it writes.
    pub const fn is_write(&self) -> bool {
        matches!(self, Self::Write { .. })
    }
}

/// A burst: `AxID`, `AxUSER` and `AxADDR`, and what it does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Burst {
    pub id: u16,
    pub user: u8,
    pub addr: u64,
    pub op: Op,
}

/// A burst's response, on B for a write and R for a read: a read's data,
/// a write's none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub id: u16,
    pub write: bool,
    pub result: AxiResult<Vec<u32>>,
}

/// The signals a master drives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "the AXI signals")]
pub struct MasterOut {
    pub awvalid: bool,
    pub awid: u16,
    pub awaddr: u64,
    pub awlen: u8,
    pub awsize: u8,
    pub awuser: u8,
    pub wvalid: bool,
    pub wdata: Beat,
    pub wstrb: u64,
    pub wlast: bool,
    pub bready: bool,
    pub arvalid: bool,
    pub arid: u16,
    pub araddr: u64,
    pub arlen: u8,
    pub arsize: u8,
    pub aruser: u8,
    pub rready: bool,
}

/// The signals a slave drives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "the AXI signals")]
pub struct SlaveOut {
    pub awready: bool,
    pub wready: bool,
    pub bvalid: bool,
    pub bid: u16,
    pub bresp: u8,
    pub arready: bool,
    pub rvalid: bool,
    pub rid: u16,
    pub rdata: Beat,
    pub rresp: u8,
    pub rlast: bool,
}

/// Bursts a `Master` keeps outstanding, and those a `Slave` takes, which
/// leaves the limit to what answers them.
const OUTSTANDING: usize = 16;
const TAKEN: usize = 256;

/// The lane of the DW at `addr` on a bus `width` DWs wide.
const fn lane(addr: u64, width: usize) -> usize {
    (addr / 4) as usize % width
}

/// An address phase.
#[derive(Clone, Copy, Debug)]
struct Phase {
    id: u16,
    user: u8,
    addr: u64,
    beats: usize,
}

/// A read's data as its beats arrive.
#[derive(Debug)]
struct Gather {
    id: u16,
    lane: usize,
    dws: usize,
    data: Vec<u32>,
    err: Option<AxiError>,
}

/// Makes bursts on a slave's pins, many outstanding, and gives their
/// responses as they come.
///
/// Each cycle `drive` gives the signals, the model settles, and `take`
/// sees the handshakes.
#[derive(Debug)]
pub struct Master {
    width: usize,
    /// Bursts pushed and not answered.
    open: usize,
    aw: VecDeque<Phase>,
    /// Each write's beats and strobes, in AW order, and the next beat of
    /// the first.
    w: VecDeque<Vec<(Beat, u64)>>,
    beat: usize,
    /// The ID of each write unanswered, in AW order.
    b: VecDeque<u16>,
    ar: VecDeque<Phase>,
    r: VecDeque<Gather>,
    responses: VecDeque<Response>,
}

impl Master {
    /// A master on a bus `width` DWs wide.
    pub fn new(width: usize) -> Self {
        assert!(width.is_power_of_two() && width <= MAX_DWS);
        Self {
            width,
            open: 0,
            aw: VecDeque::new(),
            w: VecDeque::new(),
            beat: 0,
            b: VecDeque::new(),
            ar: VecDeque::new(),
            r: VecDeque::new(),
            responses: VecDeque::new(),
        }
    }

    /// Makes `burst`, after those pushed before it.
    pub fn push(&mut self, burst: Burst) {
        let (lane, dws) = (lane(burst.addr, self.width), burst.op.dws());
        let a = Phase {
            id: burst.id,
            user: burst.user,
            addr: burst.addr & !3,
            beats: (lane + dws).div_ceil(self.width),
        };
        self.open += 1;
        match burst.op {
            Op::Read(dws) => {
                self.ar.push_back(a);
                self.r.push_back(Gather {
                    id: a.id,
                    lane,
                    dws,
                    data: Vec::with_capacity(dws),
                    err: None,
                });
            }
            Op::Write { data, strb } => {
                let mut beats = vec![([0; MAX_DWS], 0); a.beats];
                for (i, (d, s)) in data.into_iter().zip(strb).enumerate() {
                    let (beat, at) = ((lane + i) / self.width, (lane + i) % self.width);
                    beats[beat].0[at] = d;
                    beats[beat].1 |= u64::from(s & 0xf) << (4 * at);
                }
                self.aw.push_back(a);
                self.w.push_back(beats);
                self.b.push_back(a.id);
            }
        }
    }

    /// The oldest response not yet given.
    pub fn response(&mut self) -> Option<Response> {
        self.responses.pop_front()
    }

    /// Whether a burst is unanswered, or a response not given.
    pub fn busy(&self) -> bool {
        self.open > 0 || !self.responses.is_empty()
    }

    /// The signals to drive this cycle.
    pub fn drive(&self) -> MasterOut {
        let size = (4 * self.width).trailing_zeros() as u8;
        let mut m = MasterOut {
            bready: true,
            rready: true,
            awsize: size,
            arsize: size,
            ..MasterOut::default()
        };
        let issue = self.open - self.aw.len() - self.ar.len() < OUTSTANDING;
        if let Some(a) = self.aw.front().filter(|_| issue) {
            m.awvalid = true;
            (m.awid, m.awaddr, m.awlen, m.awuser) = (a.id, a.addr, (a.beats - 1) as u8, a.user);
        }
        if let Some(a) = self.ar.front().filter(|_| issue) {
            m.arvalid = true;
            (m.arid, m.araddr, m.arlen, m.aruser) = (a.id, a.addr, (a.beats - 1) as u8, a.user);
        }
        if let Some(beats) = self.w.front() {
            m.wvalid = true;
            (m.wdata, m.wstrb) = beats[self.beat];
            m.wlast = self.beat + 1 == beats.len();
        }
        m
    }

    /// Takes the cycle's handshakes, of `m` as driven and the slave's `s`.
    pub fn take(&mut self, m: &MasterOut, s: &SlaveOut) {
        if m.awvalid && s.awready {
            self.aw.pop_front();
        }
        if m.arvalid && s.arready {
            self.ar.pop_front();
        }
        if m.wvalid && s.wready {
            self.beat += 1;
            if m.wlast {
                self.w.pop_front();
                self.beat = 0;
            }
        }
        if m.bready
            && s.bvalid
            && let Some(i) = self.b.iter().position(|&id| id == s.bid)
        {
            self.b.remove(i);
            self.answer(Response {
                id: s.bid,
                write: true,
                result: AxiError::decode(s.bresp).map(|()| Vec::new()),
            });
        }
        if m.rready
            && s.rvalid
            && let Some(i) = self.r.iter().position(|g| g.id == s.rid)
        {
            let g = &mut self.r[i];
            let from = if g.data.is_empty() { g.lane } else { 0 };
            let n = (self.width - from).min(g.dws - g.data.len());
            g.data.extend_from_slice(&s.rdata[from..from + n]);
            g.err = g.err.or_else(|| AxiError::decode(s.rresp).err());
            if s.rlast {
                let g = self.r.remove(i).unwrap();
                self.answer(Response {
                    id: g.id,
                    write: false,
                    result: g.err.map_or(Ok(g.data), Err),
                });
            }
        }
    }

    fn answer(&mut self, response: Response) {
        self.open -= 1;
        self.responses.push_back(response);
    }
}

/// A burst going out on R.
#[derive(Debug)]
struct Send {
    id: u16,
    resp: u8,
    beats: Vec<Beat>,
}

/// Takes bursts from a master's pins, many outstanding: `request` gives
/// each, to answer with `respond`.
///
/// It panics at a master that breaks AXI, as hardware may hang on one: that
/// changes or withdraws what it offered before it was taken, has WLAST on
/// another beat than a burst's last, or a burst cross a 4 KiB page.
#[derive(Debug)]
pub struct Slave {
    width: usize,
    aw: VecDeque<Phase>,
    /// The beats and strobes of the write on W.
    w: Vec<(Beat, u64)>,
    /// Reads taken and not answered.
    ar: VecDeque<Phase>,
    requests: VecDeque<Burst>,
    b: VecDeque<(u16, u8)>,
    r: VecDeque<Send>,
    /// Beats of the first on R sent.
    sent: usize,
    /// What the master offered last cycle, that was not taken.
    offered: Offered,
}

/// What a master has with VALID on each channel.
#[derive(Clone, Copy, Debug, Default)]
struct Offered {
    aw: Option<(u16, u64, u8, u8)>,
    w: Option<(Beat, u64, bool)>,
    ar: Option<(u16, u64, u8, u8)>,
}

impl Slave {
    /// A slave on a bus `width` DWs wide.
    pub fn new(width: usize) -> Self {
        assert!(width.is_power_of_two() && width <= MAX_DWS);
        Self {
            width,
            aw: VecDeque::new(),
            w: Vec::new(),
            ar: VecDeque::new(),
            requests: VecDeque::new(),
            b: VecDeque::new(),
            r: VecDeque::new(),
            sent: 0,
            offered: Offered::default(),
        }
    }

    /// The oldest burst taken, to answer.
    pub fn request(&mut self) -> Option<Burst> {
        self.requests.pop_front()
    }

    /// Answers the oldest burst taken with `response`'s kind and ID.
    pub fn respond(&mut self, response: Response) {
        let resp = AxiError::encode(&response.result);
        if response.write {
            self.b.push_back((response.id, resp));
            return;
        }
        let Some(i) = self.ar.iter().position(|a| a.id == response.id) else {
            return;
        };
        let a = self.ar.remove(i).unwrap();
        let lane = lane(a.addr, self.width);
        let mut beats = vec![[0; MAX_DWS]; a.beats];
        let data = response.result.unwrap_or_default();
        for (i, d) in data
            .into_iter()
            .take(a.beats * self.width - lane)
            .enumerate()
        {
            beats[(lane + i) / self.width][(lane + i) % self.width] = d;
        }
        self.r.push_back(Send {
            id: a.id,
            resp,
            beats,
        });
    }

    /// The bytes on R that the master has yet to take.
    pub fn unread(&self) -> u64 {
        let beats: usize = self.r.iter().map(|r| r.beats.len()).sum();
        4 * (self.width * (beats - self.sent)) as u64
    }

    /// Whether a burst is taken and not answered.
    pub fn busy(&self) -> bool {
        !(self.aw.is_empty() && self.ar.is_empty() && self.b.is_empty() && self.r.is_empty())
    }

    /// The signals to drive this cycle.
    pub fn drive(&self) -> SlaveOut {
        let mut s = SlaveOut {
            awready: self.aw.len() < TAKEN,
            wready: !self.aw.is_empty(),
            arready: self.ar.len() < TAKEN,
            ..SlaveOut::default()
        };
        if let Some(&(id, resp)) = self.b.front() {
            (s.bvalid, s.bid, s.bresp) = (true, id, resp);
        }
        if let Some(r) = self.r.front() {
            (s.rvalid, s.rid, s.rresp) = (true, r.id, r.resp);
            s.rdata = r.beats[self.sent];
            s.rlast = self.sent + 1 == r.beats.len();
        }
        s
    }

    /// Takes the cycle's handshakes, of the master's `m` and `s` as driven.
    pub fn take(&mut self, m: &MasterOut, s: &SlaveOut) {
        self.check(m, s);
        if m.awvalid && s.awready {
            self.aw.push_back(Phase {
                id: m.awid,
                user: m.awuser,
                addr: m.awaddr & !3,
                beats: usize::from(m.awlen) + 1,
            });
        }
        if m.wvalid && s.wready {
            self.w.push((m.wdata, m.wstrb));
            let (beat, beats) = (self.w.len(), self.aw[0].beats);
            assert!(
                m.wlast == (beat == beats),
                "AXI: WLAST is {} on beat {beat} of {beats}",
                m.wlast
            );
            if m.wlast {
                let a = self.aw.pop_front().unwrap();
                let width = self.width;
                let dws: Vec<(u32, u8)> = (self.w.drain(..))
                    .flat_map(|(data, strb)| {
                        (0..width).map(move |at| (data[at], (strb >> (4 * at) & 0xf) as u8))
                    })
                    .skip(lane(a.addr, width))
                    .collect();
                let first = dws.iter().position(|d| d.1 != 0).unwrap_or(dws.len());
                let end = dws.iter().rposition(|d| d.1 != 0).map_or(first, |i| i + 1);
                let (data, strb) = dws[first..end].iter().copied().unzip();
                self.requests.push_back(Burst {
                    id: a.id,
                    user: a.user,
                    addr: a.addr + 4 * first as u64,
                    op: Op::Write { data, strb },
                });
            }
        }
        if m.arvalid && s.arready {
            let a = Phase {
                id: m.arid,
                user: m.aruser,
                addr: m.araddr & !3,
                beats: usize::from(m.arlen) + 1,
            };
            self.ar.push_back(a);
            self.requests.push_back(Burst {
                id: a.id,
                user: a.user,
                addr: a.addr,
                op: Op::Read(a.beats * self.width - lane(a.addr, self.width)),
            });
        }
        if s.bvalid && m.bready {
            self.b.pop_front();
        }
        if s.rvalid && m.rready {
            self.sent += 1;
            if s.rlast {
                self.r.pop_front();
                self.sent = 0;
            }
        }
    }

    /// Checks that the master keeps what it offered until it is taken, and
    /// each burst in a page.
    fn check(&mut self, m: &MasterOut, s: &SlaveOut) {
        let now = Offered {
            aw: (m.awvalid).then_some((m.awid, m.awaddr, m.awlen, m.awuser)),
            w: m.wvalid.then_some((m.wdata, m.wstrb, m.wlast)),
            ar: (m.arvalid).then_some((m.arid, m.araddr, m.arlen, m.aruser)),
        };
        let was = std::mem::take(&mut self.offered);
        assert!(was.aw.is_none() || was.aw == now.aw, "AXI: AW changed");
        assert!(was.w.is_none() || was.w == now.w, "AXI: W changed");
        assert!(was.ar.is_none() || was.ar == now.ar, "AXI: AR changed");
        self.offered = Offered {
            aw: now.aw.filter(|_| !s.awready),
            w: now.w.filter(|_| !s.wready),
            ar: now.ar.filter(|_| !s.arready),
        };
        let bytes = 4 * self.width as u64;
        for (_, addr, len, _) in [now.aw, now.ar].into_iter().flatten() {
            let end = addr / bytes * bytes + (u64::from(len) + 1) * bytes;
            assert!(
                (end - 1) / 4096 == addr / 4096,
                "AXI: a burst at {addr:#x} crosses a 4 KiB page"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A slave a DW wide that sees `cycles`, each a master's signals.
    fn sees(cycles: &[MasterOut]) {
        let mut slave = Slave::new(1);
        for m in cycles {
            let s = slave.drive();
            slave.take(m, &s);
        }
    }

    /// The address of a write of two beats at `awaddr`, and a beat of it.
    fn write(awaddr: u64, wlast: bool) -> MasterOut {
        MasterOut {
            awvalid: true,
            awaddr,
            awlen: 1,
            wvalid: true,
            wlast,
            ..MasterOut::default()
        }
    }

    #[test]
    fn a_burst_ends_with_its_page() {
        sees(&[write(0xff8, false)]);
    }

    #[test]
    #[should_panic(expected = "crosses a 4 KiB page")]
    fn a_burst_across_pages_is_refused() {
        sees(&[write(0xffc, false)]);
    }

    #[test]
    #[should_panic(expected = "WLAST is true on beat 1 of 2")]
    fn an_early_wlast_is_refused() {
        sees(&[write(0, true); 2]);
    }

    /// W is not ready before AW is taken.
    #[test]
    #[should_panic(expected = "W changed")]
    fn data_withdrawn_is_refused() {
        sees(&[write(0, false), MasterOut::default()]);
    }
}
