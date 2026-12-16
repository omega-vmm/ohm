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

  logic              awvalid, awready, wvalid, wready, bvalid, bready;
  logic              arvalid, arready, rvalid, rready;
  logic [REGS_W-1:0] awaddr, araddr;
  logic [31:0]       wdata, rdata;
  logic [3:0]        wstrb;
  logic [1:0]        bresp, rresp;

  axil_demux #(
      .ADDR_W (BAR0_W + 3),
      .SLAVE_W(REGS_W)
  ) u_demux (
      .clk, .rst_n,
      .s_axil_awvalid, .s_axil_awready, .s_axil_awaddr, .s_axil_wvalid, .s_axil_wready,
      .s_axil_wdata, .s_axil_wstrb, .s_axil_bvalid, .s_axil_bready, .s_axil_bresp,
      .s_axil_arvalid, .s_axil_arready, .s_axil_araddr, .s_axil_rvalid, .s_axil_rready,
      .s_axil_rdata, .s_axil_rresp,
      .m_axil_awvalid(awvalid), .m_axil_awready(awready), .m_axil_awaddr(awaddr),
      .m_axil_wvalid (wvalid),  .m_axil_wready (wready),  .m_axil_wdata (wdata),
      .m_axil_wstrb  (wstrb),   .m_axil_bvalid (bvalid),  .m_axil_bready(bready),
      .m_axil_bresp  (bresp),   .m_axil_arvalid(arvalid), .m_axil_arready(arready),
      .m_axil_araddr (araddr),  .m_axil_rvalid (rvalid),  .m_axil_rready(rready),
      .m_axil_rdata  (rdata),   .m_axil_rresp  (rresp)
  );

  accel0_regs_pkg::accel0_regs__in_t  hwif_in;
  accel0_regs_pkg::accel0_regs__out_t hwif_out;

  accel0_regs u_regs (
      .clk           (clk),
      .rst           (!rst_n),
      .s_axil_awready(awready), .s_axil_awvalid(awvalid), .s_axil_awaddr(awaddr),
      .s_axil_awprot (3'b000),  .s_axil_wready (wready),  .s_axil_wvalid(wvalid),
      .s_axil_wdata  (wdata),   .s_axil_wstrb  (wstrb),   .s_axil_bready(bready),
      .s_axil_bvalid (bvalid),  .s_axil_bresp  (bresp),   .s_axil_arready(arready),
      .s_axil_arvalid(arvalid), .s_axil_araddr (araddr),  .s_axil_arprot(3'b000),
      .s_axil_rready (rready),  .s_axil_rvalid (rvalid),  .s_axil_rdata (rdata),
      .s_axil_rresp  (rresp),
      .hwif_in       (hwif_in),
      .hwif_out      (hwif_out)
  );

  logic [31:0] cycles_q;

  always_ff @(posedge clk) begin
    if (!rst_n) cycles_q <= '0;
    else cycles_q <= cycles_q + 32'd1;
  end

  assign hwif_in.CYCLES.value.next = cycles_q;
  assign hwif_in.SUM.value.next    = hwif_out.OP_A.value.value + hwif_out.OP_B.value.value;

endmodule
