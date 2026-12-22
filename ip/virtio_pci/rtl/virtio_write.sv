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
    logic [12:0] len;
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
  logic        puts_full, waits_full, data_full, room, free, used_up, push, req;
  logic [13:0] reach;
  put_t        put_in, put;
  logic        put_v, put_pop, puts_some, waits_some;
  wait_t       wait_in, waiting;
  logic [QW-1:0] seg_queue;

  assign seg_queue  = seg.at.qid[QW-1:0];
  assign used_up    = up[fn(used_queue)];
  assign room       = !puts_full && !waits_full && !data_full && free;
  assign free       = !aw_valid || aw_ready;
  assign used_ready = room || !used_up;
  assign seg_ready  = room && !used_valid;
  assign push       = room && (used_valid ? used_up : seg_valid);
  assign req        = push && (used_valid || !seg.nil);
  assign reach      = 14'(seg.addr[LB-1:0]) + 14'(seg.len) - 14'd1;

  assign wait_in = '{qid: used_valid ? used_queue : seg_queue, index: used_valid && used_index};

  always_comb begin
    put_in = '{
        used:  1'b0,
        lane:  seg.addr[LB-1:0],
        len:   seg.len,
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
    end
  end

  always_ff @(posedge clk) begin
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
      .DEPTH(WRITES)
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

  // The stream: up to four of its beats, the oldest from byte pos_q.
  logic [DATA_W-1:0] buf_q[4], src;
  logic [1:0]        rd_q, wr_q, next;
  logic [2:0]        held_q;
  lane_t             pos_q;
  count_t            span;
  logic [1:0]        let_go;

  assign next     = rd_q + 2'd1;
  assign ws_ready = held_q != 3'd4;

  // The beat going out: of rest bytes of its burst, n from lane.
  logic        out_free, beat, skip, first_q, enough;
  logic [12:0] rest_q, rest;
  logic [31:0] skipped_q;
  lane_t       lane;
  count_t      n;

  assign out_free = !w_valid || w_ready;
  assign lane     = first_q ? put.lane : '0;
  assign rest     = first_q ? put.len : rest_q;
  assign n        = rest < 13'(B - int'(lane)) ? count_t'(rest) : count_t'(B - int'(lane));
  assign span     = count_t'(pos_q) + n;
  assign enough   = held_q >= 3'd2 || (held_q == 3'd1 && span <= count_t'(B));
  assign src      = buf_q[rd_q] & ONES << {pos_q, 3'b0} | buf_q[next] & ~(ONES << {pos_q, 3'b0});
  assign beat     = put_v && !put.nil && out_free && (put.used ? data_v : enough);

  // A failed operation's bytes not written are passed over, from the beat
  // that has the first of them.
  logic        skip_end;
  logic [31:0] skip_left;

  assign skip_left = first_q ? put.rest + 32'(pos_q) : skipped_q;
  assign skip      = put_v && put.nil && (skip_left == '0 || held_q != '0);
  assign skip_end  = skip && skip_left <= 32'(B);

  assign data_pop = beat && put.used;
  assign put_pop  = (beat && (put.used || rest == 13'(n))) || skip_end;

  always_comb begin
    let_go = '0;
    if (beat && !put.used) begin
      if (put.last && rest == 13'(n)) let_go = span > count_t'(B) ? 2'd2 : 2'd1;
      else let_go = 2'(span >= count_t'(B));
    end else if (skip) begin
      let_go = 2'(skip_left != '0);
    end
  end

  assign ws_end   = put_pop && put.last;
  assign ws_err   = put.err;
  assign ws_queue = put.at.qid;
  assign fin      = ws_end && put.fin;
  assign fin_at   = put.at;
  assign fin_used = put.err ? '0 : put.value;

  always_ff @(posedge clk) begin
    if (ws_valid && ws_ready) buf_q[wr_q] <= ws_data;
    if (!rst_n) begin
      rd_q    <= '0;
      wr_q    <= '0;
      held_q  <= '0;
      pos_q   <= '0;
      first_q <= 1'b1;
      w_valid <= 1'b0;
    end else begin
      if (w_ready) w_valid <= 1'b0;
      if (beat) begin
        w_valid <= 1'b1;
        if (put.used) begin
          w_data <= data;
          w_strb <= strb;
          w_last <= 1'b1;
        end else begin
          w_data <= src << {lane - pos_q, 3'b0} | src >> DATA_W - 8 * int'(lane_t'(lane - pos_q));
          w_strb <= {B{1'b1}} << lane & ~({B{1'b1}} << (count_t'(lane) + n));
          w_last <= rest == 13'(n);
          rest_q <= rest - 13'(n);
          pos_q  <= put_pop && put.last ? '0 : span[LB-1:0];
        end
      end
      if (skip) begin
        skipped_q <= skip_left - 32'(B);
        pos_q     <= '0;
      end
      if (beat || skip) first_q <= put_pop;
      if (ws_valid && ws_ready) wr_q <= wr_q + 2'd1;
      rd_q   <= rd_q + let_go;
      held_q <= held_q + 3'(ws_valid && ws_ready) - 3'(let_go);
    end
  end

  assign busy = !op_ready || puts_some || waits_some || w_valid || aw_valid || used_valid;

endmodule
