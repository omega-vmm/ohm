//! `pcie_axi_bridge`, the RTL bridge, behind the `PCIe` hard IP: `Rtl` hosts
//! a `Device` on its AXI ports, as `pcie_sim::bridge::AxiBridge` does on the
//! bridge in Rust.

use pcie_sim::Identity;
use pcie_sim::axi::{Burst, Master, MasterOut, Slave, SlaveOut};
use pcie_sim::axis::Axis;
use pcie_sim::bridge::{Access, Bar, Bus, Device};
use pcie_sim::chip::{CfgOut, Chip, ChipIn, ChipOut, words};
use std::path::Path;

verilate::include_model!(pcie_axi_bridge_tb);

/// `BAR0_W` and `BAR2_W` of the bridge as the testbench has it.
const BAR_W: u32 = 16;

#[derive(Debug)]
pub struct Rtl<D> {
    model: PcieAxiBridgeTb,
    pub device: D,
    bus: Bus,
    bar0: Slave,
    bar2: Slave,
    dma: Master,
    /// The BAR whose access the device has.
    waiting: Option<Bar>,
}

/// The access a burst of one beat on `bar` makes.
fn access(bar: Bar, burst: Burst) -> Access {
    let (addr, write) = match burst {
        Burst::Read { addr, .. } => (addr, None),
        Burst::Write {
            addr, data, strb, ..
        } => (addr, Some((data[0], strb[0]))),
    };
    let func = if bar == Bar::Bar0 {
        (addr >> BAR_W) as u8
    } else {
        0
    };
    Access {
        bar,
        func,
        offset: addr & ((1 << BAR_W) - 1),
        write,
    }
}

impl<D: Device> Rtl<D> {
    /// The AXI inputs of the bridge, from the agents' state.
    fn drive(&mut self) -> (SlaveOut, SlaveOut, MasterOut) {
        let m = &mut self.model;
        let s0 = self.bar0.drive();
        (m.m_axil_awready, m.m_axil_wready, m.m_axil_arready) = (s0.awready, s0.wready, s0.arready);
        (m.m_axil_bvalid, m.m_axil_bresp) = (s0.bvalid, s0.bresp);
        (m.m_axil_rvalid, m.m_axil_rdata, m.m_axil_rresp) = (s0.rvalid, s0.rdata, s0.rresp);
        let s2 = self.bar2.drive();
        (m.m_axi_awready, m.m_axi_wready, m.m_axi_arready) = (s2.awready, s2.wready, s2.arready);
        (m.m_axi_bvalid, m.m_axi_bresp) = (s2.bvalid, s2.bresp);
        (m.m_axi_rvalid, m.m_axi_rdata, m.m_axi_rresp, m.m_axi_rlast) =
            (s2.rvalid, s2.rdata, s2.rresp, s2.rlast);
        let d = self.dma.drive();
        (
            m.s_axi_awvalid,
            m.s_axi_awaddr,
            m.s_axi_awlen,
            m.s_axi_awuser,
        ) = (d.awvalid, d.awaddr, d.awlen, d.awuser);
        (
            m.s_axi_awsize,
            m.s_axi_awburst,
            m.s_axi_arsize,
            m.s_axi_arburst,
        ) = (2, 1, 2, 1);
        (m.s_axi_wvalid, m.s_axi_wdata, m.s_axi_wstrb, m.s_axi_wlast) =
            (d.wvalid, d.wdata, d.wstrb, d.wlast);
        (m.s_axi_bready, m.s_axi_rready) = (d.bready, d.rready);
        (
            m.s_axi_arvalid,
            m.s_axi_araddr,
            m.s_axi_arlen,
            m.s_axi_aruser,
        ) = (d.arvalid, d.araddr, d.arlen, d.aruser);
        let irq = self.bus.take_interrupt();
        m.irq_valid = irq.is_some();
        (m.irq_fn, m.irq_vector) = irq.unwrap_or_default();
        (s0, s2, d)
    }

    /// The handshakes of the cycle, from the bridge's outputs.
    fn take(&mut self, s0: &SlaveOut, s2: &SlaveOut, d: &MasterOut) {
        let m = &self.model;
        let bar0 = MasterOut {
            awvalid: m.m_axil_awvalid,
            awaddr: u64::from(m.m_axil_awaddr),
            wvalid: m.m_axil_wvalid,
            wdata: m.m_axil_wdata,
            wstrb: m.m_axil_wstrb,
            wlast: true,
            bready: m.m_axil_bready,
            arvalid: m.m_axil_arvalid,
            araddr: u64::from(m.m_axil_araddr),
            rready: m.m_axil_rready,
            ..MasterOut::default()
        };
        let bar2 = MasterOut {
            awvalid: m.m_axi_awvalid,
            awaddr: u64::from(m.m_axi_awaddr),
            awlen: m.m_axi_awlen,
            wvalid: m.m_axi_wvalid,
            wdata: m.m_axi_wdata,
            wstrb: m.m_axi_wstrb,
            wlast: m.m_axi_wlast,
            bready: m.m_axi_bready,
            arvalid: m.m_axi_arvalid,
            araddr: u64::from(m.m_axi_araddr),
            arlen: m.m_axi_arlen,
            rready: m.m_axi_rready,
            ..MasterOut::default()
        };
        let dma = SlaveOut {
            awready: m.s_axi_awready,
            wready: m.s_axi_wready,
            bvalid: m.s_axi_bvalid,
            bresp: m.s_axi_bresp,
            arready: m.s_axi_arready,
            rvalid: m.s_axi_rvalid,
            rdata: m.s_axi_rdata,
            rresp: m.s_axi_rresp,
            rlast: m.s_axi_rlast,
        };
        self.bar0.take(&bar0, s0);
        self.bar2.take(&bar2, s2);
        self.dma.take(d, &dma);
    }
}

impl<D: Device> Chip for Rtl<D> {
    const IDENTITY: Identity = D::IDENTITY;
    const ETH: bool = D::ETH;

    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self {
        Self {
            model: PcieAxiBridgeTb::new(trace, plusargs),
            device: D::new(None, plusargs),
            bus: Bus::default(),
            bar0: Slave::default(),
            bar2: Slave::default(),
            dma: Master::default(),
            waiting: None,
        }
    }

    fn cycle(&mut self, input: &ChipIn) -> ChipOut {
        if !input.rst_n {
            (self.bar0, self.bar2, self.dma, self.waiting) = Default::default();
        }
        self.bus.set_state(
            input.rst_n,
            if input.rst_n { self.model.fn_active } else { 0 },
        );
        self.bus.eth_in = input.eth;
        self.bus.config_in(&input.cfg);
        self.device.cycle(&mut self.bus);
        if let Some(response) = self.bus.take_response() {
            let slave = if self.waiting == Some(Bar::Bar2) {
                &mut self.bar2
            } else {
                &mut self.bar0
            };
            slave.respond(response.map(|d| vec![d]));
            self.waiting = None;
        }
        while let Some(burst) = self.bus.take_burst() {
            self.dma.push(burst);
        }

        let m = &mut self.model;
        m.rst_n = input.rst_n;
        m.m_axis_cq_tvalid = input.cq.tvalid;
        m.m_axis_cq_tdata = input.cq.tdata;
        m.m_axis_cq_tkeep = input.cq.tkeep;
        m.m_axis_cq_tlast = input.cq.tlast;
        m.m_axis_cq_tuser = words(input.cq.tuser);
        m.s_axis_cc_tready = input.cc_tready;
        m.s_axis_rq_tready = input.rq_tready;
        m.m_axis_rc_tvalid = input.rc.tvalid;
        m.m_axis_rc_tdata = input.rc.tdata;
        m.m_axis_rc_tkeep = input.rc.tkeep;
        m.m_axis_rc_tlast = input.rc.tlast;
        m.m_axis_rc_tuser = words(input.rc.tuser);
        m.cfg_function_status = input.cfg.function_status;
        m.cfg_vf_enable = input.cfg.vf_enable;
        m.cfg_flr_in_process = input.cfg.flr_in_process;
        m.cfg_ats_control_enable = input.cfg.ats_control_enable;
        let (s0, s2, d) = self.drive();
        self.model.eval();
        self.take(&s0, &s2, &d);

        if self.waiting.is_none() {
            let bar0 = self.bar0.request().map(|b| access(Bar::Bar0, b));
            if let Some(a) = bar0.or_else(|| self.bar2.request().map(|b| access(Bar::Bar2, b))) {
                self.bus.offer(a);
                self.waiting = Some(a.bar);
            }
        }
        while let Some(response) = self.dma.completion() {
            self.bus.complete(response);
        }

        let m = &self.model;
        let mut out = ChipOut {
            cq_tready: m.m_axis_cq_tready,
            cc: Axis {
                tvalid: m.s_axis_cc_tvalid,
                tdata: m.s_axis_cc_tdata,
                tkeep: m.s_axis_cc_tkeep,
                tlast: m.s_axis_cc_tlast,
                tuser: u128::from(m.s_axis_cc_tuser),
            },
            rq: Axis {
                tvalid: m.s_axis_rq_tvalid,
                tdata: m.s_axis_rq_tdata,
                tkeep: m.s_axis_rq_tkeep,
                tlast: m.s_axis_rq_tlast,
                tuser: u128::from(m.s_axis_rq_tuser),
            },
            rc_tready: m.m_axis_rc_tready,
            cfg: CfgOut {
                flr_done: m.cfg_flr_done,
                interrupt_msix_int: m.cfg_interrupt_msix_int,
                interrupt_msi_function_number: m.cfg_interrupt_msi_function_number,
                interrupt_msix_data: m.cfg_interrupt_msix_data,
                ..CfgOut::default()
            },
            clkreq: m.busy
                || self.bus.pending()
                || self.bar0.busy()
                || self.bar2.busy()
                || self.dma.busy(),
            eth: self.bus.eth_out,
        };
        self.bus.config_out(&mut out.cfg);
        self.model.tick();
        out
    }

    fn flush_trace(&mut self) {
        self.model.flush_trace();
    }
}
