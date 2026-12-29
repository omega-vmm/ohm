// An AXI bridge for the PCIe hard IP's user interface (pcie_axis_pkg), as
// AMD's AXI Bridge for PCI Express puts one on its integrated block, and
// as ohm_sim::bridge::AxiBridge in Rust:
//
// - BAR0 of each function goes on m_axil_*, an AXI4-Lite master at
//   {function, offset}, a DW an access, and BAR2 on m_axi_*, an AXI4
//   master at its offset, in bursts (see pcie_axi_completer).
// - s_axi_* is an AXI4 slave for the functions' DMA, the function in
//   AxUSER (see pcie_axi_requester), with an Address Translation Cache if
//   ATS.
// - irq_valid makes MSI-X vector irq_vector of function irq_fn pending; an
//   interrupt after a write's response follows its requests.
//
// The AXI4 ports are DATA_W bits wide, 32 to 512, with INCR bursts as wide
// as the bus and 16-bit IDs; the BAR2 master's are 0. cfg_max_payload and
// cfg_max_read_req are Device Control's Max Payload Size and Max Read
// Request Size. fn_active holds each function the hard IP has enabled, the
// PFS PFs from function 0 and the VFs of cfg_vf_enable, not in an FLR, and
// bus_master those with Bus Master Enable; the bridge completes an FLR at once. busy holds while a
// request arrives or is in progress.
module pcie_axi_bridge
  import pcie_axis_pkg::*;
#(
    parameter int BAR0_W      = 16,
    parameter int BAR2_W      = 12,
    parameter int DATA_W      = 512,
    parameter bit ATS         = 1'b0,
    parameter int ATC_ENTRIES = 4,
    parameter int PFS         = 1
) (
    input  logic                 clk,
    input  logic                 rst_n,

    input  logic [63:0]          m_axis_cq_tdata,
    input  logic [1:0]           m_axis_cq_tkeep,
    input  logic                 m_axis_cq_tlast,
    input  logic [CQ_USER_W-1:0] m_axis_cq_tuser,
    input  logic                 m_axis_cq_tvalid,
    output logic                 m_axis_cq_tready,

    output logic [63:0]          s_axis_cc_tdata,
    output logic [1:0]           s_axis_cc_tkeep,
    output logic                 s_axis_cc_tlast,
    output logic [CC_USER_W-1:0] s_axis_cc_tuser,
    output logic                 s_axis_cc_tvalid,
    input  logic                 s_axis_cc_tready,

    output logic [63:0]          s_axis_rq_tdata,
    output logic [1:0]           s_axis_rq_tkeep,
    output logic                 s_axis_rq_tlast,
    output logic [RQ_USER_W-1:0] s_axis_rq_tuser,
    output logic                 s_axis_rq_tvalid,
    input  logic                 s_axis_rq_tready,

    input  logic [63:0]          m_axis_rc_tdata,
    input  logic [1:0]           m_axis_rc_tkeep,
    input  logic                 m_axis_rc_tlast,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [RC_USER_W-1:0] m_axis_rc_tuser,
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic                 m_axis_rc_tvalid,
    output logic                 m_axis_rc_tready,

    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [4*MAX_FNS-1:0] cfg_function_status,
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic [MAX_FNS-1:0]   cfg_vf_enable,
    input  logic [MAX_FNS-1:0]   cfg_flr_in_process,
    output logic [MAX_FNS-1:0]   cfg_flr_done,
    input  logic [MAX_FNS-1:0]   cfg_ats_control_enable,
    input  logic [1:0]           cfg_max_payload,
    input  logic [2:0]           cfg_max_read_req,
    output logic                 cfg_interrupt_msix_int,
    output logic [7:0]           cfg_interrupt_msi_function_number,
    output logic [31:0]          cfg_interrupt_msix_data,

    output logic                 m_axil_awvalid,
    input  logic                 m_axil_awready,
    output logic [BAR0_W+2:0]    m_axil_awaddr,
    output logic [2:0]           m_axil_awprot,
    output logic                 m_axil_wvalid,
    input  logic                 m_axil_wready,
    output logic [31:0]          m_axil_wdata,
    output logic [3:0]           m_axil_wstrb,
    input  logic                 m_axil_bvalid,
    output logic                 m_axil_bready,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [1:0]           m_axil_bresp,
    /* verilator lint_on UNUSEDSIGNAL */
    output logic                 m_axil_arvalid,
    input  logic                 m_axil_arready,
    output logic [BAR0_W+2:0]    m_axil_araddr,
    output logic [2:0]           m_axil_arprot,
    input  logic                 m_axil_rvalid,
    output logic                 m_axil_rready,
    input  logic [31:0]          m_axil_rdata,
    input  logic [1:0]           m_axil_rresp,

    output logic                 m_axi_awvalid,
    input  logic                 m_axi_awready,
    output logic [15:0]          m_axi_awid,
    output logic [BAR2_W-1:0]    m_axi_awaddr,
    output logic [7:0]           m_axi_awlen,
    output logic [2:0]           m_axi_awsize,
    output logic [1:0]           m_axi_awburst,
    output logic                 m_axi_wvalid,
    input  logic                 m_axi_wready,
    output logic [DATA_W-1:0]    m_axi_wdata,
    output logic [DATA_W/8-1:0]  m_axi_wstrb,
    output logic                 m_axi_wlast,
    input  logic                 m_axi_bvalid,
    output logic                 m_axi_bready,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [15:0]          m_axi_bid,
    input  logic [1:0]           m_axi_bresp,
    /* verilator lint_on UNUSEDSIGNAL */
    output logic                 m_axi_arvalid,
    input  logic                 m_axi_arready,
    output logic [15:0]          m_axi_arid,
    output logic [BAR2_W-1:0]    m_axi_araddr,
    output logic [7:0]           m_axi_arlen,
    output logic [2:0]           m_axi_arsize,
    output logic [1:0]           m_axi_arburst,
    input  logic                 m_axi_rvalid,
    output logic                 m_axi_rready,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [15:0]          m_axi_rid,
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic [DATA_W-1:0]    m_axi_rdata,
    input  logic [1:0]           m_axi_rresp,
    input  logic                 m_axi_rlast,

    input  logic                 s_axi_awvalid,
    output logic                 s_axi_awready,
    input  logic [15:0]          s_axi_awid,
    input  logic [63:0]          s_axi_awaddr,
    input  logic [7:0]           s_axi_awlen,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [2:0]           s_axi_awsize,
    input  logic [1:0]           s_axi_awburst,
    /* verilator lint_on UNUSEDSIGNAL */
    input  fn_t                  s_axi_awuser,
    input  logic                 s_axi_wvalid,
    output logic                 s_axi_wready,
    input  logic [DATA_W-1:0]    s_axi_wdata,
    input  logic [DATA_W/8-1:0]  s_axi_wstrb,
    input  logic                 s_axi_wlast,
    output logic                 s_axi_bvalid,
    input  logic                 s_axi_bready,
    output logic [15:0]          s_axi_bid,
    output logic [1:0]           s_axi_bresp,
    input  logic                 s_axi_arvalid,
    output logic                 s_axi_arready,
    input  logic [15:0]          s_axi_arid,
    input  logic [63:0]          s_axi_araddr,
    input  logic [7:0]           s_axi_arlen,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [2:0]           s_axi_arsize,
    input  logic [1:0]           s_axi_arburst,
    /* verilator lint_on UNUSEDSIGNAL */
    input  fn_t                  s_axi_aruser,
    output logic                 s_axi_rvalid,
    input  logic                 s_axi_rready,
    output logic [15:0]          s_axi_rid,
    output logic [DATA_W-1:0]    s_axi_rdata,
    output logic [1:0]           s_axi_rresp,
    output logic                 s_axi_rlast,

    input  logic                 irq_valid,
    input  fn_t                  irq_fn,
    input  logic [4:0]           irq_vector,

    output logic [MAX_FNS-1:0]   fn_active,
    output logic [MAX_FNS-1:0]   bus_master,
    output logic                 busy
);

  localparam logic [1:0] INCR = 2'b01;

  for (genvar i = 0; i < MAX_FNS; i++) begin : g_fn
    assign bus_master[i] = cfg_function_status[4*i+2];
  end

  assign fn_active    = (cfg_vf_enable | MAX_FNS'((1 << PFS) - 1)) & ~cfg_flr_in_process;
  assign cfg_flr_done = cfg_flr_in_process;

  assign cfg_interrupt_msix_int            = irq_valid;
  assign cfg_interrupt_msi_function_number = 8'(irq_fn);
  assign cfg_interrupt_msix_data           = 32'(irq_vector);

  assign m_axil_awprot = 3'b000;
  assign m_axil_arprot = 3'b000;
  assign m_axi_awid    = '0;
  assign m_axi_arid    = '0;
  assign m_axi_awsize  = 3'($clog2(DATA_W / 8));
  assign m_axi_arsize  = 3'($clog2(DATA_W / 8));
  assign m_axi_awburst = INCR;
  assign m_axi_arburst = INCR;

  logic        inv_valid, cpl_busy, req_busy;
  fn_t         inv_fn;
  logic [15:0] inv_ta;
  logic [4:0]  inv_itag;
  logic [63:0] inv_range;

  pcie_axi_completer #(
      .BAR0_W(BAR0_W),
      .BAR2_W(BAR2_W),
      .DATA_W(DATA_W)
  ) u_completer (
      .clk, .rst_n, .cfg_max_payload,
      .m_axis_cq_tdata, .m_axis_cq_tkeep, .m_axis_cq_tlast, .m_axis_cq_tuser,
      .m_axis_cq_tvalid, .m_axis_cq_tready,
      .s_axis_cc_tdata, .s_axis_cc_tkeep, .s_axis_cc_tlast, .s_axis_cc_tuser,
      .s_axis_cc_tvalid, .s_axis_cc_tready,
      .m_axil_awvalid, .m_axil_awready, .m_axil_awaddr, .m_axil_wvalid, .m_axil_wready,
      .m_axil_wdata, .m_axil_wstrb, .m_axil_bvalid, .m_axil_bready, .m_axil_arvalid,
      .m_axil_arready, .m_axil_araddr, .m_axil_rvalid, .m_axil_rready, .m_axil_rdata,
      .m_axil_rresp,
      .m_axi_awvalid, .m_axi_awready, .m_axi_awaddr, .m_axi_awlen, .m_axi_wvalid,
      .m_axi_wready, .m_axi_wdata, .m_axi_wstrb, .m_axi_wlast, .m_axi_bvalid, .m_axi_bready,
      .m_axi_arvalid, .m_axi_arready, .m_axi_araddr, .m_axi_arlen, .m_axi_rvalid,
      .m_axi_rready, .m_axi_rdata, .m_axi_rresp, .m_axi_rlast,
      .inv_valid, .inv_fn, .inv_ta, .inv_itag, .inv_range,
      .busy(cpl_busy)
  );

  pcie_axi_requester #(
      .ATS        (ATS),
      .ATC_ENTRIES(ATC_ENTRIES),
      .DATA_W     (DATA_W)
  ) u_requester (
      .clk, .rst_n,
      .bus_master,
      .ats_en(cfg_ats_control_enable),
      .cfg_max_payload, .cfg_max_read_req,
      .s_axi_awvalid, .s_axi_awready, .s_axi_awid, .s_axi_awaddr, .s_axi_awlen,
      .s_axi_awuser, .s_axi_wvalid, .s_axi_wready, .s_axi_wdata, .s_axi_wstrb, .s_axi_wlast,
      .s_axi_bvalid, .s_axi_bready, .s_axi_bid, .s_axi_bresp,
      .s_axi_arvalid, .s_axi_arready, .s_axi_arid, .s_axi_araddr, .s_axi_arlen,
      .s_axi_aruser, .s_axi_rvalid, .s_axi_rready, .s_axi_rid, .s_axi_rdata, .s_axi_rresp,
      .s_axi_rlast,
      .s_axis_rq_tdata, .s_axis_rq_tkeep, .s_axis_rq_tlast, .s_axis_rq_tuser,
      .s_axis_rq_tvalid, .s_axis_rq_tready,
      .m_axis_rc_tdata, .m_axis_rc_tkeep, .m_axis_rc_tlast, .m_axis_rc_tvalid,
      .m_axis_rc_tready,
      .inv_valid, .inv_fn, .inv_ta, .inv_itag, .inv_range,
      .busy(req_busy)
  );

  assign busy = cpl_busy || req_busy || irq_valid || m_axis_cq_tvalid || m_axis_rc_tvalid ||
                s_axi_awvalid || s_axi_arvalid || s_axi_wvalid;

endmodule
