// The virtio PCI transport of a chip's NF functions, the PF and its VFs,
// from their BAR0 on s_axil_* at {function, offset}, their DMA on m_axi_*
// and their interrupts on irq_*. Each function has the chip's register
// block, from virtio_pci.rdl, its own on m_axil_*: offsets past it read as
// zero. Function f's block passes its COMMON block to common_*[f] and its
// NOTIFY writes to notify_*[f], and sets its ISR bits from isr_queue[f]
// and isr_config[f], clearing them on dev_reset[f]. The capabilities
// (CAPS) and each function's virtio_pci_cfg_cap are on cfg_ext_* (see
// virtio_caps). A function is reset while fn_active is low; the PF of VFs
// offers VIRTIO_F_SR_IOV beyond FEATURES. The chip's datapath takes chains
// as in virtio_vq and holds busy with fn_busy.
module virtio_pci
  import virtio_pkg::*;
#(
    parameter int          NF,
    parameter int          BAR0_W,
    parameter int          REGS_W,
    parameter int          CAPS_DW,
    parameter int          CAPS_DWS,
    parameter int          WINDOW_DW,
    parameter logic [31:0] CAPS[CAPS_DWS],
    parameter int          VECTORS,
    parameter int          NQ,
    parameter int          QSIZE,
    parameter logic [63:0] FEATURES,
    parameter int          DATA_W
) (
    input  logic                  clk,
    input  logic                  rst_n,

    input  logic [NF-1:0]         fn_active,

    input  logic                  s_axil_awvalid,
    output logic                  s_axil_awready,
    input  logic [BAR0_W+2:0]     s_axil_awaddr,
    input  logic                  s_axil_wvalid,
    output logic                  s_axil_wready,
    input  logic [31:0]           s_axil_wdata,
    input  logic [3:0]            s_axil_wstrb,
    output logic                  s_axil_bvalid,
    input  logic                  s_axil_bready,
    output logic [1:0]            s_axil_bresp,
    input  logic                  s_axil_arvalid,
    output logic                  s_axil_arready,
    input  logic [BAR0_W+2:0]     s_axil_araddr,
    output logic                  s_axil_rvalid,
    input  logic                  s_axil_rready,
    output logic [31:0]           s_axil_rdata,
    output logic [1:0]            s_axil_rresp,

    output logic                  m_axi_awvalid,
    input  logic                  m_axi_awready,
    output logic [15:0]           m_axi_awid,
    output logic [63:0]           m_axi_awaddr,
    output logic [7:0]            m_axi_awlen,
    output logic [2:0]            m_axi_awsize,
    output logic [1:0]            m_axi_awburst,
    output logic [2:0]            m_axi_awuser,
    output logic                  m_axi_wvalid,
    input  logic                  m_axi_wready,
    output logic [DATA_W-1:0]     m_axi_wdata,
    output logic [DATA_W/8-1:0]   m_axi_wstrb,
    output logic                  m_axi_wlast,
    input  logic                  m_axi_bvalid,
    output logic                  m_axi_bready,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [15:0]           m_axi_bid,
    input  logic [1:0]            m_axi_bresp,
    /* verilator lint_on UNUSEDSIGNAL */
    output logic                  m_axi_arvalid,
    input  logic                  m_axi_arready,
    output logic [15:0]           m_axi_arid,
    output logic [63:0]           m_axi_araddr,
    output logic [7:0]            m_axi_arlen,
    output logic [2:0]            m_axi_arsize,
    output logic [1:0]            m_axi_arburst,
    output logic [2:0]            m_axi_aruser,
    input  logic                  m_axi_rvalid,
    output logic                  m_axi_rready,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [15:0]           m_axi_rid,
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic [DATA_W-1:0]     m_axi_rdata,
    input  logic [1:0]            m_axi_rresp,
    input  logic                  m_axi_rlast,

    output logic                  irq_valid,
    output logic [2:0]            irq_fn,
    output logic [4:0]            irq_vector,

    input  logic                  cfg_ext_read_received,
    input  logic                  cfg_ext_write_received,
    input  logic [9:0]            cfg_ext_register_number,
    input  logic [7:0]            cfg_ext_function_number,
    input  logic [31:0]           cfg_ext_write_data,
    input  logic [3:0]            cfg_ext_write_byte_enable,
    output logic [31:0]           cfg_ext_read_data,
    output logic                  cfg_ext_read_data_valid,

    output logic                  busy,

    output logic [NF-1:0]         m_axil_awvalid,
    input  logic [NF-1:0]         m_axil_awready,
    output logic [REGS_W-1:0]     m_axil_awaddr,
    output logic [NF-1:0]         m_axil_wvalid,
    input  logic [NF-1:0]         m_axil_wready,
    output logic [31:0]           m_axil_wdata,
    output logic [3:0]            m_axil_wstrb,
    input  logic [NF-1:0]         m_axil_bvalid,
    output logic [NF-1:0]         m_axil_bready,
    input  logic [NF-1:0][1:0]    m_axil_bresp,
    output logic [NF-1:0]         m_axil_arvalid,
    input  logic [NF-1:0]         m_axil_arready,
    output logic [REGS_W-1:0]     m_axil_araddr,
    input  logic [NF-1:0]         m_axil_rvalid,
    output logic [NF-1:0]         m_axil_rready,
    input  logic [NF-1:0][31:0]   m_axil_rdata,
    input  logic [NF-1:0][1:0]    m_axil_rresp,

    input  logic [NF-1:0]         common_req,
    input  logic [NF-1:0][3:0]    common_dw,
    input  logic [NF-1:0]         common_req_is_wr,
    input  logic [NF-1:0][31:0]   common_wr_data,
    input  logic [NF-1:0][31:0]   common_wr_biten,
    output logic [NF-1:0]         common_rd_ack,
    output logic [NF-1:0][31:0]   common_rd_data,
    output logic [NF-1:0]         common_wr_ack,
    input  logic [NF-1:0]         notify,
    input  logic [NF-1:0][15:0]   notify_queue,
    output logic [NF-1:0]         isr_queue,
    output logic [NF-1:0]         isr_config,
    output logic [NF-1:0]         dev_reset,

    input  logic                  fn_busy,
    input  logic [NF*NQ-1:0]      want,
    output logic                  chain,
    output logic [15:0]           chain_queue,
    output logic [31:0]           chain_rlen,
    output logic [31:0]           chain_wlen,
    output logic                  op_ready,
    input  logic                  op_valid,
    input  logic                  op_write,
    input  logic [31:0]           op_off,
    input  logic [31:0]           op_len,
    input  logic                  fin,
    output logic                  op_done,
    output logic                  op_err,
    output logic                  rs_valid,
    output logic [DATA_W-1:0]     rs_data,
    input  logic                  ws_valid,
    output logic                  ws_ready,
    input  logic [DATA_W-1:0]     ws_data
);

  typedef logic [BAR0_W+2:0] addr_t;
  typedef addr_t             bases_t[NF];

  function automatic bases_t bases();
    for (int f = 0; f < NF; f++) bases[f] = addr_t'(f) << BAR0_W;
  endfunction

  // BAR0: the window's accesses (master 0) and the host's (1), then each
  // function's register block.
  logic        win_awvalid, win_awready, win_wvalid, win_wready, win_bvalid, win_bready;
  logic        win_arvalid, win_arready, win_rvalid, win_rready;
  addr_t       win_awaddr, win_araddr;
  logic [31:0] win_wdata;
  logic [3:0]  win_wstrb;
  logic        caps_busy;

  virtio_caps #(
      .NF       (NF),
      .BAR0_W   (BAR0_W),
      .CAPS_DW  (CAPS_DW),
      .CAPS_DWS (CAPS_DWS),
      .WINDOW_DW(WINDOW_DW),
      .CAPS     (CAPS)
  ) u_caps (
      .clk, .rst_n,
      .cfg_ext_read_received, .cfg_ext_write_received, .cfg_ext_register_number,
      .cfg_ext_function_number, .cfg_ext_write_data, .cfg_ext_write_byte_enable,
      .cfg_ext_read_data, .cfg_ext_read_data_valid,
      .m_axil_awvalid(win_awvalid), .m_axil_awready(win_awready), .m_axil_awaddr(win_awaddr),
      .m_axil_wvalid (win_wvalid),  .m_axil_wready (win_wready),  .m_axil_wdata (win_wdata),
      .m_axil_wstrb  (win_wstrb),   .m_axil_bvalid (win_bvalid),  .m_axil_bready(win_bready),
      .m_axil_arvalid(win_arvalid), .m_axil_arready(win_arready), .m_axil_araddr(win_araddr),
      .m_axil_rvalid (win_rvalid),  .m_axil_rready (win_rready),  .m_axil_rdata (s_axil_rdata),
      .busy          (caps_busy)
  );

  logic        bar_awvalid, bar_awready, bar_wvalid, bar_wready, bar_bvalid, bar_bready;
  logic        bar_arvalid, bar_arready, bar_rvalid, bar_rready;
  addr_t       bar_awaddr, bar_araddr;
  logic [31:0] bar_wdata, bar_rdata;
  logic [3:0]  bar_wstrb;
  logic [1:0]  bar_bresp, bar_rresp;

  axil_arb #(
      .N     (2),
      .ADDR_W(BAR0_W + 3)
  ) u_arb (
      .clk, .rst_n,
      .s_axil_awvalid({s_axil_awvalid, win_awvalid}),
      .s_axil_awready({s_axil_awready, win_awready}),
      .s_axil_awaddr ({s_axil_awaddr, win_awaddr}),
      .s_axil_wvalid ({s_axil_wvalid, win_wvalid}),
      .s_axil_wready ({s_axil_wready, win_wready}),
      .s_axil_wdata  ({s_axil_wdata, win_wdata}),
      .s_axil_wstrb  ({s_axil_wstrb, win_wstrb}),
      .s_axil_bvalid ({s_axil_bvalid, win_bvalid}),
      .s_axil_bready ({s_axil_bready, win_bready}),
      .s_axil_bresp  (s_axil_bresp),
      .s_axil_arvalid({s_axil_arvalid, win_arvalid}),
      .s_axil_arready({s_axil_arready, win_arready}),
      .s_axil_araddr ({s_axil_araddr, win_araddr}),
      .s_axil_rvalid ({s_axil_rvalid, win_rvalid}),
      .s_axil_rready ({s_axil_rready, win_rready}),
      .s_axil_rdata  (s_axil_rdata),
      .s_axil_rresp  (s_axil_rresp),
      .m_axil_awvalid(bar_awvalid), .m_axil_awready(bar_awready), .m_axil_awaddr(bar_awaddr),
      .m_axil_wvalid (bar_wvalid),  .m_axil_wready (bar_wready),  .m_axil_wdata (bar_wdata),
      .m_axil_wstrb  (bar_wstrb),   .m_axil_bvalid (bar_bvalid),  .m_axil_bready(bar_bready),
      .m_axil_bresp  (bar_bresp),   .m_axil_arvalid(bar_arvalid), .m_axil_arready(bar_arready),
      .m_axil_araddr (bar_araddr),  .m_axil_rvalid (bar_rvalid),  .m_axil_rready(bar_rready),
      .m_axil_rdata  (bar_rdata),   .m_axil_rresp  (bar_rresp)
  );

  axil_demux #(
      .N      (NF),
      .ADDR_W (BAR0_W + 3),
      .SLAVE_W(REGS_W),
      .BASE   (bases())
  ) u_demux (
      .clk, .rst_n,
      .s_axil_awvalid(bar_awvalid), .s_axil_awready(bar_awready), .s_axil_awaddr(bar_awaddr),
      .s_axil_wvalid (bar_wvalid),  .s_axil_wready (bar_wready),  .s_axil_wdata (bar_wdata),
      .s_axil_wstrb  (bar_wstrb),   .s_axil_bvalid (bar_bvalid),  .s_axil_bready(bar_bready),
      .s_axil_bresp  (bar_bresp),   .s_axil_arvalid(bar_arvalid), .s_axil_arready(bar_arready),
      .s_axil_araddr (bar_araddr),  .s_axil_rvalid (bar_rvalid),  .s_axil_rready(bar_rready),
      .s_axil_rdata  (bar_rdata),   .s_axil_rresp  (bar_rresp),
      .m_axil_awvalid, .m_axil_awready, .m_axil_awaddr, .m_axil_wvalid, .m_axil_wready,
      .m_axil_wdata, .m_axil_wstrb, .m_axil_bvalid, .m_axil_bready, .m_axil_bresp,
      .m_axil_arvalid, .m_axil_arready, .m_axil_araddr, .m_axil_rvalid, .m_axil_rready,
      .m_axil_rdata, .m_axil_rresp
  );

  localparam int N = NF * NQ;

  logic                vq_idle, vq_busy;
  logic [NF-1:0]       live, needs_reset, resetting;
  logic [NF-1:0][15:0] config_vector;
  logic [N-1:0]        q_enable;
  logic [15:0]         q_size[N], q_vector[N];
  logic [63:4]         q_desc[N];
  logic [63:1]         q_driver[N];
  logic [63:2]         q_device[N];

  assign m_axi_awid = '0;
  assign m_axi_arid = '0;
  assign busy       = vq_busy || resetting != '0 || fn_busy || caps_busy;
  assign isr_config = needs_reset;

  for (genvar f = 0; f < NF; f++) begin : g_fn
    logic [15:0] size[NQ], vector[NQ];
    logic [63:4] desc[NQ];
    logic [63:1] driver[NQ];
    logic [63:2] device[NQ];

    virtio_common #(
        .NQ      (NQ),
        .QSIZE   (QSIZE),
        .FEATURES(f == 0 && NF > 1 ? FEATURES | F_SR_IOV : FEATURES),
        .VECTORS (VECTORS)
    ) u_common (
        .clk          (clk),
        .rst_n        (rst_n && fn_active[f]),
        .req          (common_req[f]),
        .dw           (common_dw[f]),
        .req_is_wr    (common_req_is_wr[f]),
        .wr_data      (common_wr_data[f]),
        .wr_biten     (common_wr_biten[f]),
        .rd_ack       (common_rd_ack[f]),
        .rd_data      (common_rd_data[f]),
        .wr_ack       (common_wr_ack[f]),
        .vq_idle      (vq_idle),
        .needs_reset  (needs_reset[f]),
        .resetting    (resetting[f]),
        .dev_reset    (dev_reset[f]),
        .live         (live[f]),
        .config_vector(config_vector[f]),
        .q_enable     (q_enable[f*NQ+:NQ]),
        .q_size       (size),
        .q_vector     (vector),
        .q_desc       (desc),
        .q_driver     (driver),
        .q_device     (device)
    );

    for (genvar q = 0; q < NQ; q++) begin : g_q
      assign q_size[f*NQ+q]   = size[q];
      assign q_vector[f*NQ+q] = vector[q];
      assign q_desc[f*NQ+q]   = desc[q];
      assign q_driver[f*NQ+q] = driver[q];
      assign q_device[f*NQ+q] = device[q];
    end
  end

  virtio_vq #(
      .NF    (NF),
      .NQ    (NQ),
      .QSIZE (QSIZE),
      .DATA_W(DATA_W)
  ) u_vq (
      .clk          (clk),
      .rst_n        (rst_n),
      .live         (live),
      .q_enable     (q_enable),
      .q_size       (q_size),
      .q_vector     (q_vector),
      .q_desc       (q_desc),
      .q_driver     (q_driver),
      .q_device     (q_device),
      .config_vector(config_vector),
      .notify       (notify),
      .notify_queue (notify_queue),
      .needs_reset  (needs_reset),
      .isr_queue    (isr_queue),
      .m_axi_awuser, .m_axi_aruser,
      .m_axi_awvalid, .m_axi_awready, .m_axi_awaddr, .m_axi_awlen, .m_axi_awsize,
      .m_axi_awburst, .m_axi_wvalid, .m_axi_wready, .m_axi_wdata, .m_axi_wstrb,
      .m_axi_wlast, .m_axi_bvalid, .m_axi_bready, .m_axi_arvalid, .m_axi_arready,
      .m_axi_araddr, .m_axi_arlen, .m_axi_arsize, .m_axi_arburst, .m_axi_rvalid,
      .m_axi_rready, .m_axi_rdata, .m_axi_rresp, .m_axi_rlast,
      .irq_valid, .irq_fn, .irq_vector,
      .want         (want),
      .chain        (chain),
      .chain_queue  (chain_queue),
      .chain_rlen   (chain_rlen),
      .chain_wlen   (chain_wlen),
      .op_ready     (op_ready),
      .op_valid     (op_valid),
      .op_write     (op_write),
      .op_off       (op_off),
      .op_len       (op_len),
      .fin          (fin),
      .op_done      (op_done),
      .op_err       (op_err),
      .rs_valid     (rs_valid),
      .rs_data      (rs_data),
      .ws_valid     (ws_valid),
      .ws_ready     (ws_ready),
      .ws_data      (ws_data),
      .idle         (vq_idle),
      .busy         (vq_busy)
  );

endmodule
