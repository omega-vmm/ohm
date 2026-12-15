// The user interface of AMD's UltraScale+ PCIe integrated block (PG213): CQ,
// CC, RQ and RC, 64-bit AXI4-Stream interfaces, DWORD-aligned, without
// straddling. Descriptors take the first DWs of a packet, the payload the
// rest; payload DWs are little endian, byte 0 in bits 7:0.
package pcie_axis_pkg;

  localparam int MAX_FNS = 8;  // the PF and its VFs; VF n is function n
  typedef logic [2:0] fn_t;

  localparam int CQ_USER_W = 88;
  localparam int CC_USER_W = 33;
  localparam int RQ_USER_W = 62;
  localparam int RC_USER_W = 75;

  // CQ tuser: first_be [3:0], last_be [7:4], byte_en [15:8], sop [40].
  // RQ tuser: first_be [3:0], last_be [7:4].

  localparam logic [3:0] REQ_MEM_READ  = 4'b0000;
  localparam logic [3:0] REQ_MEM_WRITE = 4'b0001;
  localparam logic [3:0] REQ_MSG_ATS   = 4'b1110;

  localparam logic [1:0] AT_UNTRANSLATED        = 2'b00;
  localparam logic [1:0] AT_TRANSLATION_REQUEST = 2'b01;
  localparam logic [1:0] AT_TRANSLATED          = 2'b10;

  localparam logic [2:0] CPL_SC = 3'b000;
  localparam logic [2:0] CPL_CA = 3'b100;

  localparam logic [7:0] MSG_INVALIDATE_REQUEST    = 8'h01;
  localparam logic [7:0] MSG_INVALIDATE_COMPLETION = 8'h02;
  localparam logic [2:0] MSG_ROUTE_ID              = 3'b010;

  // The DWs of a Max_Payload_Size or Max_Read_Request_Size field: 128
  // bytes shifted left by it, up to 4 KiB.
  function automatic logic [10:0] size_dws(input logic [2:0] field);
    return 11'd32 << (field > 3'd5 ? 3'd5 : field);
  endfunction

  function automatic logic [10:0] min_dws(input logic [10:0] a, input logic [10:0] b);
    return a < b ? a : b;
  endfunction

  // Of the DWs from first + from to first + dws, those up to the next
  // multiple of size, a power of two up to 1024.
  function automatic logic [10:0] part_dws(input logic [9:0] first, input logic [10:0] from,
                                           input logic [10:0] dws, input logic [10:0] size);
    return min_dws(dws - from, size - ((11'(first) + from) & (size - 11'd1)));
  endfunction

  // The index of the lowest bit set in v, 0 if none.
  function automatic logic [4:0] lowest_set(input logic [31:0] v);
    lowest_set = '0;
    for (int i = 31; i >= 0; i--) if (v[i]) lowest_set = 5'(i);
  endfunction

  typedef struct packed {
    logic        rsvd1;
    logic [2:0]  attr;
    logic [2:0]  tc;
    logic [5:0]  bar_aperture;
    logic [2:0]  bar_id;
    logic [7:0]  target_function;
    logic [7:0]  tag;
    logic [15:0] requester_id;
    logic        rsvd0;
    logic [3:0]  req_type;
    logic [10:0] dword_count;
    logic [63:2] addr;
    logic [1:0]  at;
  } cq_desc_t;

  typedef struct packed {
    logic        force_ecrc;
    logic [2:0]  attr;
    logic [2:0]  tc;
    logic        completer_id_en;
    logic [15:0] completer_id;
    logic [7:0]  tag;
    logic [15:0] requester_id;
    logic        rsvd3;
    logic        poisoned;
    logic [2:0]  status;
    logic [10:0] dword_count;
    logic [1:0]  rsvd2;
    logic        locked;
    logic [12:0] byte_count;
    logic [5:0]  rsvd1;
    logic [1:0]  at;
    logic        rsvd0;
    logic [6:0]  lower_addr;
  } cc_desc_t;

  typedef struct packed {
    logic        force_ecrc;
    logic [2:0]  attr;
    logic [2:0]  tc;
    logic        requester_id_en;
    logic [15:0] completer_id;
    logic [7:0]  tag;
    logic [15:0] requester_id;
    logic        poisoned;
    logic [3:0]  req_type;
    logic [10:0] dword_count;
    logic [63:2] addr;
    logic [1:0]  at;
  } rq_desc_t;

  typedef struct packed {
    logic        rsvd2;
    logic [2:0]  attr;
    logic [2:0]  tc;
    logic        rsvd1;
    logic [15:0] completer_id;
    logic [7:0]  tag;
    logic [15:0] requester_id;
    logic        rsvd0;
    logic        poisoned;
    logic [2:0]  status;
    logic [10:0] dword_count;
    logic        rsvd;
    logic        request_completed;
    logic        locked;
    logic [12:0] byte_count;
    logic [3:0]  error_code;
    logic [11:0] lower_addr;
  } rc_desc_t;

  // A message on CQ or RQ: bytes 8 to 15 of its header, byte 8 in bits
  // 7:0, then its Message Code and routing in place of a target.
  typedef struct packed {
    logic        rsvd2;
    logic [2:0]  attr;
    logic [2:0]  tc;
    logic [5:0]  rsvd1;
    logic [2:0]  msg_routing;
    logic [7:0]  msg_code;
    logic [7:0]  tag;
    logic [15:0] requester_id;
    logic        rsvd0;
    logic [3:0]  req_type;
    logic [10:0] dword_count;
    logic [63:0] header;
  } msg_desc_t;

  function automatic logic [31:0] bswap32(input logic [31:0] d);
    return {d[7:0], d[15:8], d[23:16], d[31:24]};
  endfunction

  // Spec Table 2-38 "Calculating Byte Count from Length and Byte Enables"
  function automatic logic [11:0] be_byte_count(input logic [3:0] be);
    casez (be)
      4'b1??1:                   return 12'd4;
      4'b01?1, 4'b1?10:          return 12'd3;
      4'b0011, 4'b0110, 4'b1100: return 12'd2;
      default:                   return 12'd1;
    endcase
  endfunction

  function automatic logic [1:0] be_last_byte(input logic [3:0] be);
    casez (be)
      4'b1???: return 2'd3;
      4'b01??: return 2'd2;
      4'b001?: return 2'd1;
      default: return 2'd0;
    endcase
  endfunction

  function automatic logic [1:0] be_first_byte(input logic [3:0] be);
    casez (be)
      4'b???1: return 2'd0;
      4'b??10: return 2'd1;
      4'b?100: return 2'd2;
      4'b1000: return 2'd3;
      default: return 2'd0;
    endcase
  endfunction

endpackage
