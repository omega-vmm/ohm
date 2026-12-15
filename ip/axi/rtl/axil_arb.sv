// An AXI4-Lite arbiter: N masters share one slave, a transaction at a time,
// the lowest-numbered master with a request first.
module axil_arb #(
    parameter int N      = 2,
    parameter int ADDR_W = 32
) (
    input  logic                    clk,
    input  logic                    rst_n,

    input  logic [N-1:0]            s_axil_awvalid,
    output logic [N-1:0]            s_axil_awready,
    input  logic [N-1:0][ADDR_W-1:0] s_axil_awaddr,
    input  logic [N-1:0]            s_axil_wvalid,
    output logic [N-1:0]            s_axil_wready,
    input  logic [N-1:0][31:0]      s_axil_wdata,
    input  logic [N-1:0][3:0]       s_axil_wstrb,
    output logic [N-1:0]            s_axil_bvalid,
    input  logic [N-1:0]            s_axil_bready,
    output logic [1:0]              s_axil_bresp,
    input  logic [N-1:0]            s_axil_arvalid,
    output logic [N-1:0]            s_axil_arready,
    input  logic [N-1:0][ADDR_W-1:0] s_axil_araddr,
    output logic [N-1:0]            s_axil_rvalid,
    input  logic [N-1:0]            s_axil_rready,
    output logic [31:0]             s_axil_rdata,
    output logic [1:0]              s_axil_rresp,

    output logic                    m_axil_awvalid,
    input  logic                    m_axil_awready,
    output logic [ADDR_W-1:0]       m_axil_awaddr,
    output logic                    m_axil_wvalid,
    input  logic                    m_axil_wready,
    output logic [31:0]             m_axil_wdata,
    output logic [3:0]              m_axil_wstrb,
    input  logic                    m_axil_bvalid,
    output logic                    m_axil_bready,
    input  logic [1:0]              m_axil_bresp,
    output logic                    m_axil_arvalid,
    input  logic                    m_axil_arready,
    output logic [ADDR_W-1:0]       m_axil_araddr,
    input  logic                    m_axil_rvalid,
    output logic                    m_axil_rready,
    input  logic [31:0]             m_axil_rdata,
    input  logic [1:0]              m_axil_rresp
);

  localparam int SEL_W = N > 1 ? $clog2(N) : 1;

  logic             busy_q, we_q;
  logic [SEL_W-1:0] sel_q, sel;
  logic             want, want_w;
  logic [N-1:0]     req;

  assign req   = s_axil_awvalid | s_axil_arvalid;
  assign want  = req != '0;

  always_comb begin
    sel = '0;
    for (int i = N - 1; i >= 0; i--) if (req[i]) sel = SEL_W'(i);
  end
  assign want_w = s_axil_awvalid[sel];

  logic grant_w, grant_r;
  assign grant_w = busy_q && we_q;
  assign grant_r = busy_q && !we_q;

  assign m_axil_awvalid = grant_w && s_axil_awvalid[sel_q];
  assign m_axil_awaddr  = s_axil_awaddr[sel_q];
  assign m_axil_wvalid  = grant_w && s_axil_wvalid[sel_q];
  assign m_axil_wdata   = s_axil_wdata[sel_q];
  assign m_axil_wstrb   = s_axil_wstrb[sel_q];
  assign m_axil_bready  = grant_w && s_axil_bready[sel_q];
  assign m_axil_arvalid = grant_r && s_axil_arvalid[sel_q];
  assign m_axil_araddr  = s_axil_araddr[sel_q];
  assign m_axil_rready  = grant_r && s_axil_rready[sel_q];
  assign s_axil_bresp   = m_axil_bresp;
  assign s_axil_rdata   = m_axil_rdata;
  assign s_axil_rresp   = m_axil_rresp;

  always_comb begin
    s_axil_awready = '0;
    s_axil_wready  = '0;
    s_axil_bvalid  = '0;
    s_axil_arready = '0;
    s_axil_rvalid  = '0;
    s_axil_awready[sel_q] = grant_w && m_axil_awready;
    s_axil_wready[sel_q]  = grant_w && m_axil_wready;
    s_axil_bvalid[sel_q]  = grant_w && m_axil_bvalid;
    s_axil_arready[sel_q] = grant_r && m_axil_arready;
    s_axil_rvalid[sel_q]  = grant_r && m_axil_rvalid;
  end

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      busy_q <= 1'b0;
    end else if (!busy_q) begin
      if (want) begin
        busy_q <= 1'b1;
        sel_q  <= sel;
        we_q   <= want_w;
      end
    end else if (we_q ? m_axil_bvalid && m_axil_bready : m_axil_rvalid && m_axil_rready) begin
      busy_q <= 1'b0;
    end
  end

endmodule
