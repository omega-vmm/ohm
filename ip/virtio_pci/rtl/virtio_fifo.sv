// A FIFO in RAM of DEPTH entries, a power of two, and two more out of it, the
// one at its head in a register: push puts wdata at the tail, shown on head
// with valid three cycles later at the soonest, and pop takes the head: one every
// other cycle, or if FAST every cycle. No push while full. some says it holds
// any, shown yet or not.
module virtio_fifo #(
    parameter int W,
    parameter int DEPTH,
    parameter bit FAST = 1'b0
) (
    input  logic         clk,
    input  logic         rst_n,
    input  logic         push,
    input  logic [W-1:0] wdata,
    output logic         full,
    output logic         some,
    output logic         valid,
    output logic [W-1:0] head,
    input  logic         pop
);

  localparam int AW = $clog2(DEPTH);

  logic [AW:0] wr_q, rd_q;
  logic        re, next_v_q, move;
  logic [W-1:0] next;

  assign move = next_v_q && (!valid || pop);
  assign re   = wr_q != rd_q && (!next_v_q || (FAST && move));
  assign some = wr_q != rd_q || next_v_q || valid;
  assign full = wr_q == (rd_q ^ (AW+1)'(DEPTH));

  sdpram #(
      .WORDS(DEPTH),
      .W    (W)
  ) u_ram (
      .clk,
      .we   (push),
      .waddr(wr_q[AW-1:0]),
      .wdata,
      .re,
      .raddr(rd_q[AW-1:0]),
      .rdata(next)
  );

  always_ff @(posedge clk) begin
    if (!valid || pop) head <= next;
    if (!rst_n) begin
      wr_q     <= '0;
      rd_q     <= '0;
      next_v_q <= 1'b0;
      valid    <= 1'b0;
    end else begin
      wr_q <= wr_q + (AW+1)'(push);
      rd_q <= rd_q + (AW+1)'(re);
      if (re) next_v_q <= 1'b1;
      else if (move) next_v_q <= 1'b0;
      if (move) valid <= 1'b1;
      else if (pop) valid <= 1'b0;
    end
  end

`ifndef SYNTHESIS
  always_ff @(posedge clk) begin
    if (rst_n) begin
      assert (!push || !full) else $error("push to a full FIFO");
      assert (!pop || valid) else $error("pop of an empty FIFO");
    end
  end
`endif

endmodule
