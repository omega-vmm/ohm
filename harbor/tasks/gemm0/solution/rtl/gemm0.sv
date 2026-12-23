`include "pcie_core.svh"

// gemm0: an engine that multiplies int8 matrices, C = A B, by a program that
// sw/compile.py makes. All it reaches is in one memory of the host's, at BASE:
// A in its first page of 4096 bytes, by rows; B in its second, by columns; and
// C from its third, by rows.
//
// A program is one command, of 64 bits:
//
//   3:0    1, or it is an error
//   5:4    the beats of 64 bytes in a row of A or a column of B, less 1
//   11:8   the bursts of 4 beats in B, less 1
//   22:16  the beats in A, and a row more, less 1
//
// Nothing waits for what the link can bring at once. `u_fetch`'s requests go
// out one after another, all of one ID, so that what comes is in their order:
//
//   the program, then for each row of A its beats, each a burst of its own,
//   and all of B, in bursts of 4. After the last row, a row more and a beat.
//
// It has not the program for the first of them, and asks for what any shape
// needs: 4 beats of A, of which the first are a row, and 4 bursts of B.
//
// The other side goes by what comes, and has no count of its own: a burst of
// one beat is A's. A row of A is kept in a RAM, 8 bytes to a word, and each
// beat of B stays on the bus for the 8 cycles that it is multiplied in: LANES
// products a cycle. A sum of a whole row and column is written by itself.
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

  localparam int LANES = 8;
  localparam int WORD = 8 * LANES;
  localparam int SUM = 24;

  logic start, finish, err_q, idle_q;
  always_ff @(posedge clk) idle_q <= !rst_n || !busy;
  logic [63:0] base;
  logic [31:0] prog;

  regs #(
      .ADDR_W(BAR0_W + 3)
  ) u_regs (
      .*,
      .fail(err_q)
  );

  // The program, and whether it has come.
  logic got_q;
  logic wait_q;  // !got_q, apart, for all that takes the program
  logic [1:0] row_q;
  logic [3:0] bursts_q;
  logic [6:0] end_q;

  logic at_prog, at_b;
  logic [5:0] ar_beat;
  logic [9:0] sum_beat;

  fetch u_fetch (
      .clk,
      .rst_n,
      .start,
      .stop   (err_q),
      .finish,
      .busy,
      .got    (got_q),
      .row    (row_q),
      .bursts (bursts_q),
      .last   (end_q),
      .prog   (prog[5:0]),
      .at_prog,
      .at_b,
      .beat   (ar_beat),
      .len    (m_axi_arlen[1:0]),
      .arvalid(m_axi_arvalid),
      .arready(m_axi_arready)
  );

  pages u_pages (
      .clk,
      .base  (base[63:12]),
      .prog  (prog[31:6]),
      .at_prog,
      .at_b,
      .c_page(sum_beat[7:6]),
      .ar    (m_axi_araddr[63:12]),
      .aw    (m_axi_awaddr[63:12])
  );

  // The word of a beat of A or B, and which it is of its row or column.
  logic alone_q;  // not in a burst
  logic first_q;
  logic a_ok_q;  // a beat of A is of a row, and not what ends it all
  logic [2:0] word_q, word_d;
  logic [1:0] beat_q, beat_d;
  logic word_end, row_end;

  // The last sum was not taken yet, or there are too many not answered. One is
  // ready to write, `w_q`, in the 8 cycles until the next is begun.
  logic aw_q, w_q;
  logic [3:0] writes_q;
  wire held = aw_q || w_q && !m_axi_wready || writes_q[3];

  // What is on R once the program has come: a beat of A, which may be the one
  // after the last row, or one of B.
  // `step` is by few gates, for all that waits for it.
  wire is_a = m_axi_rlast && alone_q;
  wire b_ok = !(word_end && row_end && held);
  wire step = m_axi_rvalid && (is_a ? a_ok_q : b_ok);
  wire load = m_axi_rvalid && is_a && a_ok_q;
  wire mac = m_axi_rvalid && !is_a && b_ok;
  wire sum_last = mac && word_end && row_end;

  assign finish = m_axi_rvalid && is_a && got_q && !a_ok_q && writes_q == '0;
  assign m_axi_rready = wait_q || step && word_end || finish;

  // The first row comes with beats that may be of others, and has 4.
  wire [1:0] beat_next = row_end && !first_q ? 2'd0 : beat_q + 2'd1;
  assign word_d = step ? word_q + 3'd1 : word_q;
  assign beat_d = step && word_end ? beat_next : beat_q;

  always_ff @(posedge clk) begin
    if (idle_q) begin
      got_q <= 1'b0;
      wait_q <= 1'b1;
      row_q <= '1;
      word_q <= '0;
      word_end <= 1'b0;
      beat_q <= '0;
      alone_q <= 1'b1;
      first_q <= 1'b1;
      a_ok_q <= 1'b0;
      err_q <= 1'b0;
    end else begin
      word_q <= word_d;
      beat_q <= beat_d;
      if (step) word_end <= word_q == 3'd6;
      if (mac) begin
        alone_q <= word_end && m_axi_rlast;
        first_q <= 1'b0;
      end
      if (m_axi_rvalid && (wait_q || !is_a)) a_ok_q <= 1'b1;
      else if (load && word_end && row_end && !first_q) a_ok_q <= 1'b0;
      if (m_axi_rvalid) got_q <= 1'b1;
      if (m_axi_rvalid) wait_q <= 1'b0;
      if (m_axi_rvalid && wait_q) row_q <= m_axi_rdata[5:4];
      if (m_axi_rvalid && (m_axi_rresp[1] || wait_q && m_axi_rdata[3:0] != 4'd1) ||
          m_axi_bvalid && m_axi_bresp[1])
        err_q <= 1'b1;
    end
    // A cycle late, which is in time for a beat's last word.
    row_end <= beat_q == row_q;
    if (wait_q) begin
      bursts_q <= m_axi_rdata[11:8];
      end_q <= m_axi_rdata[22:16];
    end
  end

  // The word of the beat on R. It is 0 but for `mac`, and adds nothing then.
  logic [WORD-1:0] r_word, a_word;
  always_comb begin
    r_word = '0;
    for (int w = 0; w < 8; w++)
      r_word |= {WORD{word_q == 3'(w)}} & m_axi_rdata[WORD*w+:WORD];
  end

  ram #(
      .WORDS(32),
      .W    (WORD)
  ) u_row (
      .clk,
      .we   (load),
      .waddr({beat_q, word_q}),
      .wdata(r_word),
      .raddr({beat_d, word_d}),
      .rdata(a_word)
  );

  logic [SUM/8-1:0] sum_valid;
  logic [SUM-1:0] sum;
  dot #(
      .LANES(LANES),
      .SUM  (SUM)
  ) u_dot (
      .clk,
      .idle     (idle_q),
      .a        (a_word),
      .b        (r_word),
      .b_valid  (mac),
      .last     (sum_last),
      .valid    (sum_valid),
      .sum
  );

  // A sum is written by itself, at the next word of C.
  logic [11:0] at_q;
  logic [2:0] sum_last_q;
  logic at_carry_q;
  logic [SUM-1:0] w_sum_q;
  assign sum_beat = {2'b0, at_q[11:4]};

  always_ff @(posedge clk) begin
    if (idle_q) begin
      sum_last_q <= '0;
      aw_q <= 1'b0;
      w_q <= 1'b0;
      writes_q <= '0;
      at_q <= '1;
    end else begin
      sum_last_q <= {sum_last_q[1:0], sum_last};
      if (sum_last_q[0]) at_q[3:0] <= at_q[3:0] + 1;
      if (at_carry_q) at_q[11:4] <= at_q[11:4] + 1;
      // By when `pages` has its page.
      aw_q <= sum_last_q[2] || aw_q && !m_axi_awready;
      w_q <= sum_valid[SUM/8-1] && got_q || w_q && !m_axi_wready;
      if (sum_last_q[0] != m_axi_bvalid) writes_q <= writes_q + {{3{m_axi_bvalid}}, 1'b1};
    end
    at_carry_q <= sum_last_q[0] && &at_q[3:0] && !idle_q;
    for (int i = 0; i < SUM / 8; i++) if (sum_valid[i]) w_sum_q[8*i+:8] <= sum[8*i+:8];
  end

  assign m_axi_arid = '0;
  assign m_axi_araddr[11:0] = {ar_beat, 6'b0};
  assign m_axi_arlen[7:2] = '0;
  assign m_axi_arsize = 3'($clog2(DATA_W / 8));
  assign m_axi_arburst = 2'b01;
  assign m_axi_aruser = '0;

  assign m_axi_awvalid = aw_q;
  assign m_axi_awid = '0;
  assign m_axi_awaddr[11:0] = {sum_beat[5:0], 6'b0};
  assign m_axi_awlen = '0;
  assign m_axi_awsize = 3'($clog2(DATA_W / 8));
  assign m_axi_awburst = 2'b01;
  assign m_axi_awuser = '0;
  assign m_axi_wvalid = w_q;
  assign m_axi_wlast = 1'b1;
  assign m_axi_bready = 1'b1;
  // The sum is in every word, but its sign only in the one written: a port has
  // no buffer, and those are many.
  always_comb
    for (int w = 0; w < 16; w++) begin
      m_axi_wstrb[4*w+:4] = {4{at_q[3:0] == 4'(w)}};
      m_axi_wdata[32*w+:32] = {{9{at_q[3:0] == 4'(w) && w_sum_q[SUM-1]}}, w_sum_q[SUM-2:0]};
    end

  assign irq_valid = finish;
  assign irq_fn = '0;
  assign irq_vector = '0;

  logic unused;
  assign unused = ^{m_axi_rid, m_axi_rresp[0], m_axi_bid, m_axi_bresp[0], sum_beat[9:8], base[11:0]};
endmodule
