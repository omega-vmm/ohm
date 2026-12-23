// Levels FROM to TO of a tree of full adders that sums the partial products of
// LANES signed products of 8 bits by 8, by column: `in` has each column's bits
// at level FROM, and `out` those left of it at level TO. A tree of them all is
// less than one for each product, with less to hold where a register cuts it.
//
// Column c begins with those of the 8 x 8 bits of each product that are of
// weight 2**c. At each level a column's bits go by threes into adders, which
// leave one there and one in the next.
module tree #(
    parameter int LANES,
    parameter int FROM,
    parameter int TO
) (
    input  logic [tree_pkg::COLS-1:0][8*LANES-1:0] in,
    output logic [tree_pkg::COLS-1:0][8*LANES-1:0] out
);
  import tree_pkg::*;

  logic [COLS-1:0][8*LANES-1:0] bits[FROM:TO];
  assign bits[FROM] = in;
  assign out = bits[TO];

  for (genvar l = FROM; l < TO; l++) begin : g_level
    for (genvar c = 0; c < COLS; c++) begin : g_col
      localparam int H = height(LANES, l, c);
      localparam int ADD = H / 3;
      localparam int REST = H % 3;
      localparam int IN = c == 0 ? 0 : height(LANES, l, c - 1) / 3;
      // Those that wait go first at the next level, and carries last.
      for (genvar i = 0; i < 8 * LANES; i++) begin : g_bit
        if (i < REST) begin : g_rest
          assign bits[l+1][c][i] = bits[l][c][3*ADD+i];
        end else if (i < REST + ADD) begin : g_sum
          assign bits[l+1][c][i] = ^bits[l][c][3*(i-REST)+:3];
        end else if (i < REST + ADD + IN) begin : g_carry
          wire [2:0] x = bits[l][c-1][3*(i-REST-ADD)+:3];
          assign bits[l+1][c][i] = x[0] & x[1] | x[2] & (x[0] | x[1]);
        end else begin : g_none
          assign bits[l+1][c][i] = 1'b0;
        end
      end
    end
  end

  logic unused;
  assign unused = ^in;
endmodule
