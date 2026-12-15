// The chip's capabilities in configuration space, from CAPS_DW, served on
// the hard IP's cfg_ext: CAPS, read-only, and in the PF a
// virtio_pci_cfg_cap at WINDOW_DW (virtio 1.4, 4.1.4.9). Its pci_cfg_data
// is a window into BAR0: a 1, 2 or 4-byte access within a DW at the offset
// bar 0 and length select is one on m_axil_*, memory enabled or not, and a
// read loads what it read.
module virtio_caps #(
    parameter int          BAR0_W,
    parameter int          CAPS_DW,
    parameter int          CAPS_DWS,
    parameter int          WINDOW_DW,
    parameter logic [31:0] CAPS[CAPS_DWS]
) (
    input  logic              clk,
    input  logic              rst_n,

    input  logic              cfg_ext_read_received,
    input  logic              cfg_ext_write_received,
    input  logic [9:0]        cfg_ext_register_number,
    input  logic [7:0]        cfg_ext_function_number,
    input  logic [31:0]       cfg_ext_write_data,
    input  logic [3:0]        cfg_ext_write_byte_enable,
    output logic [31:0]       cfg_ext_read_data,
    output logic              cfg_ext_read_data_valid,

    output logic              m_axil_awvalid,
    input  logic              m_axil_awready,
    output logic [BAR0_W-1:0] m_axil_awaddr,
    output logic              m_axil_wvalid,
    input  logic              m_axil_wready,
    output logic [31:0]       m_axil_wdata,
    output logic [3:0]        m_axil_wstrb,
    input  logic              m_axil_bvalid,
    output logic              m_axil_bready,
    output logic              m_axil_arvalid,
    input  logic              m_axil_arready,
    output logic [BAR0_W-1:0] m_axil_araddr,
    input  logic              m_axil_rvalid,
    output logic              m_axil_rready,
    input  logic [31:0]       m_axil_rdata,

    output logic              busy
);

  localparam logic [9:0] R_BAR  = 10'(WINDOW_DW + 1);
  localparam logic [9:0] R_OFF  = 10'(WINDOW_DW + 2);
  localparam logic [9:0] R_LEN  = 10'(WINDOW_DW + 3);
  localparam logic [9:0] R_DATA = 10'(WINDOW_DW + 4);

  function automatic logic [31:0] merge(input logic [31:0] d, input logic [31:0] w,
                                        input logic [3:0] be);
    for (int i = 0; i < 4; i++) if (be[i]) d[8*i +: 8] = w[8*i +: 8];
    return d;
  endfunction

  logic [7:0]  bar_q;
  logic [31:0] off_q, len_q, data_q;
  logic [3:0]  be;
  logic        pf, win;

  always_comb begin
    case (len_q)
      32'd1:   be = 4'b0001 << off_q[1:0];
      32'd2:   be = off_q[0] ? 4'b0000 : 4'b0011 << off_q[1:0];
      32'd4:   be = off_q[1:0] != 2'd0 ? 4'b0000 : 4'b1111;
      default: be = 4'b0000;
    endcase
    if (bar_q != 8'd0) be = 4'b0000;
  end

  assign pf  = cfg_ext_function_number == 8'd0;
  assign win = pf && cfg_ext_register_number == R_DATA && be != 4'b0000 &&
               off_q[31:BAR0_W] == '0;

  logic [9:0]  caps_dw;
  logic [31:0] caps, regs;

  assign caps_dw = cfg_ext_register_number - 10'(CAPS_DW);
  assign caps    = caps_dw < 10'(CAPS_DWS) ? CAPS[caps_dw[$clog2(CAPS_DWS)-1:0]] : '0;

  always_comb begin
    regs = '0;
    if (pf) begin
      case (cfg_ext_register_number)
        R_BAR:   regs = {24'h0, bar_q};
        R_OFF:   regs = off_q;
        R_LEN:   regs = len_q;
        R_DATA:  regs = data_q;
        default: ;
      endcase
    end
  end

  // A window access: its address phases, then its response.
  logic        aw_q, w_q, b_q, ar_q, r_q;
  logic [31:0] mask, ldata;

  assign mask  = {{8{be[3]}}, {8{be[2]}}, {8{be[1]}}, {8{be[0]}}} >> {off_q[1:0], 3'b0};
  assign ldata = (data_q & ~mask) | (m_axil_rdata >> {off_q[1:0], 3'b0} & mask);

  assign m_axil_awvalid = aw_q;
  assign m_axil_wvalid  = w_q;
  assign m_axil_arvalid = ar_q;
  assign m_axil_bready  = b_q;
  assign m_axil_rready  = r_q;
  assign busy           = b_q || r_q;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      bar_q                   <= '0;
      off_q                   <= '0;
      len_q                   <= '0;
      data_q                  <= '0;
      aw_q                    <= 1'b0;
      w_q                     <= 1'b0;
      b_q                     <= 1'b0;
      ar_q                    <= 1'b0;
      r_q                     <= 1'b0;
      cfg_ext_read_data_valid <= 1'b0;
    end else begin
      cfg_ext_read_data_valid <= 1'b0;
      if (m_axil_awready) aw_q <= 1'b0;
      if (m_axil_wready) w_q <= 1'b0;
      if (m_axil_arready) ar_q <= 1'b0;
      if (m_axil_bvalid) b_q <= 1'b0;
      if (r_q && m_axil_rvalid) begin
        r_q                     <= 1'b0;
        data_q                  <= ldata;
        cfg_ext_read_data       <= ldata;
        cfg_ext_read_data_valid <= 1'b1;
      end

      if (cfg_ext_write_received && pf) begin
        case (cfg_ext_register_number)
          R_BAR:   if (cfg_ext_write_byte_enable[0]) bar_q <= cfg_ext_write_data[7:0];
          R_OFF:   off_q <= merge(off_q, cfg_ext_write_data, cfg_ext_write_byte_enable);
          R_LEN:   len_q <= merge(len_q, cfg_ext_write_data, cfg_ext_write_byte_enable);
          R_DATA:  data_q <= merge(data_q, cfg_ext_write_data, cfg_ext_write_byte_enable);
          default: ;
        endcase
      end
      if (cfg_ext_write_received && win) begin
        aw_q          <= 1'b1;
        w_q           <= 1'b1;
        b_q           <= 1'b1;
        m_axil_awaddr <= {off_q[BAR0_W-1:2], 2'b00};
        m_axil_wdata  <= merge(data_q, cfg_ext_write_data, cfg_ext_write_byte_enable) <<
                         {off_q[1:0], 3'b0};
        m_axil_wstrb  <= be;
      end

      if (cfg_ext_read_received && win) begin
        ar_q          <= 1'b1;
        r_q           <= 1'b1;
        m_axil_araddr <= {off_q[BAR0_W-1:2], 2'b00};
      end else if (cfg_ext_read_received) begin
        cfg_ext_read_data       <= caps | regs;
        cfg_ext_read_data_valid <= 1'b1;
      end
    end
  end

endmodule
