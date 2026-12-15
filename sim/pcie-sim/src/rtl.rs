//! A chip's RTL core on a shell: the AXI ports of a `Core`, which
//! `RtlDevice` drives as a `Device`.
//!
//! The ports, as the core sees them (`pcie_axi_ports.svh`): BAR0's
//! AXI4-Lite slave `s_axil_*`, at `{function, offset}`; BAR2's AXI4 slave
//! `s_axi_*`; the DMA's AXI4 master `m_axi_*`, with the function in
//! `AxUSER`; `irq_valid`, `irq_fn` and `irq_vector`; `fn_active`;
//! `cfg_ext_*` and `cfg_msix_table_size`, as on the hard IP (`chip`); and
//! `busy`, its clock request. The AXI4 ports are as wide as the core makes
//! them, up to 512 bits, with 16-bit IDs.

use crate::Identity;
use crate::axi::{AxiResult, Beat, Burst, MAX_DWS, Master, MasterOut, Slave, SlaveOut};
use crate::bridge::{Bar, Bus, Device};
use crate::chip::{CfgIn, CfgOut, EthIn, EthOut};
use std::collections::VecDeque;
use std::path::Path;

#[derive(Clone, Copy, Debug, Default)]
pub struct CoreIn {
    pub rst_n: bool,
    pub bar0: MasterOut,
    pub bar2: MasterOut,
    pub dma: SlaveOut,
    pub fn_active: u8,
    /// Its `cfg_ext_*` requests.
    pub cfg: CfgIn,
    pub eth: EthIn,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CoreOut {
    pub bar0: SlaveOut,
    pub bar2: SlaveOut,
    pub dma: MasterOut,
    /// The function and vector of `irq_valid`.
    pub irq: Option<(u8, u8)>,
    /// Its `cfg_ext_*` read data and `cfg_msix_table_size`.
    pub cfg: CfgOut,
    pub busy: bool,
    pub eth: EthOut,
}

/// A core's model, as `impl_core!` implements it for a Verilated one.
pub trait Core: std::fmt::Debug + Sized + 'static {
    const IDENTITY: Identity;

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

/// The DWs of `port`.
pub const fn lanes<L: Lanes>(_port: &L) -> usize {
    L::DWS
}

/// Core `C` as a `Device`: BAR accesses as AXI transactions on its slaves,
/// answered in order, and the bursts of its master as DMA.
#[derive(Debug)]
pub struct RtlDevice<C> {
    pub core: C,
    bar0: Master,
    bar2: Master,
    dma: Slave,
    /// Each access not yet answered on the bus, in order.
    order: VecDeque<Pending>,
}

/// An access on a BAR's agent, and its result once it has one.
#[derive(Debug)]
struct Pending {
    bar: Bar,
    write: bool,
    result: Option<AxiResult<Vec<u32>>>,
}

impl<C: Core> RtlDevice<C> {
    fn reset(&mut self) {
        let width = self.core.width();
        (self.bar0, self.bar2, self.dma) = (Master::new(1), Master::new(width), Slave::new(width));
        self.order.clear();
    }
}

impl<C: Core> Device for RtlDevice<C> {
    const IDENTITY: Identity = C::IDENTITY;
    const ETH: bool = C::ETH;

    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self {
        let core = C::new(trace, plusargs);
        let width = core.width();
        Self {
            core,
            bar0: Master::new(1),
            bar2: Master::new(width),
            dma: Slave::new(width),
            order: VecDeque::new(),
        }
    }

    fn cycle(&mut self, bus: &mut Bus) {
        if bus.in_reset() {
            self.reset();
        }
        while let Some(a) = bus.access() {
            let (agent, addr) = match a.bar {
                Bar::Bar0 => (
                    &mut self.bar0,
                    u64::from(a.func) << C::IDENTITY.bar0_size.trailing_zeros() | a.offset,
                ),
                Bar::Bar2 => (&mut self.bar2, a.offset),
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
        let input = CoreIn {
            rst_n: !bus.in_reset(),
            bar0: self.bar0.drive(),
            bar2: self.bar2.drive(),
            dma: self.dma.drive(),
            fn_active: bus.fn_active(),
            cfg,
            eth: bus.eth_in,
        };
        let out = self.core.cycle(&input);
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
        while let Some(result) = self.order.front_mut().and_then(|p| p.result.take()) {
            self.order.pop_front();
            bus.respond(result);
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
        for (f, size) in bus.msix_table_size.iter_mut().enumerate() {
            *size = (out.cfg.msix_table_size >> (6 * f) & 0x3f) as u8;
        }
        bus.busy = out.busy || !self.order.is_empty() || self.dma.busy();
        bus.eth_out = out.eth;
    }

    fn flush_trace(&mut self) {
        self.core.flush_trace();
    }
}

/// Implements `Core` for a Verilated model with the ports the module
/// documentation names, Ethernet's too with `eth`.
#[macro_export]
macro_rules! impl_core {
    ($model:ty, $id:expr) => {
        $crate::impl_core!(@impl $model, $id, false, |_m, _i| {}, |_m| ::std::default::Default::default());
    };
    ($model:ty, $id:expr, eth) => {
        $crate::impl_core!(@impl $model, $id, true,
            |m: &mut $model, i: &$crate::chip::EthIn| {
                m.eth_rx_valid = i.rx_valid;
                m.eth_rx_last = i.rx_last;
                m.eth_rx_bytes = i.rx_bytes;
                m.eth_rx_data = i.rx_data;
            },
            |m: &$model| $crate::chip::EthOut {
                rx_ready: m.eth_rx_ready,
                tx_valid: m.eth_tx_valid,
                tx_last: m.eth_tx_last,
                tx_bytes: m.eth_tx_bytes,
                tx_data: m.eth_tx_data,
            });
    };
    (@impl $model:ty, $id:expr, $eth:expr, $eth_in:expr, $eth_out:expr) => {
        impl $crate::rtl::Core for $model {
            const IDENTITY: $crate::Identity = $id;
            const ETH: bool = $eth;

            fn new(trace: ::std::option::Option<&::std::path::Path>, plusargs: &[&str]) -> Self {
                <$model>::new(trace, plusargs)
            }

            fn width(&self) -> usize {
                $crate::rtl::lanes(&self.s_axi_wdata)
            }

            fn cycle(&mut self, i: &$crate::rtl::CoreIn) -> $crate::rtl::CoreOut {
                use $crate::axi::{MasterOut, SlaveOut};
                use $crate::rtl::Lanes;
                self.rst_n = i.rst_n;
                self.s_axil_awvalid = i.bar0.awvalid;
                self.s_axil_awaddr = i.bar0.awaddr as _;
                self.s_axil_wvalid = i.bar0.wvalid;
                self.s_axil_wdata = i.bar0.wdata[0];
                self.s_axil_wstrb = i.bar0.wstrb as _;
                self.s_axil_bready = i.bar0.bready;
                self.s_axil_arvalid = i.bar0.arvalid;
                self.s_axil_araddr = i.bar0.araddr as _;
                self.s_axil_rready = i.bar0.rready;
                self.s_axi_awvalid = i.bar2.awvalid;
                self.s_axi_awid = i.bar2.awid;
                self.s_axi_awaddr = i.bar2.awaddr as _;
                self.s_axi_awlen = i.bar2.awlen;
                self.s_axi_awsize = i.bar2.awsize;
                self.s_axi_awburst = 1;
                self.s_axi_wvalid = i.bar2.wvalid;
                Lanes::set(&mut self.s_axi_wdata, &i.bar2.wdata);
                self.s_axi_wstrb = i.bar2.wstrb as _;
                self.s_axi_wlast = i.bar2.wlast;
                self.s_axi_bready = i.bar2.bready;
                self.s_axi_arvalid = i.bar2.arvalid;
                self.s_axi_arid = i.bar2.arid;
                self.s_axi_araddr = i.bar2.araddr as _;
                self.s_axi_arlen = i.bar2.arlen;
                self.s_axi_arsize = i.bar2.arsize;
                self.s_axi_arburst = 1;
                self.s_axi_rready = i.bar2.rready;
                self.m_axi_awready = i.dma.awready;
                self.m_axi_wready = i.dma.wready;
                self.m_axi_bvalid = i.dma.bvalid;
                self.m_axi_bid = i.dma.bid;
                self.m_axi_bresp = i.dma.bresp;
                self.m_axi_arready = i.dma.arready;
                self.m_axi_rvalid = i.dma.rvalid;
                self.m_axi_rid = i.dma.rid;
                Lanes::set(&mut self.m_axi_rdata, &i.dma.rdata);
                self.m_axi_rresp = i.dma.rresp;
                self.m_axi_rlast = i.dma.rlast;
                self.fn_active = i.fn_active;
                self.cfg_ext_read_received = i.cfg.ext_read_received;
                self.cfg_ext_write_received = i.cfg.ext_write_received;
                self.cfg_ext_register_number = i.cfg.ext_register_number;
                self.cfg_ext_function_number = i.cfg.ext_function_number;
                self.cfg_ext_write_data = i.cfg.ext_write_data;
                self.cfg_ext_write_byte_enable = i.cfg.ext_write_byte_enable;
                ($eth_in)(&mut *self, &i.eth);
                self.eval();
                let output = $crate::rtl::CoreOut {
                    bar0: SlaveOut {
                        awready: self.s_axil_awready,
                        wready: self.s_axil_wready,
                        bvalid: self.s_axil_bvalid,
                        bresp: self.s_axil_bresp,
                        arready: self.s_axil_arready,
                        rvalid: self.s_axil_rvalid,
                        rdata: Lanes::get(&self.s_axil_rdata),
                        rresp: self.s_axil_rresp,
                        rlast: true,
                        ..SlaveOut::default()
                    },
                    bar2: SlaveOut {
                        awready: self.s_axi_awready,
                        wready: self.s_axi_wready,
                        bvalid: self.s_axi_bvalid,
                        bid: self.s_axi_bid,
                        bresp: self.s_axi_bresp,
                        arready: self.s_axi_arready,
                        rvalid: self.s_axi_rvalid,
                        rid: self.s_axi_rid,
                        rdata: Lanes::get(&self.s_axi_rdata),
                        rresp: self.s_axi_rresp,
                        rlast: self.s_axi_rlast,
                    },
                    dma: MasterOut {
                        awvalid: self.m_axi_awvalid,
                        awid: self.m_axi_awid,
                        awaddr: self.m_axi_awaddr,
                        awlen: self.m_axi_awlen,
                        awsize: self.m_axi_awsize,
                        awuser: self.m_axi_awuser,
                        wvalid: self.m_axi_wvalid,
                        wdata: Lanes::get(&self.m_axi_wdata),
                        wstrb: self.m_axi_wstrb as u64,
                        wlast: self.m_axi_wlast,
                        bready: self.m_axi_bready,
                        arvalid: self.m_axi_arvalid,
                        arid: self.m_axi_arid,
                        araddr: self.m_axi_araddr,
                        arlen: self.m_axi_arlen,
                        arsize: self.m_axi_arsize,
                        aruser: self.m_axi_aruser,
                        rready: self.m_axi_rready,
                    },
                    irq: self.irq_valid.then_some((self.irq_fn, self.irq_vector)),
                    cfg: $crate::chip::CfgOut {
                        ext_read_data: self.cfg_ext_read_data,
                        ext_read_data_valid: self.cfg_ext_read_data_valid,
                        msix_table_size: self.cfg_msix_table_size,
                        ..::std::default::Default::default()
                    },
                    busy: self.busy,
                    eth: ($eth_out)(&*self),
                };
                self.tick();
                output
            }

            fn flush_trace(&mut self) {
                <$model>::flush_trace(self)
            }
        }
    };
}
