// The completer: each DW of a memory request from CQ is an access of its
// own, on the BAR0 AXI4-Lite master at {function, offset} or on the BAR2
// AXI4 master at its offset. A read's DWs are gathered into completions on
// CC of up to MPS_DW DWs, each but the last ending at a 128-byte boundary;
// if any DW fails, SLVERR or DECERR, the completion it is in is a
// Completer Abort, and the read's last. ATS Invalidate Requests go to
// inv_*.
module pcie_axi_completer
  import pcie_axis_pkg::*;
#(
    parameter int BAR0_W = 16,
    parameter int BAR2_W = 12
) (
    input  logic                 clk,
    input  logic                 rst_n,

    input  logic [63:0]          m_axis_cq_tdata,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [1:0]           m_axis_cq_tkeep,
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic                 m_axis_cq_tlast,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [CQ_USER_W-1:0] m_axis_cq_tuser,
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic                 m_axis_cq_tvalid,
    output logic                 m_axis_cq_tready,

    output logic [63:0]          s_axis_cc_tdata,
    output logic [1:0]           s_axis_cc_tkeep,
    output logic                 s_axis_cc_tlast,
    output logic [CC_USER_W-1:0] s_axis_cc_tuser,
    output logic                 s_axis_cc_tvalid,
    input  logic                 s_axis_cc_tready,

    output logic                 m_axil_awvalid,
    input  logic                 m_axil_awready,
    output logic [BAR0_W+2:0]    m_axil_awaddr,
    output logic                 m_axil_wvalid,
    input  logic                 m_axil_wready,
    output logic [31:0]          m_axil_wdata,
    output logic [3:0]           m_axil_wstrb,
    input  logic                 m_axil_bvalid,
    output logic                 m_axil_bready,
    input  logic [1:0]           m_axil_bresp,
    output logic                 m_axil_arvalid,
    input  logic                 m_axil_arready,
    output logic [BAR0_W+2:0]    m_axil_araddr,
    input  logic                 m_axil_rvalid,
    output logic                 m_axil_rready,
    input  logic [31:0]          m_axil_rdata,
    input  logic [1:0]           m_axil_rresp,

    output logic                 m_axi_awvalid,
    input  logic                 m_axi_awready,
    output logic [BAR2_W-1:0]    m_axi_awaddr,
    output logic                 m_axi_wvalid,
    input  logic                 m_axi_wready,
    output logic [31:0]          m_axi_wdata,
    output logic [3:0]           m_axi_wstrb,
    input  logic                 m_axi_bvalid,
    output logic                 m_axi_bready,
    input  logic [1:0]           m_axi_bresp,
    output logic                 m_axi_arvalid,
    input  logic                 m_axi_arready,
    output logic [BAR2_W-1:0]    m_axi_araddr,
    input  logic                 m_axi_rvalid,
    output logic                 m_axi_rready,
    input  logic [31:0]          m_axi_rdata,
    input  logic [1:0]           m_axi_rresp,

    output logic                 inv_valid,
    output fn_t                  inv_fn,
    output logic [15:0]          inv_ta,
    output logic [4:0]           inv_itag,
    output logic [63:0]          inv_range,

    output logic                 busy
);

  typedef enum logic [1:0] {S_RX, S_REQ, S_RESP, S_TX} state_t;
  state_t state_q;

  logic [31:0] rx_q[4 + MPS_DW];
  logic [5:0]  rx_n_q;
  logic [3:0]  first_be_q, last_be_q;
  cq_desc_t    d;
  /* verilator lint_off UNUSEDSIGNAL */
  msg_desc_t   m;
  /* verilator lint_on UNUSEDSIGNAL */

  assign d = {rx_q[3], rx_q[2], rx_q[1], rx_q[0]};
  assign m = d;
  assign m_axis_cq_tready = state_q == S_RX;

  logic        is_msg, is_wr, bar2;
  logic [9:0]  dw_q, cpl_first_q, cpl_dws;
  logic [11:0] dw_addr;
  logic        last_dw, cpl_end;
  logic [3:0]  dw_be;
  logic [31:0] wdata;

  assign is_msg  = d.req_type == REQ_MSG_ATS;
  assign is_wr   = d.req_type == REQ_MEM_WRITE;
  assign bar2    = d.bar_id == 3'd2;
  assign dw_addr = {d.addr[11:2] + dw_q, 2'b00};
  assign last_dw = {1'b0, dw_q} == d.dword_count - 11'd1;
  assign cpl_end = last_dw || dw_addr[6:2] == 5'h1f;
  assign dw_be   = dw_q == '0 ? first_be_q : last_dw ? last_be_q : 4'hf;
  assign wdata   = rx_q[6'd4 + 6'(dw_q)];
  assign cpl_dws = dw_q - cpl_first_q + 10'd1;

  // An Invalidate Request: its Destination ID in header bytes 8 and 9, its
  // range in the payload as the spec draws it.
  assign inv_valid = state_q == S_REQ && is_msg && m.msg_code == MSG_INVALIDATE_REQUEST;
  assign inv_fn    = fn_t'(m.header[15:8]);
  assign inv_ta    = m.requester_id;
  assign inv_itag  = m.tag[4:0];
  assign inv_range = {bswap32(rx_q[4]), bswap32(rx_q[5])};

  // One access per DW: address and data are taken together, or address
  // alone for a read, then the response.
  logic aw_done_q, w_done_q, req, aw_ok, w_ok, ar_ok, resp_valid, resp_err;
  logic [31:0] rdata;

  assign req            = state_q == S_REQ && !is_msg;
  assign m_axil_awvalid = req && is_wr && !bar2 && !aw_done_q;
  assign m_axil_wvalid  = req && is_wr && !bar2 && !w_done_q;
  assign m_axil_arvalid = req && !is_wr && !bar2;
  assign m_axil_awaddr  = {d.target_function[2:0], BAR0_W'({d.addr[63:12], dw_addr})};
  assign m_axil_araddr  = m_axil_awaddr;
  assign m_axil_wdata   = wdata;
  assign m_axil_wstrb   = dw_be;
  assign m_axil_bready  = state_q == S_RESP && is_wr && !bar2;
  assign m_axil_rready  = state_q == S_RESP && !is_wr && !bar2;

  assign m_axi_awvalid  = req && is_wr && bar2 && !aw_done_q;
  assign m_axi_wvalid   = req && is_wr && bar2 && !w_done_q;
  assign m_axi_arvalid  = req && !is_wr && bar2;
  assign m_axi_awaddr   = BAR2_W'({d.addr[63:12], dw_addr});
  assign m_axi_araddr   = m_axi_awaddr;
  assign m_axi_wdata    = wdata;
  assign m_axi_wstrb    = dw_be;
  assign m_axi_bready   = state_q == S_RESP && is_wr && bar2;
  assign m_axi_rready   = state_q == S_RESP && !is_wr && bar2;

  assign aw_ok      = aw_done_q || (bar2 ? m_axi_awready : m_axil_awready);
  assign w_ok       = w_done_q || (bar2 ? m_axi_wready : m_axil_wready);
  assign ar_ok      = bar2 ? m_axi_arready : m_axil_arready;
  assign resp_valid = is_wr ? (bar2 ? m_axi_bvalid : m_axil_bvalid) :
                              (bar2 ? m_axi_rvalid : m_axil_rvalid);
  assign resp_err   = (is_wr ? (bar2 ? m_axi_bresp : m_axil_bresp) :
                               (bar2 ? m_axi_rresp : m_axil_rresp)) >= 2'b10;
  assign rdata      = bar2 ? m_axi_rdata : m_axil_rdata;

  // The completion of DWs cpl_first_q to dw_q, from the buffered read data.
  logic [31:0] cpl_q[MPS_DW];
  logic        err_q, with_data;
  logic [12:0] mem_bytes;
  cc_desc_t    c;
  logic [5:0]  tx_n, tx_dw_q;

  assign with_data = !err_q;
  // A later completion's Byte Count is what is left, from its first DW.
  assign mem_bytes = d.dword_count == 11'd1 ? 13'(be_byte_count(first_be_q)) :
                     {d.dword_count, 2'b00} - 13'(be_first_byte(first_be_q)) -
                     13'(2'd3 - be_last_byte(last_be_q));

  always_comb begin
    c                 = '0;
    c.lower_addr      = cpl_first_q == '0 ? {d.addr[6:2], be_first_byte(first_be_q)} : 7'd0;
    c.byte_count      = cpl_first_q == '0 ? mem_bytes :
                        mem_bytes + 13'(be_first_byte(first_be_q)) - {1'b0, cpl_first_q, 2'b00};
    c.dword_count     = with_data ? 11'(cpl_dws) : 11'd0;
    c.status          = err_q ? CPL_CA : CPL_SC;
    c.requester_id    = d.requester_id;
    c.tag             = d.tag;
    c.completer_id    = {8'h00, d.target_function};
    c.tc              = d.tc;
    c.attr            = d.attr;
  end

  function automatic logic [31:0] cc_dw(input logic [5:0] i);
    return i < 6'd3 ? c[32*i +: 32] : cpl_q[5'(i - 6'd3)];
  endfunction

  assign tx_n             = 6'd3 + (with_data ? 6'(cpl_dws) : 6'd0);
  assign s_axis_cc_tvalid = state_q == S_TX;
  assign s_axis_cc_tdata  = {cc_dw(tx_dw_q + 6'd1), cc_dw(tx_dw_q)};
  assign s_axis_cc_tkeep  = {tx_dw_q + 6'd1 < tx_n, 1'b1};
  assign s_axis_cc_tlast  = tx_dw_q + 6'd2 >= tx_n;
  assign s_axis_cc_tuser  = '0;

  assign busy = state_q != S_RX;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q     <= S_RX;
      rx_n_q      <= '0;
      dw_q        <= '0;
      cpl_first_q <= '0;
      err_q       <= 1'b0;
      aw_done_q   <= 1'b0;
      w_done_q    <= 1'b0;
      tx_dw_q     <= '0;
    end else begin
      case (state_q)
        S_RX: begin
          if (m_axis_cq_tvalid) begin
            rx_q[rx_n_q] <= m_axis_cq_tdata[31:0];
            if (m_axis_cq_tkeep[1]) rx_q[rx_n_q + 6'd1] <= m_axis_cq_tdata[63:32];
            if (rx_n_q == '0) {last_be_q, first_be_q} <= m_axis_cq_tuser[7:0];
            rx_n_q <= m_axis_cq_tlast ? '0 : rx_n_q + 6'd2;
            if (m_axis_cq_tlast) begin
              dw_q        <= '0;
              cpl_first_q <= '0;
              err_q       <= 1'b0;
              state_q     <= S_REQ;
            end
          end
        end

        S_REQ: begin
          if (is_msg) begin
            state_q <= S_RX;
          end else if (is_wr) begin
            aw_done_q <= !(aw_ok && w_ok) && aw_ok;
            w_done_q  <= !(aw_ok && w_ok) && w_ok;
            if (aw_ok && w_ok) state_q <= S_RESP;
          end else if (ar_ok) begin
            state_q <= S_RESP;
          end
        end

        S_RESP: begin
          if (resp_valid) begin
            if (!is_wr) begin
              cpl_q[5'(dw_q - cpl_first_q)] <= rdata;
              err_q <= err_q || resp_err;
            end
            if (!last_dw && (is_wr || !cpl_end)) begin
              dw_q    <= dw_q + 10'd1;
              state_q <= S_REQ;
            end else begin
              tx_dw_q <= '0;
              state_q <= is_wr ? S_RX : S_TX;
            end
          end
        end

        // A read with DWs left goes on with them, unless it failed.
        S_TX: begin
          if (s_axis_cc_tready) begin
            tx_dw_q <= tx_dw_q + 6'd2;
            if (s_axis_cc_tlast) begin
              if (with_data && !last_dw) begin
                dw_q        <= dw_q + 10'd1;
                cpl_first_q <= dw_q + 10'd1;
                state_q     <= S_REQ;
              end else begin
                state_q <= S_RX;
              end
            end
          end
        end

        default: state_q <= S_RX;
      endcase
    end
  end

endmodule
