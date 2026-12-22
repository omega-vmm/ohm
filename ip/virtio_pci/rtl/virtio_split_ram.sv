// A RAM of WORDS words of DATA_W bits, a write port and a read port, whose
// words' first OFF bytes have addresses of their own.
module virtio_split_ram #(
    parameter int WORDS,
    parameter int DATA_W,
    parameter int OFF,
    localparam int AW = $clog2(WORDS)
) (
    input  logic              clk,
    input  logic              we,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [AW-1:0]     waddr_l,  // of no bytes, if OFF is 0
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic [AW-1:0]     waddr_h,
    input  logic [DATA_W-1:0] wdata,
    input  logic              re,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [AW-1:0]     raddr_l,
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic [AW-1:0]     raddr_h,
    output logic [DATA_W-1:0] rdata
);

  localparam int LOW = 8 * OFF;

  if (OFF != 0) begin : g_low
    sdpram #(
        .WORDS(WORDS),
        .W    (LOW)
    ) u_low (
        .clk, .we, .re,
        .waddr(waddr_l),
        .raddr(raddr_l),
        .wdata(wdata[LOW-1:0]),
        .rdata(rdata[LOW-1:0])
    );
  end

  sdpram #(
      .WORDS(WORDS),
      .W    (DATA_W - LOW)
  ) u_high (
      .clk, .we, .re,
      .waddr(waddr_h),
      .raddr(raddr_h),
      .wdata(wdata[DATA_W-1:LOW]),
      .rdata(rdata[DATA_W-1:LOW])
  );

endmodule
