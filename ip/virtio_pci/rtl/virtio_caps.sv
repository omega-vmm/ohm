// The chip's capabilities in configuration space, from CAPS_DW, served on
// the hard IP's cfg_ext: CAPS, read-only, and in each of the NF functions a
// virtio_pci_cfg_cap at WINDOW_DW (virtio 1.4, 4.1.4.9). Its pci_cfg_data
// is a window into the function's BAR0: a 1, 2 or 4-byte access within a
// DW at the offset bar 0 and length select is one on m_axil_*, at
// {function, offset}, memory enabled or not, and a read loads what it read.
module virtio_caps #(
    parameter int          NF,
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
    output logic [BAR0_W+2:0] m_axil_awaddr,
    output logic              m_axil_wvalid,
    input  logic              m_axil_wready,
    output logic [31:0]       m_axil_wdata,
    output logic [3:0]        m_axil_wstrb,
    input  logic              m_axil_bvalid,
    output logic              m_axil_bready,
    output logic              m_axil_arvalid,
    input  logic              m_axil_arready,
    output logic [BAR0_W+2:0] m_axil_araddr,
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

  // The lanes a window access takes, if its length is of a kind.
  function automatic logic [3:0] lanes(input logic near, input logic [1:0] off,
                                       input logic [2:0] kind);
    lanes = {4{near}} & ({4{kind[0]}} & 4'b0001 << off |
                         {4{kind[1] && !off[0]}} & 4'b0011 << off |
                         {4{kind[2] && off == 2'd0}});
  endfunction

  // Each function's window registers; fn's are those of the access.
  logic [7:0]  bar_q[NF];
  logic [31:0] off_q[NF], len_q[NF], data_q[NF];
  logic [7:0]  bar;
  logic [31:0] off, len, data;
  localparam int FW = NF > 1 ? $clog2(NF) : 1;

  // An access, a cycle after it comes; and of each function's window, kept
  // with its registers, whether it is in BAR0, by each, and its length is of
  // 1, 2 or 4 bytes.
  logic [FW-1:0] fn, win_fn_q;
  logic [NF-1:0] hit_q;  // fn's bit, if it is ours
  logic          at_bar_q, at_off_q, at_len_q, at_data_q;
  logic [3:0]  be;
  logic        bar0_q[NF], near_q[NF];
  logic [2:0]  kind_q[NF];
  logic        ours, win, rd_q, wr_q;
  logic [9:0]  dw_q;
  logic [31:0] wdata_q;
  logic [3:0]  wbe_q;

  always_ff @(posedge clk) begin
    rd_q     <= rst_n && cfg_ext_read_received;
    wr_q     <= rst_n && cfg_ext_write_received;
    ours     <= cfg_ext_function_number < 8'(NF);
    fn       <= cfg_ext_function_number[FW-1:0];
    dw_q     <= cfg_ext_register_number;
    for (int f = 0; f < NF; f++) hit_q[f] <= cfg_ext_function_number == 8'(f);
    at_bar_q  <= cfg_ext_register_number == R_BAR;
    at_off_q  <= cfg_ext_register_number == R_OFF;
    at_len_q  <= cfg_ext_register_number == R_LEN;
    at_data_q <= cfg_ext_register_number == R_DATA;
    wdata_q  <= cfg_ext_write_data;
    wbe_q    <= cfg_ext_write_byte_enable;
  end

  always_comb begin
    be   = '0;
    bar  = '0;
    off  = '0;
    len  = '0;
    data = '0;
    for (int f = 0; f < NF; f++) begin
      if (hit_q[f]) begin
        be   |= lanes(bar0_q[f] && near_q[f], off_q[f][1:0], kind_q[f]);
        bar  |= bar_q[f];
        off  |= off_q[f];
        len  |= len_q[f];
        data |= data_q[f];
      end
    end
  end

  // The registers as a write leaves them.
  logic [7:0]  bar_new;
  logic [31:0] off_new, len_new;

  assign bar_new = at_bar_q && wbe_q[0] ? wdata_q[7:0] : bar;
  assign off_new = at_off_q ? merge(off, wdata_q, wbe_q) : off;
  assign len_new = at_len_q ? merge(len, wdata_q, wbe_q) : len;

  assign win = ours && at_data_q && be != 4'b0000;

  logic [9:0]  caps_dw;
  logic [31:0] caps, regs;

  assign caps_dw = dw_q - 10'(CAPS_DW);
  assign caps    = caps_dw < 10'(CAPS_DWS) ? CAPS[caps_dw[$clog2(CAPS_DWS)-1:0]] : '0;

  assign regs = {32{at_bar_q}} & {24'h0, bar} | {32{at_off_q}} & off | {32{at_len_q}} & len |
                {32{at_data_q}} & data;

  // A window read: its address phase, then its response, which loads the
  // data register of function win_fn_q with the lanes be_q took.
  logic        aw_q, w_q, b_q, ar_q, r_q, got_q;
  logic [31:0] rdata_q;  // as it came, a cycle before it is put in its lanes
  logic [3:0]  be_q;
  logic [1:0]  lane_q;
  logic [31:0] mask, ldata;

  assign mask  = {{8{be_q[3]}}, {8{be_q[2]}}, {8{be_q[1]}}, {8{be_q[0]}}} >> {lane_q, 3'b0};
  assign ldata = (data_q[win_fn_q] & ~mask) | (rdata_q >> {lane_q, 3'b0} & mask);

  assign m_axil_awvalid = aw_q;
  assign m_axil_wvalid  = w_q;
  assign m_axil_arvalid = ar_q;
  assign m_axil_bready  = b_q;
  assign m_axil_rready  = r_q;
  assign busy           = b_q || r_q || got_q || rd_q || wr_q;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      for (int f = 0; f < NF; f++) begin
        bar_q[f]  <= '0;
        off_q[f]  <= '0;
        len_q[f]  <= '0;
        data_q[f] <= '0;
        bar0_q[f] <= 1'b1;
        near_q[f] <= 1'b1;
        kind_q[f] <= '0;
      end
      aw_q                    <= 1'b0;
      w_q                     <= 1'b0;
      b_q                     <= 1'b0;
      ar_q                    <= 1'b0;
      r_q                     <= 1'b0;
      got_q                   <= 1'b0;
      cfg_ext_read_data_valid <= 1'b0;
    end else begin
      cfg_ext_read_data_valid <= 1'b0;
      if (m_axil_awready) aw_q <= 1'b0;
      if (m_axil_wready) w_q <= 1'b0;
      if (m_axil_arready) ar_q <= 1'b0;
      if (m_axil_bvalid) b_q <= 1'b0;
      got_q   <= r_q && m_axil_rvalid;
      rdata_q <= m_axil_rdata;
      if (r_q && m_axil_rvalid) r_q <= 1'b0;
      if (got_q) begin
        data_q[win_fn_q]        <= ldata;
        cfg_ext_read_data       <= ldata;
        cfg_ext_read_data_valid <= 1'b1;
      end

      if (wr_q && ours) begin
        bar0_q[fn] <= bar_new == 8'd0;
        near_q[fn] <= off_new[31:BAR0_W] == '0;
        kind_q[fn] <= {len_new == 32'd4, len_new == 32'd2, len_new == 32'd1};
        case (dw_q)
          R_BAR:   bar_q[fn] <= bar_new;
          R_OFF:   off_q[fn] <= off_new;
          R_LEN:   len_q[fn] <= len_new;
          R_DATA:  data_q[fn] <= merge(data, wdata_q, wbe_q);
          default: ;
        endcase
      end
      if (wr_q && win) begin
        aw_q          <= 1'b1;
        w_q           <= 1'b1;
        b_q           <= 1'b1;
        m_axil_awaddr <= {3'(fn), off[BAR0_W-1:2], 2'b00};
        m_axil_wdata  <= merge(data, wdata_q, wbe_q) <<
                         {off[1:0], 3'b0};
        m_axil_wstrb  <= be;
      end

      if (rd_q && win) begin
        ar_q          <= 1'b1;
        r_q           <= 1'b1;
        win_fn_q      <= fn;
        be_q          <= be;
        lane_q        <= off[1:0];
        m_axil_araddr <= {3'(fn), off[BAR0_W-1:2], 2'b00};
      end else if (rd_q) begin
        cfg_ext_read_data       <= caps | regs;
        cfg_ext_read_data_valid <= 1'b1;
      end
    end
  end

endmodule
