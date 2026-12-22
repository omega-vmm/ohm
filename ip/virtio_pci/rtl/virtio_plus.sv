// The sum of an address and a number of 32 bits, a cycle after them: in
// 16-bit pieces, each added up with a carry into it and without at once, then
// chosen from.
module virtio_plus
  import virtio_pkg::*;
(
    input  logic        clk,
    input  logic [63:0] a,
    input  logic [31:0] b,
    output logic [63:0] sum
);

  logic [16:0] low_q, high_q, high_1_q;
  logic [31:0] top_q, top_1_q;
  logic [63:0] up;
  logic        carry;

  assign up = inc({32'd0, a[63:32]});

  always_ff @(posedge clk) begin
    low_q    <= {1'b0, a[15:0]} + {1'b0, b[15:0]};
    high_q   <= {1'b0, a[31:16]} + {1'b0, b[31:16]};
    high_1_q <= {1'b0, a[31:16]} + {1'b0, b[31:16]} + 17'd1;
    top_q    <= a[63:32];
    top_1_q  <= up[31:0];
  end

  assign carry = low_q[16] ? high_1_q[16] : high_q[16];
  assign sum   = {carry ? top_1_q : top_q, low_q[16] ? high_1_q[15:0] : high_q[15:0], low_q[15:0]};

  logic unused;
  assign unused = ^up[63:32];

endmodule
