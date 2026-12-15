//! The root complex with a chip, set up as tests start from, and `App`, the
//! device that tests of the bridges drive.

use crate::Identity;
use crate::axi::{AxiError, Burst};
use crate::bridge::{Access, Bar, Bus, Device};
use crate::chip::Chip;
use crate::config::{CAPS, MAX_FNS};
use crate::rc::RootComplex;
use pci_host::{HOST, HOST_SIZE, IOVA};
use std::collections::VecDeque;
use std::path::Path;

/// An endpoint with BAR0 on.
pub fn endpoint<C: Chip>() -> RootComplex<C> {
    let mut rc = RootComplex::new(C::new(None, &[]));
    pci_host::enable_bar0(&mut rc);
    rc
}

/// An endpoint with BAR0 and bus mastering on, which reaches the host's RAM
/// at its own addresses.
pub fn master<C: Chip>() -> RootComplex<C> {
    let mut rc = endpoint();
    pci_host::enable_master(&mut rc);
    rc.memory.map_ram(HOST, HOST_SIZE);
    rc
}

/// Chip `C` out of reset, as `Function` has it: it reaches the host's RAM
/// at `IOVA`.
pub fn function<C: Chip>() -> RootComplex<C> {
    let mut rc = RootComplex::new(C::new(None, &[]));
    rc.memory.map_ram(IOVA, HOST_SIZE);
    rc
}

/// The device the bridges' tests drive: BAR0 and BAR2 as memories, and the
/// bursts and interrupts it is given.
pub const IDENTITY: Identity = Identity {
    vendor_id: 0x1234,
    device_id: 0x0e90,
    revision: 0x02,
    class_code: 0x00ff_0000,
    subsys_vendor_id: 0x1234,
    subsys_id: 0x0001,
    bar0_size: 1 << 16,
    bar2_size: 1 << 16,
    msix_vectors: 4,
    msix_offset: 0xe000,
    total_vfs: 2,
    vf_device_id: 0x0e91,
    ats: true,
    caps: &[0x0008_9809, 0x0001_e000, 0x0008_0009, 0xdead_beef],
};

/// An access to BAR0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppReq {
    pub func: u8,
    pub write: bool,
    pub addr: u16,
    /// 0 for a read, as is `biten`.
    pub data: u32,
    pub biten: u32,
}

/// A burst to make.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dma {
    Read {
        addr: u64,
        len: u8,
    },
    /// `be` gives the strobes of the first and last beat.
    Write {
        addr: u64,
        data: Vec<u32>,
        be: [u8; 2],
    },
}

/// `IDENTITY`'s device.
#[derive(Debug)]
pub struct App {
    /// BAR0 of every function, which answers after `latency` cycles, with
    /// SLVERR if `err`.
    pub mem: Vec<u32>,
    pub latency: u32,
    pub err: bool,
    pub requests: Vec<AppReq>,
    pending: Option<(Access, u32)>,
    /// BAR2, which answers each access at once.
    pub bar2: Vec<u32>,
    /// Bursts to make, one at a time, from `func`.
    pub dma: VecDeque<Dma>,
    started: bool,
    /// Each read burst's data, None if any beat failed.
    pub reads: Vec<Option<Vec<u32>>>,
    /// Vectors to raise, one a cycle, of `func`.
    pub msix: VecDeque<u8>,
    pub func: u8,
    /// `fn_active` as last sampled.
    pub active: u8,
    /// The MSI-X Table Size each function offers.
    pub vectors: [u8; MAX_FNS],
}

const fn mask(strb: u8) -> u32 {
    let mut m = 0;
    let mut i = 0;
    while i < 4 {
        if strb >> i & 1 != 0 {
            m |= 0xff << (8 * i);
        }
        i += 1;
    }
    m
}

const fn merge(old: u32, data: u32, strb: u8) -> u32 {
    old & !mask(strb) | data & mask(strb)
}

impl Device for App {
    const IDENTITY: Identity = IDENTITY;

    fn new(_trace: Option<&Path>, _plusargs: &[&str]) -> Self {
        Self {
            mem: vec![0; IDENTITY.bar0_size as usize / 4],
            latency: 0,
            err: false,
            requests: Vec::new(),
            pending: None,
            bar2: vec![0; IDENTITY.bar2_size as usize / 4],
            dma: VecDeque::new(),
            started: false,
            reads: Vec::new(),
            msix: VecDeque::new(),
            func: 0,
            active: 0,
            vectors: [IDENTITY.msix_vectors as u8; MAX_FNS],
        }
    }

    fn cycle(&mut self, bus: &mut Bus) {
        if bus.in_reset() {
            self.pending = None;
        }
        if self.pending.is_none()
            && let Some(access) = bus.access()
        {
            let dw = (access.offset / 4) as usize;
            match access.bar {
                Bar::Bar0 => {
                    let (data, strb) = access.write.unwrap_or_default();
                    self.requests.push(AppReq {
                        func: access.func,
                        write: access.write.is_some(),
                        addr: access.offset as u16,
                        data,
                        biten: mask(strb),
                    });
                    self.pending = Some((access, self.latency));
                }
                Bar::Bar2 => {
                    if let Some((data, strb)) = access.write {
                        self.bar2[dw] = merge(self.bar2[dw], data, strb);
                    }
                    bus.respond(Ok(self.bar2[dw]));
                }
            }
        }
        match self.pending {
            Some((access, 0)) => {
                self.pending = None;
                let dw = (access.offset / 4) as usize;
                if let Some((data, strb)) = access.write
                    && !self.err
                {
                    self.mem[dw] = merge(self.mem[dw], data, strb);
                }
                bus.respond(if self.err {
                    Err(AxiError::Slave)
                } else {
                    Ok(self.mem[dw])
                });
            }
            Some((access, n)) => self.pending = Some((access, n - 1)),
            None => {}
        }

        if let Some(response) = bus.completion() {
            if let Some(Dma::Read { .. }) = self.dma.pop_front() {
                self.reads.push(response.ok());
            }
            self.started = false;
        }
        if !self.started
            && let Some(dma) = self.dma.front()
        {
            bus.burst(match dma {
                Dma::Read { addr, len } => Burst::Read {
                    user: self.func,
                    addr: *addr,
                    beats: usize::from(*len),
                },
                Dma::Write { addr, data, be } => {
                    let n = data.len();
                    let strb = (0..n).map(|i| {
                        if i == 0 {
                            be[0]
                        } else if i == n - 1 {
                            be[1]
                        } else {
                            0xf
                        }
                    });
                    Burst::Write {
                        user: self.func,
                        addr: *addr,
                        data: data.clone(),
                        strb: strb.collect(),
                    }
                }
            });
            self.started = true;
        }
        if let Some(vector) = self.msix.pop_front() {
            bus.interrupt(self.func, vector);
        }

        if let Some(c) = bus.config()
            && c.write.is_none()
        {
            let cap = usize::from(c.reg).checked_sub(usize::from(CAPS / 4));
            bus.config_read_data(cap.and_then(|c| IDENTITY.caps.get(c)).copied().unwrap_or(0));
        }
        self.active = bus.fn_active();
        bus.msix_table_size = self.vectors;
        bus.busy = self.pending.is_some() || !self.dma.is_empty() || !self.msix.is_empty();
    }
}
