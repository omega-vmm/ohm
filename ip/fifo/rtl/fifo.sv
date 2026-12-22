// A FIFO of DEPTH entries of type T, a power of two of them, its head
// shown before it is popped: push puts wdata at the tail, and pop takes
// the head. count is how many it holds; neither push when full nor pop
// when empty.
module fifo #(
    parameter type T,
    parameter int  DEPTH,
    localparam int CNT_W = $clog2(DEPTH + 1)
) (
    input  logic             clk,
    input  logic             rst_n,
    input  logic             push,
    input  T                 wdata,
    input  logic             pop,
    output T                 head,
    output logic [CNT_W-1:0] count
);

  localparam int PTR_W = DEPTH > 1 ? $clog2(DEPTH) : 1;

  T                 mem_q[DEPTH];
  logic [PTR_W-1:0] rd_q, wr_q;

  assign head = mem_q[rd_q];

  always_ff @(posedge clk) begin
    if (push) mem_q[wr_q] <= wdata;
    if (!rst_n) begin
      rd_q  <= '0;
      wr_q  <= '0;
      count <= '0;
    end else begin
      if (push) wr_q <= wr_q + 1'b1;
      if (pop) rd_q <= rd_q + 1'b1;
      count <= count + CNT_W'(push) - CNT_W'(pop);
    end
  end

`ifndef SYNTHESIS
  always_ff @(posedge clk) begin
    if (rst_n) begin
      assert (!push || count != CNT_W'(DEPTH)) else $error("push to a full FIFO");
      assert (!pop || count != '0) else $error("pop of an empty FIFO");
    end
  end
`endif

endmodule
