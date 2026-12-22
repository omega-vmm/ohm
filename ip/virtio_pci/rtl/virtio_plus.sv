// The sum of an address and a number of 32 bits, in 16-bit pieces, each added
// up with a carry into it and without at once.
module virtio_plus
  import virtio_pkg::*;
(
    input  logic [63:0] a,
    input  logic [31:0] b,
    output logic [63:0] sum
);

  // Kept, or synthesis makes each pair one adder and the carry goes through.
  (* keep *) logic [16:0] low, high, high_1;
  logic [63:0] up;
  logic        carry;

  assign low    = {1'b0, a[15:0]} + {1'b0, b[15:0]};
  assign high   = {1'b0, a[31:16]} + {1'b0, b[31:16]};
  assign high_1 = {1'b0, a[31:16]} + {1'b0, b[31:16]} + 17'd1;
  assign up     = inc({32'd0, a[63:32]});
  assign carry  = low[16] ? high_1[16] : high[16];
  assign sum    = {carry ? up[31:0] : a[63:32], low[16] ? high_1[15:0] : high[15:0], low[15:0]};

  logic unused;
  assign unused = ^up[63:32];

endmodule
