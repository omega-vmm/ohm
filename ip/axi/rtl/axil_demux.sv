// An AXI4-Lite demultiplexer: a transaction to [BASE[i], BASE[i] +
// 2**SLAVE_W) goes to slave i, at its offset there; any other reads as zero
// and ignores writes, with OKAY. One transaction at a time; a write is
// taken once both its address and data are valid.
module axil_demux #(
    parameter int                N       = 1,
    parameter int                ADDR_W  = 32,
    parameter int                SLAVE_W = 12,
    parameter logic [ADDR_W-1:0] BASE[N] = '{default: '0}
) (
    input  logic                     clk,
    input  logic                     rst_n,

    input  logic                     s_axil_awvalid,
    output logic                     s_axil_awready,
    input  logic [ADDR_W-1:0]        s_axil_awaddr,
    input  logic                     s_axil_wvalid,
    output logic                     s_axil_wready,
    input  logic [31:0]              s_axil_wdata,
    input  logic [3:0]               s_axil_wstrb,
    output logic                     s_axil_bvalid,
    input  logic                     s_axil_bready,
    output logic [1:0]               s_axil_bresp,
    input  logic                     s_axil_arvalid,
    output logic                     s_axil_arready,
    input  logic [ADDR_W-1:0]        s_axil_araddr,
    output logic                     s_axil_rvalid,
    input  logic                     s_axil_rready,
    output logic [31:0]              s_axil_rdata,
    output logic [1:0]               s_axil_rresp,

    output logic [N-1:0]             m_axil_awvalid,
    input  logic [N-1:0]             m_axil_awready,
    output logic [SLAVE_W-1:0]       m_axil_awaddr,
    output logic [N-1:0]             m_axil_wvalid,
    input  logic [N-1:0]             m_axil_wready,
    output logic [31:0]              m_axil_wdata,
    output logic [3:0]               m_axil_wstrb,
    input  logic [N-1:0]             m_axil_bvalid,
    output logic [N-1:0]             m_axil_bready,
    input  logic [N-1:0][1:0]        m_axil_bresp,
    output logic [N-1:0]             m_axil_arvalid,
    input  logic [N-1:0]             m_axil_arready,
    output logic [SLAVE_W-1:0]       m_axil_araddr,
    input  logic [N-1:0]             m_axil_rvalid,
    output logic [N-1:0]             m_axil_rready,
    input  logic [N-1:0][31:0]       m_axil_rdata,
    input  logic [N-1:0][1:0]        m_axil_rresp
);

  localparam int SEL_W = $clog2(N + 1);
  localparam int IDX_W = N > 1 ? $clog2(N) : 1;

  typedef enum logic [1:0] {D_IDLE, D_REQ, D_RESP} state_t;
  state_t state_q;

  logic              we_q, aw_done_q, w_done_q;
  logic [SEL_W-1:0]  sel_q, sel;  // N: none
  logic [SLAVE_W-1:0] addr_q;
  logic [ADDR_W-1:0] addr;
  logic [31:0]       wdata_q;
  logic [3:0]        wstrb_q;
  logic              take_w, take_r, hit;

  assign take_w = state_q == D_IDLE && s_axil_awvalid && s_axil_wvalid;
  assign take_r = state_q == D_IDLE && s_axil_arvalid && !take_w;
  assign addr   = take_w ? s_axil_awaddr : s_axil_araddr;

  always_comb begin
    sel = SEL_W'(N);
    for (int i = N - 1; i >= 0; i--) begin
      if ((addr >> SLAVE_W) == (BASE[i] >> SLAVE_W)) sel = SEL_W'(i);
    end
  end

  logic [IDX_W-1:0] idx;  // sel_q, when it hits

  assign hit = sel_q != SEL_W'(N);
  assign idx = IDX_W'(sel_q);

  assign s_axil_awready = take_w;
  assign s_axil_wready  = take_w;
  assign s_axil_arready = take_r;

  assign m_axil_awaddr = addr_q;
  assign m_axil_araddr = addr_q;
  assign m_axil_wdata  = wdata_q;
  assign m_axil_wstrb  = wstrb_q;

  always_comb begin
    m_axil_awvalid = '0;
    m_axil_wvalid  = '0;
    m_axil_arvalid = '0;
    m_axil_bready  = '0;
    m_axil_rready  = '0;
    s_axil_bvalid  = 1'b0;
    s_axil_bresp   = 2'b00;
    s_axil_rvalid  = 1'b0;
    s_axil_rdata   = '0;
    s_axil_rresp   = 2'b00;
    if (state_q == D_REQ && hit) begin
      m_axil_awvalid[idx] = we_q && !aw_done_q;
      m_axil_wvalid[idx]  = we_q && !w_done_q;
      m_axil_arvalid[idx] = !we_q;
    end
    if (state_q == D_RESP) begin
      if (hit) begin
        m_axil_bready[idx] = we_q && s_axil_bready;
        m_axil_rready[idx] = !we_q && s_axil_rready;
        s_axil_bvalid        = we_q && m_axil_bvalid[idx];
        s_axil_bresp         = m_axil_bresp[idx];
        s_axil_rvalid        = !we_q && m_axil_rvalid[idx];
        s_axil_rdata         = m_axil_rdata[idx];
        s_axil_rresp         = m_axil_rresp[idx];
      end else begin
        s_axil_bvalid = we_q;
        s_axil_rvalid = !we_q;
      end
    end
  end

  logic aw_ok, w_ok;
  assign aw_ok = aw_done_q || (hit && m_axil_awready[idx]);
  assign w_ok  = w_done_q || (hit && m_axil_wready[idx]);

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q   <= D_IDLE;
      aw_done_q <= 1'b0;
      w_done_q  <= 1'b0;
    end else begin
      case (state_q)
        D_IDLE: begin
          if (take_w || take_r) begin
            we_q    <= take_w;
            sel_q   <= sel;
            addr_q  <= addr[SLAVE_W-1:0];
            wdata_q <= s_axil_wdata;
            wstrb_q <= s_axil_wstrb;
            state_q <= D_REQ;
          end
        end
        D_REQ: begin
          if (!hit) begin
            state_q <= D_RESP;
          end else if (we_q) begin
            aw_done_q <= !(aw_ok && w_ok) && aw_ok;
            w_done_q  <= !(aw_ok && w_ok) && w_ok;
            if (aw_ok && w_ok) state_q <= D_RESP;
          end else if (m_axil_arready[idx]) begin
            state_q <= D_RESP;
          end
        end
        D_RESP: begin
          if (we_q ? s_axil_bvalid && s_axil_bready : s_axil_rvalid && s_axil_rready) begin
            state_q <= D_IDLE;
          end
        end
        default: state_q <= D_IDLE;
      endcase
    end
  end

endmodule
