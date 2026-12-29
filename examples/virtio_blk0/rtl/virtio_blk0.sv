`include "pcie_core.svh"
`include "virtio_pci.svh"

// virtio_blk0: a virtio block device of RAM on the virtio PCI transport
// (virtio_pci). The disk is a beat to a word, a bank of spram for each DW lane.
module virtio_blk0
  import virtio_blk0_pkg::*;
#(
    parameter int BAR0_W = virtio_blk0_pcie_pkg::BAR0_W,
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
    `PCIE_CFG_EXT
);

  localparam int NF     = 1;
  localparam int REGS_W = virtio_blk0_regs_pkg::VIRTIO_BLK0_REGS_MIN_ADDR_WIDTH;
  localparam int WORDS  = DISK_BYTES / (DATA_W / 8);
  localparam int RAM_W  = $clog2(WORDS);

  `VIRTIO_PCI_WIRES;
  `VIRTIO_PCI_REGS(virtio_blk0_regs, 0);

  assign hwif_in.DEVICE.CAPACITY_LO.CAPACITY.next = 32'(SECTORS);
  assign hwif_in.DEVICE.CAPACITY_HI.CAPACITY.next = '0;
  assign hwif_in.DEVICE.SEG_MAX.SEG_MAX.next      = 32'(SEG_MAX);

  logic              chain, op_ready, op_valid, op_write, fin, op_done, op_err;
  logic              rs_valid, ws_valid, ws_ready;
  logic [31:0]       chain_rlen, chain_wlen, op_off, op_len;
  logic [DATA_W-1:0] rs_data, ws_data;

  // The engine's side of virtio_serial, which gives a request at a time.
  logic               up, vq_want, vq_chain_valid, r_op_valid, r_op_ready, w_op_valid, w_op_ready;
  logic               vq_rs_valid, rs_end, rs_err, vq_ws_valid, vq_ws_ready, ws_end, ws_err;
  logic [15:0]        rs_queue, ws_queue;
  virtio_pkg::chain_t vq_chain;
  virtio_pkg::op_t    r_op, w_op;
  logic [DATA_W-1:0]  vq_ws_data;

  virtio_pci #(
      .NF       (NF),
      .BAR0_W   (BAR0_W),
      .REGS_W   (REGS_W),
      .CAPS_DW  (virtio_blk0_pcie_pkg::CAPS_DW),
      .CAPS_DWS (virtio_blk0_pcie_pkg::CAPS_DWS),
      .WINDOW_DW(virtio_blk0_pcie_pkg::WINDOW_DW),
      .CAPS     (virtio_blk0_pcie_pkg::CAPS),
      .VECTORS  (virtio_blk0_pcie_pkg::MSIX_VECTORS),
      .NQ       (1),
      .QSIZE    (QSIZE),
      .CHAINS   (4),
      .READS    (4),
      .FEATURES (FEATURES),
      .DATA_W   (DATA_W)
  ) u_virtio (
      .*,
      .fn_active  (fn_active[0]),
      .bus_master (bus_master[0]),
      .fn_busy    (chain),
      .want       (vq_want),
      .chain_valid(vq_chain_valid),
      .chain      (vq_chain),
      .rs_valid   (vq_rs_valid),
      .ws_valid   (vq_ws_valid),
      .ws_ready   (vq_ws_ready),
      .ws_data    (vq_ws_data)
  );

  virtio_serial #(
      .NF    (NF),
      .NQ    (1),
      .DATA_W(DATA_W)
  ) u_serial (
      .*,
      .want       (1'b1),
      /* verilator lint_off PINCONNECTEMPTY */
      .chain_queue()
      /* verilator lint_on PINCONNECTEMPTY */
  );

  logic              ram_we, ram_re;
  logic [RAM_W-1:0]  ram_addr;
  logic [DATA_W-1:0] ram_wdata, ram_rdata;

  virtio_blk0_req #(
      .DATA_W(DATA_W),
      .RAM_W (RAM_W)
  ) u_req (.*);

  spram #(
      .WORDS(WORDS),
      .W    (DATA_W)
  ) u_ram (
      .clk,
      .we   (ram_we),
      .re   (ram_re),
      .addr (ram_addr),
      .wdata(ram_wdata),
      .rdata(ram_rdata)
  );

  logic unused;
  assign unused = ^{fn_active[7:1], bus_master[7:1]};

endmodule
