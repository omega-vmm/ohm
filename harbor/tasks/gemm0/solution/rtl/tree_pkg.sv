// The shape of `tree`.
package tree_pkg;
  // Enough for the sum of 8 products, less their constant, which is positive.
  localparam int COLS = 20;

  // The bits in column `col` of the tree of `lanes` products at `level`.
  function automatic int height(int lanes, int level, int col);
    int h[COLS];
    for (int c = 0; c < COLS; c++) h[c] = c < 8 ? lanes * (c + 1) : c < 15 ? lanes * (15 - c) : 0;
    for (int l = 0; l < level; l++)
      for (int c = COLS - 1; c >= 0; c--) h[c] = h[c] / 3 + h[c] % 3 + (c == 0 ? 0 : h[c-1] / 3);
    for (int c = 0; c < COLS; c++) if (c == col) return h[c];
    return 0;
  endfunction
endpackage
