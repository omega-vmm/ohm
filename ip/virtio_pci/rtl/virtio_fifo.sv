// A FIFO in RAM of DEPTH entries, a power of two, and one more at its head:
// push puts wdata at the tail, shown on head with valid two cycles later at
// the soonest, and pop takes the head. No push while full. some says it holds
// any, shown yet or not.
module virtio_fifo #(
    parameter int W,
    parameter int DEPTH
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
  logic        re;

  assign re   = wr_q != rd_q && (!valid || pop);
  assign some = wr_q != rd_q || valid;
  assign full = wr_q - rd_q == (AW+1)'(DEPTH);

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
      .rdata(head)
  );

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      wr_q  <= '0;
      rd_q  <= '0;
      valid <= 1'b0;
    end else begin
      wr_q <= wr_q + (AW+1)'(push);
      rd_q <= rd_q + (AW+1)'(re);
      if (re) valid <= 1'b1;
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
