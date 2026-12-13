module counter (
    input  logic       clk,
    input  logic       rst_n,
    input  logic       en,
    input  logic       finish,
    output logic [7:0] count
);

  always_ff @(posedge clk) begin
    if (!rst_n) count <= '0;
    else if (en) count <= count + 8'd1;
    if (finish) $finish;
  end

endmodule
