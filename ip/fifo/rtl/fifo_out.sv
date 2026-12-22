// A FIFO whose head is a register, for what is too slow to read and use in a
// cycle: what is pushed is at the head two cycles later at the soonest. It
// holds DEPTH entries, and one more at its head; valid is that it has one
// there, and pop, only then, takes it.
module fifo_out #(
    parameter type T,
    parameter int  DEPTH
) (
    input  logic clk,
    input  logic rst_n,
    input  logic push,
    input  T     wdata,
    input  logic pop,
    output logic valid,
    output T     head
);

  T                             next;
  logic [$clog2(DEPTH + 1)-1:0] count;
  logic                         load;

  assign load = count != '0 && (!valid || pop);

  fifo #(
      .T    (T),
      .DEPTH(DEPTH)
  ) u_fifo (
      .clk, .rst_n, .push, .wdata,
      .pop (load),
      .head(next),
      .count
  );

  always_ff @(posedge clk) begin
    if (!rst_n) valid <= 1'b0;
    else if (load) valid <= 1'b1;
    else if (pop) valid <= 1'b0;
    if (load) head <= next;
  end

`ifndef SYNTHESIS
  always_ff @(posedge clk) begin
    if (rst_n) assert (!pop || valid) else $error("pop of a FIFO with no head");
  end
`endif

endmodule
