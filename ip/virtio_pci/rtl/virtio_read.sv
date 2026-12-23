// Reads of chains' readable parts, one operation after another, their bursts
// up to READS under way and answered in order. Each operation's bytes come
// out on rs_*, packed from the low byte, a beat at a time, the last partial;
// rs_end, with its last beat or alone if it has none, ends it, with rs_err if
// a read failed or it ran past the part, when beats may be missing. rs_* has
// no ready: an operation is given once there is room for it.
//
// A beat takes three cycles through: held with what there is to do with it,
// rotated to follow the operation's bytes so far, then merged with them.
module virtio_read
  import virtio_pkg::*;
#(
    parameter int NF,
    parameter int NQ,
    parameter int QSIZE,
    parameter int READS,
    parameter int DATA_W,
    localparam int N  = NF * NQ,
    localparam int QW = N > 1 ? $clog2(N) : 1,
    localparam int CW = $clog2(QSIZE)
) (
    input  logic              clk,
    input  logic              rst_n,
    input  logic [NF-1:0]     up,

    input  logic              store_we,
    input  logic [QW+CW-1:0]  store_addr,
    input  desc_t             store_desc,

    input  logic              op_valid,
    output logic              op_ready,
    input  op_t               op,

    output logic              ar_valid,
    input  logic              ar_ready,
    output logic [63:0]       ar_addr,
    output logic [7:0]        ar_len,
    output pcie_pkg::fn_t     ar_fn,
    input  logic              r_valid,
    output logic              r_ready,
    input  logic [DATA_W-1:0] r_data,
    input  logic              r_err,
    input  logic              r_last,

    output logic              rs_valid,
    output logic [DATA_W-1:0] rs_data,
    output logic              rs_end,
    output logic              rs_err,
    output logic [15:0]       rs_queue,

    // The end of a chain, and its used length.
    output logic              fin,
    output ref_t              fin_at,
    output logic [31:0]       fin_used,

    output logic              busy
);

  localparam int B  = DATA_W / 8;
  localparam int LB = $clog2(B);
  localparam logic [DATA_W-1:0] ONES = '1;

  typedef logic [LB-1:0] lane_t;
  typedef logic [LB:0]   count_t;

  // What a burst's beats are for: its bytes from lane of the first to before
  // upto, of it and those after.
  typedef struct packed {
    lane_t       lane;
    logic [13:0] upto;
    logic        one;  // there are none after
    logic        last;
    logic        nil;
    logic        err;
    ref_t        at;
    logic        fin;
    logic [31:0] used;
  } get_t;

  logic   seg_valid, seg_ready;
  /* verilator lint_off UNUSEDSIGNAL */
  burst_t seg;  // without rest
  /* verilator lint_on UNUSEDSIGNAL */

  virtio_seg #(
      .NF   (NF),
      .NQ   (NQ),
      .QSIZE(QSIZE),
      .WRITE(1'b0)
  ) u_seg (
      .clk, .rst_n, .up,
      .store_we, .store_addr, .store_desc,
      .op_valid, .op_ready, .op,
      .burst_valid(seg_valid),
      .burst_ready(seg_ready),
      .burst      (seg)
  );

  logic        full, some, get_v, pop;
  get_t        get;
  logic [13:0] upto, reach;

  assign upto      = 14'(seg.addr[LB-1:0]) + 14'(seg.len);
  assign reach     = upto - 14'd1;
  assign ar_valid  = seg_valid && !seg.nil && !full;
  assign ar_addr   = {seg.addr[63:2], 2'd0};
  assign ar_len    = 8'(reach >> LB);
  assign ar_fn     = 3'(int'(seg.at.qid[QW-1:0]) / NQ);
  assign seg_ready = !full && (seg.nil || ar_ready);

  virtio_fifo #(
      .W    ($bits(get_t)),
      .DEPTH(READS)
  ) u_gets (
      .clk,
      .rst_n,
      .push (seg_valid && seg_ready),
      .wdata({seg.addr[LB-1:0], upto, upto <= 14'(B), seg.last, seg.nil, seg.err, seg.at, seg.fin, seg.used}),
      .full (full),
      .some (some),
      .valid(get_v),
      .head (get),
      .pop  (pop)
  );

  // The beat coming in: n bytes from lane, of its burst's up to rest from the
  // beat's first, after have_q of the operation's waiting.
  typedef struct packed {
    lane_t       have;
    count_t      n;
    logic        last;
    logic        err;
    ref_t        at;
    logic        fin;
    logic [31:0] used;
  } beat_t;

  logic              take, nil, flush_q, open_q, a_v_q, b_v_q, err_q, first_q, fin_q, few, few_q;
  logic [13:0]       rest_q, rest;
  lane_t             have_q, lane, a_rot_q;
  count_t            n;
  beat_t             a, a_q, b_q;
  logic [DATA_W-1:0] a_data_q, a_turned, b_data_q, acc_q, low, merged;
  count_t            total;

  assign nil     = get_v && get.nil && open_q;
  assign r_ready = get_v && !get.nil && open_q;
  assign take    = r_valid && r_ready;
  assign pop     = nil || (take && r_last);
  assign lane    = first_q ? get.lane : '0;
  assign rest    = first_q ? get.upto : rest_q;
  assign few     = first_q ? get.one : few_q;
  assign n       = nil ? '0 : (few ? count_t'(rest) : count_t'(B)) - count_t'(lane);
  assign a = '{
      have: have_q,
      n:    n,
      last: get.last && (nil || r_last),
      err:  err_q || (nil ? get.err : r_err),
      at:   get.at,
      fin:  get.fin,
      used: get.used
  };

  // a_data_q, its bytes a_rot_q higher, around.
  always_comb begin
    a_turned = a_data_q;
    for (int i = 0; i < LB; i++)
      if (a_rot_q[i]) a_turned = a_turned << (8 << i) | a_turned >> (DATA_W - (8 << i));
  end

  assign total  = count_t'(b_q.have) + b_q.n;
  assign low    = ~(ONES << {b_q.have, 3'b0});
  assign merged = acc_q & low | b_data_q & ~low;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      a_v_q    <= 1'b0;
      b_v_q    <= 1'b0;
      flush_q  <= 1'b0;
      open_q   <= 1'b1;
      have_q   <= '0;
      err_q    <= 1'b0;
      first_q  <= 1'b1;
      rs_valid <= 1'b0;
      rs_end   <= 1'b0;
      fin      <= 1'b0;
    end else begin
      rs_valid <= 1'b0;
      rs_end   <= 1'b0;
      fin      <= 1'b0;
      if (flush_q) begin
        flush_q  <= 1'b0;
        open_q   <= 1'b1;  // as !flush_q, for what comes in
        rs_valid <= 1'b1;
        rs_data  <= acc_q;
        rs_end   <= 1'b1;
        fin      <= fin_q;
      end else begin
        a_v_q <= take || nil;
        b_v_q <= a_v_q;
        if (take || nil) begin
          a_q      <= a;
          a_data_q <= r_data;
          a_rot_q  <= have_q - lane;
          rest_q   <= rest - 14'(B);
          few_q    <= rest <= 14'(2 * B);
          first_q  <= pop;
          have_q   <= a.last ? '0 : have_q + n[LB-1:0];
          err_q    <= !a.last && a.err;
        end
        if (a_v_q) begin
          b_q      <= a_q;
          b_data_q <= a_turned;
        end
        if (b_v_q) begin
          acc_q    <= total >= count_t'(B) ? b_data_q : merged;
          rs_valid <= total >= count_t'(B) || (b_q.last && total != '0);
          rs_data  <= merged;
          rs_err   <= b_q.err;
          rs_queue <= b_q.at.qid;
          fin_at   <= b_q.at;
          fin_used <= b_q.err ? '0 : b_q.used;
          fin_q    <= b_q.fin;
          if (b_q.last) begin
            flush_q <= total > count_t'(B);
            open_q  <= total <= count_t'(B);
            rs_end  <= total <= count_t'(B);
            fin     <= total <= count_t'(B) && b_q.fin;
          end
        end
      end
    end
  end

  assign busy = !op_ready || some || a_v_q || b_v_q || flush_q || rs_end;

endmodule
