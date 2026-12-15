module counter (
    input  logic       clk,
    input  logic       rst_n,
    input  logic       en,
    input  logic       finish,
    output logic [7:0] count,
    output logic [7:0] step
);

  initial if (!$value$plusargs("step=%d", step)) step = 8'd1;

  always_ff @(posedge clk) begin
    if (!rst_n) count <= '0;
    else if (en) count <= count + step;
    if (finish) $finish;
  end

endmodule
