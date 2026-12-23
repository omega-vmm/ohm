// The sum of the products of `a` and `b`, LANES signed bytes of each a cycle,
// up to and with those that come with `last`. `sum` has each byte of it for
// the one cycle of that bit of `valid`, the lowest first. They are also set
// while `idle` and just after, for there to be no sum before the first.
// Without `b_valid` it adds 0.
module dot #(
    parameter int LANES,
    parameter int SUM
) (
    input  logic               clk,
    input  logic               idle,
    input  logic [8*LANES-1:0] a,
    input  logic [8*LANES-1:0] b,
    input  logic               b_valid,
    input  logic               last,
    output logic [SUM/8-1:0]   valid,
    output logic [SUM-1:0]     sum
);
  import tree_pkg::*;

  // The levels of the tree before each of its registers.
  localparam int CUT1 = 4;
  localparam int CUT2 = 8;
  localparam int CUT3 = 10;
  // `sum` is added by parts of so many bits, each a cycle after the one below.
  localparam int PART = 8;
  localparam int PARTS = SUM / PART;

  // Baugh and Wooley's: a partial product of one sign bit is inverted, so that
  // all of them are positive, for a constant that is the same each cycle and
  // cancels them if b is 0.
  localparam logic [SUM-1:0] BIAS = SUM'(LANES * (256 - 32768));

  logic [8*LANES-1:0] a_q, b_q;
  logic [6:0] last_q;
  logic [PARTS-1:0] keep_q;  // ~valid, apart, as it has a load
  assign valid = last_q[6-:PARTS];
  always_ff @(posedge clk) begin
    a_q <= a;
    b_q <= b & {8 * LANES{b_valid}};
    if (idle) last_q <= '1;
    else last_q <= {last_q[5:0], last};
    keep_q <= ~last_q[5-:PARTS];
  end

  logic [COLS-1:0][8*LANES-1:0] pp, cut1, cut1_q, cut2, cut2_q, cut3, cut3_q, unused;
  always_comb begin
    pp = '0;
    for (int l = 0; l < LANES; l++)
      for (int i = 0; i < 8; i++)
        for (int j = 0; j < 8; j++)
          // Column c's bits are of i from max(0, c - 7).
          pp[i+j][l*(i+j<8?i+j+1 : 15-i-j)+(i+j<8?i : 7-j)] =
              (a_q[8*l+i] & b_q[8*l+j]) ^ ((i == 7) != (j == 7));
  end

  tree #(.LANES(LANES), .FROM(0), .TO(CUT1)) u_tree1 (.in(pp), .out(cut1));
  tree #(.LANES(LANES), .FROM(CUT1), .TO(CUT2)) u_tree2 (.in(cut1_q), .out(cut2));
  tree #(.LANES(LANES), .FROM(CUT2), .TO(CUT3)) u_tree3 (.in(cut2_q), .out(cut3));
  always_ff @(posedge clk) begin
    cut1_q <= cut1;
    cut2_q <= cut2;
    cut3_q <= cut3;
  end

  // Three rows and the sum so far. The bias is where the third has nothing.
  logic [SUM-1:0] x, y, z;
  always_comb begin
    {x, y, z} = '0;
    for (int c = 0; c < COLS; c++) {z[c], y[c], x[c]} = cut3_q[c][2:0];
    z |= BIAS;
  end
  for (genvar c = 0; c < COLS; c++) begin : g_check
    if (height(LANES, CUT3, c) > (BIAS[c] ? 2 : 3)) begin : g_bad
      $error("the tree leaves too many bits in a column");
    end
  end

  // Two rows of them, and the carries of each part.
  logic [SUM:0] s1, c1;
  assign s1 = {1'b0, x ^ y ^ z};
  assign c1 = {x & y | z & (x | y), 1'b0};

  logic [PARTS:0] save, carry;
  assign save[0] = 1'b0;
  assign carry[0] = 1'b0;
  for (genvar p = 0; p < PARTS; p++) begin : g_part
    logic [PART-1:0] s[p+1], c[p+1];
    assign s[0] = s1[PART*p+:PART];
    assign c[0] = c1[PART*p+:PART];
    for (genvar d = 0; d < p; d++) begin : g_late
      always_ff @(posedge clk) begin
        s[d+1] <= s[d];
        c[d+1] <= c[d];
      end
    end

    logic [PART-1:0] was, s2, c2;
    assign was = sum[PART*p+:PART] & {PART{keep_q[p]}};
    assign s2 = s[p] ^ c[p] ^ was;
    assign c2 = s[p] & c[p] | was & (s[p] | c[p]);
    always_ff @(posedge clk) begin
      save[p+1] <= c2[PART-1];
      {carry[p+1], sum[PART*p+:PART]} <= (PART+1)'(s2) + (PART+1)'({c2[PART-2:0], save[p]}) +
          (PART+1)'(carry[p]);
    end
  end

  assign unused = cut3_q;
  logic unused_carry;
  assign unused_carry = ^{save[PARTS], carry[PARTS], s1[SUM], c1[SUM]};
endmodule
