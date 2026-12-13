// The 4 KiB Identify data structures, one DW at a time.
module nvme0_identify
  import nvme0_pkg::*;
#(
    parameter logic [15:0] VID,
    parameter logic [15:0] SSVID
) (
    input  ident_t      page,
    input  logic [9:0]  dw,
    output logic [31:0] data
);

  localparam logic [8*40-1:0] SN = "0001                ";
  localparam logic [8*40-1:0] MN = "pcie nvme0                              ";
  localparam logic [8*40-1:0] FR = "1.0     ";

  // DW j of an ASCII field of len bytes, stored at the low end of s.
  function automatic logic [31:0] text(input logic [8*40-1:0] s, input int len, input int j);
    return pcie_ep_pkg::bswap32(s[8*len-1-32*j-:32]);
  endfunction

  always_comb begin
    data = '0;
    case (page)
      ID_CTRL: begin
        case (dw) inside
          10'd0:          data = {SSVID, VID};
          [10'd1:10'd5]:  data = text(SN, 20, int'(dw) - 1);
          [10'd6:10'd15]: data = text(MN, 40, int'(dw) - 6);
          [10'd16:10'd17]: data = text(FR, 8, int'(dw) - 16);
          10'd19:         data = {16'h0, 8'(MDTS), 8'h0};      // CNTLID, MDTS, CMIC
          10'd20:         data = 32'h0001_0200;                 // VER 1.2
          10'd64:         data = 32'h0303_0000;                 // AERL, ACL 4; OACS none
          10'd128:        data = 32'h0000_4466;                 // CQES, SQES: 16 and 64 bytes
          10'd129:        data = 32'd1;                         // NN
          default:        data = '0;
        endcase
      end
      ID_NS: begin
        case (dw)
          10'd0, 10'd2, 10'd4: data = 32'(NS_BLOCKS);           // NSZE, NCAP, NUSE
          10'd32:              data = 32'h0009_0000;            // LBAF0: 512-byte blocks
          default:             data = '0;
        endcase
      end
      ID_NS_LIST: data = dw == '0 ? 32'd1 : '0;
      default: ;
    endcase
  end

endmodule
