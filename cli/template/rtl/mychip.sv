`include "axil_demux.svh"
`include "pcie_core.svh"

module mychip #(
    parameter int BAR0_W = mychip_pcie_pkg::BAR0_W
) (
    input logic clk,
    input logic rst_n,
    `PCIE_BAR0
);

  localparam int REGS_W = mychip_regs_pkg::MYCHIP_REGS_MIN_ADDR_WIDTH;

  `AXIL_DEMUX_MASTERS(1, REGS_W);

  // The PF's registers; the rest of BAR0, and the VFs', read as zero.
  axil_demux #(
      .ADDR_W (BAR0_W + 3),
      .SLAVE_W(REGS_W)
  ) u_demux (.*);

  mychip_regs_pkg::mychip_regs__in_t  hwif_in;
  mychip_regs_pkg::mychip_regs__out_t hwif_out;

  mychip_regs u_regs (
      .clk,
      .rst(!rst_n),
      `AXIL_DEMUX_REGS(0),
      .hwif_in,
      .hwif_out
  );

  assign hwif_in.SUM.value.next = hwif_out.OP_A.value.value + hwif_out.OP_B.value.value;

endmodule
