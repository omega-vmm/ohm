// The pages of gemm0's transfers: BASE's and one of A, B or C, or the
// program's.
//
// The carries of BASE and the program's page go through registers, so `ar` is
// right 12 cycles after `at_prog` changes. With no program they are those of
// BASE and 1, which a page of a matrix has or has not: that is a cycle late.
module pages (
    input  logic        clk,
    input  logic [51:0] base,
    input  logic [25:0] prog,
    input  logic        at_prog,
    input  logic        at_b,
    input  logic [1:0]  c_page,
    output logic [51:0] ar,
    output logic [51:0] aw
);

  // Bits 2:0 are added at once.
  logic ar_carry, aw_carry;
  assign {ar_carry, ar[2:0]} = 4'(base[2:0]) + 4'(at_prog ? prog[2:0] : {2'b0, at_b});
  assign {aw_carry, aw[2:0]} = 4'(base[2:0]) + 4'(3'(c_page) + 3'd2);

  // By 5 bits, each with the carry the last had a cycle ago.
  wire [51:3] add = {26'b0, prog[25:3] & {23{at_prog}}};
  logic low_q, ar_on_q;
  logic [51:3] carry;
  logic [10:0] carry_d, carry_q;
  always_ff @(posedge clk) carry_q <= carry_d;
  always_comb begin
    logic c;
    c = low_q;
    carry_d = '0;
    for (int i = 3; i < 52; i++) begin
      if (i % 5 == 0) begin
        carry_d[i/5] = c;
        c = carry_q[i/5];
      end
      carry[i] = c;
      c = base[i] & add[i] | c & (base[i] | add[i]);
    end
  end

  logic aw_on_q;
  always_ff @(posedge clk) begin
    low_q <= !at_prog || ar_carry;
    ar_on_q <= at_prog || ar_carry;
    aw_on_q <= aw_carry;
  end
  assign ar[51:3] = base[51:3] ^ add ^ (carry & {49{ar_on_q}});
  assign aw[51:3] = base[51:3] ^ (carry & {49{aw_on_q}});
endmodule
