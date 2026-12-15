// accel0: an adder and a cycle counter. Its registers are BAR0, of the PF
// only; offsets past them read as zero. It has no BAR2, DMA, interrupts or
// configuration registers of its own.
module accel0 #(
    parameter int BAR0_W = accel0_id_pkg::BAR0_W,
    parameter int BAR2_W = 12,
    parameter int DATA_W = 512
) (
`include "pcie_axi_ports.svh"
);

  localparam int REGS_W = accel0_regs_pkg::ACCEL0_REGS_MIN_ADDR_WIDTH;

  logic              awvalid, awready, wvalid, wready, bvalid, bready;
  logic              arvalid, arready, rvalid, rready;
  logic [REGS_W-1:0] awaddr, araddr;
  logic [31:0]       wdata, rdata;
  logic [3:0]        wstrb;
  logic [1:0]        bresp, rresp;

  axil_demux #(
      .ADDR_W (BAR0_W),
      .SLAVE_W(REGS_W)
  ) u_demux (
      .clk, .rst_n,
      .s_axil_awvalid, .s_axil_awready, .s_axil_awaddr(s_axil_awaddr[BAR0_W-1:0]),
      .s_axil_wvalid, .s_axil_wready, .s_axil_wdata, .s_axil_wstrb,
      .s_axil_bvalid, .s_axil_bready, .s_axil_bresp,
      .s_axil_arvalid, .s_axil_arready, .s_axil_araddr(s_axil_araddr[BAR0_W-1:0]),
      .s_axil_rvalid, .s_axil_rready, .s_axil_rdata, .s_axil_rresp,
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

  assign {m_axi_awvalid, m_axi_wvalid, m_axi_arvalid} = '0;
  assign {m_axi_awid, m_axi_awaddr, m_axi_awlen, m_axi_awsize, m_axi_awburst} = '0;
  assign {m_axi_awuser, m_axi_wdata, m_axi_wstrb, m_axi_wlast} = '0;
  assign {m_axi_arid, m_axi_araddr, m_axi_arlen, m_axi_arsize, m_axi_arburst} = '0;
  assign m_axi_aruser = '0;
  assign {m_axi_bready, m_axi_rready} = '1;
  assign {irq_valid, irq_fn, irq_vector} = '0;
  assign {cfg_ext_read_data, cfg_ext_read_data_valid, cfg_msix_table_size} = '0;
  assign busy = 1'b0;

  logic unused;
  assign unused = ^{s_axil_awaddr[BAR0_W+:3], s_axil_araddr[BAR0_W+:3], m_axi_awready,
                    m_axi_wready, m_axi_bvalid, m_axi_bid, m_axi_bresp, m_axi_arready,
                    m_axi_rvalid, m_axi_rid, m_axi_rdata, m_axi_rresp, m_axi_rlast, fn_active, cfg_ext_read_received,
                    cfg_ext_write_received, cfg_ext_register_number, cfg_ext_function_number,
                    cfg_ext_write_data, cfg_ext_write_byte_enable};

endmodule
