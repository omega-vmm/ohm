`include "pcie_core.svh"
`include "virtio_pci.svh"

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
    input  pcie_pkg::fns_t fn_active,
    input  pcie_pkg::fns_t bus_master,
    output logic       busy,
    `PCIE_BAR0,
    `PCIE_DMA,
    `PCIE_MSIX,
    `PCIE_CFG_EXT,
    `PCIE_ETH
);

  localparam int NF     = 1;
  localparam int REGS_W = virtio_net0_regs_pkg::VIRTIO_NET0_REGS_MIN_ADDR_WIDTH;

  `VIRTIO_PCI_WIRES;
  `VIRTIO_PCI_REGS(virtio_net0_regs, 0);

  logic                 eth_busy, up, chain_valid, r_op_valid, r_op_ready, w_op_valid;
  logic                 w_op_ready, rs_valid, rs_end, rs_err, ws_valid, ws_ready, ws_end, ws_err;
  logic [1:0]           want;
  logic [15:0]          rs_queue, ws_queue;
  virtio_pkg::chain_t   chain;
  virtio_pkg::op_t      r_op, w_op;
  logic [DATA_W-1:0]    rs_data, ws_data;

  virtio_pci #(
      .NF       (NF),
      .BAR0_W   (BAR0_W),
      .REGS_W   (REGS_W),
      .CAPS_DW  (virtio_net0_pcie_pkg::CAPS_DW),
      .CAPS_DWS (virtio_net0_pcie_pkg::CAPS_DWS),
      .WINDOW_DW(virtio_net0_pcie_pkg::WINDOW_DW),
      .CAPS     (virtio_net0_pcie_pkg::CAPS),
      .VECTORS  (virtio_net0_pcie_pkg::MSIX_VECTORS),
      .NQ       (2),
      .QSIZE    (QSIZE),
      .CHAINS   (CHAINS),
      .READS    (READS),
      .FEATURES (FEATURES),
      .DATA_W   (DATA_W)
  ) u_virtio (
      .*,
      .fn_active (fn_active[0]),
      .bus_master(bus_master[0]),
      .fn_busy   (eth_busy)
  );

  virtio_net #(
      .NP       (1),
      .TAG      (1'b0),
      .DATA_W   (DATA_W),
      .TX_BEATS (TX_BEATS),
      .RX_FRAMES(RX_FRAMES)
  ) u_net (
      .*,
      .eth_rx_abort(!rst_n),
      .eth_rx_pair (3'd0),
      .eth_rx_tag  ('0),
      /* verilator lint_off PINCONNECTEMPTY */
      .eth_rx_room (),
      .eth_tx_pair (),
      .eth_tx_tag  (),
      /* verilator lint_on PINCONNECTEMPTY */
      .eth_tx_ready(1'b1),
      .busy        (eth_busy)
  );

  logic unused;
  assign unused = ^{fn_active[7:1], bus_master[7:1], up, rs_queue, ws_queue, ws_end, ws_err};

endmodule
