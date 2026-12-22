// The used rings. A chain done, on fin of either mover, waits its queue's
// turn and those before it in the queue; then the queue's chains done one
// after another, up to BATCH of them, have their used elements written, a
// write to each beat of the ring they are in, and then the used index after
// them all. So chains are used in the order they were made available.
//
// A batch is at least two writes, so a queue has none for HOLD cycles after
// its last: one chain done alone is used at once, and those of a busy queue
// together.
module virtio_used
  import virtio_pkg::*;
#(
    parameter int NF,
    parameter int NQ,
    parameter int CHAINS,
    parameter int DATA_W,
    localparam int N  = NF * NQ,
    localparam int QW = N > 1 ? $clog2(N) : 1,
    localparam int SW = $clog2(CHAINS)
) (
    input  logic                clk,
    input  logic                rst_n,

    input  logic [N-1:0]        on,
    input  logic [15:0]         q_mask[N],  // its size, less one
    input  logic [63:2]         q_device[N],

    input  logic                r_fin,
    input  ref_t                r_fin_at,
    input  logic [31:0]         r_fin_used,
    input  logic                w_fin,
    input  ref_t                w_fin_at,
    input  logic [31:0]         w_fin_used,
    output logic                w_hold,  // no w_fin after the cycle after

    output logic [N-1:0]        freed,

    output logic                used_valid,
    output logic                used_none,  // not used_valid
    input  logic                used_ready,
    output logic [QW-1:0]       used_queue,
    output logic                used_index,
    output logic [63:2]         used_addr,
    output logic [DATA_W-1:0]   used_data,
    output logic [DATA_W/8-1:0] used_strb,

    // A chain put away, a batch begun, for the functions' counts.
    output logic [NF-1:0]       ended,
    output logic [NF-1:0]       began,
    output logic                busy
);

  localparam int B     = DATA_W / 8;
  localparam int LB    = $clog2(B);
  localparam int BATCH = 16;
  localparam int HOLD  = 128;

  typedef struct packed {
    logic [15:0] head;
    logic [31:0] len;
  } done_t;

  typedef enum logic [2:0] {U_PICK, U_LOAD, U_ADD, U_READ, U_WORD, U_NEXT, U_FLUSH} state_t;

  // The word to write next: a chain's head, its bytes, or the used index.
  typedef struct packed {
    logic id;
    logic len;
    logic index;
  } word_t;

  function automatic int fn(input logic [QW-1:0] q);
    return int'(q) / NQ;
  endfunction

  // The chains done, one put away a cycle. The read mover's wait for the
  // write mover's, which is held while two do: so there are never five.
  typedef struct packed {
    ref_t        at;
    logic [31:0] used;
  } end_t;

  logic                     put_q;
  ref_t                     at;
  logic [31:0]              put_used_q;
  end_t                     r_end;
  logic [2:0]               r_ends;
  logic [N-1:0][CHAINS-1:0] done_q;
  logic [QW-1:0]            at_q;
  logic [SW-1:0]            at_slot;

  fifo #(
      .T    (end_t),
      .DEPTH(4)
  ) u_ends (
      .clk,
      .rst_n,
      .push (r_fin),
      .wdata({r_fin_at, r_fin_used}),
      .pop  (r_ends != '0 && !w_fin),
      .head (r_end),
      .count(r_ends)
  );

  assign w_hold  = r_ends >= 3'd2;

  always_ff @(posedge clk) begin
    put_q      <= rst_n && (w_fin || r_ends != '0);
    at         <= w_fin ? w_fin_at : r_end.at;
    put_used_q <= w_fin ? w_fin_used : r_end.used;
  end

  assign at_q    = at.qid[QW-1:0];
  assign at_slot = at.slot[SW-1:0];
  assign ended   = NF'(put_q) << fn(at_q);

  // The queue whose turn it is.
  state_t        state_q;
  logic [QW-1:0] q_q;
  logic [15:0]   used_q[N];
  logic [N-1:0]  due, ready_q, turn, turn_q, off_q;
  // Its next used index, and its ring.
  logic [15:0]   used, mask_q, place;
  logic [63:2]   ring_q;
  logic [63:0]   element;
  logic [$clog2(HOLD+1)-1:0] hold_q[N];
  logic [NF-1:0] fn_ready, fn_turn;
  logic [SW-1:0] slot;
  done_t         done;

  for (genvar f = 0; f < NF; f++) begin : g_turn
    assign fn_ready[f] = ready_q[f*NQ+:NQ] != '0;

    rr_arb #(
        .N(NQ)
    ) u_queues (
        .clk,
        .rst_n,
        .req  (ready_q[f*NQ+:NQ] & {NQ{fn_turn[f]}}),
        .grant(turn[f*NQ+:NQ])
    );
  end

  rr_arb #(
      .N(NF)
  ) u_fns (
      .clk,
      .rst_n,
      .req  (fn_ready & {NF{state_q == U_PICK}}),
      .grant(fn_turn)
  );

  for (genvar q = 0; q < N; q++) begin : g_q
    assign due[q]   = !off_q[q] && done_q[q][used_q[q][SW-1:0]];

    always_ff @(posedge clk) begin
      if (!rst_n) begin
        ready_q[q] <= 1'b0;
        freed[q]   <= 1'b0;
      end else begin
        ready_q[q] <= due[q] && hold_q[q] == '0;
        freed[q]   <= state_q == U_READ && turn_q[q];
      end
    end
  end

  assign slot  = used[SW-1:0];
  assign place = used & mask_q;

  // A cycle behind used: U_ADD waits for a batch's first, U_NEXT for others.
  virtio_plus u_element (
      .clk,
      .a  ({2'd0, ring_q}),
      .b  ({15'd0, place, 1'b1}),
      .sum(element)
  );

  sdpram #(
      .WORDS((1 << QW) * CHAINS),
      .W    ($bits(done_t))
  ) u_done (
      .clk,
      .we   (put_q),
      .waddr({at_q, at_slot}),
      .wdata({at.head, put_used_q}),
      .re   (state_q == U_READ),
      .raddr({q_q, slot}),
      .rdata(done)
  );

  // The write being made up, of the beat line_q; the DW to go in it next,
  // which split_q says is not of that beat, and carry_q that it is of the one
  // after dw_q's. A batch's elements follow one another but where the ring
  // begins again.
  logic                       more_q;  // due[q_q], a cycle late
  logic                       any_q, split_q, carry_q, same;
  logic [63:LB]               line_q;
  logic [DATA_W-1:0]          data_q;
  logic [B-1:0]               strb_q;
  logic [63:2]                dw_q;
  logic [31:0]                dw;
  logic [$clog2(BATCH+1)-1:0] n_q;
  word_t                      word_q;
  logic [63:0]                line_1;  // the beat after dw_q's, a cycle behind it

  virtio_inc u_line (
      .clk,
      .v  (64'(dw_q[63:LB])),
      .sum(line_1)
  );

  assign same = !any_q || !split_q;
  assign dw   = {32{word_q.id}} & {16'd0, done.head} | {32{word_q.len}} & done.len |
                {32{word_q.index}} & {used, 16'd0};

  assign used_queue = q_q;
  assign used_addr  = {line_q, (LB-2)'(0)};
  assign used_data  = data_q;
  assign used_strb  = strb_q;

  assign busy = put_q || r_ends != '0 || state_q != U_PICK || due != '0 || freed != '0;

  always_comb begin
    began = '0;
    for (int q = 0; q < N; q++) if (turn[q]) began[q/NQ] = 1'b1;
  end

  always_ff @(posedge clk) begin
    off_q  <= ~on;
    more_q <= due[q_q];
    if (!rst_n) begin
      state_q <= U_PICK;
      used_valid <= 1'b0;
      used_none  <= 1'b1;
      done_q  <= '0;
      for (int q = 0; q < N; q++) begin
        used_q[q] <= '0;
        hold_q[q] <= '0;
      end
    end else begin
      if (put_q) done_q[at_q][at_slot] <= 1'b1;
      for (int q = 0; q < N; q++) if (hold_q[q] != '0) hold_q[q] <= hold_q[q] - 1'b1;

      case (state_q)
        U_PICK: begin
          any_q  <= 1'b0;
          used_index <= 1'b0;
          n_q    <= '0;
          turn_q <= turn;
          for (int q = 0; q < N; q++) begin
            if (turn[q]) begin
              q_q     <= QW'(q);
              hold_q[q] <= ($clog2(HOLD+1))'(HOLD);
              state_q <= U_LOAD;
            end
          end
        end

        U_LOAD: begin
          used    <= used_q[q_q];
          mask_q  <= q_mask[q_q];
          ring_q  <= q_device[q_q];
          state_q <= U_ADD;
        end

        U_ADD: state_q <= U_READ;

        U_READ: begin
          done_q[q_q][slot] <= 1'b0;
          n_q               <= n_q + 1'b1;
          for (int q = 0; q < N; q++) if (turn_q[q]) used_q[q] <= used + 16'd1;
          dw_q              <= element[61:0];
          carry_q           <= 1'b0;
          if (place == '0) split_q <= 1'b1;
          word_q            <= '{id: 1'b1, default: 1'b0};
          state_q           <= U_WORD;
        end

        U_WORD: begin
          if (same) begin
            any_q  <= 1'b1;
            line_q <= dw_q[63:LB];
            data_q[{dw_q[LB-1:2], 5'd0}+:32] <= dw;
            strb_q <= (any_q ? strb_q : '0) |
                      B'(word_q.index ? 4'b1100 : 4'b1111) << {dw_q[LB-1:2], 2'd0};
            dw_q[LB-1:2] <= dw_q[LB-1:2] + 1'b1;
            split_q      <= dw_q[LB-1:2] == '1;
            carry_q      <= dw_q[LB-1:2] == '1;
            if (word_q.id) begin
              word_q <= '{len: 1'b1, default: 1'b0};
            end else if (word_q.len) begin
              used    <= used + 16'd1;
              state_q <= U_NEXT;
            end else begin
              used_index <= 1'b1;
              state_q    <= U_FLUSH;
              used_valid <= 1'b1;
              used_none  <= 1'b0;
            end
          end else begin
            state_q        <= U_FLUSH;
            used_valid     <= 1'b1;
            used_none      <= 1'b0;
            if (carry_q) dw_q[63:LB] <= line_1[63-LB:0];
            carry_q        <= 1'b0;
          end
        end

        U_NEXT: begin
          if (more_q && n_q != ($clog2(BATCH+1))'(BATCH)) begin
            state_q <= U_READ;
          end else begin
            word_q     <= '{index: 1'b1, default: 1'b0};
            state_q    <= U_FLUSH;
            used_valid <= 1'b1;
            used_none  <= 1'b0;
            carry_q    <= 1'b0;
            dw_q       <= ring_q;
          end
        end

        default: begin  // U_FLUSH
          any_q <= 1'b0;
          if (used_ready) begin
            state_q    <= used_index ? U_PICK : U_WORD;
            used_valid <= 1'b0;
            used_none  <= 1'b1;
          end
        end
      endcase

      for (int q = 0; q < N; q++) begin
        if (off_q[q]) begin
          used_q[q] <= '0;
          done_q[q] <= '0;
          hold_q[q] <= '0;
        end
      end
    end
  end

  logic unused;
  assign unused = ^{element[63:62], line_1[63:64-LB], at.qid, at.slot, at.wfirst, at.has_w};

`ifndef SYNTHESIS
  always_ff @(posedge clk) begin
    if (rst_n) begin
      assert (!put_q || !on[at_q] || !done_q[at_q][at_slot]) else $error("a chain ended twice");
    end
  end
`endif

endmodule
