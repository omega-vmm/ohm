// The engine's operations (virtio_vq) shared by two devices, each with queues
// of its own: a's taken before b's, and each write's beats from the one whose
// operation it is.
module virtio_share
  import virtio_pkg::*;
#(
    parameter int DATA_W
) (
    input  logic              clk,
    input  logic              rst_n,

    input  logic              a_r_op_valid,
    output logic              a_r_op_ready,
    input  op_t               a_r_op,
    input  logic              a_w_op_valid,
    output logic              a_w_op_ready,
    input  op_t               a_w_op,
    input  logic              a_ws_valid,
    output logic              a_ws_ready,
    input  logic [DATA_W-1:0] a_ws_data,

    input  logic              b_r_op_valid,
    output logic              b_r_op_ready,
    input  op_t               b_r_op,
    input  logic              b_w_op_valid,
    output logic              b_w_op_ready,
    input  op_t               b_w_op,
    input  logic              b_ws_valid,
    output logic              b_ws_ready,
    input  logic [DATA_W-1:0] b_ws_data,

    output logic              r_op_valid,
    input  logic              r_op_ready,
    output op_t               r_op,
    output logic              w_op_valid,
    input  logic              w_op_ready,
    output op_t               w_op,
    output logic              ws_valid,
    input  logic              ws_ready,
    output logic [DATA_W-1:0] ws_data
);

  localparam int B     = DATA_W / 8;
  localparam int DEPTH = 4;

  // The writes whose beats are to come, oldest first; one of none goes from
  // the head at once.
  typedef struct packed {
    logic        b;
    logic [31:0] len;
  } from_t;

  logic                       push, pop, room, last, load, from_v_q, from_b_q;
  from_t                      next;
  (* keep *) logic            from_d_q;  // from_b_q, for the data
  logic [31:0]                last_q;  // the last beat's number
  logic [$clog2(DEPTH+1)-1:0] count;
  logic [31:0]                sent_q;

  assign r_op_valid   = a_r_op_valid || b_r_op_valid;
  assign r_op         = a_r_op_valid ? a_r_op : b_r_op;
  assign a_r_op_ready = r_op_ready;
  assign b_r_op_ready = r_op_ready && !a_r_op_valid;

  assign room         = count != ($clog2(DEPTH+1))'(DEPTH);
  assign w_op_valid   = room && (a_w_op_valid || b_w_op_valid);
  assign w_op         = a_w_op_valid ? a_w_op : b_w_op;
  assign a_w_op_ready = room && w_op_ready;
  assign b_w_op_ready = room && w_op_ready && !a_w_op_valid;
  assign push         = w_op_valid && w_op_ready;

  fifo #(
      .T    (from_t),
      .DEPTH(DEPTH)
  ) u_from (
      .clk,
      .rst_n,
      .push,
      .wdata('{b: !a_w_op_valid, len: w_op.len}),
      .pop  (load),
      .head (next),
      .count
  );

  assign load       = count != '0 && (!from_v_q || pop);
  assign ws_valid   = from_v_q && (from_b_q ? b_ws_valid : a_ws_valid);
  assign ws_data    = from_d_q ? b_ws_data : a_ws_data;
  assign a_ws_ready = from_v_q && !from_b_q && ws_ready;
  assign b_ws_ready = from_v_q && from_b_q && ws_ready;
  assign last       = sent_q == last_q;
  assign pop        = ws_valid && ws_ready && last;

  always_ff @(posedge clk) begin
    if (load) begin
      from_b_q <= next.b;
      from_d_q <= next.b;
      last_q   <= (next.len - 32'd1) >> $clog2(B);
    end
    if (!rst_n) from_v_q <= 1'b0;
    else if (load) from_v_q <= next.len != '0;
    else if (pop) from_v_q <= 1'b0;
    if (!rst_n) sent_q <= '0;
    else if (ws_valid && ws_ready) sent_q <= last ? '0 : sent_q + 32'd1;
  end

endmodule
