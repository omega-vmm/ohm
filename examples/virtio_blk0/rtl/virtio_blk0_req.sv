// A block request: the 16-byte header leads the readable part, then OUT
// data; IN or GET_ID data leads the writable part, whose last byte is the
// status. IN and OUT data must be whole sectors within the disk, or the
// request fails with IOERR before moving any; a failed read also gives IOERR,
// though an OUT may have written part.
module virtio_blk0_req
  import virtio_blk0_pkg::*;
#(
    parameter int DATA_W,
    parameter int RAM_W
) (
    input  logic              clk,
    input  logic              rst_n,

    input  logic              chain,
    input  logic [31:0]       chain_rlen,
    input  logic [31:0]       chain_wlen,
    input  logic              op_ready,
    output logic              op_valid,
    output logic              op_write,
    output logic [31:0]       op_off,
    output logic [31:0]       op_len,
    output logic              fin,
    input  logic              op_done,
    input  logic              op_err,
    input  logic              rs_valid,
    input  logic [DATA_W-1:0] rs_data,
    output logic              ws_valid,
    input  logic              ws_ready,
    output logic [DATA_W-1:0] ws_data,

    output logic              ram_we,
    output logic              ram_re,
    output logic [RAM_W-1:0]  ram_addr,
    output logic [DATA_W-1:0] ram_wdata,
    input  logic [DATA_W-1:0] ram_rdata
);

  localparam int B = DATA_W / 8;  // bytes a beat

  typedef enum logic [2:0] {B_IDLE, B_HDR, B_DATA, B_STATUS, B_FIN} state_t;

  state_t           state_q;
  logic             issued_q;
  logic [31:0]      type_q;
  logic [63:0]      sector_q;
  logic [7:0]       status_q;
  logic [31:0]      len_q;
  logic [RAM_W-1:0] ptr_q;

  logic [31:0] out_len, in_len, id_len, data_len;
  logic        fits;
  state_t      to_status;

  assign out_len   = chain_rlen - 32'd16;
  assign in_len    = chain_wlen == '0 ? '0 : chain_wlen - 32'd1;
  assign id_len    = in_len < 32'd20 ? in_len : 32'd20;
  assign data_len  = type_q == T_OUT ? out_len : in_len;
  assign fits      = data_len[8:0] == '0 && sector_q < 64'(SECTORS) &&
                     64'(data_len[31:9]) <= 64'(SECTORS) - sector_q;
  assign to_status = chain_wlen == '0 ? B_FIN : B_STATUS;

  always_comb begin
    op_write = 1'b1;
    op_off   = '0;
    op_len   = len_q;
    case (state_q)
      B_HDR: begin
        op_write = 1'b0;
        op_len   = 32'd16;
      end
      B_DATA: begin
        if (type_q == T_OUT) begin
          op_write = 1'b0;
          op_off   = 32'd16;
        end
      end
      default: begin
        op_off = chain_wlen - 32'd1;
        op_len = 32'd1;
      end
    endcase
  end

  assign op_valid = !issued_q && state_q inside {B_HDR, B_DATA, B_STATUS};
  assign fin      = state_q == B_FIN;

  // The write stream, a beat ahead of the virtqueue.
  logic [31:0]       src_left_q;
  logic [DATA_W-1:0] out_q;
  logic              out_v_q, from_ram, fetch;
  logic [159:0]      serial;

  assign from_ram = state_q == B_DATA && type_q == T_IN;
  assign fetch    = issued_q && src_left_q != '0 && (!out_v_q || ws_ready);
  assign ws_valid = out_v_q;
  assign ws_data  = from_ram ? ram_rdata : out_q;

  assign serial = {<<8{SERIAL}};

  assign ram_we    = state_q == B_DATA && rs_valid;
  assign ram_re    = fetch && from_ram;
  assign ram_addr  = ptr_q;
  assign ram_wdata = rs_data;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q  <= B_IDLE;
      issued_q <= 1'b0;
      out_v_q  <= 1'b0;
    end else begin
      if (op_valid && op_ready) begin
        issued_q   <= 1'b1;
        src_left_q <= op_write ? (op_len + 32'(B - 1)) >> $clog2(B) : '0;
      end
      if (fetch) begin
        src_left_q <= src_left_q - 32'd1;
        out_v_q    <= 1'b1;
        out_q      <= state_q == B_STATUS ? DATA_W'(status_q) : DATA_W'(serial);
      end else if (ws_ready) begin
        out_v_q <= 1'b0;
      end
      if (ram_we || ram_re) ptr_q <= ptr_q + 1'b1;
      if (state_q == B_HDR && rs_valid) begin
        type_q   <= rs_data[31:0];
        sector_q <= rs_data[127:64];
      end
      if (op_done) issued_q <= 1'b0;

      case (state_q)
        B_IDLE: begin
          out_v_q <= 1'b0;
          if (chain) begin
            if (chain_rlen < 32'd16) begin
              status_q <= S_IOERR;
              state_q  <= to_status;
            end else begin
              state_q <= B_HDR;
            end
          end
        end

        B_HDR: begin
          if (op_done) begin
            state_q  <= to_status;
            status_q <= S_OK;
            ptr_q    <= RAM_W'(sector_q * 64'(512 / B));
            if (op_err) begin
              status_q <= S_IOERR;
            end else begin
              case (type_q)
                T_IN, T_OUT: begin
                  len_q <= data_len;
                  if (!fits) status_q <= S_IOERR;
                  else if (data_len != '0) state_q <= B_DATA;
                end
                T_GET_ID: begin
                  len_q <= id_len;
                  if (id_len != '0) state_q <= B_DATA;
                end
                T_FLUSH: ;
                default: status_q <= S_UNSUPP;
              endcase
            end
          end
        end

        B_DATA: begin
          if (op_done) begin
            if (op_err) status_q <= S_IOERR;
            state_q <= to_status;
          end
        end

        B_STATUS: if (op_done) state_q <= B_FIN;

        B_FIN: if (op_ready) state_q <= B_IDLE;

        default: state_q <= B_IDLE;
      endcase

      if (!chain && state_q != B_IDLE) begin
        state_q  <= B_IDLE;
        issued_q <= 1'b0;
      end
    end
  end

endmodule
