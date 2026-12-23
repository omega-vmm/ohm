`include "axil_demux.svh"
`include "pcie_core.svh"

// gemm0: an engine that multiplies int8 matrices, C = A B, by a program that
// sw/compile.py makes. It has a scratchpad of 256 beats of 64 bytes and 16
// sums of 32 bits, and all it reaches is in one memory of the host's, at BASE,
// by beat.
//
// A command is 64 bits, 8 to a beat, the first in the low bits:
//
//   3:0  HALT   0
//        LOAD   1   scratchpad[15:8] <- host[47:16]
//        MAC    2   sum[7:4] += scratchpad[15:8] . scratchpad[23:16], bytes
//                   by bytes, signed
//        STORE  3   host[47:16] <- the 16 sums, which are then 0
//
// It does one command at a time, and one transfer: LANES products a cycle.
module gemm0 #(
    parameter int BAR0_W = gemm0_pcie_pkg::BAR0_W,
    parameter int DATA_W = 512
) (
    input  logic clk,
    input  logic rst_n,
    output logic busy,
    `PCIE_BAR0,
    `PCIE_DMA,
    `PCIE_MSIX
);

  localparam int REGS_W = gemm0_regs_pkg::GEMM0_REGS_MIN_ADDR_WIDTH;
  localparam int LANES = 8;
  localparam int GROUPS = DATA_W / 8 / LANES;
  localparam int SUMS = DATA_W / 32;
  localparam int PAD = 256;

  `AXIL_DEMUX_MASTERS(1, REGS_W);

  axil_demux #(
      .ADDR_W (BAR0_W + 3),
      .SLAVE_W(REGS_W)
  ) u_demux (.*);

  gemm0_regs_pkg::gemm0_regs__in_t  hwif_in;
  gemm0_regs_pkg::gemm0_regs__out_t hwif_out;

  gemm0_regs u_regs (
      .clk,
      .rst(!rst_n),
      `AXIL_DEMUX_REGS(0),
      .hwif_in,
      .hwif_out
  );

  typedef enum logic [3:0] {
    IDLE,
    FETCH,
    DECODE,
    LOAD,
    READ_B,
    TAKE_B,
    MAC,
    STORE,
    FINISH
  } state_e;

  typedef enum logic [3:0] {
    OP_HALT  = 4'd0,
    OP_LOAD  = 4'd1,
    OP_MAC   = 4'd2,
    OP_STORE = 4'd3
  } op_e;

  state_e state_q;
  logic err_q, ar_q, aw_q, w_q;
  logic [31:0] pc_q, beat_q;
  logic [DATA_W-1:0] cmds_q, a_q, b_q;
  logic [2:0] cmd_q;
  logic [$clog2(GROUPS)-1:0] group_q;
  logic [31:0] sum_q[SUMS];

  wire [63:0] cmd = cmds_q[64*cmd_q+:64];
  wire op_e op = op_e'(cmd[3:0]);
  wire [3:0] cmd_sum = cmd[7:4];
  wire [7:0] cmd_a = cmd[15:8];
  wire [7:0] cmd_b = cmd[23:16];
  wire [31:0] cmd_host = cmd[47:16];

  logic pad_we, pad_re;
  logic [7:0] pad_addr;
  logic [DATA_W-1:0] pad_rdata;

  spram #(
      .WORDS(PAD),
      .W    (DATA_W)
  ) u_pad (
      .clk,
      .we   (pad_we),
      .re   (pad_re),
      .addr (pad_addr),
      .wdata(m_axi_rdata),
      .rdata(pad_rdata)
  );

  wire r = m_axi_rvalid && m_axi_rready;

  assign pad_we = state_q == LOAD && r;
  assign pad_re = state_q == DECODE || state_q == READ_B;
  assign pad_addr = state_q == READ_B ? cmd_b : cmd_a;

  // The products of a group of LANES bytes, summed.
  logic signed [18:0] dot;
  always_comb begin
    dot = '0;
    for (int l = 0; l < LANES; l++)
      dot += 19'($signed(a_q[8*(32'(group_q)*LANES+l)+:8]) * $signed(b_q[8*(32'(group_q)*LANES+l)+:8]));
  end

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q <= IDLE;
      err_q <= 1'b0;
      ar_q <= 1'b0;
      aw_q <= 1'b0;
      w_q <= 1'b0;
    end else begin
      if (m_axi_arready) ar_q <= 1'b0;
      if (m_axi_awready) aw_q <= 1'b0;
      if (m_axi_wready) w_q <= 1'b0;
      if (r && m_axi_rresp[1]) err_q <= 1'b1;
      if (m_axi_bvalid && m_axi_bresp[1]) err_q <= 1'b1;

      unique case (state_q)
        IDLE:
        if (hwif_out.CTRL.start.value) begin
          err_q <= 1'b0;
          pc_q <= hwif_out.PROG.value.value;
          beat_q <= hwif_out.PROG.value.value;
          cmd_q <= '0;
          for (int s = 0; s < SUMS; s++) sum_q[s] <= '0;
          ar_q <= 1'b1;
          state_q <= FETCH;
        end

        FETCH:
        if (r) begin
          cmds_q <= m_axi_rdata;
          pc_q <= pc_q + 1;
          state_q <= DECODE;
        end

        DECODE: begin
          beat_q <= cmd_host;
          group_q <= '0;
          unique case (op)
            OP_HALT: state_q <= FINISH;
            OP_LOAD: begin
              ar_q <= 1'b1;
              state_q <= LOAD;
            end
            OP_MAC: state_q <= READ_B;
            OP_STORE: begin
              aw_q <= 1'b1;
              w_q <= 1'b1;
              state_q <= STORE;
            end
            default: begin
              err_q <= 1'b1;
              state_q <= FINISH;
            end
          endcase
        end

        LOAD: if (r) next();

        READ_B: begin
          a_q <= pad_rdata;
          state_q <= TAKE_B;
        end

        TAKE_B: begin
          b_q <= pad_rdata;
          state_q <= MAC;
        end

        MAC: begin
          sum_q[cmd_sum] <= sum_q[cmd_sum] + 32'(dot);
          group_q <= group_q + 1;
          if (32'(group_q) == GROUPS - 1) next();
        end

        STORE:
        if (m_axi_bvalid) begin
          for (int s = 0; s < SUMS; s++) sum_q[s] <= '0;
          next();
        end

        FINISH: state_q <= IDLE;

        default: state_q <= IDLE;
      endcase
    end
  end

  // On to the next command, in the next beat of them if this was its last.
  task automatic next();
    cmd_q <= cmd_q + 1;
    if (cmd_q == 3'd7) begin
      beat_q <= pc_q;
      ar_q <= 1'b1;
      state_q <= FETCH;
    end else state_q <= DECODE;
  endtask

  assign busy = state_q != IDLE;

  wire [63:0] base = {hwif_out.BASE_HI.value.value, hwif_out.BASE_LO.value.value};
  wire [63:0] addr = base + {26'b0, beat_q, 6'b0};

  assign m_axi_arvalid = ar_q;
  assign m_axi_arid = '0;
  assign m_axi_araddr = addr;
  assign m_axi_arlen = '0;
  assign m_axi_arsize = 3'($clog2(DATA_W / 8));
  assign m_axi_arburst = 2'b01;
  assign m_axi_aruser = '0;
  assign m_axi_rready = 1'b1;

  assign m_axi_awvalid = aw_q;
  assign m_axi_awid = '0;
  assign m_axi_awaddr = addr;
  assign m_axi_awlen = '0;
  assign m_axi_awsize = 3'($clog2(DATA_W / 8));
  assign m_axi_awburst = 2'b01;
  assign m_axi_awuser = '0;
  assign m_axi_wvalid = w_q;
  assign m_axi_wstrb = '1;
  assign m_axi_wlast = 1'b1;
  assign m_axi_bready = 1'b1;

  always_comb for (int s = 0; s < SUMS; s++) m_axi_wdata[32*s+:32] = sum_q[s];

  logic unused;
  assign unused = ^{m_axi_rid, m_axi_rresp[0], m_axi_rlast, m_axi_bid, m_axi_bresp[0], cmd[63:48]};

  assign irq_valid = state_q == FINISH;
  assign irq_fn = '0;
  assign irq_vector = '0;

  assign hwif_in.STATUS.busy.next = state_q != IDLE;
  assign hwif_in.STATUS.done.hwset = state_q == FINISH && !err_q;
  assign hwif_in.STATUS.error.hwset = state_q == FINISH && err_q;

endmodule
