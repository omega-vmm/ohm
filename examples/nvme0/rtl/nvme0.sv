// nvme0: an NVMe controller for each function, the PF's primary and each
// VF's secondary (see nvme0_ctrl), each with a private namespace in RAM.
//
// BAR2 is the PF's Controller Memory Buffer; it has no configuration
// registers of its own.
module nvme0
  import nvme0_pkg::*;
#(
    parameter int BAR0_W = nvme0_id_pkg::BAR0_W,
    parameter int BAR2_W = nvme0_id_pkg::BAR2_W,
    parameter int DATA_W = 512
) (
`include "pcie_axi_ports.svh"
);

  localparam int REGS_W  = nvme0_regs_pkg::NVME0_REGS_MIN_ADDR_WIDTH;
  localparam int VECTORS = nvme0_id_pkg::MSIX_VECTORS;
  localparam int NC      = 1 + nvme0_id_pkg::TOTAL_VFS;
  localparam int NS_ROWS = NS_BYTES / (DATA_W / 8);

  typedef logic [BAR0_W+2:0] addr_t;
  typedef addr_t bases_t[NC];
  function automatic bases_t bases();
    for (int c = 0; c < NC; c++) bases[c] = addr_t'(c) << BAR0_W;
  endfunction

  logic [NC-1:0]           awvalid, awready, wvalid, wready, bvalid, bready;
  logic [NC-1:0]           arvalid, arready, rvalid, rready;
  logic [NC-1:0][1:0]      bresp, rresp;
  logic [NC-1:0][31:0]     rdata;
  logic [REGS_W-1:0]       awaddr, araddr;
  logic [31:0]             wdata;
  logic [3:0]              wstrb;

  axil_demux #(
      .N      (NC),
      .ADDR_W (BAR0_W + 3),
      .SLAVE_W(REGS_W),
      .BASE   (bases())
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

  nvme0_regs_pkg::nvme0_regs__in_t  hwif_in[NC];
  nvme0_regs_pkg::nvme0_regs__out_t hwif_out[NC];

  if ($size(hwif_out[0].DB) != NQ) begin : g_check_nq
    $error("nvme0.rdl has %0d doorbell pairs, NQ is %0d", $size(hwif_out[0].DB), NQ);
  end

  logic [15:0]      sq_tail[NC*NQ], cq_head[NC*NQ];
  logic [NC*NQ-1:0] sq_db_clr, cq_db_clr;
  logic [NC-1:0]    cc_en, rdy, cfs, ctl_rst;
  logic [11:0]      asqs[NC], acqs[NC];
  logic [63:12]     asq[NC], acq[NC];
  logic [15:0]      vectors[NC];
  logic             ram_we, ram_re;
  logic [$clog2(NC*NS_ROWS)-1:0] ram_addr;
  logic [DATA_W-1:0] ram_wdata, ram_rdata;

  // Each controller's registers, held in reset while its function is.
  for (genvar c = 0; c < NC; c++) begin : g_ctl
    nvme0_regs u_regs (
        .clk           (clk),
        .rst           (!rst_n || !fn_active[c] || ctl_rst[c]),
        .s_axil_awready(awready[c]), .s_axil_awvalid(awvalid[c]), .s_axil_awaddr(awaddr),
        .s_axil_awprot (3'b000),     .s_axil_wready (wready[c]),  .s_axil_wvalid(wvalid[c]),
        .s_axil_wdata  (wdata),      .s_axil_wstrb  (wstrb),      .s_axil_bready(bready[c]),
        .s_axil_bvalid (bvalid[c]),  .s_axil_bresp  (bresp[c]),   .s_axil_arready(arready[c]),
        .s_axil_arvalid(arvalid[c]), .s_axil_araddr (araddr),     .s_axil_arprot(3'b000),
        .s_axil_rready (rready[c]),  .s_axil_rvalid (rvalid[c]),  .s_axil_rdata (rdata[c]),
        .s_axil_rresp  (rresp[c]),
        .hwif_in       (hwif_in[c]),
        .hwif_out      (hwif_out[c])
    );

    for (genvar i = 0; i < NQ; i++) begin : g_db
      assign sq_tail[c*NQ+i] = hwif_out[c].DB[i].SQTDBL.SQT.value;
      assign cq_head[c*NQ+i] = hwif_out[c].DB[i].CQHDBL.CQH.value;
      assign hwif_in[c].DB[i].SQTDBL.SQT.hwclr = sq_db_clr[c*NQ+i];
      assign hwif_in[c].DB[i].CQHDBL.CQH.hwclr = cq_db_clr[c*NQ+i];
    end

    assign cc_en[c] = hwif_out[c].CC.EN.value;
    assign asqs[c]  = hwif_out[c].AQA.ASQS.value;
    assign acqs[c]  = hwif_out[c].AQA.ACQS.value;
    assign asq[c]   = {hwif_out[c].ASQ_HI.ASQB.value, hwif_out[c].ASQ_LO.ASQB.value};
    assign acq[c]   = {hwif_out[c].ACQ_HI.ACQB.value, hwif_out[c].ACQ_LO.ACQB.value};

    assign hwif_in[c].CMBLOC.BIR.next   = c == 0 ? 3'd2 : 3'd0;
    assign hwif_in[c].CMBLOC.OFST.next  = '0;
    assign hwif_in[c].CMBSZ.SQS.next    = 1'b0;
    assign hwif_in[c].CMBSZ.CQS.next    = 1'b0;
    assign hwif_in[c].CMBSZ.LISTS.next  = 1'b0;
    assign hwif_in[c].CMBSZ.RDS.next    = c == 0;
    assign hwif_in[c].CMBSZ.WDS.next    = c == 0;
    assign hwif_in[c].CMBSZ.SZU.next    = c == 0 ? 4'd2 : 4'd0;
    assign hwif_in[c].CMBSZ.SZ.next     = c == 0 ? 20'(1 << (BAR2_W - 20)) : '0;
    assign hwif_in[c].CSTS.RDY.next  = rdy[c];
    assign hwif_in[c].CSTS.CFS.next  = cfs[c];
    assign hwif_in[c].CSTS.SHST.next = hwif_out[c].CC.SHN.value != '0 ? 2'b10 : 2'b00;
  end

  // A secondary's MSI-X Table Size is its vectors, or 1 if it has none.
  always_comb begin
    cfg_msix_table_size = '0;
    for (int c = 1; c < NC; c++) begin
      cfg_msix_table_size[6*c+:6] = vectors[c] == '0 ? 6'd1 : 6'(vectors[c]);
    end
  end

  nvme0_ctrl #(
      .VID    (nvme0_id_pkg::VENDOR_ID),
      .SSVID  (nvme0_id_pkg::SUBSYS_VENDOR_ID),
      .VECTORS(VECTORS),
      .NC     (NC),
      .DATA_W (DATA_W)
  ) u_ctrl (
      .clk, .rst_n,
      .cc_en,
      .mqes(hwif_out[0].CAP_LO.MQES.value),
      .asqs, .acqs, .asq, .acq, .sq_tail, .cq_head, .sq_db_clr, .cq_db_clr,
      .rdy, .cfs, .ctl_rst, .vectors,
      .m_axi_awvalid, .m_axi_awready, .m_axi_awid, .m_axi_awaddr, .m_axi_awlen,
      .m_axi_awsize, .m_axi_awburst, .m_axi_awuser, .m_axi_wvalid, .m_axi_wready,
      .m_axi_wdata, .m_axi_wstrb, .m_axi_wlast, .m_axi_bvalid, .m_axi_bready, .m_axi_bid,
      .m_axi_bresp, .m_axi_arvalid, .m_axi_arready, .m_axi_arid, .m_axi_araddr,
      .m_axi_arlen, .m_axi_arsize, .m_axi_arburst, .m_axi_aruser, .m_axi_rvalid,
      .m_axi_rready, .m_axi_rid, .m_axi_rdata, .m_axi_rresp, .m_axi_rlast,
      .irq_valid, .irq_fn, .irq_vector,
      .ram_we, .ram_re, .ram_addr, .ram_wdata, .ram_rdata,
      .busy
  );

  nvme0_cmb #(
      .ADDR_W(BAR2_W),
      .DATA_W(DATA_W)
  ) u_cmb (
      .clk, .rst_n,
      .s_axi_awvalid, .s_axi_awready, .s_axi_awid, .s_axi_awaddr, .s_axi_awlen,
      .s_axi_awsize, .s_axi_awburst, .s_axi_wvalid, .s_axi_wready, .s_axi_wdata,
      .s_axi_wstrb, .s_axi_wlast, .s_axi_bvalid, .s_axi_bready, .s_axi_bid, .s_axi_bresp,
      .s_axi_arvalid, .s_axi_arready, .s_axi_arid, .s_axi_araddr, .s_axi_arlen,
      .s_axi_arsize, .s_axi_arburst, .s_axi_rvalid, .s_axi_rready, .s_axi_rid,
      .s_axi_rdata, .s_axi_rresp, .s_axi_rlast
  );

  assign cfg_ext_read_data       = '0;
  assign cfg_ext_read_data_valid = 1'b0;

  // The namespaces, a row of DATA_W bits at each address, a bank for each DW.
  for (genvar k = 0; k < DATA_W / 32; k++) begin : g_ram
    spram #(
        .WORDS(NC * NS_ROWS)
    ) u_ram (
        .clk  (clk),
        .we   (ram_we),
        .re   (ram_re),
        .addr (ram_addr),
        .wdata(ram_wdata[32*k+:32]),
        .rdata(ram_rdata[32*k+:32])
    );
  end

  logic unused;
  assign unused = ^{fn_active, cfg_ext_read_received, cfg_ext_write_received,
                    cfg_ext_register_number, cfg_ext_function_number, cfg_ext_write_data,
                    cfg_ext_write_byte_enable};

endmodule
