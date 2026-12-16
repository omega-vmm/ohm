// An axil_demux's masters, m_axil_*, to N slaves of SLAVE_W address bits;
// and the AXI4-Lite ports of a PeakRDL register block on master f.

`define AXIL_DEMUX_MASTERS(N, SLAVE_W) \
    logic [N-1:0]       m_axil_awvalid, m_axil_awready, m_axil_wvalid, m_axil_wready; \
    logic [N-1:0]       m_axil_bvalid, m_axil_bready, m_axil_arvalid, m_axil_arready; \
    logic [N-1:0]       m_axil_rvalid, m_axil_rready; \
    logic [SLAVE_W-1:0] m_axil_awaddr, m_axil_araddr; \
    logic [31:0]        m_axil_wdata; \
    logic [3:0]         m_axil_wstrb; \
    logic [N-1:0][31:0] m_axil_rdata; \
    logic [N-1:0][1:0]  m_axil_bresp, m_axil_rresp

`define AXIL_DEMUX_REGS(f) \
    .s_axil_awvalid(m_axil_awvalid[f]), .s_axil_awready(m_axil_awready[f]), \
    .s_axil_awaddr (m_axil_awaddr),     .s_axil_awprot (3'b000), \
    .s_axil_wvalid (m_axil_wvalid[f]),  .s_axil_wready (m_axil_wready[f]), \
    .s_axil_wdata  (m_axil_wdata),      .s_axil_wstrb  (m_axil_wstrb), \
    .s_axil_bvalid (m_axil_bvalid[f]),  .s_axil_bready (m_axil_bready[f]), \
    .s_axil_bresp  (m_axil_bresp[f]),   .s_axil_arvalid(m_axil_arvalid[f]), \
    .s_axil_arready(m_axil_arready[f]), .s_axil_araddr (m_axil_araddr), \
    .s_axil_arprot (3'b000),            .s_axil_rvalid (m_axil_rvalid[f]), \
    .s_axil_rready (m_axil_rready[f]),  .s_axil_rdata  (m_axil_rdata[f]), \
    .s_axil_rresp  (m_axil_rresp[f])
