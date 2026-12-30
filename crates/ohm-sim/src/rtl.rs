//! A chip's RTL core on a shell: the AXI ports of a `Core`, as
//! `pcie_core.svh` gives them, which `RtlDevice` drives as a `Device`.

use crate::Links;
use crate::axi::{AxiResult, Beat, Burst, MAX_DWS, Master, MasterOut, Slave, SlaveOut};
use crate::bridge::{Bar, Bus, Device};
use crate::chip::{CfgIn, CfgOut, EthIn, EthOut, MAX_LINKS};
use std::collections::VecDeque;
use std::path::Path;

#[derive(Clone, Copy, Debug, Default)]
pub struct CoreIn {
    pub links: [CoreLinkIn; MAX_LINKS],
    pub eth: EthIn,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CoreOut {
    pub links: [CoreLinkOut; MAX_LINKS],
    pub busy: bool,
    pub eth: EthOut,
}

/// A core's inputs from the shell of a link.
#[derive(Clone, Copy, Debug, Default)]
pub struct CoreLinkIn {
    pub rst_n: bool,
    pub bar0: MasterOut,
    pub bar2: MasterOut,
    pub dma: SlaveOut,
    pub fn_active: u8,
    pub bus_master: u8,
    /// Its `cfg_ext_*` requests.
    pub cfg: CfgIn,
}

/// A core's outputs to the shell of a link.
#[derive(Clone, Copy, Debug, Default)]
pub struct CoreLinkOut {
    pub bar0: SlaveOut,
    pub bar2: SlaveOut,
    pub dma: MasterOut,
    /// The function and vector of `irq_valid`.
    pub irq: Option<(u8, u8)>,
    /// Its `cfg_ext_*` read data and `cfg_msix_table_size`.
    pub cfg: CfgOut,
}

/// A core's model, as `ohm-build` implements it for a Verilated one.
pub trait Core: std::fmt::Debug + Sized + 'static {
    /// The PFs on each link.
    const LINKS: Links;

    const ETH: bool = false;

    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self;

    /// The DWs of a beat on its AXI4 ports.
    fn width(&self) -> usize;

    /// One clock cycle: the outputs before the edge, given `input`.
    fn cycle(&mut self, input: &CoreIn) -> CoreOut;

    fn flush_trace(&mut self) {}
}

/// A Verilated model's data port: a DW in each lane.
pub trait Lanes {
    /// The DWs of the port.
    const DWS: usize;

    /// The port's lanes, those above it 0.
    fn get(&self) -> Beat;

    /// Sets the port to the lanes of `beat` it has.
    fn set(&mut self, beat: &Beat);
}

impl Lanes for u32 {
    const DWS: usize = 1;

    fn get(&self) -> Beat {
        let mut b = [0; MAX_DWS];
        b[0] = *self;
        b
    }

    fn set(&mut self, beat: &Beat) {
        *self = beat[0];
    }
}

impl Lanes for u64 {
    const DWS: usize = 2;

    fn get(&self) -> Beat {
        let mut b = [0; MAX_DWS];
        (b[0], b[1]) = (*self as u32, (*self >> 32) as u32);
        b
    }

    fn set(&mut self, beat: &Beat) {
        *self = Self::from(beat[1]) << 32 | Self::from(beat[0]);
    }
}

impl<const N: usize> Lanes for [u32; N] {
    const DWS: usize = N;

    fn get(&self) -> Beat {
        let mut b = [0; MAX_DWS];
        b[..N].copy_from_slice(self);
        b
    }

    fn set(&mut self, beat: &Beat) {
        self.copy_from_slice(&beat[..N]);
    }
}

/// A value moved onto a port, or off one, as wide as the other side is: a
/// Verilated model's ports are as wide as the RTL makes them.
pub trait Wire<T> {
    /// `self` as a `T`, truncated if `T` is narrower.
    fn wire(self) -> T;
}

impl<T> Wire<T> for T {
    fn wire(self) -> T {
        self
    }
}

macro_rules! wire {
    ($($narrow:ty => $wide:ty),*) => {$(
        impl Wire<$wide> for $narrow {
            fn wire(self) -> $wide {
                <$wide>::from(self)
            }
        }

        impl Wire<$narrow> for $wide {
            fn wire(self) -> $narrow {
                self as $narrow
            }
        }
    )*};
}

wire!(u8 => u16, u8 => u32, u8 => u64, u16 => u32, u16 => u64, u32 => u64);

/// `value` on a port, or off one: see `Wire`.
pub fn wire<F: Wire<T>, T>(value: F) -> T {
    value.wire()
}

/// The DWs of `port`.
pub const fn lanes<L: Lanes>(_port: &L) -> usize {
    L::DWS
}

/// Core `C` as a `Device`: BAR accesses as AXI transactions on its slaves,
/// answered in order, and the bursts of its master as DMA.
#[derive(Debug)]
pub struct RtlDevice<C> {
    pub core: C,
    links: [Agents; MAX_LINKS],
}

/// The AXI agents on a link's ports of the core.
#[derive(Debug)]
struct Agents {
    bar0: Master,
    bar2: Master,
    dma: Slave,
    /// Each access not yet answered on the bus, in order.
    order: VecDeque<Pending>,
    /// An access was answered this cycle. The core gets the next one too,
    /// for what the access set off: a register's write pulses a cycle
    /// after the write's response.
    answered: bool,
}

/// An access on a BAR's agent, and its result once it has one.
#[derive(Debug)]
struct Pending {
    bar: Bar,
    write: bool,
    result: Option<AxiResult<Vec<u32>>>,
}

impl Agents {
    fn new(width: usize) -> Self {
        Self {
            bar0: Master::new(1),
            bar2: Master::new(width),
            dma: Slave::new(width),
            order: VecDeque::new(),
            answered: false,
        }
    }

    /// The core's inputs from `bus`, whose BAR0 is `bar0_size` bytes.
    fn input(&mut self, bus: &mut Bus, bar0_size: u64) -> CoreLinkIn {
        while let Some(a) = bus.access() {
            let (agent, addr) = match a.bar {
                Bar::Bar0 => (
                    &mut self.bar0,
                    u64::from(a.func) << bar0_size.trailing_zeros() | a.offset,
                ),
                // `ohm-build` gives a chip with RTL no BAR1 or BAR3.
                Bar::Bar1 | Bar::Bar2 | Bar::Bar3 => (&mut self.bar2, a.offset),
            };
            self.order.push_back(Pending {
                bar: a.bar,
                write: a.op.is_write(),
                result: None,
            });
            agent.push(Burst {
                id: 0,
                user: 0,
                addr,
                op: a.op,
            });
        }
        while let Some(response) = bus.completion() {
            self.dma.respond(response);
        }

        let mut cfg = CfgIn::default();
        if let Some(c) = bus.config() {
            cfg.ext_read_received = c.write.is_none();
            cfg.ext_write_received = c.write.is_some();
            (cfg.ext_function_number, cfg.ext_register_number) = (c.func, c.reg);
            (cfg.ext_write_data, cfg.ext_write_byte_enable) = c.write.unwrap_or_default();
        }
        let dma = self.dma.drive();
        CoreLinkIn {
            rst_n: !bus.in_reset(),
            bar0: self.bar0.drive(),
            bar2: self.bar2.drive(),
            dma: SlaveOut {
                wready: dma.wready && !bus.hold_writes,
                ..dma
            },
            fn_active: bus.fn_active(),
            bus_master: bus.bus_master(),
            cfg,
        }
    }

    /// Gives `bus` the core's outputs `out`, given its inputs `input`.
    fn output(&mut self, bus: &mut Bus, input: &CoreLinkIn, out: &CoreLinkOut) {
        self.bar0.take(&input.bar0, &out.bar0);
        self.bar2.take(&input.bar2, &out.bar2);
        self.dma.take(&out.dma, &input.dma);

        // Bursts with one ID are answered in order on each of B and R.
        for (bar, agent) in [(Bar::Bar0, &mut self.bar0), (Bar::Bar2, &mut self.bar2)] {
            while let Some(r) = agent.response() {
                let p = (self.order.iter_mut())
                    .find(|p| p.bar == bar && p.write == r.write && p.result.is_none());
                p.unwrap().result = Some(r.result);
            }
        }
        self.answered = false;
        while let Some(result) = self.order.front_mut().and_then(|p| p.result.take()) {
            self.order.pop_front();
            bus.respond(result);
            self.answered = true;
        }
        while let Some(burst) = self.dma.request() {
            bus.burst(burst);
        }
        if let Some((func, vector)) = out.irq {
            bus.interrupt(func, vector);
        }
        if out.cfg.ext_read_data_valid {
            bus.config_read_data(out.cfg.ext_read_data);
        }
        bus.msix_table_size = out.cfg.msix_table_size;
    }

    fn busy(&self) -> bool {
        !self.order.is_empty() || self.answered || self.dma.busy()
    }
}

impl<C: Core> Device for RtlDevice<C> {
    const LINKS: Links = C::LINKS;
    const ETH: bool = C::ETH;

    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self {
        let core = C::new(trace, plusargs);
        let width = core.width();
        Self {
            core,
            links: std::array::from_fn(|_| Agents::new(width)),
        }
    }

    fn width(&self) -> usize {
        self.core.width()
    }

    fn cycle(&mut self, links: &mut [Bus], eth: EthIn) -> EthOut {
        let width = self.core.width();
        let mut input = CoreIn {
            eth,
            ..CoreIn::default()
        };
        for (i, bus) in links.iter_mut().enumerate() {
            if bus.in_reset() {
                self.links[i] = Agents::new(width);
            }
            input.links[i] = self.links[i].input(bus, C::LINKS[i][0].bar0_size);
        }
        let out = self.core.cycle(&input);
        for (i, bus) in links.iter_mut().enumerate() {
            let agents = &mut self.links[i];
            agents.output(bus, &input.links[i], &out.links[i]);
            bus.busy = out.busy || agents.busy();
        }
        out.eth
    }

    fn flush_trace(&mut self) {
        self.core.flush_trace();
    }
}
