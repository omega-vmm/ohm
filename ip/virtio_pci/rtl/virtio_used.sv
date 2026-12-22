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
    input  logic [15:0]         q_size[N],
    input  logic [63:2]         q_device[N],

    input  logic                r_fin,
    input  ref_t                r_fin_at,
    input  logic [31:0]         r_fin_used,
    input  logic                w_fin,
    input  ref_t                w_fin_at,
    input  logic [31:0]         w_fin_used,

    output logic [N-1:0]        freed,

    output logic                used_valid,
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

  typedef enum logic [2:0] {U_PICK, U_READ, U_ID, U_LEN, U_NEXT, U_FLUSH, U_INDEX} state_t;

  function automatic int fn(input logic [QW-1:0] q);
    return int'(q) / NQ;
  endfunction

  // The chains done, one put away a cycle. The read mover's wait for the
  // write mover's: neither ends two in a row.
  logic                     r_v_q, put;
  ref_t                     r_at_q, at;
  logic [31:0]              r_used_q;
  logic [N-1:0][CHAINS-1:0] done_q;
  logic [QW-1:0]            at_q;
  logic [SW-1:0]            at_slot;

  assign put     = w_fin || r_v_q;
  assign at      = w_fin ? w_fin_at : r_at_q;
  assign at_q    = at.qid[QW-1:0];
  assign at_slot = at.slot[SW-1:0];
  assign ended   = NF'(put) << fn(at_q);

  // The queue whose turn it is.
  state_t        state_q;
  logic [QW-1:0] q_q;
  logic [15:0]   used_q[N], used, size;
  logic [N-1:0]  due, ready, turn;
  logic [$clog2(HOLD+1)-1:0] hold_q[N];
  logic [NF-1:0] fn_ready, fn_turn;
  logic [SW-1:0] slot;
  done_t         done;

  for (genvar f = 0; f < NF; f++) begin : g_turn
    assign fn_ready[f] = ready[f*NQ+:NQ] != '0;

    rr_arb #(
        .N(NQ)
    ) u_queues (
        .clk,
        .rst_n,
        .req  (ready[f*NQ+:NQ] & {NQ{fn_turn[f]}}),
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
    assign due[q]   = on[q] && done_q[q][used_q[q][SW-1:0]];
    assign ready[q] = due[q] && hold_q[q] == '0;
    assign freed[q] = state_q == U_READ && q_q == QW'(q);
  end

  assign used = used_q[q_q];
  assign slot = used[SW-1:0];
  assign size = q_size[q_q];

  sdpram #(
      .WORDS((1 << QW) * CHAINS),
      .W    ($bits(done_t))
  ) u_done (
      .clk,
      .we   (put),
      .waddr({at_q, at_slot}),
      .wdata({at.head, w_fin ? w_fin_used : r_used_q}),
      .re   (state_q == U_READ),
      .raddr({q_q, slot}),
      .rdata(done)
  );

  // The write being made up, of the beat line_q; the DW to go in it next.
  logic                       any_q, same;
  logic [63:LB]               line_q;
  logic [DATA_W-1:0]          data_q;
  logic [B-1:0]               strb_q;
  logic [63:2]                dw_q;
  logic [31:0]                dw;
  logic [$clog2(BATCH+1)-1:0] n_q;
  state_t                     back_q;

  assign same = !any_q || dw_q[63:LB] == line_q;
  assign dw   = state_q == U_ID ? {16'd0, done.head} :
                state_q == U_LEN ? done.len : {used, 16'd0};

  assign used_valid = state_q == U_FLUSH;
  assign used_queue = q_q;
  assign used_index = back_q == U_PICK;
  assign used_addr  = {line_q, (LB-2)'(0)};
  assign used_data  = data_q;
  assign used_strb  = strb_q;

  assign busy = put || state_q != U_PICK || due != '0;

  always_comb begin
    began = '0;
    for (int q = 0; q < N; q++) if (turn[q]) began[q/NQ] = 1'b1;
  end

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q <= U_PICK;
      r_v_q   <= 1'b0;
      done_q  <= '0;
      for (int q = 0; q < N; q++) begin
        used_q[q] <= '0;
        hold_q[q] <= '0;
      end
    end else begin
      if (r_fin) begin
        r_v_q    <= 1'b1;
        r_at_q   <= r_fin_at;
        r_used_q <= r_fin_used;
      end else if (!w_fin) begin
        r_v_q <= 1'b0;
      end
      if (put) done_q[at_q][at_slot] <= 1'b1;
      for (int q = 0; q < N; q++) if (hold_q[q] != '0) hold_q[q] <= hold_q[q] - 1'b1;

      case (state_q)
        U_PICK: begin
          any_q <= 1'b0;
          n_q   <= '0;
          for (int q = 0; q < N; q++) begin
            if (turn[q]) begin
              q_q     <= QW'(q);
              hold_q[q] <= ($clog2(HOLD+1))'(HOLD);
              state_q <= U_READ;
            end
          end
        end

        U_READ: begin
          done_q[q_q][slot] <= 1'b0;
          n_q               <= n_q + 1'b1;
          dw_q              <= q_device[q_q] + 62'd1 + {45'd0, used & (size - 16'd1), 1'b0};
          state_q           <= U_ID;
        end

        U_ID, U_LEN, U_INDEX: begin
          if (same) begin
            any_q  <= 1'b1;
            line_q <= dw_q[63:LB];
            data_q[{dw_q[LB-1:2], 5'd0}+:32] <= dw;
            strb_q <= (any_q ? strb_q : '0) |
                      B'(state_q == U_INDEX ? 4'b1100 : 4'b1111) << {dw_q[LB-1:2], 2'd0};
            dw_q   <= dw_q + 62'd1;
            case (state_q)
              U_ID:  state_q <= U_LEN;
              U_LEN: begin
                used_q[q_q] <= used + 16'd1;
                state_q     <= U_NEXT;
              end
              default: begin
                back_q  <= U_PICK;
                state_q <= U_FLUSH;
              end
            endcase
          end else begin
            back_q  <= state_q;
            state_q <= U_FLUSH;
          end
        end

        U_NEXT: begin
          if (due[q_q] && n_q != ($clog2(BATCH+1))'(BATCH)) begin
            state_q <= U_READ;
          end else begin
            back_q  <= U_INDEX;
            state_q <= U_FLUSH;
            dw_q    <= q_device[q_q];
          end
        end

        default: begin  // U_FLUSH
          any_q <= 1'b0;
          if (used_ready) state_q <= back_q;
        end
      endcase

      for (int q = 0; q < N; q++) begin
        if (!on[q]) begin
          used_q[q] <= '0;
          done_q[q] <= '0;
          hold_q[q] <= '0;
        end
      end
    end
  end

  logic unused;
  assign unused = ^{at.qid, at.slot, at.wfirst, at.has_w};

`ifndef SYNTHESIS
  always_ff @(posedge clk) begin
    if (rst_n) begin
      assert (!r_fin || !r_v_q || !w_fin) else $error("a chain's end lost");
      assert (!put || !on[at_q] || !done_q[at_q][at_slot]) else $error("a chain ended twice");
    end
  end
`endif

endmodule
