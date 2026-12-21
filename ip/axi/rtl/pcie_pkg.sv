// A chip's functions on a link: its PF, then the PF's VFs.
package pcie_pkg;

  localparam int MAX_FNS = 8;
  typedef logic [$clog2(MAX_FNS)-1:0] fn_t;
  // A bit for each function, function f's bit f.
  typedef logic [MAX_FNS-1:0] fns_t;

endpackage
