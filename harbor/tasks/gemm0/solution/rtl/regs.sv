// The registers of regs.rdl, on AXI4-Lite: a write is taken once it has both
// address and data, and all else reads as zero and ignores writes. Nothing is
// kept of a transaction but what it answers with.
module regs #(
    parameter int ADDR_W
) (
    input logic clk,
    input logic rst_n,

    input  logic              s_axil_awvalid,
    output logic              s_axil_awready,
    input  logic [ADDR_W-1:0] s_axil_awaddr,
    input  logic              s_axil_wvalid,
    output logic              s_axil_wready,
    input  logic [31:0]       s_axil_wdata,
    input  logic [3:0]        s_axil_wstrb,
    output logic              s_axil_bvalid,
    input  logic              s_axil_bready,
    output logic [1:0]        s_axil_bresp,
    input  logic              s_axil_arvalid,
    output logic              s_axil_arready,
    input  logic [ADDR_W-1:0] s_axil_araddr,
    output logic              s_axil_rvalid,
    input  logic              s_axil_rready,
    output logic [31:0]       s_axil_rdata,
    output logic [1:0]        s_axil_rresp,

    input  logic        busy,
    input  logic        finish,
    input  logic        fail,
    output logic        start,
    output logic [63:0] base,
    output logic [31:0] prog
);
  import gemm0_regs_pkg::*;

  // By word.
  localparam logic [3:0] VERSION = 4'h0, BASE_LO = 4'h4, BASE_HI = 4'h5, PROG = 4'h6, CTRL = 4'h7,
      STATUS = 4'h8;

  logic done_q, error_q;
  logic [4:0] rsel_q;  // the register that is read
  wire [3:0] raddr = s_axil_araddr[5:2];

  // A write's address is decoded in one cycle, and it is taken in the next.
  logic we_q;
  logic [4:0] sel_d, sel_q;
  wire [3:0] waddr = s_axil_awaddr[5:2];
  assign sel_d = {waddr == STATUS, waddr == CTRL, waddr == PROG, waddr == BASE_HI, waddr == BASE_LO};
  always_ff @(posedge clk) begin
    we_q <= rst_n && s_axil_awvalid && s_axil_wvalid && !we_q && !s_axil_bvalid;
    sel_q <= sel_d & {5{s_axil_awaddr[ADDR_W-1:6] == '0}};
  end
  assign s_axil_awready = we_q;
  assign s_axil_wready = we_q;
  assign s_axil_bresp = '0;
  assign s_axil_arready = !s_axil_rvalid;
  assign s_axil_rresp = '0;

  assign start = we_q && sel_q[3] && s_axil_wstrb[0] && s_axil_wdata[0];

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      s_axil_bvalid <= 1'b0;
      s_axil_rvalid <= 1'b0;
      done_q <= 1'b0;
      error_q <= 1'b0;
    end else begin
      s_axil_bvalid <= we_q || s_axil_bvalid && !s_axil_bready;
      s_axil_rvalid <= s_axil_rvalid ? !s_axil_rready : s_axil_arvalid;
      if (we_q && sel_q[4] && s_axil_wstrb[0]) begin
        if (s_axil_wdata[1]) done_q <= 1'b0;
        if (s_axil_wdata[2]) error_q <= 1'b0;
      end
      if (finish && !fail) done_q <= 1'b1;
      if (finish && fail) error_q <= 1'b1;
    end
    if (s_axil_arready) begin
      rsel_q <= {raddr == VERSION, raddr == STATUS, raddr == PROG, raddr == BASE_HI, raddr == BASE_LO} &
          {5{s_axil_araddr[ADDR_W-1:6] == '0}};
    end
  end

  // PROG, BASE_HI and BASE_LO, by byte. A reset clears one by neither setting
  // nor keeping it, which takes no gate for each bit.
  logic [11:0] set, keep;
  logic [95:0] all;
  assign {prog, base} = all;
  always_comb
    for (int b = 0; b < 12; b++) begin
      set[b] = rst_n && we_q && sel_q[b/4] && s_axil_wstrb[b%4];
      keep[b] = rst_n && !(we_q && sel_q[b/4] && s_axil_wstrb[b%4]);
    end
  always_ff @(posedge clk)
    for (int b = 0; b < 12; b++)
      all[8*b+:8] <= {8{set[b]}} & s_axil_wdata[8*(b%4)+:8] | {8{keep[b]}} & all[8*b+:8];

  always_comb begin
    s_axil_rdata = {32{rsel_q[0]}} & base[31:0] | {32{rsel_q[1]}} & base[63:32] | {32{rsel_q[2]}} & prog;
    s_axil_rdata[2:0] |= {3{rsel_q[3]}} & {error_q, done_q, busy};
    s_axil_rdata[16] |= rsel_q[4];
  end

  logic unused;
  assign unused = ^{s_axil_awaddr[1:0], s_axil_araddr[1:0]};
endmodule
