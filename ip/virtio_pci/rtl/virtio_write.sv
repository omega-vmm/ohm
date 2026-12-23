// Writes: of chains' writable parts, one operation after another, and of the
// used rings' (virtio_used), which go out in the order they are taken, so
// that a used element follows the bytes it is for. An operation's bytes come
// on ws_*, packed from the low byte, a beat at a time, the last partial, and
// all are taken, even those of an operation that fails. ws_end is its end.
//
// WRITES bursts may be unanswered. As each used index is, published says so.
module virtio_write
  import virtio_pkg::*;
#(
    parameter int NF,
    parameter int NQ,
    parameter int QSIZE,
    parameter int WRITES,
    parameter int DATA_W,
    localparam int N  = NF * NQ,
    localparam int QW = N > 1 ? $clog2(N) : 1,
    localparam int FW = NF > 1 ? $clog2(NF) : 1,
    localparam int CW = $clog2(QSIZE)
) (
    input  logic                clk,
    input  logic                rst_n,
    input  logic [NF-1:0]       up,

    input  logic                store_we,
    input  logic [QW+CW-1:0]    store_addr,
    input  desc_t               store_desc,

    input  logic                op_valid,
    output logic                op_ready,
    input  op_t                 op,
    input  logic                ws_valid,
    output logic                ws_ready,
    input  logic [DATA_W-1:0]   ws_data,
    output logic                ws_end,
    output logic                ws_err,
    output logic [15:0]         ws_queue,

    // A used ring's write, of a beat; index is the used index.
    input  logic                used_valid,
    input  logic                used_none,  // not used_valid
    output logic                used_ready,
    input  logic [QW-1:0]       used_queue,
    input  logic                used_index,
    input  logic [63:2]         used_addr,
    input  logic [DATA_W-1:0]   used_data,
    input  logic [DATA_W/8-1:0] used_strb,

    output logic                aw_valid,
    input  logic                aw_ready,
    output logic [63:0]         aw_addr,
    output logic [7:0]          aw_len,
    output pcie_pkg::fn_t       aw_fn,
    output logic                w_valid,
    input  logic                w_ready,
    output logic [DATA_W-1:0]   w_data,
    output logic [DATA_W/8-1:0] w_strb,
    output logic                w_last,
    input  logic                b_valid,

    input  logic                hold,  // no fin after the cycle after
    output logic                fin,
    output ref_t                fin_at,
    output logic [31:0]         fin_used,

    output logic [N-1:0]        published,
    // A burst begun and ended, for the functions' counts, and a used index
    // written, or dropped with its function.
    output logic [NF-1:0]       began,
    output logic [NF-1:0]       ended,
    output logic [NF-1:0]       index_out,
    output logic                busy
);

  localparam int B  = DATA_W / 8;
  localparam int LB = $clog2(B);
  localparam logic [DATA_W-1:0] ONES = '1;

  typedef logic [LB-1:0] lane_t;
  typedef logic [LB:0]   count_t;

  // What goes out on W, burst by burst, a used ring's data apart.
  typedef struct packed {
    logic        used;
    lane_t       lane;
    logic [13:0] upto;  // lane, and the burst's bytes
    logic        one;   // which are of a beat, or it is no operation's
    logic        last;
    logic        nil;
    logic        err;
    logic [31:0] rest;
    ref_t        at;
    logic        fin;
    logic [31:0] value;
  } put_t;

  // An unanswered burst.
  typedef struct packed {
    logic [QW-1:0] qid;
    logic          index;
  } wait_t;

  function automatic logic [FW-1:0] fn(input logic [QW-1:0] q);
    return FW'(int'(q) / NQ);
  endfunction

  logic   seg_valid, seg_ready;
  burst_t seg;

  virtio_seg #(
      .NF   (NF),
      .NQ   (NQ),
      .QSIZE(QSIZE),
      .WRITE(1'b1)
  ) u_seg (
      .clk, .rst_n, .up,
      .store_we, .store_addr, .store_desc,
      .op_valid, .op_ready, .op,
      .burst_valid(seg_valid),
      .burst_ready(seg_ready),
      .burst      (seg)
  );

  // The next burst: a used ring's before an operation's, dropped if its
  // function is down.
  logic        puts_full, waits_full, data_full, room, free, used_up_q, push, req;
  logic [13:0] upto, reach;
  put_t        put_in, put;
  logic        put_v, put_pop, puts_some, waits_some;
  wait_t       wait_in, waiting;
  logic [QW-1:0] seg_queue;

  assign seg_queue  = seg.at.qid[QW-1:0];
  assign room       = !puts_full && !waits_full && !data_full && free;
  assign free       = !aw_valid || aw_ready;
  assign used_ready = room || !used_up_q;
  assign seg_ready  = room && used_none;
  assign push       = room && (used_valid ? used_up_q : seg_valid);
  assign req        = push && (used_valid || !seg.nil);
  assign upto       = 14'(seg.addr[LB-1:0]) + 14'(seg.len);
  assign reach      = upto - 14'd1;

  assign wait_in = '{qid: used_valid ? used_queue : seg_queue, index: used_valid && used_index};

  always_comb begin
    put_in = '{
        used:  1'b0,
        lane:  seg.addr[LB-1:0],
        upto:  upto,
        one:   seg.nil || upto <= 14'(B),
        last:  seg.last,
        nil:   seg.nil,
        err:   seg.err,
        rest:  seg.nil ? seg.rest : '0,
        at:    seg.at,
        fin:   seg.fin,
        value: seg.used
    };
    if (used_valid) begin
      put_in      = '0;
      put_in.used = 1'b1;
      put_in.one  = 1'b1;
    end
  end

  // used_queue is there a cycle before used_valid at the least.
  always_ff @(posedge clk) begin
    used_up_q <= up[fn(used_queue)];
    if (!rst_n) begin
      aw_valid <= 1'b0;
    end else begin
      if (aw_ready) aw_valid <= 1'b0;
      if (req) begin
        aw_valid <= 1'b1;
        aw_addr  <= used_valid ? {used_addr, 2'd0} : {seg.addr[63:2], 2'd0};
        aw_len   <= used_valid ? '0 : 8'(reach >> LB);
        aw_fn    <= 3'(fn(wait_in.qid));
      end
    end
  end

  virtio_fifo #(
      .W    ($bits(put_t)),
      .DEPTH(WRITES)
  ) u_puts (
      .clk, .rst_n,
      .push (push),
      .wdata(put_in),
      .full (puts_full),
      .some (puts_some),
      .valid(put_v),
      .head (put),
      .pop  (put_pop)
  );

  virtio_fifo #(
      .W    ($bits(wait_t)),
      .DEPTH(WRITES),
      .FAST (1'b1)
  ) u_waits (
      .clk, .rst_n,
      .push (req),
      .wdata(wait_in),
      .full (waits_full),
      .some (waits_some),
      /* verilator lint_off PINCONNECTEMPTY */
      .valid(),
      /* verilator lint_on PINCONNECTEMPTY */
      .head (waiting),
      .pop  (b_valid)
  );

  logic                data_v, data_pop;
  logic [DATA_W-1:0]   data;
  logic [DATA_W/8-1:0] strb;

  virtio_fifo #(
      .W    (DATA_W + B),
      .DEPTH(4)
  ) u_data (
      .clk, .rst_n,
      .push (push && used_valid),
      .wdata({used_strb, used_data}),
      .full (data_full),
      /* verilator lint_off PINCONNECTEMPTY */
      .some (),
      /* verilator lint_on PINCONNECTEMPTY */
      .valid(data_v),
      .head ({strb, data}),
      .pop  (data_pop)
  );

  always_comb begin
    published = '0;
    if (b_valid && waiting.index) published[waiting.qid] = 1'b1;
    began     = NF'(req) << fn(wait_in.qid);
    ended     = NF'(b_valid) << fn(waiting.qid);
    index_out = NF'(used_valid && used_ready && used_index) << fn(used_queue);
  end

  // The next beat to go out: n bytes from lane, of its burst's up to rest from
  // the beat's first.
  typedef struct packed {
    logic        used;
    lane_t       lane;
    count_t      upto;
    count_t      n;
    lane_t       n_1;   // one less
    logic        last;  // of its burst
    logic        op_last;
    logic        nil;
    logic        err;
    logic [31:0] rest;
    ref_t        at;
    logic        fin;
    logic [31:0] value;
  } beat_t;

  logic        first_q, few, few_q, last, plan, p_v_q, p_go, n_v_q;
  logic [13:0] rest_q, rest;
  lane_t       lane;
  count_t      ends;
  beat_t       p_q, planned, n_q;
  (* keep *) logic p_used_q;  // p_q.used, for the data

  // Planned while there is room for one more after p_q, n_q, so that nothing
  // waits on whether p_q goes.
  assign plan    = put_v && !n_v_q;
  assign lane    = first_q ? put.lane : '0;
  assign rest    = first_q ? put.upto : rest_q;
  assign few     = first_q ? put.one : few_q;
  assign last    = few;
  assign ends    = few ? count_t'(rest) : count_t'(B);
  assign put_pop = plan && last;

  assign planned = '{
      used:    put.used,
      lane:    lane,
      upto:    ends,
      n:       ends - count_t'(lane),
      n_1:     lane_t'(ends - count_t'(lane) - count_t'(1)),
      last:    last,
      op_last: last && put.last,
      nil:     put.nil,
      err:     put.err,
      rest:    put.rest,
      at:      put.at,
      fin:     put.fin,
      value:   put.value
  };

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      p_v_q   <= 1'b0;
      n_v_q   <= 1'b0;
      first_q <= 1'b1;
    end else begin
      if (!p_v_q || p_go) begin
        p_v_q <= n_v_q || plan;
        n_v_q <= 1'b0;
      end else if (plan) begin
        n_v_q <= 1'b1;
      end
      if (plan) begin
        first_q <= last;
        rest_q  <= rest - 14'(B);
        few_q   <= rest <= 14'(2 * B);
      end
    end
    if (!p_v_q || p_go) begin
      p_q      <= n_v_q ? n_q : planned;
      p_used_q <= n_v_q ? n_q.used : planned.used;
    end
    if (!n_v_q) n_q <= planned;
  end

  // The stream: up to four of its beats, the oldest from byte pos_q.
  logic [DATA_W-1:0] buf_q[4], src;
  logic [1:0]        rd_q, wr_q, next;
  logic [2:0]        held_q;
  lane_t             pos_q;
  count_t            span;
  logic              over, whole;  // past the oldest beat, or to its end
  logic [1:0]        let_go;

  assign next     = rd_q + 2'd1;
  assign ws_ready = held_q != 3'd4;

  // The beat's bytes, gathered into x_q, then turned to be from its lane.
  logic              x_v_q, x_last_q, out_free, x_free, may, beat, enough;
  logic [DATA_W-1:0] x_data_q, x_turned;
  logic [B-1:0]      x_strb_q;
  lane_t             x_turn_q;

  always_comb begin
    x_turned = x_data_q;
    for (int i = 0; i < LB; i++)
      if (x_turn_q[i]) x_turned = x_turned << (8 << i) | x_turned >> (DATA_W - (8 << i));
  end

  assign out_free = !w_valid || w_ready;
  assign x_free   = !x_v_q || out_free;
  assign span     = count_t'(pos_q) + p_q.n;
  assign over     = 1'((count_t'(pos_q) + count_t'(p_q.n_1)) >> LB);
  assign whole    = span[LB];
  assign enough   = held_q >= 3'd2 || (held_q == 3'd1 && !over);
  assign src      = buf_q[rd_q] & ONES << {pos_q, 3'b0} | buf_q[next] & ~(ONES << {pos_q, 3'b0});
  assign may      = !hold || !p_q.fin;
  assign beat     = p_v_q && !p_q.nil && may && x_free && (p_q.used ? data_v : enough);

  // A failed operation's bytes not written are passed over, from the beat
  // that has the first of them, once they are counted: a beat every other
  // cycle, as none_q and final_q follow skipped_q.
  logic        skip, skip_end, skipping_q, known_q, none_q, final_q, counts_q;
  lane_t       held_from_q;
  logic [31:0] skipped_q;

  assign skip     = p_v_q && p_q.nil && may && known_q && (none_q || held_q != '0);
  assign skip_end = skip && final_q;

  assign data_pop = beat && p_q.used;
  assign p_go     = beat || skip_end;

  always_comb begin
    let_go = '0;
    if (beat && !p_q.used) begin
      if (p_q.op_last) let_go = over ? 2'd2 : 2'd1;
      else let_go = 2'(whole);
    end else if (skip) begin
      let_go = 2'(!none_q);
    end
  end

  always_ff @(posedge clk) begin
    if (ws_valid && ws_ready) buf_q[wr_q] <= ws_data;
    if (x_free) begin
      x_data_q <= p_used_q ? data : src;
      x_turn_q <= p_q.used ? '0 : p_q.lane - pos_q;
      x_strb_q <= p_used_q ? strb : {B{1'b1}} << p_q.lane & ~({B{1'b1}} << p_q.upto);
      x_last_q <= p_q.last;
    end
    if (out_free) begin
      w_data <= x_turned;
      w_strb <= x_strb_q;
      w_last <= x_last_q;
    end
    ws_err   <= p_q.err;
    ws_queue <= p_q.at.qid;
    fin_at   <= p_q.at;
    fin_used <= p_q.err ? '0 : p_q.value;
    if (!rst_n) begin
      rd_q       <= '0;
      wr_q       <= '0;
      held_q     <= '0;
      pos_q      <= '0;
      skipping_q <= 1'b0;
      counts_q   <= 1'b0;
      known_q    <= 1'b0;
      x_v_q      <= 1'b0;
      w_valid    <= 1'b0;
      ws_end     <= 1'b0;
      fin        <= 1'b0;
    end else begin
      if (x_free) x_v_q <= beat;
      if (out_free) w_valid <= x_v_q;
      ws_end <= p_go && p_q.op_last;
      fin    <= p_go && p_q.op_last && p_q.fin;
      if (beat && !p_q.used) pos_q <= p_q.op_last ? '0 : span[LB-1:0];
      if (skip) pos_q <= '0;
      counts_q    <= p_v_q && p_q.nil && !skip_end;
      held_from_q <= pos_q;
      skipping_q  <= counts_q && !skip_end;
      known_q    <= skipping_q && !skip;
      none_q     <= skipped_q == '0;
      final_q    <= skipped_q <= 32'(B);
      skipped_q  <= !skipping_q ? p_q.rest + 32'(held_from_q) : skip ? skipped_q - 32'(B) : skipped_q;
      if (ws_valid && ws_ready) wr_q <= wr_q + 2'd1;
      rd_q   <= rd_q + let_go;
      held_q <= held_q + 3'(ws_valid && ws_ready) - 3'(let_go);
    end
  end

  assign busy = !op_ready || puts_some || waits_some || p_v_q || x_v_q || ws_end || w_valid || aw_valid || used_valid;

endmodule
