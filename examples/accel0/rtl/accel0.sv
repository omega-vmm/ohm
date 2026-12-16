`include "axil_demux.svh"
`include "pcie_core.svh"

// accel0: an adder and a cycle counter. Its registers are the PF's BAR0;
// the rest of BAR0, and the VFs', read as zero.
module accel0 #(
    parameter int BAR0_W = accel0_pcie_pkg::BAR0_W
) (
    input logic clk,
    input logic rst_n,
    `PCIE_BAR0
);

  localparam int REGS_W = accel0_regs_pkg::ACCEL0_REGS_MIN_ADDR_WIDTH;

  `AXIL_DEMUX_MASTERS(1, REGS_W);

  axil_demux #(
      .ADDR_W (BAR0_W + 3),
      .SLAVE_W(REGS_W)
  ) u_demux (.*);

  accel0_regs_pkg::accel0_regs__in_t  hwif_in;
  accel0_regs_pkg::accel0_regs__out_t hwif_out;

  accel0_regs u_regs (
      .clk,
      .rst(!rst_n),
      `AXIL_DEMUX_REGS(0),
      .hwif_in,
      .hwif_out
  );

  logic [31:0] cycles_q;

  always_ff @(posedge clk) begin
    if (!rst_n) cycles_q <= '0;
    else cycles_q <= cycles_q + 32'd1;
  end

  assign hwif_in.CYCLES.value.next = cycles_q;
  assign hwif_in.SUM.value.next    = hwif_out.OP_A.value.value + hwif_out.OP_B.value.value;

endmodule
