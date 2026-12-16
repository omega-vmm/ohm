`include "pcie_core.svh"

// virtio_net0: a virtio network device on the virtio PCI transport
// (virtio_pci), its frames on eth_*.
module virtio_net0
  import virtio_net0_pkg::*;
#(
    parameter int BAR0_W = virtio_net0_pcie_pkg::BAR0_W,
    parameter int DATA_W = 512
) (
    input  logic       clk,
    input  logic       rst_n,
    input  logic [7:0] fn_active,
    output logic       busy,
    `PCIE_BAR0,
    `PCIE_DMA,
    `PCIE_MSIX,
    `PCIE_CFG_EXT,
    `PCIE_ETH
);

  localparam int REGS_W = virtio_net0_regs_pkg::VIRTIO_NET0_REGS_MIN_ADDR_WIDTH;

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
      .rst           (!rst_n || !fn_active[0]),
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

  logic              dev_reset, eth_busy, chain, op_ready, op_valid, op_write, fin, op_done;
  logic              op_err, rs_valid, ws_valid, ws_ready;
  logic [1:0]        want;
  logic [15:0]       chain_queue;
  logic [31:0]       chain_rlen, chain_wlen, op_off, op_len;
  logic [DATA_W-1:0] rs_data, ws_data;

  assign hwif_in.ISR.QUEUE.hwclr  = dev_reset;
  assign hwif_in.ISR.CONFIG.hwclr = dev_reset;

  virtio_pci #(
      .NF       (1),
      .BAR0_W   (BAR0_W),
      .REGS_W   (REGS_W),
      .CAPS_DW  (virtio_net0_pcie_pkg::CAPS_DW),
      .CAPS_DWS (virtio_net0_pcie_pkg::CAPS_DWS),
      .WINDOW_DW(virtio_net0_pcie_pkg::WINDOW_DW),
      .CAPS     (virtio_net0_pcie_pkg::CAPS),
      .VECTORS  (virtio_net0_pcie_pkg::MSIX_VECTORS),
      .NQ       (2),
      .QSIZE    (QSIZE),
      .FEATURES (FEATURES),
      .DATA_W   (DATA_W)
  ) u_virtio (
      .*,
      .fn_active       (fn_active[0]),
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

  virtio_net #(
      .NP    (1),
      .DATA_W(DATA_W)
  ) u_net (
      .*,
      .eth_rx_pair (3'd0),
      /* verilator lint_off PINCONNECTEMPTY */
      .eth_tx_pair (),
      /* verilator lint_on PINCONNECTEMPTY */
      .eth_tx_ready(1'b1),
      .busy        (eth_busy)
  );

  logic unused;
  assign unused = ^fn_active[7:1];

endmodule
