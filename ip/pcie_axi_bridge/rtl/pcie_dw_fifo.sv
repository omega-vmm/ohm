// A FIFO of DWs that takes up to IN of them a cycle, the first push_n of
// push_data, and shows the first OUT, of which it drops pop_n. It holds
// DEPTH, a power of two; count is how many.
module pcie_dw_fifo #(
    parameter int DEPTH = 512,
    parameter int IN    = 2,
    parameter int OUT   = 2,
    localparam int CNT_W = $clog2(DEPTH + 1)
) (
    input  logic                  clk,
    input  logic                  rst_n,
    input  logic [CNT_W-1:0]      push_n,
    input  logic [IN-1:0][31:0]   push_data,
    input  logic [CNT_W-1:0]      pop_n,
    output logic [OUT-1:0][31:0]  head,
    output logic [CNT_W-1:0]      count
);

  localparam int PTR_W = $clog2(DEPTH);

  logic [31:0]      mem_q[DEPTH];
  logic [PTR_W-1:0] rd_q, wr_q;

  for (genvar i = 0; i < OUT; i++) begin : g_head
    assign head[i] = mem_q[rd_q + PTR_W'(i)];
  end

  always_ff @(posedge clk) begin
    for (int i = 0; i < IN; i++) begin
      if (CNT_W'(i) < push_n) mem_q[wr_q + PTR_W'(i)] <= push_data[i];
    end
    if (!rst_n) begin
      rd_q  <= '0;
      wr_q  <= '0;
      count <= '0;
    end else begin
      rd_q  <= rd_q + PTR_W'(pop_n);
      wr_q  <= wr_q + PTR_W'(push_n);
      count <= count + push_n - pop_n;
    end
  end

endmodule
