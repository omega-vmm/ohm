//! AXI4 transactions, and the agents that make and take them on a model's
//! pins: 32-bit data, INCR bursts of 4-byte beats, one at a time. AXI4-Lite
//! is a burst of one beat, its `xLEN` and `xLAST` unused.

use std::collections::VecDeque;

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
    pub const fn encode(resp: AxiResult<()>) -> u8 {
        match resp {
            Ok(()) => 0b00,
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

pub type AxiResult<T> = Result<T, AxiError>;

/// A burst, with `xUSER` `user`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Burst {
    Read {
        user: u8,
        addr: u64,
        beats: usize,
    },
    /// A strobe for each beat.
    Write {
        user: u8,
        addr: u64,
        data: Vec<u32>,
        strb: Vec<u8>,
    },
}

impl Burst {
    pub const fn user(&self) -> u8 {
        match self {
            Self::Read { user, .. } | Self::Write { user, .. } => *user,
        }
    }
}

/// A burst's response: a read's data, a write's none.
pub type Response = AxiResult<Vec<u32>>;

/// The signals a master drives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "the AXI signals")]
pub struct MasterOut {
    pub awvalid: bool,
    pub awaddr: u64,
    pub awlen: u8,
    pub awuser: u8,
    pub wvalid: bool,
    pub wdata: u32,
    pub wstrb: u8,
    pub wlast: bool,
    pub bready: bool,
    pub arvalid: bool,
    pub araddr: u64,
    pub arlen: u8,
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
    pub bresp: u8,
    pub arready: bool,
    pub rvalid: bool,
    pub rdata: u32,
    pub rresp: u8,
    pub rlast: bool,
}

/// Makes bursts on a slave's pins, in order: each `drive`s the cycle's
/// signals, the model settles, and `take` sees its handshakes.
#[derive(Debug, Default)]
pub struct Master {
    queue: VecDeque<Burst>,
    aw_done: bool,
    beat: usize,
    data: Vec<u32>,
    err: Option<AxiError>,
    done: VecDeque<Response>,
}

impl Master {
    pub fn push(&mut self, burst: Burst) {
        self.queue.push_back(burst);
    }

    /// The response to the oldest burst not yet answered.
    pub fn completion(&mut self) -> Option<Response> {
        self.done.pop_front()
    }

    pub fn busy(&self) -> bool {
        !self.queue.is_empty()
    }

    pub fn drive(&self) -> MasterOut {
        let mut m = MasterOut::default();
        match self.queue.front() {
            Some(Burst::Read { user, addr, beats }) => {
                m.arvalid = !self.aw_done;
                (m.araddr, m.arlen, m.aruser) = (*addr, (beats - 1) as u8, *user);
                m.rready = true;
            }
            Some(Burst::Write {
                user,
                addr,
                data,
                strb,
            }) => {
                m.awvalid = !self.aw_done;
                (m.awaddr, m.awlen, m.awuser) = (*addr, (data.len() - 1) as u8, *user);
                m.wvalid = self.beat < data.len();
                if m.wvalid {
                    (m.wdata, m.wstrb) = (data[self.beat], strb[self.beat]);
                    m.wlast = self.beat == data.len() - 1;
                }
                m.bready = true;
            }
            None => {}
        }
        m
    }

    pub fn take(&mut self, m: &MasterOut, s: &SlaveOut) {
        self.aw_done |= m.awvalid && s.awready || m.arvalid && s.arready;
        if m.wvalid && s.wready {
            self.beat += 1;
        }
        let end = if m.bready && s.bvalid {
            Some(AxiError::decode(s.bresp).err())
        } else if m.rready && s.rvalid {
            self.data.push(s.rdata);
            self.err = self.err.or_else(|| AxiError::decode(s.rresp).err());
            s.rlast.then_some(self.err)
        } else {
            None
        };
        if let Some(err) = end {
            self.queue.pop_front();
            let data = std::mem::take(&mut self.data);
            self.done.push_back(err.map_or(Ok(data), Err));
            self.err = None;
            (self.aw_done, self.beat) = (false, 0);
        }
    }
}

/// Takes bursts from a master's pins, one at a time: `request` gives each
/// to answer with `respond`.
#[derive(Debug, Default)]
pub struct Slave {
    aw: Option<(u64, u8)>,
    w: Vec<(u32, u8)>,
    w_done: bool,
    /// The burst taken: whether a write, and its beats.
    open: Option<(bool, usize)>,
    request: Option<Burst>,
    response: Option<Response>,
    sent: usize,
}

impl Slave {
    /// A burst taken, to answer.
    pub const fn request(&mut self) -> Option<Burst> {
        self.request.take()
    }

    pub fn respond(&mut self, response: Response) {
        self.response = Some(response);
    }

    pub const fn busy(&self) -> bool {
        self.aw.is_some() || !self.w.is_empty() || self.open.is_some()
    }

    pub fn drive(&self) -> SlaveOut {
        let taking = self.open.is_none();
        let mut s = SlaveOut {
            awready: taking && self.aw.is_none(),
            wready: taking && !self.w_done,
            arready: taking && self.aw.is_none() && self.w.is_empty(),
            ..SlaveOut::default()
        };
        if let (Some((write, beats)), Some(r)) = (self.open, &self.response) {
            let resp = AxiError::encode(r.as_ref().map(|_| ()).map_err(|&e| e));
            if write {
                (s.bvalid, s.bresp) = (true, resp);
            } else {
                s.rvalid = true;
                s.rdata = r
                    .as_ref()
                    .ok()
                    .and_then(|d| d.get(self.sent))
                    .copied()
                    .unwrap_or(0);
                s.rresp = resp;
                s.rlast = self.sent + 1 == beats;
            }
        }
        s
    }

    pub fn take(&mut self, m: &MasterOut, s: &SlaveOut) {
        if m.awvalid && s.awready {
            self.aw = Some((m.awaddr, m.awuser));
        }
        if m.wvalid && s.wready {
            self.w.push((m.wdata, m.wstrb));
            self.w_done = m.wlast;
        }
        if self.w_done
            && let Some((addr, user)) = self.aw.take()
        {
            let (data, strb) = self.w.iter().copied().unzip();
            self.request = Some(Burst::Write {
                user,
                addr,
                data,
                strb,
            });
            self.open = Some((true, 1));
        }
        if m.arvalid && s.arready {
            let beats = usize::from(m.arlen) + 1;
            self.request = Some(Burst::Read {
                user: m.aruser,
                addr: m.araddr,
                beats,
            });
            self.open = Some((false, beats));
        }
        if s.bvalid && m.bready || s.rvalid && m.rready && s.rlast {
            (self.open, self.response, self.sent) = (None, None, 0);
            self.w.clear();
            self.w_done = false;
        } else if s.rvalid && m.rready {
            self.sent += 1;
        }
    }
}
