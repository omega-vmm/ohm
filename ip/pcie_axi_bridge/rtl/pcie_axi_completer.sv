// The completer: memory requests from CQ as accesses to the BARs, and the
// completions of reads on CC, as pcie_sim::bridge::Completer.
//
// It takes up to CQ_DEPTH requests, a write's payload into a FIFO, before
// the first is answered. Their accesses are made in order, up to ACCESSES
// unanswered, a read's only once every write access before it is answered,
// as PCIe orders them: one per DW on the BAR0 AXI4-Lite master at
// {function, offset}, and on the BAR2 AXI4 master one burst per part of
// the request that ends at a 1 KiB boundary. Responses are taken in access
// order, a read's data into a FIFO, from which each completion is sent
// once it is whole: completions end at Max Payload Size boundaries. Once a
// read fails, the completion it is in is a Completer Abort, its last, and
// no access is made past it. ATS Invalidate Requests go to inv_*.
module pcie_axi_completer
  import pcie_axis_pkg::*;
#(
    parameter int BAR0_W = 16,
    parameter int BAR2_W = 12,
    parameter int DATA_W = 512
) (
    input  logic                 clk,
    input  logic                 rst_n,
    input  logic [1:0]           cfg_max_payload,

    input  logic [63:0]          m_axis_cq_tdata,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [1:0]           m_axis_cq_tkeep,
    input  logic                 m_axis_cq_tlast,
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
    output logic                 m_axil_arvalid,
    input  logic                 m_axil_arready,
    output logic [BAR0_W+2:0]    m_axil_araddr,
    input  logic                 m_axil_rvalid,
    output logic                 m_axil_rready,
    input  logic [31:0]          m_axil_rdata,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [1:0]           m_axil_rresp,
    /* verilator lint_on UNUSEDSIGNAL */

    output logic                 m_axi_awvalid,
    input  logic                 m_axi_awready,
    output logic [BAR2_W-1:0]    m_axi_awaddr,
    output logic [7:0]           m_axi_awlen,
    output logic                 m_axi_wvalid,
    input  logic                 m_axi_wready,
    output logic [DATA_W-1:0]    m_axi_wdata,
    output logic [DATA_W/8-1:0]  m_axi_wstrb,
    output logic                 m_axi_wlast,
    input  logic                 m_axi_bvalid,
    output logic                 m_axi_bready,
    output logic                 m_axi_arvalid,
    input  logic                 m_axi_arready,
    output logic [BAR2_W-1:0]    m_axi_araddr,
    output logic [7:0]           m_axi_arlen,
    input  logic                 m_axi_rvalid,
    output logic                 m_axi_rready,
    input  logic [DATA_W-1:0]    m_axi_rdata,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [1:0]           m_axi_rresp,
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic                 m_axi_rlast,

    output logic                 inv_valid,
    output fn_t                  inv_fn,
    output logic [15:0]          inv_ta,
    output logic [4:0]           inv_itag,
    output logic [63:0]          inv_range,

    output logic                 busy
);

  localparam int LANES     = DATA_W / 32;
  localparam int CQ_DEPTH  = 8;
  localparam int ACCESSES  = 8;
  localparam int BURST_DWS = 256;
  localparam int CPL_JOBS  = 8;
  // A write's payload, and a completion's, is at most a Max Payload Size of
  // 1 KiB.
  localparam int MPS_DWS   = 256;
  localparam int OFF_W     = BAR0_W > BAR2_W ? BAR0_W : BAR2_W;
  localparam int SLOT_W    = $clog2(CQ_DEPTH);
  localparam int CNT_W     = $clog2(MPS_DWS + 1);

  typedef logic [SLOT_W-1:0]             slot_t;
  typedef logic [$clog2(ACCESSES+1)-1:0] open_t;
  typedef logic [$clog2(CPL_JOBS+1)-1:0] jobs_t;

  // A memory request: what its accesses and completions need of it.
  typedef struct packed {
    logic             write;
    logic             bar2;
    fn_t              fn;
    logic [10:0]      dws;
    logic [3:0]       first_be;
    logic [3:0]       last_be;
    logic [9:0]       first;  // its first DW in the page
    logic [OFF_W-1:2] off;    // its first DW in the BAR
    logic [15:0]      requester;
    logic [7:0]       tag;
    logic [2:0]       tc;
    logic [2:0]       attr;
  } target_t;

  logic [10:0] mps;
  assign mps = size_dws({1'b0, cfg_max_payload});

  // The count_q requests taken and not finished, from head_q, the first
  // skip_q of which make no more accesses: each one's next access,
  // accesses unanswered, and whether its last completion is made.
  target_t             t_q[CQ_DEPTH];
  logic [10:0]         next_q[CQ_DEPTH];
  open_t               open_q[CQ_DEPTH];
  logic [CQ_DEPTH-1:0] done_q;
  slot_t               head_q, tail, iss;
  logic [SLOT_W:0]     count_q, skip_q;

  assign tail = head_q + slot_t'(count_q);
  assign iss  = head_q + slot_t'(skip_q);

  // ---- CQ: descriptor, payload into the payload FIFO ----

  logic [1:0]  rx_beat_q;  // 0 and 1 the descriptor's, 2 the first payload's, 3 after
  logic [31:0] rx_q[4];
  logic [3:0]  rx_first_be_q, rx_last_be_q;
  logic [63:0] rx_pl_q;
  logic [CNT_W-1:0] pl_count;
  logic        cq_take, cq_end;
  cq_desc_t    rx_d;
  /* verilator lint_off UNUSEDSIGNAL */
  msg_desc_t   rx_m;
  /* verilator lint_on UNUSEDSIGNAL */
  logic [63:0] rx_pl;

  assign rx_d  = {rx_beat_q == 2'd1 ? m_axis_cq_tdata : {rx_q[3], rx_q[2]}, rx_q[1], rx_q[0]};
  assign rx_m  = rx_d;
  assign rx_pl = rx_beat_q == 2'd2 ? m_axis_cq_tdata : rx_pl_q;

  assign m_axis_cq_tready = count_q < (SLOT_W+1)'(CQ_DEPTH) && pl_count <= CNT_W'(MPS_DWS - 2);
  assign cq_take = m_axis_cq_tvalid && m_axis_cq_tready;
  assign cq_end  = cq_take && m_axis_cq_tlast && rx_beat_q != 2'd0;

  logic push_target;
  assign push_target = cq_end && rx_d.dword_count != '0 &&
                       (rx_d.req_type == REQ_MEM_READ || rx_d.req_type == REQ_MEM_WRITE);

  logic [OFF_W-1:2] aperture;
  target_t          t_new;
  assign aperture = (OFF_W-2)'(((64'd1 << rx_d.bar_aperture) - 64'd1) >> 2);
  assign t_new    = '{write: rx_d.req_type == REQ_MEM_WRITE, bar2: rx_d.bar_id == 3'd2,
                      fn: fn_t'(rx_d.target_function), dws: rx_d.dword_count,
                      first_be: rx_first_be_q, last_be: rx_last_be_q, first: rx_d.addr[11:2],
                      off: rx_d.addr[OFF_W-1:2] & aperture, requester: rx_d.requester_id,
                      tag: rx_d.tag, tc: rx_d.tc, attr: rx_d.attr};

  logic [CNT_W-1:0]       pl_push_n, pl_pop_n;
  logic [LANES-1:0][31:0] pl_head;

  assign pl_push_n = cq_take && rx_beat_q[1] && rx_d.req_type == REQ_MEM_WRITE ?
                     CNT_W'(1) + CNT_W'(m_axis_cq_tkeep[1]) : '0;

  pcie_dw_fifo #(
      .DEPTH(MPS_DWS),
      .IN   (2),
      .OUT  (LANES)
  ) u_payload (
      .clk, .rst_n,
      .push_n   (pl_push_n),
      .push_data(m_axis_cq_tdata),
      .pop_n    (pl_pop_n),
      .head     (pl_head),
      .count    (pl_count)
  );

  // ---- Accesses: the first request that has one to make makes it ----

  /* verilator lint_off UNUSEDSIGNAL */
  target_t     it;
  /* verilator lint_on UNUSEDSIGNAL */
  logic [10:0] inext, ilen, ipart_end;
  logic [3:0]  ilane;
  logic [OFF_W-1:2] ioff;
  logic        ivalid, iwants, ifire, ifree;
  open_t       open_all_q, writes_q;

  // The failure of the read being gathered, if any (see the gatherer).
  logic        g_err_q;
  slot_t       g_slot_q;
  logic [10:0] g_from_q;

  assign ivalid    = skip_q != count_q;
  assign it        = t_q[iss];
  assign inext     = next_q[iss];
  assign ioff      = it.off + (OFF_W-2)'(inext);
  assign ilane     = 4'(ioff & (OFF_W-2)'(LANES - 1));
  assign ilen      = it.bar2 ? part_dws(it.first, inext, it.dws, 11'(BURST_DWS)) : 11'd1;
  assign ipart_end = g_from_q + part_dws(it.first, g_from_q, it.dws, mps);
  assign iwants    = inext < it.dws && !done_q[iss] &&
                     !(g_err_q && g_slot_q == iss && inext >= ipart_end);

  // Each port's address, and the write data, wait to be taken.
  logic             aw0_q, ar0_q, aw2_q, ar2_q, w_q;
  logic [BAR0_W+2:0] addr0_q;
  logic [BAR2_W-1:0] addr2_q;
  logic [7:0]       len2_q;

  assign ifree = !(it.bar2 ? (it.write ? aw2_q : ar2_q) : (it.write ? aw0_q : ar0_q)) &&
                 !(it.write && w_q);
  assign ifire = ivalid && iwants && ifree && open_all_q != open_t'(ACCESSES) &&
                 (it.write || writes_q == '0);

  assign m_axil_awvalid = aw0_q;
  assign m_axil_arvalid = ar0_q;
  assign m_axil_awaddr  = addr0_q;
  assign m_axil_araddr  = addr0_q;
  assign m_axi_awvalid  = aw2_q;
  assign m_axi_arvalid  = ar2_q;
  assign m_axi_awaddr   = addr2_q;
  assign m_axi_araddr   = addr2_q;
  assign m_axi_awlen    = len2_q;
  assign m_axi_arlen    = len2_q;

  // A write's data, from the payload FIFO: DW w_dw_q of its request, to
  // lanes from w_lane_q on.
  logic        w_bar2_q;
  logic [10:0] w_dw_q, w_left_q, w_dws_q;
  logic [3:0]  w_lane_q, w_first_be_q, w_last_be_q;
  logic [4:0]  w_n;
  logic        w_take;

  function automatic logic [3:0] w_be(input logic [10:0] dw);
    return dw == '0 ? w_first_be_q : dw == w_dws_q - 11'd1 ? w_last_be_q : 4'hf;
  endfunction

  assign w_n = w_bar2_q ? 5'(min_dws(11'(LANES) - 11'(w_lane_q), w_left_q)) : 5'd1;

  always_comb begin
    m_axi_wdata = '0;
    m_axi_wstrb = '0;
    for (int j = 0; j < LANES; j++) begin
      if (j >= int'(w_lane_q) && 5'(j) < 5'(w_lane_q) + w_n) begin
        m_axi_wdata[32*j +: 32] = pl_head[j - int'(w_lane_q)];
        m_axi_wstrb[4*j +: 4]   = w_be(w_dw_q + 11'(j) - 11'(w_lane_q));
      end
    end
  end

  assign m_axil_wvalid = w_q && !w_bar2_q;
  assign m_axil_wdata  = pl_head[0];
  assign m_axil_wstrb  = w_be(w_dw_q);
  assign m_axi_wvalid  = w_q && w_bar2_q;
  assign m_axi_wlast   = 11'(w_n) == w_left_q;
  assign w_take        = w_bar2_q ? m_axi_wvalid && m_axi_wready : m_axil_wvalid && m_axil_wready;
  assign pl_pop_n      = w_take ? CNT_W'(w_n) : '0;

  // Accesses made and not answered, in order: their request, port, and
  // for a read its DWs and first lane.
  typedef struct packed {
    slot_t       slot;
    logic        write;
    logic        bar2;
    logic [10:0] dws;
    logic [3:0]  lane;
  } access_t;

  access_t a_q[ACCESSES];
  logic [$clog2(ACCESSES)-1:0] a_rd_q, a_wr_q;
  access_t ah;
  assign ah = a_q[a_rd_q];

  // ---- Responses, in access order; a read's data is gathered into the
  // completion of DWs g_from_q on, of which it has g_cnt_q ----

  logic [10:0] g_cnt_q, g_left_q;
  logic [3:0]  g_lane_q;
  logic        g_first_q;

  /* verilator lint_off UNUSEDSIGNAL */
  target_t     gt;
  /* verilator lint_on UNUSEDSIGNAL */
  logic        g_valid, g_rvalid, g_last, g_drop, g_fire, g_beat_done, g_part_done, g_err;
  logic        a_done;
  logic [10:0] g_left, g_beat, g_part, g_take;
  logic [3:0]  g_lane;
  logic [LANES-1:0][31:0] g_data;
  logic        b_take;

  assign gt       = t_q[ah.slot];
  assign g_valid  = open_all_q != '0 && !ah.write;
  assign g_rvalid = ah.bar2 ? m_axi_rvalid : m_axil_rvalid;
  assign g_last   = ah.bar2 ? m_axi_rlast : 1'b1;
  assign g_data   = ah.bar2 ? m_axi_rdata : (DATA_W)'(m_axil_rdata);
  assign g_lane   = g_first_q ? ah.lane : g_lane_q;
  assign g_left   = g_first_q ? ah.dws : g_left_q;
  assign g_beat   = min_dws((ah.bar2 ? 11'(LANES) : 11'd1) - 11'(g_lane), g_left);
  assign g_drop   = done_q[ah.slot];
  assign g_part   = part_dws(gt.first, g_from_q, gt.dws, mps) - g_cnt_q;
  assign g_take   = g_drop ? g_beat : min_dws(g_beat, g_part);
  assign g_err    = g_err_q || (ah.bar2 ? m_axi_rresp[1] : m_axil_rresp[1]);

  // A completion's descriptor, and how many of the FIFO's DWs it takes.
  typedef struct packed {
    cc_desc_t    desc;
    logic [10:0] dws;
  } job_t;

  logic [CNT_W-1:0] cpl_count, cpl_push_n, cpl_pop_n;
  logic [1:0][31:0] cpl_head;
  jobs_t            jobs_q;

  assign g_fire      = g_valid && g_rvalid &&
                       (g_drop || (11'(cpl_count) + g_take <= 11'(MPS_DWS) &&
                                   jobs_q != jobs_t'(CPL_JOBS)));
  assign g_beat_done = g_take == g_beat;
  assign g_part_done = g_fire && !g_drop && g_take == g_part;
  assign m_axil_rready = g_fire && !ah.bar2 && g_beat_done;
  assign m_axi_rready  = g_fire && ah.bar2 && g_beat_done;

  assign m_axil_bready = open_all_q != '0 && ah.write && !ah.bar2;
  assign m_axi_bready  = open_all_q != '0 && ah.write && ah.bar2;
  assign b_take = ah.bar2 ? m_axi_bvalid && m_axi_bready : m_axil_bvalid && m_axil_bready;
  assign a_done = b_take || (g_fire && g_beat_done && g_last);

  logic [LANES-1:0][31:0] g_push;
  always_comb begin
    g_push = '0;
    for (int j = 0; j < LANES; j++) begin
      if (j + int'(g_lane) < LANES) g_push[j] = g_data[j + int'(g_lane)];
    end
  end
  assign cpl_push_n = g_fire && !g_drop ? CNT_W'(g_take) : '0;

  pcie_dw_fifo #(
      .DEPTH(MPS_DWS),
      .IN   (LANES),
      .OUT  (2)
  ) u_cpl (
      .clk, .rst_n,
      .push_n   (cpl_push_n),
      .push_data(g_push),
      .pop_n    (cpl_pop_n),
      .head     (cpl_head),
      .count    (cpl_count)
  );

  // Spec Table 2-38 "Calculating Byte Count from Length and Byte Enables"
  logic [12:0] g_bytes;
  job_t        g_job;
  assign g_bytes = gt.dws == 11'd1 ? 13'(be_byte_count(gt.first_be)) :
                   {gt.dws, 2'b00} - 13'(be_first_byte(gt.first_be)) -
                   13'(2'd3 - be_last_byte(gt.last_be));
  always_comb begin
    g_job                   = '0;
    g_job.dws               = g_cnt_q + g_take;
    g_job.desc.lower_addr   = g_from_q == '0 ? {gt.first[4:0], be_first_byte(gt.first_be)} : '0;
    g_job.desc.byte_count   = g_from_q == '0 ? g_bytes :
                              g_bytes + 13'(be_first_byte(gt.first_be)) - {g_from_q, 2'b00};
    g_job.desc.dword_count  = g_err ? '0 : g_job.dws;
    g_job.desc.status       = g_err ? CPL_CA : CPL_SC;
    g_job.desc.requester_id = gt.requester;
    g_job.desc.tag          = gt.tag;
    g_job.desc.completer_id = 16'(gt.fn);
    g_job.desc.tc           = gt.tc;
    g_job.desc.attr         = gt.attr;
  end

  // ---- CC: each completion, then its data, or for a Completer Abort its
  // data dropped ----

  job_t j_q[CPL_JOBS];
  logic [$clog2(CPL_JOBS)-1:0] j_rd_q, j_wr_q;
  job_t jh;
  logic [10:0] cc_beat_q;
  logic [11:0] cc_n, cc_dw;
  logic        cc_ca, cc_take;

  assign jh    = j_q[j_rd_q];
  assign cc_ca = jh.desc.status != CPL_SC;
  assign cc_n  = 12'd3 + (cc_ca ? 12'd0 : 12'(jh.dws));
  assign cc_dw = {cc_beat_q, 1'b0};

  // Beat 1 takes data DW 0 in its upper lane, each later one two.
  function automatic logic [31:0] cc_lane(input logic [11:0] dw);
    return dw < 12'd3 ? jh.desc[32*dw[1:0] +: 32] : cpl_head[dw[0] && cc_dw != 12'd2];
  endfunction

  assign s_axis_cc_tvalid = jobs_q != '0;
  assign s_axis_cc_tdata  = {cc_lane(cc_dw + 12'd1), cc_lane(cc_dw)};
  assign s_axis_cc_tkeep  = {cc_dw + 12'd1 < cc_n, 1'b1};
  assign s_axis_cc_tlast  = cc_dw + 12'd2 >= cc_n;
  assign s_axis_cc_tuser  = '0;
  assign cc_take          = s_axis_cc_tvalid && s_axis_cc_tready;
  assign cpl_pop_n        = !cc_take ? '0 :
                            cc_ca ? (s_axis_cc_tlast ? CNT_W'(jh.dws) : '0) :
                            CNT_W'(cc_dw >= 12'd4) + CNT_W'(cc_dw >= 12'd2 && s_axis_cc_tkeep[1]);

  // ---- Requests leave once each access they made is answered ----

  logic retire;
  assign retire = count_q != '0 && open_q[head_q] == '0 &&
                  (done_q[head_q] || (t_q[head_q].write && next_q[head_q] == t_q[head_q].dws));

  assign busy = count_q != '0 || jobs_q != '0 || rx_beat_q != '0 || inv_valid;

  always_ff @(posedge clk) begin
    if (cq_take) begin
      if (rx_beat_q == 2'd0) begin
        {rx_q[1], rx_q[0]}            <= m_axis_cq_tdata;
        {rx_last_be_q, rx_first_be_q} <= m_axis_cq_tuser[7:0];
      end
      if (rx_beat_q == 2'd1) {rx_q[3], rx_q[2]} <= m_axis_cq_tdata;
      if (rx_beat_q == 2'd2) rx_pl_q <= m_axis_cq_tdata;
    end
    if (push_target) begin
      t_q[tail]    <= t_new;
      next_q[tail] <= '0;
    end
    if (ifire) begin
      a_q[a_wr_q] <= '{slot: iss, write: it.write, bar2: it.bar2, dws: ilen,
                       lane: it.bar2 ? ilane : 4'd0};
      if (it.bar2) begin
        addr2_q <= BAR2_W'({ioff, 2'b00});
        len2_q  <= 8'((11'(ilane) + ilen - 11'd1) / 11'(LANES));
      end else begin
        addr0_q <= {it.fn, BAR0_W'({ioff, 2'b00})};
      end
      if (it.write) begin
        w_bar2_q     <= it.bar2;
        w_dw_q       <= inext;
        w_left_q     <= ilen;
        w_lane_q     <= it.bar2 ? ilane : 4'd0;
        w_dws_q      <= it.dws;
        w_first_be_q <= it.first_be;
        w_last_be_q  <= it.last_be;
      end
    end
    if (w_take) begin
      w_dw_q   <= w_dw_q + 11'(w_n);
      w_left_q <= w_left_q - 11'(w_n);
      w_lane_q <= '0;
    end
    if (g_part_done) j_q[j_wr_q] <= g_job;

    if (!rst_n) begin
      rx_beat_q  <= '0;
      count_q    <= '0;
      head_q     <= '0;
      skip_q     <= '0;
      open_all_q <= '0;
      writes_q   <= '0;
      a_rd_q     <= '0;
      a_wr_q     <= '0;
      {aw0_q, ar0_q, aw2_q, ar2_q, w_q} <= '0;
      g_first_q  <= 1'b1;
      g_cnt_q    <= '0;
      g_from_q   <= '0;
      g_err_q    <= 1'b0;
      jobs_q     <= '0;
      j_rd_q     <= '0;
      j_wr_q     <= '0;
      cc_beat_q  <= '0;
      inv_valid  <= 1'b0;
      for (int i = 0; i < CQ_DEPTH; i++) open_q[i] <= '0;
    end else begin
      if (cq_take) rx_beat_q <= m_axis_cq_tlast ? 2'd0 : rx_beat_q + {1'b0, rx_beat_q != 2'd3};

      inv_valid <= cq_end && rx_m.req_type == REQ_MSG_ATS &&
                   rx_m.msg_code == MSG_INVALIDATE_REQUEST;
      inv_fn    <= fn_t'(rx_m.header[15:8]);
      inv_ta    <= rx_m.requester_id;
      inv_itag  <= rx_m.tag[4:0];
      inv_range <= {bswap32(rx_pl[31:0]), bswap32(rx_pl[63:32])};

      if (push_target) done_q[tail] <= 1'b0;
      count_q <= count_q + (SLOT_W+1)'(push_target) - (SLOT_W+1)'(retire);
      skip_q  <= skip_q + (SLOT_W+1)'(ivalid && !iwants) - (SLOT_W+1)'(retire);
      if (retire) head_q <= head_q + 1'b1;

      if (m_axil_awvalid && m_axil_awready) aw0_q <= 1'b0;
      if (m_axil_arvalid && m_axil_arready) ar0_q <= 1'b0;
      if (m_axi_awvalid && m_axi_awready) aw2_q <= 1'b0;
      if (m_axi_arvalid && m_axi_arready) ar2_q <= 1'b0;
      if (w_take && (!w_bar2_q || m_axi_wlast)) w_q <= 1'b0;
      if (ifire) begin
        next_q[iss] <= inext + ilen;
        a_wr_q <= a_wr_q + 1'b1;
        if (it.write) begin
          w_q <= 1'b1;
          if (it.bar2) aw2_q <= 1'b1;
          else aw0_q <= 1'b1;
        end else if (it.bar2) begin
          ar2_q <= 1'b1;
        end else begin
          ar0_q <= 1'b1;
        end
      end

      if (a_done) a_rd_q <= a_rd_q + 1'b1;
      open_all_q <= open_all_q + open_t'(ifire) - open_t'(a_done);
      writes_q   <= writes_q + open_t'(ifire && it.write) - open_t'(b_take);
      for (int s = 0; s < CQ_DEPTH; s++) begin
        open_q[s] <= open_q[s] + open_t'(ifire && iss == slot_t'(s)) -
                     open_t'(a_done && ah.slot == slot_t'(s));
      end

      if (g_fire) begin
        g_first_q <= g_beat_done && g_last;
        g_lane_q  <= g_beat_done ? 4'd0 : g_lane + 4'(g_take);
        g_left_q  <= g_left - g_take;
        if (!g_drop) begin
          g_slot_q <= ah.slot;
          if (g_part_done) begin
            g_cnt_q <= '0;
            g_err_q <= 1'b0;
            if (g_err || g_from_q + g_job.dws == gt.dws) begin
              done_q[ah.slot] <= 1'b1;
              g_from_q <= '0;
            end else begin
              g_from_q <= g_from_q + g_job.dws;
            end
          end else begin
            g_cnt_q <= g_cnt_q + g_take;
            g_err_q <= g_err;
          end
        end
      end

      if (g_part_done) j_wr_q <= j_wr_q + 1'b1;
      if (cc_take && s_axis_cc_tlast) j_rd_q <= j_rd_q + 1'b1;
      jobs_q <= jobs_q + jobs_t'(g_part_done) - jobs_t'(cc_take && s_axis_cc_tlast);
      if (cc_take) cc_beat_q <= s_axis_cc_tlast ? '0 : cc_beat_q + 11'd1;
    end
  end

endmodule
