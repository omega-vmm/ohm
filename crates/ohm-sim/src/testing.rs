//! The root complex with a chip, set up as tests start from, and `App`, the
//! device that tests of the bridges drive.

use crate::Identity;
use crate::axi::{AxiError, Burst, Op};
use crate::bridge::{Access, Bar, Bus, Device};
use crate::chip::{Chip, EthIn, EthOut};
use crate::config::{CAPS, MAX_FNS};
use crate::rc::{Port, RootComplex};
use pci_host::{HOST, HOST_SIZE, IOVA};
use pcie_link::tlp::byte_mask;
use std::collections::VecDeque;
use std::path::Path;

/// An endpoint with BAR0 on, whose root complex records.
pub fn endpoint<C: Chip>() -> RootComplex<C> {
    let mut rc = RootComplex::new(C::new(None, &[]));
    rc.record();
    pci_host::enable_bar0(&mut rc);
    rc
}

/// An endpoint with BAR0 and bus mastering on, which reaches the host's RAM
/// at its own addresses.
pub fn master<C: Chip>() -> RootComplex<C> {
    let mut rc = endpoint();
    pci_host::enable_master(&mut rc);
    rc.upstream().memory.map_ram(HOST, HOST_SIZE);
    rc
}

/// Chip `C` out of reset, as `Function` has it: on each link, it reaches
/// the RAM of the link's host at `IOVA`.
pub fn function<C: Chip>() -> RootComplex<C> {
    let mut rc = RootComplex::new(C::new(None, &[]));
    for link in 0..C::LINKS.len() {
        rc.select(link);
        rc.upstream().memory.map_ram(IOVA, HOST_SIZE);
    }
    rc.select(0);
    rc
}

/// `ports`, the VFs of each link's first PF enabled; `Port::function` gives each.
pub fn vfs<C: Chip>() -> Vec<Port<C>> {
    let mut ports = ports::<C>();
    for (port, pfs) in ports.iter_mut().zip(C::LINKS) {
        if pfs[0].total_vfs != 0 {
            let n = pfs[0].total_vfs.try_into().expect("up to 7 VFs");
            pci_host::enable_vfs(port, n);
        }
    }
    ports
}

/// `function`, a port on each link.
pub fn ports<C: Chip>() -> Vec<Port<C>> {
    Port::all(function())
}

/// The device the bridges' tests drive: BAR0 and BAR2 as memories, and the
/// bursts and interrupts it is given. It is functions 0, 2 and 3.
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

/// Its second PF: functions 1 and 4.
pub const SECOND: Identity = Identity {
    device_id: 0x0e92,
    class_code: 0x00ff_0100,
    subsys_id: 0x0002,
    bar2_size: 0,
    msix_vectors: 2,
    total_vfs: 1,
    vf_device_id: 0x0e93,
    ats: false,
    caps: &[],
    ..IDENTITY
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
        len: usize,
    },
    /// `be` gives the strobes of the first and last DW.
    Write {
        addr: u64,
        data: Vec<u32>,
        be: [u8; 2],
    },
}

/// `IDENTITY`'s device.
#[derive(Debug)]
pub struct App {
    /// BAR0 of every function, which answers each access in turn after
    /// `latency` cycles, with SLVERR if `err`.
    pub mem: Vec<u32>,
    pub latency: u32,
    pub err: bool,
    pub requests: Vec<AppReq>,
    /// The accesses unanswered as each arrived.
    pub depths: Vec<usize>,
    pending: VecDeque<(Access, u32)>,
    /// BAR2, which answers each access as it comes to it.
    pub bar2: Vec<u32>,
    /// The offset and DWs of each access to BAR2, and whether a write.
    pub bar2_accesses: Vec<(u64, usize, bool)>,
    /// Bursts to make, all at once, from `func`, with IDs that go round
    /// `ids` of them.
    pub dma: VecDeque<Dma>,
    pub ids: u16,
    made: u16,
    in_flight: usize,
    /// Each read burst's data, None if any beat failed.
    pub reads: Vec<Option<Vec<u32>>>,
    /// The ID of each burst answered, and whether a write, in turn.
    pub responses: Vec<(u16, bool)>,
    /// Vectors to raise, one a cycle, of `func`.
    pub msix: VecDeque<u8>,
    pub func: u8,
    /// `fn_active` as last sampled.
    pub active: u8,
    /// The MSI-X Table Size each function offers.
    pub vectors: [u8; MAX_FNS],
}

/// `op` on `mem` from DW `dw`: a read's data.
fn access(mem: &mut [u32], dw: usize, op: &Op) -> Vec<u32> {
    match op {
        Op::Read(n) => mem[dw..dw + n].to_vec(),
        Op::Write { data, strb } => {
            for (i, (&d, &s)) in data.iter().zip(strb).enumerate() {
                let m = byte_mask(s);
                mem[dw + i] = mem[dw + i] & !m | d & m;
            }
            Vec::new()
        }
    }
}

impl App {
    fn burst(&self, dma: &Dma) -> Burst {
        let id = self.made % self.ids.max(1);
        let (addr, op) = match dma {
            Dma::Read { addr, len } => (*addr, Op::Read(*len)),
            Dma::Write { addr, data, be } => {
                let n = data.len();
                let strb = (0..n).map(|i| match i {
                    0 => be[0],
                    _ if i == n - 1 => be[1],
                    _ => 0xf,
                });
                let (data, strb) = (data.clone(), strb.collect());
                (*addr, Op::Write { data, strb })
            }
        };
        Burst {
            id,
            user: self.func,
            addr,
            op,
        }
    }
}

impl Device for App {
    const IDENTITY: Identity = IDENTITY;
    const LINKS: &'static [&'static [Identity]] = &[&[IDENTITY, SECOND]];

    fn new(_trace: Option<&Path>, _plusargs: &[&str]) -> Self {
        Self {
            mem: vec![0; IDENTITY.bar0_size as usize / 4],
            latency: 0,
            err: false,
            requests: Vec::new(),
            depths: Vec::new(),
            pending: VecDeque::new(),
            bar2: vec![0; IDENTITY.bar2_size as usize / 4],
            bar2_accesses: Vec::new(),
            dma: VecDeque::new(),
            ids: 1,
            made: 0,
            in_flight: 0,
            reads: Vec::new(),
            responses: Vec::new(),
            msix: VecDeque::new(),
            func: 0,
            active: 0,
            vectors: [IDENTITY.msix_vectors as u8; MAX_FNS],
        }
    }

    fn cycle(&mut self, links: &mut [Bus], _eth: EthIn) -> EthOut {
        let bus = &mut links[0];
        if bus.in_reset() {
            self.pending.clear();
        }
        while let Some(a) = bus.access() {
            self.depths.push(self.pending.len());
            if a.bar == Bar::Bar0 {
                let (data, strb) = match &a.op {
                    Op::Write { data, strb } => (data[0], strb[0]),
                    Op::Read(_) => (0, 0),
                };
                self.requests.push(AppReq {
                    func: a.func,
                    write: a.op.is_write(),
                    addr: a.offset as u16,
                    data,
                    biten: byte_mask(strb),
                });
            } else {
                self.bar2_accesses
                    .push((a.offset, a.op.dws(), a.op.is_write()));
            }
            let latency = if a.bar == Bar::Bar0 { self.latency } else { 0 };
            self.pending.push_back((a, latency));
        }
        while let Some((_, left)) = self.pending.front_mut() {
            if *left > 0 {
                *left -= 1;
                break;
            }
            let (a, _) = self.pending.pop_front().unwrap();
            let dw = (a.offset / 4) as usize;
            bus.respond(match a.bar {
                Bar::Bar0 if self.err => Err(AxiError::Slave),
                Bar::Bar0 => Ok(access(&mut self.mem, dw, &a.op)),
                Bar::Bar2 => Ok(access(&mut self.bar2, dw, &a.op)),
            });
        }

        while let Some(r) = bus.completion() {
            if !r.write {
                self.reads.push(r.result.ok());
            }
            self.responses.push((r.id, r.write));
            self.in_flight -= 1;
        }
        while let Some(dma) = self.dma.pop_front() {
            bus.burst(self.burst(&dma));
            self.made = self.made.wrapping_add(1);
            self.in_flight += 1;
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
        bus.busy = !self.pending.is_empty() || self.in_flight > 0 || !self.msix.is_empty();
        EthOut::default()
    }
}
