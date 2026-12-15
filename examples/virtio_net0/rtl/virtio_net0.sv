// virtio_net0: a virtio network device on the virtio PCI transport
// (virtio_pci), its frames on eth_*. BAR0 is on s_axil_*, the DMA on
// m_axi_*; it has no BAR2.
module virtio_net0
  import virtio_net0_pkg::*;
#(
    parameter int BAR0_W = virtio_net0_id_pkg::BAR0_W,
    parameter int BAR2_W = 12,
    parameter int DATA_W = 512
) (
`include "pcie_axi_ports.svh",

    input  logic              eth_rx_valid,
    input  logic              eth_rx_last,
    input  logic [2:0]        eth_rx_bytes,
    input  logic [31:0]       eth_rx_data,
    output logic              eth_rx_ready,
    output logic              eth_tx_valid,
    output logic              eth_tx_last,
    output logic [2:0]        eth_tx_bytes,
    output logic [31:0]       eth_tx_data
);

  localparam int REGS_W = virtio_net0_regs_pkg::VIRTIO_NET0_REGS_MIN_ADDR_WIDTH;
  localparam int DWS    = DATA_W / 32;
  localparam int WORDS  = (BUF_DWS + DWS - 1) / DWS;
  localparam int RAM_W  = $clog2(WORDS);

  logic              m_axil_awvalid, m_axil_awready, m_axil_wvalid, m_axil_wready;
  logic              m_axil_bvalid, m_axil_bready, m_axil_arvalid, m_axil_arready;
  logic              m_axil_rvalid, m_axil_rready;
  logic [REGS_W-1:0] m_axil_awaddr, m_axil_araddr;
  logic [31:0]       m_axil_wdata, m_axil_rdata;
  logic [3:0]        m_axil_wstrb;
  logic [1:0]        m_axil_bresp, m_axil_rresp;

  virtio_net0_regs_pkg::virtio_net0_regs__in_t  hwif_in;
  virtio_net0_regs_pkg::virtio_net0_regs__out_t hwif_out;

  virtio_net0_regs u_regs (
      .clk,
      .rst           (!rst_n),
      .s_axil_awvalid(m_axil_awvalid), .s_axil_awready(m_axil_awready),
      .s_axil_awaddr (m_axil_awaddr),  .s_axil_awprot (3'b000),
      .s_axil_wvalid (m_axil_wvalid),  .s_axil_wready (m_axil_wready),
      .s_axil_wdata  (m_axil_wdata),   .s_axil_wstrb  (m_axil_wstrb),
      .s_axil_bvalid (m_axil_bvalid),  .s_axil_bready (m_axil_bready),
      .s_axil_bresp  (m_axil_bresp),   .s_axil_arvalid(m_axil_arvalid),
      .s_axil_arready(m_axil_arready), .s_axil_araddr (m_axil_araddr),
      .s_axil_arprot (3'b000),         .s_axil_rvalid (m_axil_rvalid),
      .s_axil_rready (m_axil_rready),  .s_axil_rdata  (m_axil_rdata),
      .s_axil_rresp  (m_axil_rresp),
      .hwif_in,
      .hwif_out
  );

  axi_decerr #(
      .ADDR_W(BAR2_W),
      .DATA_W(DATA_W)
  ) u_bar2 (
      .clk, .rst_n,
      .s_axi_awvalid, .s_axi_awready, .s_axi_awid, .s_axi_awaddr, .s_axi_awlen,
      .s_axi_awsize, .s_axi_awburst, .s_axi_wvalid, .s_axi_wready, .s_axi_wdata,
      .s_axi_wstrb, .s_axi_wlast, .s_axi_bvalid, .s_axi_bready, .s_axi_bid, .s_axi_bresp,
      .s_axi_arvalid, .s_axi_arready, .s_axi_arid, .s_axi_araddr, .s_axi_arlen,
      .s_axi_arsize, .s_axi_arburst, .s_axi_rvalid, .s_axi_rready, .s_axi_rid,
      .s_axi_rdata, .s_axi_rresp, .s_axi_rlast
  );

  assign cfg_msix_table_size = '0;

  logic              dev_reset, eth_busy, chain, op_ready, op_valid, op_write, fin, op_done;
  logic              op_err, rs_valid, ws_valid, ws_ready;
  logic [1:0]        want;
  logic [15:0]       chain_queue;
  logic [31:0]       chain_rlen, chain_wlen, op_off, op_len;
  logic [DATA_W-1:0] rs_data, ws_data;

  assign hwif_in.ISR.QUEUE.hwclr  = dev_reset;
  assign hwif_in.ISR.CONFIG.hwclr = dev_reset;

  virtio_pci #(
      .BAR0_W   (BAR0_W),
      .REGS_W   (REGS_W),
      .CAPS_DW  (virtio_net0_id_pkg::CAPS_DW),
      .CAPS_DWS (virtio_net0_id_pkg::CAPS_DWS),
      .WINDOW_DW(virtio_net0_id_pkg::WINDOW_DW),
      .CAPS     (virtio_net0_id_pkg::CAPS),
      .VECTORS  (virtio_net0_id_pkg::MSIX_VECTORS),
      .NQ       (2),
      .QSIZE    (QSIZE),
      .FEATURES (FEATURES),
      .DATA_W   (DATA_W)
  ) u_virtio (
      .*,
      .common_req      (hwif_out.COMMON.req),
      .common_dw       (hwif_out.COMMON.addr[5:2]),
      .common_req_is_wr(hwif_out.COMMON.req_is_wr),
      .common_wr_data  (hwif_out.COMMON.wr_data),
      .common_wr_biten (hwif_out.COMMON.wr_biten),
      .common_rd_ack   (hwif_in.COMMON.rd_ack),
      .common_rd_data  (hwif_in.COMMON.rd_data),
      .common_wr_ack   (hwif_in.COMMON.wr_ack),
      .notify          (hwif_out.NOTIFY.QUEUE.swmod),
      .notify_queue    (hwif_out.NOTIFY.QUEUE.value),
      .isr_queue       (hwif_in.ISR.QUEUE.hwset),
      .isr_config      (hwif_in.ISR.CONFIG.hwset),
      .fn_busy         (eth_busy),
      .want            (want),
      .chain_queue     (chain_queue)
  );

  logic              txb_we, txb_re, rxb_re;
  logic [DWS-1:0]    rxb_we;
  logic [RAM_W-1:0]  txb_addr, rxb_addr;
  logic [31:0]       rxb_wdata;
  logic [DATA_W-1:0] txb_wdata, txb_rdata, rxb_rdata;

  virtio_net0_eth #(
      .DATA_W(DATA_W),
      .RAM_W (RAM_W)
  ) u_eth (
      .*,
      .busy(eth_busy)
  );

  for (genvar i = 0; i < DWS; i++) begin : g_buf
    spram #(
        .WORDS(WORDS)
    ) u_txb (
        .clk,
        .we   (txb_we),
        .re   (txb_re),
        .addr (txb_addr),
        .wdata(txb_wdata[32*i+:32]),
        .rdata(txb_rdata[32*i+:32])
    );

    spram #(
        .WORDS(WORDS)
    ) u_rxb (
        .clk,
        .we   (rxb_we[i]),
        .re   (rxb_re),
        .addr (rxb_addr),
        .wdata(rxb_wdata),
        .rdata(rxb_rdata[32*i+:32])
    );
  end

  logic unused_fn_active;  // only the PF, which is never reset
  assign unused_fn_active = ^fn_active;

endmodule
