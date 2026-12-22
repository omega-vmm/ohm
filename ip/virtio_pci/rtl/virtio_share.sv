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

  // The writes whose beats are to come, oldest first.
  typedef struct packed {
    logic        b;
    logic [31:0] beats;
  } from_t;

  logic                       push, pop, room, last;
  from_t                      from;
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
  assign push         = w_op_valid && w_op_ready && w_op.len != '0;

  fifo #(
      .T    (from_t),
      .DEPTH(DEPTH)
  ) u_from (
      .clk,
      .rst_n,
      .push,
      .wdata('{b: !a_w_op_valid, beats: (w_op.len + 32'(B - 1)) >> $clog2(B)}),
      .pop,
      .head (from),
      .count
  );

  assign ws_valid   = count != '0 && (from.b ? b_ws_valid : a_ws_valid);
  assign ws_data    = from.b ? b_ws_data : a_ws_data;
  assign a_ws_ready = count != '0 && !from.b && ws_ready;
  assign b_ws_ready = count != '0 && from.b && ws_ready;
  assign last       = sent_q == from.beats - 32'd1;
  assign pop        = ws_valid && ws_ready && last;

  always_ff @(posedge clk) begin
    if (!rst_n) sent_q <= '0;
    else if (ws_valid && ws_ready) sent_q <= last ? '0 : sent_q + 32'd1;
  end

endmodule
