// The requester: AXI4 bursts on s_axi_* become memory requests on RQ, from
// the function in AxUSER, one at a time. A burst is of 32-bit beats, INCR,
// and within a 4 KiB page, as AXI4 has it; it goes in requests of up to
// MPS_DW DWs that end at 128-byte boundaries. A write's beats are taken
// before its request is sent; their WSTRB give the first and last DW's byte
// enables, those between being whole. A read's data returns from RC as it
// arrives. One read is outstanding at a time, with tag 0.
//
// With ATS, a burst takes its page's translation from the ATC (see
// pcie_atc), whose Translation Requests take tag 1. Without its function's
// Bus Master Enable, a burst goes nowhere and gets SLVERR, as does the
// rest of a read once a completion fails.
module pcie_axi_requester
  import pcie_axis_pkg::*;
#(
    parameter bit ATS         = 1'b0,
    parameter int ATC_ENTRIES = 4
) (
    input  logic                 clk,
    input  logic                 rst_n,
    input  logic [MAX_FNS-1:0]   bus_master,
    input  logic [MAX_FNS-1:0]   ats_en,

    input  logic                 s_axi_awvalid,
    output logic                 s_axi_awready,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [63:0]          s_axi_awaddr,
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic [7:0]           s_axi_awlen,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [2:0]           s_axi_awsize,
    input  logic [1:0]           s_axi_awburst,
    /* verilator lint_on UNUSEDSIGNAL */
    input  fn_t                  s_axi_awuser,
    input  logic                 s_axi_wvalid,
    output logic                 s_axi_wready,
    input  logic [31:0]          s_axi_wdata,
    input  logic [3:0]           s_axi_wstrb,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic                 s_axi_wlast,
    /* verilator lint_on UNUSEDSIGNAL */
    output logic                 s_axi_bvalid,
    input  logic                 s_axi_bready,
    output logic [1:0]           s_axi_bresp,
    input  logic                 s_axi_arvalid,
    output logic                 s_axi_arready,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [63:0]          s_axi_araddr,
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic [7:0]           s_axi_arlen,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [2:0]           s_axi_arsize,
    input  logic [1:0]           s_axi_arburst,
    /* verilator lint_on UNUSEDSIGNAL */
    input  fn_t                  s_axi_aruser,
    output logic                 s_axi_rvalid,
    input  logic                 s_axi_rready,
    output logic [31:0]          s_axi_rdata,
    output logic [1:0]           s_axi_rresp,
    output logic                 s_axi_rlast,

    output logic [63:0]          s_axis_rq_tdata,
    output logic [1:0]           s_axis_rq_tkeep,
    output logic                 s_axis_rq_tlast,
    output logic [RQ_USER_W-1:0] s_axis_rq_tuser,
    output logic                 s_axis_rq_tvalid,
    input  logic                 s_axis_rq_tready,

    input  logic [63:0]          m_axis_rc_tdata,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [1:0]           m_axis_rc_tkeep,
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic                 m_axis_rc_tlast,
    input  logic                 m_axis_rc_tvalid,
    output logic                 m_axis_rc_tready,

    input  logic                 inv_valid,
    input  fn_t                  inv_fn,
    input  logic [15:0]          inv_ta,
    input  logic [4:0]           inv_itag,
    input  logic [63:0]          inv_range,

    output logic                 busy
);

  localparam logic [1:0] OKAY = 2'b00, SLVERR = 2'b10;
  localparam logic [7:0] TAG_READ = 8'd0, TAG_TRANSLATION = 8'd1;

  typedef enum logic [2:0] {R_IDLE, R_XLATE, R_WDATA, R_RQ, R_RC, R_DROP, R_RESP} state_t;
  state_t state_q;

  logic        we_q, err_q;
  fn_t         fn_q;
  logic [63:2] addr_q;
  logic [1:0]  at_q;
  logic [8:0]  left_q;   // beats of the burst not yet sent or returned
  logic [5:0]  chunk;    // DWs in the next request
  logic [5:0]  sent_q;   // DWs in the last one
  logic [5:0]  got_q;    // write beats of it taken
  logic [3:0]  first_be_q, last_be_q;
  logic [31:0] wbuf_q[MPS_DW];

  assign chunk = 6'(left_q) < 6'd32 - 6'(addr_q[6:2]) && left_q < 9'd32 ?
                 6'(left_q) : 6'd32 - 6'(addr_q[6:2]);

  // Translation, or none.
  logic        up_valid, up_ready, dn_translated;
  logic [63:2] dn_addr;
  logic        hd_valid, hd_ready, hd_inv;
  fn_t         hd_fn;
  logic [63:12] hd_page;
  logic [15:0] hd_ta;
  logic [31:0] hd_itags;
  logic        tc_valid, atc_busy, in_flight;
  logic [2:0]  tc_status;
  logic [63:0] tc_entry;

  assign up_valid  = state_q == R_XLATE;
  assign in_flight = state_q != R_IDLE && state_q != R_XLATE;

  if (ATS) begin : g_atc
    /* verilator lint_off UNUSEDSIGNAL */
    logic dn_valid;
    /* verilator lint_on UNUSEDSIGNAL */
    pcie_atc #(
        .ENTRIES(ATC_ENTRIES)
    ) u_atc (
        .clk          (clk),
        .rst_n        (rst_n),
        .ats_en       (ats_en),
        .bus_master   (bus_master),
        .up_valid     (up_valid),
        .up_ready     (up_ready),
        .up_fn        (fn_q),
        .up_we        (we_q),
        .up_addr      (addr_q),
        .dn_valid     (dn_valid),
        .dn_ready     (1'b1),
        .dn_addr      (dn_addr),
        .dn_translated(dn_translated),
        .hd_valid     (hd_valid),
        .hd_ready     (hd_ready),
        .hd_inv       (hd_inv),
        .hd_fn        (hd_fn),
        .hd_page      (hd_page),
        .hd_ta        (hd_ta),
        .hd_itags     (hd_itags),
        .tc_valid     (tc_valid),
        .tc_status    (tc_status),
        .tc_entry     (tc_entry),
        .inv_valid    (inv_valid),
        .inv_fn       (inv_fn),
        .inv_ta       (inv_ta),
        .inv_itag     (inv_itag),
        .inv_range    (inv_range),
        .in_flight    (in_flight),
        .busy         (atc_busy)
    );
  end else begin : g_no_atc
    assign up_ready      = up_valid;
    assign dn_addr       = addr_q;
    assign dn_translated = 1'b0;
    assign hd_valid      = 1'b0;
    assign hd_inv        = 1'b0;
    assign hd_fn         = '0;
    assign hd_page       = '0;
    assign hd_ta         = '0;
    assign hd_itags      = '0;
    assign atc_busy      = 1'b0;
    /* verilator lint_off UNUSEDSIGNAL */
    logic unused;
    assign unused = &{1'b0, ats_en, hd_ready, tc_valid, tc_status, tc_entry, inv_valid, inv_fn,
                      inv_ta, inv_itag, inv_range, in_flight};
    /* verilator lint_on UNUSEDSIGNAL */
  end

  // RQ: one packet at a time, the ATC's before the burst's: a descriptor,
  // then for a write the beats of wbuf_q.
  logic        tx_q, tx_hd_q, own_q, tx_own, tx_done;
  rq_desc_t    tx_desc_q;
  logic [5:0]  tx_n_q, tx_dw_q;
  logic [7:0]  tx_be_q;
  rq_desc_t    own;
  msg_desc_t   inv;
  rq_desc_t    tr;

  always_comb begin
    own                 = '0;
    own.at              = at_q;
    own.addr            = addr_q;
    own.dword_count     = 11'(chunk);
    own.req_type        = we_q ? REQ_MEM_WRITE : REQ_MEM_READ;
    own.requester_id    = {8'h00, 5'h00, fn_q};
    own.tag             = TAG_READ;

    tr                  = '0;
    tr.at               = AT_TRANSLATION_REQUEST;
    tr.addr             = {hd_page, 10'h0};
    tr.dword_count      = 11'd2;
    tr.req_type         = REQ_MEM_READ;
    tr.requester_id     = {8'h00, 5'h00, hd_fn};
    tr.tag              = TAG_TRANSLATION;

    // One Invalidate Completion of hd_itags to hd_ta.
    inv                 = '0;
    inv.header          = {bswap32(hd_itags), bswap32({hd_ta, 13'h0, 3'd1})};
    inv.req_type        = REQ_MSG_ATS;
    inv.requester_id    = {8'h00, 5'h00, hd_fn};
    inv.msg_code        = MSG_INVALIDATE_COMPLETION;
    inv.msg_routing     = MSG_ROUTE_ID;
  end

  assign hd_ready = !tx_q;
  assign tx_own   = !tx_q && !hd_valid && state_q == R_RQ && !own_q;
  assign tx_done  = tx_q && s_axis_rq_tready && s_axis_rq_tlast;

  function automatic logic [31:0] rq_dw(input logic [5:0] i);
    return i < 6'd4 ? tx_desc_q[32*i +: 32] : wbuf_q[5'(i - 6'd4)];
  endfunction

  assign s_axis_rq_tvalid = tx_q;
  assign s_axis_rq_tdata  = {rq_dw(tx_dw_q + 6'd1), rq_dw(tx_dw_q)};
  assign s_axis_rq_tkeep  = {tx_dw_q + 6'd1 < tx_n_q, 1'b1};
  assign s_axis_rq_tlast  = tx_dw_q + 6'd2 >= tx_n_q;
  assign s_axis_rq_tuser  = tx_dw_q == '0 ? RQ_USER_W'(tx_be_q) : '0;

  // RC, a DW at a time: the descriptor, then the payload, to R for a read
  // or the ATC for a Translation Completion.
  logic [10:0] rc_dw_q;
  logic [2:0][31:0] rc_desc_q;
  logic [31:0] rc_dw, entry_q;
  logic        rc_lane, rc_lane_last, rc_take, rc_end, rc_payload, rc_is_tr;
  /* verilator lint_off UNUSEDSIGNAL */
  rc_desc_t    rc;
  /* verilator lint_on UNUSEDSIGNAL */

  assign rc_lane      = rc_dw_q[0];
  assign rc_dw        = rc_lane ? m_axis_rc_tdata[63:32] : m_axis_rc_tdata[31:0];
  assign rc_lane_last = rc_lane || !m_axis_rc_tkeep[1];
  assign rc_payload   = rc_dw_q >= 11'd3;
  assign rc           = {rc_dw_q == 11'd2 ? rc_dw : rc_desc_q[2], rc_desc_q[1], rc_desc_q[0]};
  assign rc_is_tr     = rc.tag == TAG_TRANSLATION;
  assign rc_take      = m_axis_rc_tvalid && (!rc_payload || rc_is_tr || s_axi_rready);
  assign rc_end       = rc_take && rc_lane_last && m_axis_rc_tlast;
  assign m_axis_rc_tready = rc_take && rc_lane_last;

  // A Translation Completion is a CA unless it is a Cpl or a CplD of one
  // entry, as the spec draws it.
  assign tc_valid  = rc_end && rc_is_tr;
  assign tc_status = rc.status == CPL_SC && rc.dword_count != 11'd2 ? CPL_CA : rc.status;
  assign tc_entry  = {bswap32(entry_q), bswap32(rc_dw)};

  logic rd_beat, rc_failed;
  assign rd_beat   = state_q == R_RC && m_axis_rc_tvalid && rc_payload && !rc_is_tr;
  assign rc_failed = rc.error_code != 4'd0 || rc.status != CPL_SC;

  assign s_axi_awready = state_q == R_IDLE;
  assign s_axi_arready = state_q == R_IDLE && !s_axi_awvalid;
  assign s_axi_wready  = (state_q == R_WDATA && got_q != chunk) || state_q == R_DROP;
  assign s_axi_bvalid  = state_q == R_RESP && we_q;
  assign s_axi_bresp   = err_q ? SLVERR : OKAY;
  assign s_axi_rvalid  = rd_beat || (state_q == R_RESP && !we_q);
  assign s_axi_rdata   = rd_beat ? rc_dw : '0;
  assign s_axi_rresp   = rd_beat ? OKAY : SLVERR;
  assign s_axi_rlast   = left_q == 9'd1;

  assign busy = state_q != R_IDLE || tx_q || atc_busy || rc_dw_q != '0;

  logic r_take;
  assign r_take = s_axi_rvalid && s_axi_rready;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q <= R_IDLE;
      tx_q    <= 1'b0;
      own_q   <= 1'b0;
      rc_dw_q <= '0;
      err_q   <= 1'b0;
    end else begin
      if (rc_take) begin
        rc_dw_q <= rc_end ? '0 : rc_dw_q + 11'd1;
        if (!rc_payload) rc_desc_q[2'(rc_dw_q)] <= rc_dw;
        if (rc_dw_q == 11'd3) entry_q <= rc_dw;
      end
      if (r_take) left_q <= left_q - 9'd1;

      if (tx_q && s_axis_rq_tready) tx_dw_q <= tx_dw_q + 6'd2;
      if (tx_done) tx_q <= 1'b0;
      if (!tx_q && hd_valid) begin
        tx_q      <= 1'b1;
        tx_hd_q   <= 1'b1;
        tx_desc_q <= hd_inv ? rq_desc_t'(inv) : tr;
        tx_n_q    <= 6'd4;
        tx_be_q   <= hd_inv ? 8'h00 : 8'hff;
        tx_dw_q   <= '0;
      end else if (tx_own) begin
        tx_q      <= 1'b1;
        tx_hd_q   <= 1'b0;
        own_q     <= 1'b1;
        sent_q    <= chunk;
        tx_desc_q <= own;
        tx_n_q    <= 6'd4 + (we_q ? chunk : 6'd0);
        tx_be_q   <= {chunk == 6'd1 ? 4'h0 : we_q ? last_be_q : 4'hf, we_q ? first_be_q : 4'hf};
        tx_dw_q   <= '0;
      end

      case (state_q)
        R_IDLE: begin
          err_q <= 1'b0;
          got_q <= '0;
          if (s_axi_awvalid) begin
            we_q    <= 1'b1;
            fn_q    <= s_axi_awuser;
            addr_q  <= s_axi_awaddr[63:2];
            left_q  <= {1'b0, s_axi_awlen} + 9'd1;
            state_q <= R_XLATE;
          end else if (s_axi_arvalid) begin
            we_q    <= 1'b0;
            fn_q    <= s_axi_aruser;
            addr_q  <= s_axi_araddr[63:2];
            left_q  <= {1'b0, s_axi_arlen} + 9'd1;
            state_q <= R_XLATE;
          end
        end

        R_XLATE: begin
          if (up_ready) begin
            addr_q <= dn_addr;
            at_q   <= dn_translated ? AT_TRANSLATED : AT_UNTRANSLATED;
            if (!bus_master[fn_q]) begin
              err_q   <= 1'b1;
              state_q <= we_q ? R_DROP : R_RESP;
            end else begin
              state_q <= we_q ? R_WDATA : R_RQ;
            end
          end
        end

        R_WDATA: begin
          if (s_axi_wvalid && s_axi_wready) begin
            wbuf_q[5'(got_q)] <= s_axi_wdata;
            if (got_q == '0) first_be_q <= s_axi_wstrb;
            last_be_q <= s_axi_wstrb;
            got_q     <= got_q + 6'd1;
          end
          if (got_q == chunk) state_q <= R_RQ;
        end

        R_RQ: begin
          if (tx_done && !tx_hd_q) begin
            own_q <= 1'b0;
            if (we_q) begin
              addr_q  <= addr_q + 62'(sent_q);
              left_q  <= left_q - 9'(sent_q);
              got_q   <= '0;
              state_q <= left_q == 9'(sent_q) ? R_RESP : R_WDATA;
            end else begin
              state_q <= R_RC;
            end
          end
        end

        // The read's completions, up to the last of its request.
        R_RC: begin
          if (rc_end && !rc_is_tr) begin
            if (rc_failed) begin
              err_q   <= 1'b1;
              state_q <= left_q == 9'(r_take) ? R_IDLE : R_RESP;
            end else if (rc.request_completed) begin
              addr_q  <= addr_q + 62'(sent_q);
              state_q <= left_q == 9'(r_take) ? R_IDLE : R_RQ;
            end
          end
        end

        R_DROP: begin
          if (s_axi_wvalid && left_q == 9'd1) state_q <= R_RESP;
          if (s_axi_wvalid) left_q <= left_q - 9'd1;
        end

        R_RESP: begin
          if (we_q ? s_axi_bready : r_take && s_axi_rlast) state_q <= R_IDLE;
        end

        default: state_q <= R_IDLE;
      endcase
    end
  end

endmodule
