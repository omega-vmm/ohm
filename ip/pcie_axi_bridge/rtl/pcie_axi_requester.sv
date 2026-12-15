// The requester: AXI4 bursts on s_axi_* as memory requests on RQ, from
// the function in AxUSER, as pcie_sim::bridge::Requester.
//
// Bursts are INCR, as wide as the bus, and start in the order they arrive,
// up to FLIGHTS in flight, each in a slot of the flight table; an age
// matrix keeps their order. A burst fails with SLVERR, and sends nothing,
// if its function's Bus Master Enable is clear or it crosses a 4 KiB page.
// With ATS it takes its page's translation from the ATC (see pcie_atc),
// whose "in flight" is any burst in flight.
//
// A read goes in requests that end at Max Read Request Size boundaries,
// once there are tags free for all of them, of TAGS; their completions
// fill the burst's slot of the read buffer, as wide as the bus, and once
// the last arrives the burst is answered. A write's beats go into runs of
// DWs that a request's byte enables can take, whole but for a first that
// ends at byte 3 and a last that starts at byte 0, and that end at Max
// Payload Size boundaries; bytes left out go in no request. Each run is a
// request, and the burst is answered once its last is sent. Responses of
// one ID are given in order, on B and R apart, and other IDs may pass.
//
// Translation Requests take tag TAG_TRANSLATION; the ATC's packets go
// before the bursts' at a packet boundary.
module pcie_axi_requester
  import pcie_axis_pkg::*;
#(
    parameter bit ATS         = 1'b0,
    parameter int ATC_ENTRIES = 4,
    parameter int DATA_W      = 512
) (
    input  logic                 clk,
    input  logic                 rst_n,
    input  logic [MAX_FNS-1:0]   bus_master,
    input  logic [MAX_FNS-1:0]   ats_en,
    input  logic [1:0]           cfg_max_payload,
    input  logic [2:0]           cfg_max_read_req,

    input  logic                 s_axi_awvalid,
    output logic                 s_axi_awready,
    input  logic [15:0]          s_axi_awid,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [63:0]          s_axi_awaddr,
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic [7:0]           s_axi_awlen,
    input  fn_t                  s_axi_awuser,
    input  logic                 s_axi_wvalid,
    output logic                 s_axi_wready,
    input  logic [DATA_W-1:0]    s_axi_wdata,
    input  logic [DATA_W/8-1:0]  s_axi_wstrb,
    input  logic                 s_axi_wlast,
    output logic                 s_axi_bvalid,
    input  logic                 s_axi_bready,
    output logic [15:0]          s_axi_bid,
    output logic [1:0]           s_axi_bresp,
    input  logic                 s_axi_arvalid,
    output logic                 s_axi_arready,
    input  logic [15:0]          s_axi_arid,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [63:0]          s_axi_araddr,
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic [7:0]           s_axi_arlen,
    input  fn_t                  s_axi_aruser,
    output logic                 s_axi_rvalid,
    input  logic                 s_axi_rready,
    output logic [15:0]          s_axi_rid,
    output logic [DATA_W-1:0]    s_axi_rdata,
    output logic [1:0]           s_axi_rresp,
    output logic                 s_axi_rlast,

    output logic [63:0]          s_axis_rq_tdata,
    output logic [1:0]           s_axis_rq_tkeep,
    output logic                 s_axis_rq_tlast,
    output logic [RQ_USER_W-1:0] s_axis_rq_tuser,
    output logic                 s_axis_rq_tvalid,
    input  logic                 s_axis_rq_tready,

    input  logic [63:0]          m_axis_rc_tdata,
    input  logic [1:0]           m_axis_rc_tkeep,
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

  localparam int LANES     = DATA_W / 32;
  localparam int FLIGHTS   = 16;
  localparam int TAGS      = 32;
  localparam int BURSTS    = 4;
  localparam int RUNS      = 16;
  // A burst's DWs, within a 4 KiB page.
  localparam int SLOT_DWS  = LANES * 256 < 1024 ? LANES * 256 : 1024;
  // A run, of up to a Max Payload Size of 1 KiB, and a beat.
  localparam int WDATA_DWS = 512;
  localparam int SLOT_W    = $clog2(FLIGHTS);
  localparam int WD_CNT_W  = $clog2(WDATA_DWS + 1);
  localparam logic [7:0] TAG_TRANSLATION = 8'h80;
  localparam logic [1:0] OKAY = 2'b00, SLVERR = 2'b10;

  typedef logic [SLOT_W-1:0]           slot_t;
  typedef logic [SLOT_W:0]             slots_t;
  typedef logic [$clog2(BURSTS+1)-1:0] bursts_t;
  typedef logic [$clog2(RUNS+1)-1:0]   runs_t;

  // ---- Bursts as they arrive, AW before AR in a cycle ----

  typedef struct packed {
    logic        write;
    logic [15:0] id;
    fn_t         fn;
    logic [63:2] addr;
    logic [7:0]  len;
  } burst_t;

  burst_t q_q[BURSTS];
  logic [$clog2(BURSTS)-1:0] q_rd_q, q_wr_q;
  bursts_t q_n_q;
  logic q_full, aw_take, ar_take;

  assign q_full        = q_n_q == bursts_t'(BURSTS);
  assign s_axi_awready = !q_full;
  assign s_axi_arready = !q_full && !s_axi_awvalid;
  assign aw_take       = s_axi_awvalid && s_axi_awready;
  assign ar_take       = s_axi_arvalid && s_axi_arready;

  // ---- The flight table ----

  typedef struct packed {
    logic        write;
    logic        err;
    logic [15:0] id;
    fn_t         fn;
    logic [63:2] addr;  // translated
    logic [1:0]  at;
    logic [7:0]  len;
    logic [3:0]  lane;
    logic [10:0] dws;
    logic [10:0] size;  // of its requests
  } flight_t;

  flight_t              f_q[FLIGHTS];
  logic [FLIGHTS-1:0]   f_valid_q, f_sent_q;
  logic [5:0]           f_open_q[FLIGHTS];  // a read's requests not completed
  logic [FLIGHTS-1:0]   older_q[FLIGHTS];   // [i][j]: i started before j
  logic [5:0]           tags_q;             // tags taken or promised

  // ---- Starting the oldest burst ----

  burst_t      h;
  logic        h_valid, h_bad, h_room, h_tags, start_err, start_ok, start;
  logic [3:0]  h_lane;
  logic [12:0] h_dws;
  logic [10:0] h_size;
  logic [2:0]  mrrs;
  logic [5:0]  h_reads;
  slot_t       f_new;
  logic        up_valid, up_ready, dn_translated;
  logic [63:2] dn_addr;

  assign h       = q_q[q_rd_q];
  assign h_valid = q_n_q != '0;
  assign h_lane  = 4'(h.addr & 62'(LANES - 1));
  assign h_dws   = 13'((14'(h.len) + 14'd1) * 14'(LANES)) - 13'(h_lane);
  assign h_bad   = !bus_master[h.fn] || 14'(h.addr[11:2]) + 14'(h_dws) > 14'd1024;
  assign h_size  = size_dws(h.write ? {1'b0, cfg_max_payload} : cfg_max_read_req);
  // A read's requests, which end at multiples of h_size, 32 DWs << mrrs.
  assign mrrs    = cfg_max_read_req > 3'd5 ? 3'd5 : cfg_max_read_req;
  assign h_reads = 6'(((14'(h.addr[11:2] & 10'(h_size - 11'd1)) + 14'(h_dws) - 14'd1) >>
                       (4'd5 + 4'(mrrs))) + 14'd1);
  assign h_room  = !(&f_valid_q);
  assign h_tags  = h.write || 7'(tags_q) + 7'(h_reads) <= 7'(TAGS);

  assign start_err = h_valid && h_room && h_bad;
  assign up_valid  = h_valid && h_room && !h_bad && h_tags;
  assign start_ok  = up_ready;
  assign start     = start_err || start_ok;

  assign f_new = slot_t'(lowest_set(32'(~f_valid_q)));

  flight_t f_start;
  assign f_start = '{write: h.write, err: h_bad, id: h.id, fn: h.fn, addr: dn_addr,
                     at: dn_translated ? AT_TRANSLATED : AT_UNTRANSLATED, len: h.len,
                     lane: h_lane, dws: 11'(h_dws), size: h_size};

  // Translation, or none.
  logic         hd_valid, hd_ready, hd_inv;
  fn_t          hd_fn;
  logic [63:12] hd_page;
  logic [15:0]  hd_ta;
  logic [31:0]  hd_itags;
  logic         tc_valid, atc_busy;
  logic [2:0]   tc_status;
  logic [63:0]  tc_entry;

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
        .up_fn        (h.fn),
        .up_we        (h.write),
        .up_addr      (h.addr),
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
        .in_flight    (|f_valid_q),
        .busy         (atc_busy)
    );
  end else begin : g_no_atc
    assign up_ready      = up_valid;
    assign dn_addr       = h.addr;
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
                      inv_ta, inv_itag, inv_range};
    /* verilator lint_on UNUSEDSIGNAL */
  end

  // Bursts started, for RQ, and writes, for their beats, in order.
  slot_t jobs_q[FLIGHTS], wq_q[FLIGHTS];
  logic [SLOT_W-1:0] j_rd_q, j_wr_q, wq_rd_q, wq_wr_q;
  slots_t            j_n_q, wq_n_q;

  // ---- A write's beats as runs, its DWs into the write data FIFO ----

  typedef struct packed {
    logic        last;  // of its burst; of no DWs if len is 0
    logic [10:0] off;
    logic [10:0] len;
    logic [3:0]  first_be;
    logic [3:0]  last_be;
  } run_t;

  run_t run_q[RUNS];
  logic [$clog2(RUNS)-1:0] run_rd_q, run_wr_q;
  runs_t run_n_q;

  slot_t       ws;
  /* verilator lint_off UNUSEDSIGNAL */
  flight_t     fw;
  /* verilator lint_on UNUSEDSIGNAL */
  logic        w_valid, w_can, w_beat_end, w_push, w_final, w_fire, w_run_push;
  // The lane and DW of the burst the beat goes on from (wi_*), and the
  // run open so far, with its last DW's strobes (ru_*).
  logic        wi_first_q;
  logic [4:0]  wi_lane_q, w_lane0, w_used;
  logic [10:0] wi_off_q, w_off;
  logic [10:0] ru_len_q, ru_off_q;
  logic [3:0]  ru_first_be_q, ru_last_q;
  logic [10:0] st_len, st_off;
  logic [3:0]  st_first_be, st_last;
  run_t        w_run;
  logic [WD_CNT_W-1:0] wd_count, wd_push_n, wd_pop_n;
  logic [LANES-1:0][31:0] wd_push;
  logic [1:0][31:0] wd_head;

  assign ws      = wq_q[wq_rd_q];
  assign fw      = f_q[ws];
  assign w_valid = wq_n_q != '0 && s_axi_wvalid;
  assign w_lane0 = wi_first_q ? {1'b0, fw.lane} : wi_lane_q;
  assign w_can   = fw.err || (run_n_q != runs_t'(RUNS) &&
                              wd_count <= WD_CNT_W'(WDATA_DWS - LANES));

  function automatic logic to_top(input logic [3:0] be);
    return be == 4'h8 || be == 4'hc || be == 4'he || be == 4'hf;
  endfunction

  function automatic logic from_bottom(input logic [3:0] be);
    return be == 4'h1 || be == 4'h3 || be == 4'h7 || be == 4'hf;
  endfunction

  // Lanes from w_lane0 on, up to the first that ends a run.
  always_comb begin
    logic       halt;
    logic [3:0] s;
    int         n;
    st_len      = ru_len_q;
    st_off      = ru_off_q;
    st_first_be = ru_first_be_q;
    st_last     = ru_last_q;
    w_off       = wi_first_q ? '0 : wi_off_q;
    w_used      = w_lane0;
    w_push      = 1'b0;
    w_run       = '0;
    wd_push     = '0;
    n           = 0;
    s           = '0;
    halt        = fw.err;
    for (int j = 0; j < LANES; j++) begin
      if (5'(j) >= w_lane0 && !halt) begin
        s = s_axi_wstrb[4*j +: 4];
        if (s != '0 && st_len != '0 &&
            ((11'(fw.addr[11:2]) + w_off) & (fw.size - 11'd1)) != '0 &&
            (st_last == 4'hf || (st_len == 11'd1 && to_top(st_last))) && from_bottom(s)) begin
          st_len  = st_len + 11'd1;
          st_last = s;
        end else begin
          if (st_len != '0) begin
            w_run  = '{last: 1'b0, off: st_off, len: st_len, first_be: st_first_be,
                       last_be: st_len == 11'd1 ? 4'h0 : st_last};
            w_push = 1'b1;
            halt   = 1'b1;
          end
          st_len      = s != '0 ? 11'd1 : 11'd0;
          st_off      = w_off;
          st_first_be = s;
          st_last     = s;
        end
        if (s != '0) begin
          wd_push[n] = s_axi_wdata[32*j +: 32];
          n++;
        end
        w_off  = w_off + 11'd1;
        w_used = 5'(j + 1);
      end
    end
    wd_push_n  = WD_CNT_W'(n);
    w_beat_end = fw.err || w_used == 5'(LANES);
    w_final    = w_valid && w_can && w_beat_end && s_axi_wlast && !w_push && !fw.err;
    if (w_final) begin
      w_run = '{last: 1'b1, off: st_off, len: st_len, first_be: st_first_be,
                last_be: st_len == 11'd1 ? 4'h0 : st_last};
    end
  end

  assign w_fire       = w_valid && w_can;
  assign w_run_push   = w_fire && w_push || w_final;
  assign s_axi_wready = wq_n_q != '0 && w_can && w_beat_end && (!s_axi_wlast || !w_push);

  pcie_dw_fifo #(
      .DEPTH(WDATA_DWS),
      .IN   (LANES),
      .OUT  (2)
  ) u_wdata (
      .clk, .rst_n,
      .push_n   (w_fire ? wd_push_n : '0),
      .push_data(wd_push),
      .pop_n    (wd_pop_n),
      .head     (wd_head),
      .count    (wd_count)
  );

  // ---- RQ: the ATC's packets, then each started burst's requests ----

  slot_t       js;
  /* verilator lint_off UNUSEDSIGNAL */
  flight_t     fj;
  /* verilator lint_on UNUSEDSIGNAL */
  run_t        rh;
  logic        tx_q, tx_take, tx_end, j_valid, j_empty, j_skip, j_load, hd_load;
  logic        tx_sent_q;      // the packet ends its write burst
  slot_t       tx_slot_q;
  rq_desc_t    tx_desc_q, j_desc;
  logic [8:0]  tx_n_q, tx_dw_q;
  logic [7:0]  tx_be_q, j_be;
  logic [10:0] rd_off_q, rd_n;
  logic [4:0]  tag_free;
  logic [TAGS-1:0] tag_busy_q;
  slot_t       tag_slot_q[TAGS];
  logic [10:0] tag_next_q[TAGS], tag_end_q[TAGS];
  rq_desc_t    tr;
  msg_desc_t   inv;

  assign js       = jobs_q[j_rd_q];
  assign fj       = f_q[js];
  assign rh       = run_q[run_rd_q];
  assign j_valid  = j_n_q != '0 && (!fj.write || run_n_q != '0);
  // A write's last run may be empty: it ends the burst, and sends nothing.
  assign j_empty  = j_valid && fj.write && rh.len == '0;
  assign rd_n     = part_dws(fj.addr[11:2], rd_off_q, fj.dws, fj.size);
  assign hd_ready = !tx_q;
  assign hd_load  = hd_valid && hd_ready;
  assign j_load   = !tx_q && !hd_valid && j_valid && !j_empty;
  assign j_skip   = !tx_q && !hd_valid && j_empty;

  assign tag_free = lowest_set(32'(~tag_busy_q));

  always_comb begin
    j_desc              = '0;
    j_desc.at           = fj.at;
    j_desc.addr         = fj.addr + 62'(fj.write ? rh.off : rd_off_q);
    j_desc.dword_count  = fj.write ? rh.len : rd_n;
    j_desc.req_type     = fj.write ? REQ_MEM_WRITE : REQ_MEM_READ;
    j_desc.requester_id = 16'(fj.fn);
    j_desc.tag          = fj.write ? 8'h00 : {3'b000, tag_free};
    j_be                = fj.write ? {rh.last_be, rh.first_be} :
                                     {rd_n == 11'd1 ? 4'h0 : 4'hf, 4'hf};

    tr                  = '0;
    tr.at               = AT_TRANSLATION_REQUEST;
    tr.addr             = {hd_page, 10'h0};
    tr.dword_count      = 11'd2;
    tr.req_type         = REQ_MEM_READ;
    tr.requester_id     = 16'(hd_fn);
    tr.tag              = TAG_TRANSLATION;

    // One Invalidate Completion of hd_itags to hd_ta.
    inv                 = '0;
    inv.header          = {bswap32(hd_itags), bswap32({hd_ta, 13'h0, 3'd1})};
    inv.req_type        = REQ_MSG_ATS;
    inv.requester_id    = 16'(hd_fn);
    inv.msg_code        = MSG_INVALIDATE_COMPLETION;
    inv.msg_routing     = MSG_ROUTE_ID;
  end

  function automatic logic [31:0] rq_lane(input logic [8:0] dw);
    return dw < 9'd4 ? tx_desc_q[32*dw[1:0] +: 32] : wd_head[dw[0]];
  endfunction

  assign s_axis_rq_tvalid = tx_q;
  assign s_axis_rq_tdata  = {rq_lane(tx_dw_q + 9'd1), rq_lane(tx_dw_q)};
  assign s_axis_rq_tkeep  = {tx_dw_q + 9'd1 < tx_n_q, 1'b1};
  assign s_axis_rq_tlast  = tx_dw_q + 9'd2 >= tx_n_q;
  assign s_axis_rq_tuser  = tx_dw_q == '0 ? RQ_USER_W'(tx_be_q) : '0;
  assign tx_take          = tx_q && s_axis_rq_tready;
  assign tx_end           = tx_take && s_axis_rq_tlast;
  assign wd_pop_n         = tx_take && tx_dw_q >= 9'd4 ?
                            WD_CNT_W'(1) + WD_CNT_W'(s_axis_rq_tkeep[1]) : '0;

  // ---- RC: completions into the read buffer, a Translation Completion
  // to the ATC ----

  logic [31:0] rbuf_q[FLIGHTS * SLOT_DWS];
  logic [10:0] rc_dw_q;     // the first DW of the beat
  logic [31:0] rc0_q, rc1_q, rc2_q, tc_dw0_q, tc_dw1_q;
  logic [10:0] rc_got_q;    // data DWs within its Dword Count
  /* verilator lint_off UNUSEDSIGNAL */
  rc_desc_t    rc;
  /* verilator lint_on UNUSEDSIGNAL */
  logic        rc_take, rc_end, rc_tr, rc_rd;
  logic [4:0]  rc_tag;
  logic [1:0]  rc_data;     // lanes with data within the Dword Count
  logic [1:0]  rc_keep;     // and within the request
  logic [10:0] rc_got;
  logic [10:0] rc_pos;

  assign m_axis_rc_tready = 1'b1;
  assign rc_take = m_axis_rc_tvalid;
  assign rc_end  = rc_take && m_axis_rc_tlast;
  assign rc      = {rc_dw_q == 11'd2 ? m_axis_rc_tdata[31:0] : rc2_q, rc1_q, rc0_q};
  assign rc_tag  = rc.tag[4:0];
  assign rc_tr   = rc.tag == TAG_TRANSLATION;
  assign rc_rd   = rc.tag < 8'(TAGS) && tag_busy_q[rc_tag];
  assign rc_pos  = tag_next_q[rc_tag];

  always_comb begin
    rc_got = rc_got_q;
    for (int l = 0; l < 2; l++) begin
      rc_data[l] = m_axis_rc_tkeep[l] && rc_dw_q + 11'(l) >= 11'd3 && rc_got < rc.dword_count;
      rc_got     = rc_got + 11'(rc_data[l]);
    end
    rc_keep[0] = rc_data[0] && rc_pos < tag_end_q[rc_tag];
    rc_keep[1] = rc_data[1] && rc_pos + 11'(rc_keep[0]) < tag_end_q[rc_tag];
  end

  // A Translation Completion is a CA unless it is a Cpl or a CplD of one
  // entry, as the spec draws it.
  assign tc_valid  = rc_end && rc_dw_q != '0 && rc_tr;
  assign tc_status = rc.status == CPL_SC && rc_got != 11'd2 ? CPL_CA : rc.status;
  assign tc_entry  = {bswap32(rc_dw_q == 11'd2 ? m_axis_rc_tdata[63:32] : tc_dw0_q),
                      bswap32(rc_dw_q == 11'd4 ? m_axis_rc_tdata[31:0] : tc_dw1_q)};

  logic rc_done;  // the completion of tag rc_tag ends its request
  assign rc_done = rc_end && rc_dw_q != '0 && !rc_tr && rc_rd && rc.request_completed;

  // ---- B and R: the oldest burst answered whose ID no older one of its
  // kind has ----

  logic [FLIGHTS-1:0] b_ok, r_ok, b_pick, r_pick;
  always_comb begin
    for (int s = 0; s < FLIGHTS; s++) begin
      b_ok[s] = f_valid_q[s] && f_q[s].write && f_sent_q[s];
      r_ok[s] = f_valid_q[s] && !f_q[s].write && f_open_q[s] == '0;
      for (int t = 0; t < FLIGHTS; t++) begin
        if (f_valid_q[t] && older_q[t][s] && f_q[t].write == f_q[s].write &&
            f_q[t].id == f_q[s].id) begin
          b_ok[s] = 1'b0;
          r_ok[s] = 1'b0;
        end
      end
    end
    b_pick = b_ok;
    r_pick = r_ok;
    for (int s = 0; s < FLIGHTS; s++) begin
      for (int t = 0; t < FLIGHTS; t++) begin
        if (older_q[t][s] && b_ok[t]) b_pick[s] = 1'b0;
        if (older_q[t][s] && r_ok[t]) r_pick[s] = 1'b0;
      end
    end
  end

  logic  b_q, r_q, b_done, r_done;
  slot_t b_slot_q, r_slot_q;
  logic [7:0] r_beat_q;
  slot_t b_first, r_first;
  assign b_first = slot_t'(lowest_set(32'(b_pick)));
  assign r_first = slot_t'(lowest_set(32'(r_pick)));

  assign s_axi_bvalid = b_q;
  assign s_axi_bid    = f_q[b_slot_q].id;
  assign s_axi_bresp  = f_q[b_slot_q].err ? SLVERR : OKAY;
  assign b_done       = s_axi_bvalid && s_axi_bready;

  assign s_axi_rvalid = r_q;
  assign s_axi_rid    = f_q[r_slot_q].id;
  assign s_axi_rresp  = f_q[r_slot_q].err ? SLVERR : OKAY;
  assign s_axi_rlast  = r_beat_q == f_q[r_slot_q].len;
  assign r_done       = s_axi_rvalid && s_axi_rready && s_axi_rlast;
  always_comb begin
    for (int l = 0; l < LANES; l++) begin
      s_axi_rdata[32*l +: 32] = f_q[r_slot_q].err ? '0 :
          rbuf_q[int'(r_slot_q) * SLOT_DWS + int'(r_beat_q) * LANES + l];
    end
  end

  assign busy = h_valid || (|f_valid_q) || tx_q || rc_dw_q != '0 || atc_busy;

  always_ff @(posedge clk) begin
    if (aw_take) q_q[q_wr_q] <= '{write: 1'b1, id: s_axi_awid, fn: s_axi_awuser,
                                  addr: s_axi_awaddr[63:2], len: s_axi_awlen};
    if (ar_take) q_q[q_wr_q] <= '{write: 1'b0, id: s_axi_arid, fn: s_axi_aruser,
                                  addr: s_axi_araddr[63:2], len: s_axi_arlen};
    if (start) begin
      f_q[f_new] <= f_start;
      f_open_q[f_new] <= h.write || h_bad ? '0 : h_reads;
      for (int s = 0; s < FLIGHTS; s++) begin
        older_q[s][f_new] <= f_valid_q[s];
        older_q[f_new][s] <= 1'b0;
      end
      if (h.write) wq_q[wq_wr_q] <= f_new;
      if (!h_bad) jobs_q[j_wr_q] <= f_new;
    end
    if (w_run_push) run_q[run_wr_q] <= w_run;
    if (hd_load) begin
      tx_desc_q <= hd_inv ? rq_desc_t'(inv) : tr;
      tx_n_q    <= 9'd4;
      tx_be_q   <= hd_inv ? 8'h00 : 8'hff;
      tx_sent_q <= 1'b0;
    end else if (j_load) begin
      tx_desc_q <= j_desc;
      tx_n_q    <= 9'd4 + (fj.write ? 9'(rh.len) : 9'd0);
      tx_be_q   <= j_be;
      tx_slot_q <= js;
      tx_sent_q <= fj.write && rh.last;
      if (!fj.write) begin
        tag_slot_q[tag_free] <= js;
        tag_next_q[tag_free] <= 11'(fj.lane) + rd_off_q;
        tag_end_q[tag_free]  <= 11'(fj.lane) + rd_off_q + rd_n;
      end
    end
    if (rc_take) begin
      if (rc_dw_q == '0) {rc1_q, rc0_q} <= m_axis_rc_tdata;
      if (rc_dw_q == 11'd2) {tc_dw0_q, rc2_q} <= m_axis_rc_tdata;
      if (rc_dw_q == 11'd4) tc_dw1_q <= m_axis_rc_tdata[31:0];
      if (rc_dw_q != '0 && rc_rd && !rc_tr) begin
        if (rc_keep[0]) begin
          rbuf_q[int'(tag_slot_q[rc_tag]) * SLOT_DWS + int'(rc_pos)] <= m_axis_rc_tdata[31:0];
        end
        if (rc_keep[1]) begin
          rbuf_q[int'(tag_slot_q[rc_tag]) * SLOT_DWS + int'(rc_pos) + int'(rc_keep[0])] <=
              m_axis_rc_tdata[63:32];
        end
        tag_next_q[rc_tag] <= rc_pos + 11'(rc_keep[0]) + 11'(rc_keep[1]);
      end
    end

    if (!rst_n) begin
      q_rd_q     <= '0;
      q_wr_q     <= '0;
      q_n_q      <= '0;
      f_valid_q  <= '0;
      tags_q     <= '0;
      tag_busy_q <= '0;
      j_rd_q     <= '0;
      j_wr_q     <= '0;
      j_n_q      <= '0;
      wq_rd_q    <= '0;
      wq_wr_q    <= '0;
      wq_n_q     <= '0;
      run_rd_q   <= '0;
      run_wr_q   <= '0;
      run_n_q    <= '0;
      wi_first_q <= 1'b1;
      ru_len_q   <= '0;
      tx_q       <= 1'b0;
      rd_off_q   <= '0;
      rc_dw_q    <= '0;
      rc_got_q   <= '0;
      b_q        <= 1'b0;
      r_q        <= 1'b0;
    end else begin
      if (aw_take || ar_take) q_wr_q <= q_wr_q + 1'b1;
      if (start) q_rd_q <= q_rd_q + 1'b1;
      q_n_q <= q_n_q + bursts_t'(aw_take || ar_take) - bursts_t'(start);

      if (start) begin
        f_valid_q[f_new] <= 1'b1;
        f_sent_q[f_new]  <= 1'b0;
        if (h.write) wq_wr_q <= wq_wr_q + 1'b1;
        if (!h_bad) j_wr_q <= j_wr_q + 1'b1;
      end
      tags_q <= tags_q + (start_ok && !h.write ? h_reads : '0) - 6'(rc_done);
      wq_n_q <= wq_n_q + slots_t'(start && h.write) -
                slots_t'(w_fire && s_axi_wready && s_axi_wlast);
      j_n_q  <= j_n_q + slots_t'(start_ok) - slots_t'(
                j_skip ||
                j_load && (fj.write ? rh.last : rd_off_q + rd_n == fj.dws));

      // The beats of the oldest write.
      if (w_fire) begin
        ru_len_q      <= w_final ? '0 : st_len;
        ru_off_q      <= st_off;
        ru_first_be_q <= st_first_be;
        ru_last_q     <= st_last;
        wi_off_q      <= w_off;
        if (s_axi_wready) begin
          wi_lane_q  <= '0;
          wi_first_q <= s_axi_wlast;
          if (s_axi_wlast) begin
            wq_rd_q <= wq_rd_q + 1'b1;
            if (fw.err) f_sent_q[ws] <= 1'b1;
          end
        end else begin
          wi_lane_q  <= w_used;
          wi_first_q <= 1'b0;
        end
      end
      if (w_run_push) run_wr_q <= run_wr_q + 1'b1;
      run_n_q <= run_n_q + runs_t'(w_run_push) -
                 runs_t'(j_skip || (j_load && fj.write));

      // RQ.
      if (tx_take) tx_dw_q <= tx_dw_q + 9'd2;
      if (tx_end) begin
        tx_q <= 1'b0;
        if (tx_sent_q) f_sent_q[tx_slot_q] <= 1'b1;
      end
      if (hd_load || j_load) begin
        tx_q    <= 1'b1;
        tx_dw_q <= '0;
      end
      if (j_skip) begin
        f_sent_q[js] <= 1'b1;
        run_rd_q     <= run_rd_q + 1'b1;
        j_rd_q       <= j_rd_q + 1'b1;
      end
      if (j_load) begin
        if (fj.write) begin
          run_rd_q <= run_rd_q + 1'b1;
          if (rh.last) j_rd_q <= j_rd_q + 1'b1;
        end else begin
          tag_busy_q[tag_free] <= 1'b1;
          if (rd_off_q + rd_n == fj.dws) begin
            rd_off_q <= '0;
            j_rd_q   <= j_rd_q + 1'b1;
          end else begin
            rd_off_q <= rd_off_q + rd_n;
          end
        end
      end

      // RC.
      if (rc_take) begin
        rc_dw_q  <= rc_end ? '0 : rc_dw_q + 11'd2;
        rc_got_q <= rc_end ? '0 : rc_got;
      end
      if (rc_end && rc_dw_q != '0 && !rc_tr && rc_rd) begin
        if (rc.error_code != '0) f_q[tag_slot_q[rc_tag]].err <= 1'b1;
        if (rc.request_completed) begin
          tag_busy_q[rc_tag] <= 1'b0;
          f_open_q[tag_slot_q[rc_tag]] <= f_open_q[tag_slot_q[rc_tag]] - 6'd1;
        end
      end

      // B and R.
      if (!b_q && b_ok != '0) begin
        b_q      <= 1'b1;
        b_slot_q <= b_first;
      end
      if (b_done) begin
        b_q <= 1'b0;
        f_valid_q[b_slot_q] <= 1'b0;
      end
      if (!r_q && r_ok != '0) begin
        r_q      <= 1'b1;
        r_slot_q <= r_first;
        r_beat_q <= '0;
      end
      if (s_axi_rvalid && s_axi_rready) r_beat_q <= r_beat_q + 8'd1;
      if (r_done) begin
        r_q <= 1'b0;
        f_valid_q[r_slot_q] <= 1'b0;
      end
    end
  end

endmodule
