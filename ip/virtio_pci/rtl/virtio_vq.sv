// Split virtqueues of NF functions with NQ queues each, many chains at once:
// queue q of function f is f * NQ + q. A function's live, notify and
// configuration vector are its own, and so are the needs_reset and isr_queue
// its queues raise; its DMA and interrupts carry its number.
//
// Each queue has up to CHAINS chains under way, from its available ring to
// its used ring, through stages that each work in order and none of which
// waits for another chain's memory:
//
//   virtio_ring   reads available indices, heads and descriptors ahead
//   here          gives out chains read, a queue's in their order
//   virtio_read   moves chains' readable parts in, on rs_*
//   virtio_write  moves bytes out to their writable parts, from ws_*
//   virtio_used   writes used elements and indices, as many at once as are due
//
// A chain read of a queue in want is given out with chain_valid, for a cycle;
// a queue in want takes it, and no other is given until the cycle after, so
// that want may follow; it comes three cycles after the want it answers, or
// more. What has it makes its operations, readable ones on
// r_op and writable ones on w_op, the last with fin, whatever becomes of its
// function: those of one that is down fail. Operations of a kind are carried
// out in the order they are given.
//
// Ring reads have ID 1 and data's ID 0, so neither waits for the other; READS
// of each may be under way, and as many writes.
//
// A function is up from when it is live, and what it had under way before is
// over, until it is not. idle is that it is down and nothing is under way.
module virtio_vq
  import virtio_pkg::*;
#(
    parameter int NF,
    parameter int NQ,
    parameter int QSIZE,
    parameter int CHAINS,
    parameter int READS,
    parameter int DATA_W,
    localparam int N = NF * NQ
) (
    input  logic                  clk,
    input  logic                  rst_n,

    input  logic [NF-1:0]         live,
    input  logic [N-1:0]          q_enable,
    input  logic [15:0]           q_size[N],
    input  logic [15:0]           q_vector[N],
    input  logic [63:4]           q_desc[N],
    input  logic [63:1]           q_driver[N],
    input  logic [63:2]           q_device[N],
    input  logic [NF-1:0][15:0]   config_vector,
    input  logic [NF-1:0]         notify,
    input  logic [NF-1:0][15:0]   notify_queue,
    output logic [NF-1:0]         needs_reset,
    output logic [NF-1:0]         isr_queue,

    output pcie_pkg::fn_t         m_axi_awuser,
    output pcie_pkg::fn_t         m_axi_aruser,
    output logic [15:0]           m_axi_arid,
    input  logic [15:0]           m_axi_rid,
    output logic                  m_axi_awvalid,
    input  logic                  m_axi_awready,
    output logic [63:0]           m_axi_awaddr,
    output logic [7:0]            m_axi_awlen,
    output logic [2:0]            m_axi_awsize,
    output logic [1:0]            m_axi_awburst,
    output logic                  m_axi_wvalid,
    input  logic                  m_axi_wready,
    output logic [DATA_W-1:0]     m_axi_wdata,
    output logic [DATA_W/8-1:0]   m_axi_wstrb,
    output logic                  m_axi_wlast,
    input  logic                  m_axi_bvalid,
    output logic                  m_axi_bready,
    output logic                  m_axi_arvalid,
    input  logic                  m_axi_arready,
    output logic [63:0]           m_axi_araddr,
    output logic [7:0]            m_axi_arlen,
    output logic [2:0]            m_axi_arsize,
    output logic [1:0]            m_axi_arburst,
    input  logic                  m_axi_rvalid,
    output logic                  m_axi_rready,
    input  logic [DATA_W-1:0]     m_axi_rdata,
    input  logic [1:0]            m_axi_rresp,  // SLVERR or DECERR
    input  logic                  m_axi_rlast,
    output logic                  irq_valid,
    output pcie_pkg::fn_t         irq_fn,
    output logic [4:0]            irq_vector,

    input  logic [N-1:0]          want,
    output logic                  chain_valid,
    output chain_t                chain,
    input  logic                  r_op_valid,
    output logic                  r_op_ready,
    input  op_t                   r_op,
    output logic                  rs_valid,
    output logic [DATA_W-1:0]     rs_data,
    output logic                  rs_end,
    output logic                  rs_err,
    output logic [15:0]           rs_queue,
    input  logic                  w_op_valid,
    output logic                  w_op_ready,
    input  op_t                   w_op,
    input  logic                  ws_valid,
    output logic                  ws_ready,
    input  logic [DATA_W-1:0]     ws_data,
    output logic                  ws_end,
    output logic                  ws_err,
    output logic [15:0]           ws_queue,

    output logic [NF-1:0]         up,
    output logic [NF-1:0]         idle,
    output logic                  busy
);

  localparam int QW = N > 1 ? $clog2(N) : 1;
  localparam int SW = $clog2(CHAINS);
  localparam int CW = $clog2(QSIZE);
  localparam int LB = $clog2(DATA_W / 8);

  if (DATA_W < 128) begin : g_check_width
    $error("a descriptor is a beat: DATA_W is %0d, under 128", DATA_W);
  end
  if (CHAINS < 2 || CHAINS != 1 << SW || CHAINS > QSIZE) begin : g_check_chains
    $error("CHAINS is a power of two from 2 to QSIZE, not %0d", CHAINS);
  end
  if (READS < 2 || READS != 1 << $clog2(READS)) begin : g_check_reads
    $error("READS is a power of two from 2, not %0d", READS);
  end

  localparam logic [15:0] ID_DATA = 16'd0, ID_RING = 16'd1;

  // Up and down. What a function has under way is counted as it begins and
  // ends, a cycle late, and is over once the count has been none for long
  // enough that all of it is counted.
  localparam int TW = $clog2(N * CHAINS + 4 * READS + 32);

  logic [15:0]          q_mask[N];
  logic [NF-1:0]        up_q, quiet, notified_q;
  logic [N-1:0]         on, on_q, kick;
  logic [NF-1:0]        ring_read, ring_chain, ring_end, ring_drop, given, chain_end;
  logic [NF-1:0]        batch_q;
  logic [NF-1:0]        write_began, write_ended, batch_began, index_out;
  logic                 r_fin, w_fin, w_hold;
  ref_t                 r_fin_at, w_fin_at;
  logic [31:0]          r_fin_used, w_fin_used;

  assign up = up_q & live;

  for (genvar f = 0; f < NF; f++) begin : g_fn
    logic [TW-1:0] count_q;
    logic [3:0]    began_q, still_q;
    logic [4:0]    ended_q;

    assign quiet[f] = still_q == '1;
    assign idle[f]  = !up_q[f] && !live[f] && quiet[f];

    always_ff @(posedge clk) begin
      if (!rst_n) begin
        count_q <= '0;
        began_q <= '0;
        ended_q <= '0;
        still_q <= '1;
        up_q[f] <= 1'b0;
      end else begin
        began_q <= {ring_read[f], ring_chain[f], given[f], write_began[f]};
        ended_q <= {ring_end[f], ring_drop[f], chain_end[f], write_ended[f], index_out[f]};
        count_q <= count_q + TW'($countones(began_q)) + TW'(batch_q[f]) - TW'($countones(ended_q));
        if (up[f] || count_q != '0) still_q <= '0;
        else if (still_q != '1) still_q <= still_q + 1'b1;
        if (!live[f]) up_q[f] <= 1'b0;
        else if (quiet[f]) up_q[f] <= 1'b1;
      end
    end
  end

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      notified_q <= '0;
      batch_q    <= '0;
      on_q       <= '0;
    end else begin
      for (int q = 0; q < N; q++) q_mask[q] <= q_size[q] - 16'd1;
      notified_q <= notify;
      batch_q    <= batch_began;
      for (int q = 0; q < N; q++) on_q[q] <= up[q/NQ] && (on_q[q] || q_enable[q]);
    end
  end

  // A queue on is on until its function goes down.
  for (genvar q = 0; q < N; q++) begin : g_q
    assign on[q]   = on_q[q] && up[q/NQ];
    assign kick[q] = notified_q[q/NQ] && notify_queue[q/NQ] == 16'(q % NQ);
  end

  // Reads: the rings', then data's.
  logic          ring_ar_valid, ring_ar_ready, data_ar_valid, data_ar_ready, ar_free;
  logic [63:0]   ring_ar_addr, data_ar_addr;
  logic [7:0]    data_ar_len;
  pcie_pkg::fn_t ring_ar_fn, data_ar_fn;
  logic          ring_r, data_r_ready;

  assign ar_free       = !m_axi_arvalid || m_axi_arready;
  assign ring_ar_ready = ar_free;
  assign data_ar_ready = ar_free && !ring_ar_valid;
  assign ring_r        = m_axi_rid == ID_RING;
  assign m_axi_rready  = ring_r || data_r_ready;
  assign m_axi_arsize  = 3'(LB);
  assign m_axi_awsize  = 3'(LB);
  assign m_axi_arburst = 2'b01;  // INCR
  assign m_axi_awburst = 2'b01;
  assign m_axi_bready  = 1'b1;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      m_axi_arvalid <= 1'b0;
    end else begin
      if (m_axi_arready) m_axi_arvalid <= 1'b0;
      if (ar_free && (ring_ar_valid || data_ar_valid)) begin
        m_axi_arvalid <= 1'b1;
        m_axi_arid    <= ring_ar_valid ? ID_RING : ID_DATA;
        m_axi_araddr  <= ring_ar_valid ? ring_ar_addr : data_ar_addr;
        m_axi_arlen   <= ring_ar_valid ? '0 : data_ar_len;
        m_axi_aruser  <= ring_ar_valid ? ring_ar_fn : data_ar_fn;
      end
    end
  end

  logic [N-1:0]             published, freed;
  logic [N-1:0][CHAINS-1:0] walked, taken;
  logic                     slot_busy, slot_re, store_we, ring_work;
  logic [QW+SW-1:0]         slot_addr;
  chain_t                   slot_chain;
  logic [QW+CW-1:0]         store_addr;
  desc_t                    store_desc;

  virtio_ring #(
      .NF    (NF),
      .NQ    (NQ),
      .QSIZE (QSIZE),
      .CHAINS(CHAINS),
      .READS (READS),
      .DATA_W(DATA_W)
  ) u_ring (
      .*,
      .fail       (needs_reset),
      .ar_valid   (ring_ar_valid),
      .ar_ready   (ring_ar_ready),
      .ar_addr    (ring_ar_addr),
      .ar_fn      (ring_ar_fn),
      .r_valid    (m_axi_rvalid && ring_r),
      .r_data     (m_axi_rdata),
      .r_err      (m_axi_rresp[1]),
      .began_read (ring_read),
      .began_chain(ring_chain),
      .ended      (ring_end),
      .dropped    (ring_drop),
      .work       (ring_work)
  );

  // Chains given out: functions take turns, and each one's queues.
  typedef enum logic [1:0] {G_PICK, G_LOAD, G_GIVE, G_WAIT} give_t;

  give_t         give_q;
  logic [SW-1:0] next_q[N];
  logic [N-1:0]  ready, ready_q, due, turn;  // a chain read; and wanted
  logic          took;
  logic [QW-1:0] took_of_q;
  logic [N-1:0]  off_q;
  logic [NF-1:0] fn_ready, fn_turn;

  rr_arb #(
      .N(NF)
  ) u_fns (
      .clk,
      .rst_n,
      .req  (fn_ready & {NF{give_q == G_PICK}}),
      .grant(fn_turn)
  );

  for (genvar f = 0; f < NF; f++) begin : g_turn
    assign fn_ready[f] = due[f*NQ+:NQ] != '0;
    assign given[f]    = turn[f*NQ+:NQ] != '0;

    rr_arb #(
        .N(NQ)
    ) u_queues (
        .clk,
        .rst_n,
        .req  (due[f*NQ+:NQ] & {NQ{fn_turn[f]}}),
        .grant(turn[f*NQ+:NQ])
    );
  end

  always_comb begin
    for (int q = 0; q < N; q++) begin
      ready[q] = on[q] && walked[q][next_q[q]];
      due[q]   = ready_q[q] && want[q];
      taken[q] = CHAINS'(took && took_of_q == QW'(q)) << next_q[q];
    end
  end

  assign slot_re   = give_q == G_LOAD;
  assign took      = give_q == G_LOAD && !slot_busy;
  assign slot_addr = {took_of_q, next_q[took_of_q]};

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      give_q      <= G_PICK;
      ready_q     <= '0;
      chain_valid <= 1'b0;
      for (int q = 0; q < N; q++) next_q[q] <= '0;
    end else begin
      chain_valid <= 1'b0;
      ready_q     <= ready;
      off_q       <= ~on;
      case (give_q)
        G_PICK: if (turn != '0) give_q <= G_LOAD;
        G_LOAD: if (!slot_busy) give_q <= G_GIVE;
        G_GIVE: begin
          chain_valid <= 1'b1;
          chain       <= slot_chain;
          give_q      <= G_WAIT;
        end
        default: give_q <= G_PICK;
      endcase
      for (int q = 0; q < N; q++) begin
        if (turn[q]) took_of_q <= QW'(q);
        if (took && took_of_q == QW'(q)) next_q[q] <= next_q[q] + 1'b1;
        if (off_q[q]) next_q[q] <= '0;
      end
    end
  end

  logic read_busy, write_busy, used_busy;

  virtio_read #(
      .NF    (NF),
      .NQ    (NQ),
      .QSIZE (QSIZE),
      .READS (READS),
      .DATA_W(DATA_W)
  ) u_read (
      .*,
      .op_valid(r_op_valid),
      .op_ready(r_op_ready),
      .op      (r_op),
      .ar_valid(data_ar_valid),
      .ar_ready(data_ar_ready),
      .ar_addr (data_ar_addr),
      .ar_len  (data_ar_len),
      .ar_fn   (data_ar_fn),
      .r_valid (m_axi_rvalid && !ring_r),
      .r_ready (data_r_ready),
      .r_data  (m_axi_rdata),
      .r_err   (m_axi_rresp[1]),
      .r_last  (m_axi_rlast),
      .fin     (r_fin),
      .fin_at  (r_fin_at),
      .fin_used(r_fin_used),
      .busy    (read_busy)
  );

  logic                used_valid, used_none, used_ready, used_index;
  logic [QW-1:0]       used_queue;
  logic [63:2]         used_addr;
  logic [DATA_W-1:0]   used_data;
  logic [DATA_W/8-1:0] used_strb;

  virtio_write #(
      .NF    (NF),
      .NQ    (NQ),
      .QSIZE (QSIZE),
      .WRITES(READS),
      .DATA_W(DATA_W)
  ) u_write (
      .*,
      .op_valid(w_op_valid),
      .op_ready(w_op_ready),
      .op      (w_op),
      .aw_valid(m_axi_awvalid),
      .aw_ready(m_axi_awready),
      .aw_addr (m_axi_awaddr),
      .aw_len  (m_axi_awlen),
      .aw_fn   (m_axi_awuser),
      .w_valid (m_axi_wvalid),
      .w_ready (m_axi_wready),
      .w_data  (m_axi_wdata),
      .w_strb  (m_axi_wstrb),
      .w_last  (m_axi_wlast),
      .b_valid (m_axi_bvalid),
      .hold    (w_hold),
      .fin     (w_fin),
      .fin_at  (w_fin_at),
      .fin_used(w_fin_used),
      .began   (write_began),
      .ended   (write_ended),
      .busy    (write_busy)
  );

  virtio_used #(
      .NF    (NF),
      .NQ    (NQ),
      .CHAINS(CHAINS),
      .DATA_W(DATA_W)
  ) u_used (
      .*,
      .ended(chain_end),
      .began(batch_began),
      .busy (used_busy)
  );

  // Its clock is needed while a function is coming up or going down, too.
  logic [NF-1:0] turning;

  assign turning = (live ^ up_q) | (~up & ~quiet);
  assign busy    = turning != '0 || notified_q != '0 || ring_work || due != '0 || ready != ready_q ||
                   give_q != G_PICK || r_op_valid || w_op_valid || m_axi_arvalid || read_busy || write_busy || used_busy;

  logic unused;
  assign unused = m_axi_rresp[0];

endmodule
