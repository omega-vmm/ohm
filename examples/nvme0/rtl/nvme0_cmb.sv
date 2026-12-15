// The Controller Memory Buffer: RAM of WORDS DWs, behind BAR2. req pulses
// for a cycle, as pcie_ep's mem_req does, to write the bytes biten enables
// or to read the DW into rdata; ack follows the next cycle.
module nvme0_cmb #(
    parameter int WORDS
) (
    input  logic                     clk,
    input  logic                     rst_n,
    input  logic                     req,
    input  logic                     we,
    input  logic [$clog2(WORDS)-1:0] addr,
    input  logic [31:0]              wdata,
    input  logic [31:0]              biten,
    output logic                     ack,
    output logic [31:0]              rdata
);

  (* ram_block *) logic [31:0] mem[WORDS];

  always_ff @(posedge clk) begin
    for (int b = 0; b < 4; b++) begin
      if (req && we && biten[8*b]) mem[addr][8*b+:8] <= wdata[8*b+:8];
    end
    if (req && !we) rdata <= mem[addr];
  end

  always_ff @(posedge clk) begin
    if (!rst_n) ack <= 1'b0;
    else ack <= req;
  end

endmodule
