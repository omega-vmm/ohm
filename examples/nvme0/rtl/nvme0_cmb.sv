// The Controller Memory Buffer: RAM of 2**ADDR_W bytes on an AXI4 slave of
// INCR bursts, one at a time, each beat a DATA_W-bit row of it. A burst may
// start mid-row: a write's strobes leave the lanes below alone, and a
// read's master ignores them.
module nvme0_cmb #(
    parameter int ADDR_W = 20,
    parameter int DATA_W = 512
) (
    input  logic                clk,
    input  logic                rst_n,

    input  logic                s_axi_awvalid,
    output logic                s_axi_awready,
    input  logic [15:0]         s_axi_awid,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [ADDR_W-1:0]   s_axi_awaddr,  // the lane in a row
    input  logic [7:0]          s_axi_awlen,   // WLAST ends the burst
    input  logic [2:0]          s_axi_awsize,
    input  logic [1:0]          s_axi_awburst,
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic                s_axi_wvalid,
    output logic                s_axi_wready,
    input  logic [DATA_W-1:0]   s_axi_wdata,
    input  logic [DATA_W/8-1:0] s_axi_wstrb,
    input  logic                s_axi_wlast,
    output logic                s_axi_bvalid,
    input  logic                s_axi_bready,
    output logic [15:0]         s_axi_bid,
    output logic [1:0]          s_axi_bresp,
    input  logic                s_axi_arvalid,
    output logic                s_axi_arready,
    input  logic [15:0]         s_axi_arid,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [ADDR_W-1:0]   s_axi_araddr,
    input  logic [2:0]          s_axi_arsize,
    input  logic [1:0]          s_axi_arburst,
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic [7:0]          s_axi_arlen,
    output logic                s_axi_rvalid,
    input  logic                s_axi_rready,
    output logic [15:0]         s_axi_rid,
    output logic [DATA_W-1:0]   s_axi_rdata,
    output logic [1:0]          s_axi_rresp,
    output logic                s_axi_rlast
);

  localparam int BW = $clog2(DATA_W / 8);

  typedef enum logic [1:0] {M_IDLE, M_WRITE, M_RESP, M_READ} state_t;
  state_t state_q;

  (* ram_block *) logic [DATA_W-1:0] mem[2**(ADDR_W-BW)];

  logic [ADDR_W-1:BW] row_q;
  logic [15:0]        id_q;
  logic [8:0]         left_q;  // read beats not yet fetched
  logic               re, we;

  assign we = s_axi_wvalid && s_axi_wready;
  assign re = state_q == M_READ && left_q != '0 && (!s_axi_rvalid || s_axi_rready);

  assign s_axi_awready = state_q == M_IDLE;
  assign s_axi_arready = state_q == M_IDLE && !s_axi_awvalid;
  assign s_axi_wready  = state_q == M_WRITE;
  assign s_axi_bvalid  = state_q == M_RESP;
  assign s_axi_bid     = id_q;
  assign s_axi_bresp   = 2'b00;
  assign s_axi_rid     = id_q;
  assign s_axi_rresp   = 2'b00;

  always_ff @(posedge clk) begin
    for (int b = 0; b < DATA_W / 8; b++) begin
      if (we && s_axi_wstrb[b]) mem[row_q][8*b+:8] <= s_axi_wdata[8*b+:8];
    end
    if (re) s_axi_rdata <= mem[row_q];
  end

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q      <= M_IDLE;
      s_axi_rvalid <= 1'b0;
    end else begin
      if (we || re) row_q <= row_q + 1'b1;
      if (re) begin
        left_q       <= left_q - 9'd1;
        s_axi_rvalid <= 1'b1;
        s_axi_rlast  <= left_q == 9'd1;
      end else if (s_axi_rready) begin
        s_axi_rvalid <= 1'b0;
      end
      case (state_q)
        M_IDLE: begin
          if (s_axi_awvalid) begin
            id_q    <= s_axi_awid;
            row_q   <= s_axi_awaddr[ADDR_W-1:BW];
            state_q <= M_WRITE;
          end else if (s_axi_arvalid) begin
            id_q    <= s_axi_arid;
            row_q   <= s_axi_araddr[ADDR_W-1:BW];
            left_q  <= {1'b0, s_axi_arlen} + 9'd1;
            state_q <= M_READ;
          end
        end
        M_WRITE: if (we && s_axi_wlast) state_q <= M_RESP;
        M_RESP:  if (s_axi_bready) state_q <= M_IDLE;
        M_READ:  if (s_axi_rvalid && s_axi_rready && s_axi_rlast) state_q <= M_IDLE;
        default: state_q <= M_IDLE;
      endcase
    end
  end

endmodule
