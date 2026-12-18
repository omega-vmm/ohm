//! `pcie_axi_bridge`, the RTL bridge, behind the `PCIe` hard IP: `Rtl` hosts
//! a `Device` on its AXI ports, as `pcie_sim::bridge::AxiBridge` does on the
//! bridge in Rust.
//!
//! Agents take the bridge's BAR0 and BAR2 bursts and offer them to the
//! device as accesses, which it answers in turn, and make its DMA bursts on
//! the bridge's slave.

use pcie_sim::Identity;
use pcie_sim::axi::{Burst, Master, MasterOut, Response, Slave, SlaveOut};
use pcie_sim::axis::Axis;
use pcie_sim::bridge::{Access, Bar, Bus, Device};
use pcie_sim::chip::{CfgOut, Chip, ChipIn, ChipOut, LinkOut};
use pcie_sim::rtl::{Lanes, lanes};
use std::collections::VecDeque;
use std::path::Path;

verilate::include_model!(pcie_axi_bridge_tb);

/// `BAR0_W` and `BAR2_W` of the bridge as the testbench has it.
const BAR_W: u32 = 16;

/// A `tuser` wider than 64 bits, as a Verilated model has it.
const fn words(v: u128) -> [u32; 3] {
    [v as u32, (v >> 32) as u32, (v >> 64) as u32]
}

#[derive(Debug)]
pub struct Rtl<D> {
    model: PcieAxiBridgeTb,
    pub device: D,
    bus: Bus,
    bar0: Slave,
    bar2: Slave,
    dma: Master,
    /// The BAR, ID and kind of each access the device has not answered.
    order: VecDeque<(Bar, u16, bool)>,
}

/// The access `burst` on `bar` makes.
fn access(bar: Bar, burst: Burst) -> Access {
    let func = if bar == Bar::Bar0 {
        (burst.addr >> BAR_W) as u8
    } else {
        0
    };
    Access {
        bar,
        func,
        offset: burst.addr & ((1 << BAR_W) - 1),
        op: burst.op,
    }
}

impl<D: Device> Rtl<D> {
    fn reset(&mut self) {
        let width = lanes(&self.model.m_axi_wdata);
        (self.bar0, self.bar2, self.dma) = (Slave::new(1), Slave::new(width), Master::new(width));
        self.order.clear();
    }

    /// The bridge's AXI inputs, from the agents.
    fn drive(&mut self) -> (SlaveOut, SlaveOut, MasterOut) {
        let m = &mut self.model;
        let s0 = self.bar0.drive();
        (m.m_axil_awready, m.m_axil_wready, m.m_axil_arready) = (s0.awready, s0.wready, s0.arready);
        (m.m_axil_bvalid, m.m_axil_bresp) = (s0.bvalid, s0.bresp);
        (m.m_axil_rvalid, m.m_axil_rdata, m.m_axil_rresp) = (s0.rvalid, s0.rdata[0], s0.rresp);
        let s2 = self.bar2.drive();
        (m.m_axi_awready, m.m_axi_wready, m.m_axi_arready) = (s2.awready, s2.wready, s2.arready);
        (m.m_axi_bvalid, m.m_axi_bid, m.m_axi_bresp) = (s2.bvalid, s2.bid, s2.bresp);
        (m.m_axi_rvalid, m.m_axi_rid, m.m_axi_rresp, m.m_axi_rlast) =
            (s2.rvalid, s2.rid, s2.rresp, s2.rlast);
        m.m_axi_rdata.set(&s2.rdata);
        let d = self.dma.drive();
        (m.s_axi_awvalid, m.s_axi_awid, m.s_axi_awaddr) = (d.awvalid, d.awid, d.awaddr);
        (m.s_axi_awlen, m.s_axi_awsize, m.s_axi_awuser) = (d.awlen, d.awsize, d.awuser);
        (m.s_axi_wvalid, m.s_axi_wstrb, m.s_axi_wlast) = (d.wvalid, d.wstrb, d.wlast);
        m.s_axi_wdata.set(&d.wdata);
        (m.s_axi_arvalid, m.s_axi_arid, m.s_axi_araddr) = (d.arvalid, d.arid, d.araddr);
        (m.s_axi_arlen, m.s_axi_arsize, m.s_axi_aruser) = (d.arlen, d.arsize, d.aruser);
        (m.s_axi_awburst, m.s_axi_arburst) = (1, 1);
        (m.s_axi_bready, m.s_axi_rready) = (d.bready, d.rready);
        let irq = self.bus.take_interrupt();
        m.irq_valid = irq.is_some();
        (m.irq_fn, m.irq_vector) = irq.unwrap_or_default();
        (s0, s2, d)
    }

    /// The cycle's handshakes, from the bridge's outputs.
    fn take(&mut self, s0: &SlaveOut, s2: &SlaveOut, d: &MasterOut) {
        let m = &self.model;
        let bar0 = MasterOut {
            awvalid: m.m_axil_awvalid,
            awaddr: u64::from(m.m_axil_awaddr),
            wvalid: m.m_axil_wvalid,
            wdata: m.m_axil_wdata.get(),
            wstrb: u64::from(m.m_axil_wstrb),
            wlast: true,
            bready: m.m_axil_bready,
            arvalid: m.m_axil_arvalid,
            araddr: u64::from(m.m_axil_araddr),
            rready: m.m_axil_rready,
            ..MasterOut::default()
        };
        let bar2 = MasterOut {
            awvalid: m.m_axi_awvalid,
            awid: m.m_axi_awid,
            awaddr: u64::from(m.m_axi_awaddr),
            awlen: m.m_axi_awlen,
            awsize: m.m_axi_awsize,
            wvalid: m.m_axi_wvalid,
            wdata: m.m_axi_wdata.get(),
            wstrb: m.m_axi_wstrb,
            wlast: m.m_axi_wlast,
            bready: m.m_axi_bready,
            arvalid: m.m_axi_arvalid,
            arid: m.m_axi_arid,
            araddr: u64::from(m.m_axi_araddr),
            arlen: m.m_axi_arlen,
            arsize: m.m_axi_arsize,
            rready: m.m_axi_rready,
            ..MasterOut::default()
        };
        let dma = SlaveOut {
            awready: m.s_axi_awready,
            wready: m.s_axi_wready,
            bvalid: m.s_axi_bvalid,
            bid: m.s_axi_bid,
            bresp: m.s_axi_bresp,
            arready: m.s_axi_arready,
            rvalid: m.s_axi_rvalid,
            rid: m.s_axi_rid,
            rdata: m.s_axi_rdata.get(),
            rresp: m.s_axi_rresp,
            rlast: m.s_axi_rlast,
        };
        self.bar0.take(&bar0, s0);
        self.bar2.take(&bar2, s2);
        self.dma.take(d, &dma);
    }

    /// Offers the bursts the slaves took to the device.
    fn offer(&mut self) {
        for bar in [Bar::Bar0, Bar::Bar2] {
            let slave = if bar == Bar::Bar0 {
                &mut self.bar0
            } else {
                &mut self.bar2
            };
            while let Some(burst) = slave.request() {
                self.order.push_back((bar, burst.id, burst.op.is_write()));
                self.bus.offer(access(bar, burst));
            }
        }
    }
}

impl<D: Device> Chip for Rtl<D> {
    const IDENTITY: Identity = D::IDENTITY;
    const LINKS: &'static [&'static [Identity]] = D::LINKS;
    const ETH: bool = D::ETH;

    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self {
        const { assert!(D::LINKS.len() == 1, "the bridge has one link") };
        let model = PcieAxiBridgeTb::new(trace, plusargs);
        let width = lanes(&model.m_axi_wdata);
        Self {
            model,
            device: D::new(None, plusargs),
            bus: Bus::default(),
            bar0: Slave::new(1),
            bar2: Slave::new(width),
            dma: Master::new(width),
            order: VecDeque::new(),
        }
    }

    fn cycle(&mut self, input: &ChipIn) -> ChipOut {
        let link = &input.links[0];
        if !link.rst_n {
            self.reset();
        }
        self.bus.set_state(
            link.rst_n,
            if link.rst_n { self.model.fn_active } else { 0 },
        );
        self.bus.config_in(&link.cfg);
        let eth = self
            .device
            .cycle(std::slice::from_mut(&mut self.bus), input.eth);
        while let Some(result) = self.bus.take_result() {
            let Some((bar, id, write)) = self.order.pop_front() else {
                break;
            };
            let slave = if bar == Bar::Bar0 {
                &mut self.bar0
            } else {
                &mut self.bar2
            };
            slave.respond(Response { id, write, result });
        }
        while let Some(burst) = self.bus.take_burst() {
            self.dma.push(burst);
        }

        let m = &mut self.model;
        m.rst_n = link.rst_n;
        m.m_axis_cq_tvalid = link.cq.tvalid;
        m.m_axis_cq_tdata = link.cq.tdata;
        m.m_axis_cq_tkeep = link.cq.tkeep;
        m.m_axis_cq_tlast = link.cq.tlast;
        m.m_axis_cq_tuser = words(link.cq.tuser);
        m.s_axis_cc_tready = link.cc_tready;
        m.s_axis_rq_tready = link.rq_tready;
        m.m_axis_rc_tvalid = link.rc.tvalid;
        m.m_axis_rc_tdata = link.rc.tdata;
        m.m_axis_rc_tkeep = link.rc.tkeep;
        m.m_axis_rc_tlast = link.rc.tlast;
        m.m_axis_rc_tuser = words(link.rc.tuser);
        m.cfg_function_status = link.cfg.function_status;
        m.cfg_vf_enable = link.cfg.vf_enable;
        m.cfg_flr_in_process = link.cfg.flr_in_process;
        m.cfg_ats_control_enable = link.cfg.ats_control_enable;
        m.cfg_max_payload = link.cfg.max_payload;
        m.cfg_max_read_req = link.cfg.max_read_req;
        let (s0, s2, d) = self.drive();
        self.model.eval();
        self.take(&s0, &s2, &d);
        self.offer();
        while let Some(response) = self.dma.response() {
            self.bus.complete(response);
        }

        let m = &self.model;
        let mut out = LinkOut {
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
        };
        self.bus.config_out(&mut out.cfg);
        let clkreq =
            m.busy || self.bus.pending() || self.bar0.busy() || self.bar2.busy() || self.dma.busy();
        self.model.tick();
        let mut chip = ChipOut {
            clkreq,
            eth,
            ..ChipOut::default()
        };
        chip.links[0] = out;
        chip
    }

    fn flush_trace(&mut self) {
        self.model.flush_trace();
    }
}
