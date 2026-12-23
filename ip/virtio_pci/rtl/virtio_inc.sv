// One more than v, a cycle after it: in 16-bit pieces, each one more, then
// chosen by whether those below it were all ones.
module virtio_inc (
    input  logic        clk,
    input  logic [63:0] v,
    output logic [63:0] sum
);

  logic [63:16] v_q;
  logic [63:0]  more_q;
  logic [2:0]   ones_q;

  always_ff @(posedge clk) begin
    v_q <= v[63:16];
    for (int i = 0; i < 4; i++) more_q[16*i+:16] <= v[16*i+:16] + 16'd1;
    for (int i = 0; i < 3; i++) ones_q[i] <= v[16*i+:16] == '1;
  end

  assign sum = {ones_q == '1 ? more_q[63:48] : v_q[63:48],
                ones_q[1:0] == '1 ? more_q[47:32] : v_q[47:32],
                ones_q[0] ? more_q[31:16] : v_q[31:16],
                more_q[15:0]};

endmodule
