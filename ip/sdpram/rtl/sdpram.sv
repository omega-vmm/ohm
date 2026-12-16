// Simple dual-port RAM, a write port and a read port, registered read.
module sdpram #(
    parameter int WORDS,
    parameter int W
) (
    input  logic                     clk,
    input  logic                     we,
    input  logic [$clog2(WORDS)-1:0] waddr,
    input  logic [W-1:0]             wdata,
    input  logic                     re,
    input  logic [$clog2(WORDS)-1:0] raddr,
    output logic [W-1:0]             rdata
);

  (* ram_block *) logic [W-1:0] mem[WORDS];

  always_ff @(posedge clk) begin
    if (we) mem[waddr] <= wdata;
    if (re) rdata <= mem[raddr];
  end

endmodule
