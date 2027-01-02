// The 4 KiB Identify data structures, one DW at a time, as controller
// cntlid sees them. Controller c is function c, and its private namespace
// is c + 1; controller 0 is the primary, and the rest its secondaries.
// The Serial Number, which silicon would have in fuses, is in simulation the
// +serial plusarg, or for +device=N, one of a lab's several, SERIAL-N, so that
// each chip's subsystem is its own.
module nvme0_identify
  import nvme0_pkg::*;
#(
    parameter logic [15:0] VID,
    parameter logic [15:0] SSVID,
    parameter int          VECTORS,
    parameter int          NC
) (
    input  ident_t        page,
    input  logic [9:0]    dw,
    input  logic [15:0]   cntlid,
    input  logic [15:0]   cntid,  // the first secondary to list
    input  logic [NC-1:0] online,
    input  logic [15:0]   nvq[NC],
    input  logic [15:0]   nvi[NC],
    output logic [31:0]   data
);

  // An ASCII field of n bytes: the len bytes of s, then spaces.
  function automatic logic [8*40-1:0] field(input logic [8*40-1:0] s, input int len, input int n);
    field = '0;
    for (int i = 0; i < n; i++) field[8*(n-1-i)+:8] = i < len ? s[8*(len-1-i)+:8] : " ";
  endfunction

  localparam int SN_LEN = $bits(nvme0_params_pkg::SERIAL) / 8;
  localparam int MN_LEN = $bits(nvme0_params_pkg::MODEL) / 8;
  localparam logic [8*40-1:0] SN = field(320'(nvme0_params_pkg::SERIAL), SN_LEN, 20);
  localparam logic [8*40-1:0] MN = field(320'(nvme0_params_pkg::MODEL), MN_LEN, 40);
  localparam logic [8*40-1:0] FR = "1.0     ";

  // DW j of an ASCII field of len bytes, stored at the low end of s.
  function automatic logic [31:0] text(input logic [8*40-1:0] s, input int len, input int j);
    return {<<8{s[8*len-1-32*j-:32]}};
  endfunction

  logic [8*40-1:0] sn;
`ifdef SYNTHESIS
  assign sn = SN;
`else
  initial begin
    string serial;
    int    device;
    sn = SN;
    if ($value$plusargs("device=%d", device) && device > 0)
      serial = $sformatf("%s-%0d", nvme0_params_pkg::SERIAL, device);
    if ($value$plusargs("serial=%s", serial) || serial.len() > 0) begin
      for (int i = 0; i < 20; i++) sn[8*(19-i)+:8] = i < serial.len() ? serial[i] : " ";
    end
  end
`endif

  logic [31:0] vqrfa, virfa;
  logic [15:0] first;

  always_comb begin
    vqrfa = '0;
    virfa = '0;
    for (int s = 1; s < NC; s++) begin
      vqrfa += 32'(nvq[s]);
      virfa += 32'(nvi[s]);
    end
  end

  assign first = cntid == '0 ? 16'd1 : cntid;

  always_comb begin
    data = '0;
    case (page)
      ID_CTRL: begin
        case (dw) inside
          10'd0:          data = {SSVID, VID};
          [10'd1:10'd5]:  data = text(sn, 20, int'(dw) - 1);
          [10'd6:10'd15]: data = text(MN, 40, int'(dw) - 6);
          [10'd16:10'd17]: data = text(FR, 8, int'(dw) - 16);
          10'd19:         data = {cntlid, 8'(MDTS), 8'h02};     // CNTLID, MDTS; CMIC: controllers
          10'd20:         data = 32'h0001_0200;                 // VER 1.2
          10'd64:         data = {16'h0303, cntlid == '0 ? 16'h0080 : 16'h0};  // AERL, ACL 4; OACS
          10'd128:        data = 32'h0000_4466;                 // CQES, SQES: 16 and 64 bytes
          10'd129:        data = 32'(NC);                       // NN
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
      ID_NS_LIST: data = dw == '0 ? 32'(cntlid) + 32'd1 : '0;
      // The flexible resources are a secondary's queue pairs, the admin pair
      // included, and its interrupt vectors: as many as the primary has.
      ID_PRI_CAP: begin
        case (dw)
          10'd1:  data = 32'h3;                                 // CRT: VQ, VI
          10'd8:  data = 32'((NC - 1) * NQ);                    // VQFRT
          10'd9:  data = vqrfa;
          10'd10: data = {16'(NQ), 16'h0};                      // VQPRT, VQRFAP
          10'd11: data = {16'd1, 16'(NQ)};                      // VQGRAN, VQFRSM
          10'd16: data = 32'((NC - 1) * VECTORS);               // VIFRT
          10'd17: data = virfa;
          10'd18: data = {16'(VECTORS), 16'h0};                 // VIPRT, VIRFAP
          10'd19: data = {16'd1, 16'(VECTORS)};                 // VIGRAN, VIFRSM
          default: data = '0;
        endcase
      end
      // Secondaries from first on: NUMID, then 32 bytes each.
      ID_SEC_LIST: begin
        if (dw == '0 && first < 16'(NC)) data = 32'(NC) - 32'(first);
        for (int s = 1; s < NC; s++) begin
          if (16'(s) >= first && int'(dw[9:3]) == 1 + s - int'(first)) begin
            case (dw[2:0])
              3'd0:    data = {16'h0, 16'(s)};                  // PCID, SCID
              3'd1:    data = {31'h0, online[s]};               // SCS
              3'd2:    data = {nvq[s], 16'(s)};                 // NVQ, VFN
              3'd3:    data = {16'h0, nvi[s]};                  // NVI
              default: ;
            endcase
          end
        end
      end
      default: ;
    endcase
  end

endmodule
