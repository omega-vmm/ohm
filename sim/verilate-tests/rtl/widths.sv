module widths (
    input  logic        b1_i,
    input  logic [7:0]  b8_i,
    input  logic [15:0] b16_i,
    input  logic [31:0] b32_i,
    input  logic [63:0] b64_i,
    input  logic [99:0] b100_i,
    input  logic [11:4] lsb4_i,
    input  logic        in,
    output logic        b1_o,
    output logic [7:0]  b8_o,
    output logic [15:0] b16_o,
    output logic [31:0] b32_o,
    output logic [63:0] b64_o,
    output logic [99:0] b100_o,
    output logic [11:4] lsb4_o,
    output logic        as
);

  assign b1_o   = ~b1_i;
  assign b8_o   = b8_i + 8'd1;
  assign b16_o  = b16_i + 16'd1;
  assign b32_o  = b32_i + 32'd1;
  assign b64_o  = b64_i + 64'd1;
  assign b100_o = b100_i + 100'd1;
  assign lsb4_o = lsb4_i + 8'd1;
  assign as     = ~in;

endmodule
