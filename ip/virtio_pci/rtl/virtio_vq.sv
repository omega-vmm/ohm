// Split virtqueues, one descriptor chain at a time, of NF functions with NQ
// queues each: queue q of function f is f * NQ + q in want and chain_queue.
// A function's live, notify and configuration vector are its own, and so
// are the needs_reset and isr_queue its queues raise; its DMA and
// interrupts carry its number.
//
// A queue's available index is read when it comes up and on each notify
// pulse; notify_queue holds the queue from the next cycle. Functions take
// turns, and each one's queues theirs, a turn being a chain of a queue in
// want or, with none known, a read of its index: no function's notifies or
// chains hold up another's for longer. A chain is opened with the total
// lengths of its readable and writable parts. Each operation moves op_len
// bytes from op_off within one part: taken on op_ready, ended by op_done,
// with op_err if a read fails or it runs past the part. rs_* and ws_* pack
// bytes a beat at a time from the low byte, the last beat partial; rs_* has
// no ready. fin writes the used element (length: bytes written) and used
// index, then, once every write is answered, reads the avail flags to decide
// on an interrupt.
//
// Each ring access is a single beat: an index or flags, a descriptor, a used
// element's field. A ring read waits for every burst to be answered, so its
// beat is the only one coming; one ID serves all. An operation's bursts end
// at 4 KiB boundaries, up to OUT in flight; a FIFO keeps each one's first
// lane and length for the data path, which rotates bytes between the bus
// lanes and the stream.
//
// A head or next index past the queue, a chain longer than the queue, an
// indirect descriptor, a readable descriptor after a writable one, or a
// failed ring read sets needs_reset, raises the configuration vector and
// stops the queues.
module virtio_vq
  import virtio_pkg::*;
#(
    parameter int NF,
    parameter int NQ,
    parameter int QSIZE,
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
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [1:0]            m_axi_rresp,  // SLVERR or DECERR
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic                  m_axi_rlast,
    output logic                  irq_valid,
    output pcie_pkg::fn_t         irq_fn,
    output logic [4:0]            irq_vector,

    input  logic [N-1:0]          want,
    output logic                  chain,
    output logic [15:0]           chain_queue,
    output logic [31:0]           chain_rlen,
    output logic [31:0]           chain_wlen,
    output logic                  op_ready,
    input  logic                  op_valid,
    input  logic                  op_write,
    input  logic [31:0]           op_off,
    input  logic [31:0]           op_len,
    input  logic                  fin,
    output logic                  op_done,
    output logic                  op_err,
    output logic                  rs_valid,
    output logic [DATA_W-1:0]     rs_data,
    input  logic                  ws_valid,
    output logic                  ws_ready,
    input  logic [DATA_W-1:0]     ws_data,

    output logic                  idle,
    output logic                  busy
);

  localparam int QW  = N > 1 ? $clog2(N) : 1;
  localparam int FW  = NF > 1 ? $clog2(NF) : 1;
  localparam int CW  = $clog2(QSIZE);
  localparam int B   = DATA_W / 8;  // bytes a beat
  localparam int LB  = $clog2(B);
  localparam int OUT = 4;

  if (DATA_W < 128) begin : g_check_width
    $error("a descriptor is a beat: DATA_W is %0d, under 128", DATA_W);
  end

  localparam logic [DATA_W-1:0] ONES = '1;

  typedef logic [LB-1:0]            lane_t;
  typedef logic [LB:0]              count_t;  // up to a beat of bytes
  typedef logic [$clog2(OUT+1)-1:0] n_t;

  typedef enum logic [3:0] {
    S_IDLE,
    S_GET,
    S_GET_DATA,
    S_READY,
    S_LOAD,
    S_SEEK,
    S_REQ,
    S_DRAIN,
    S_PUT,
    S_PUT_DATA
  } state_t;

  typedef enum logic [1:0] {G_AVAIL, G_HEAD, G_DESC, G_FLAGS} get_t;
  typedef enum logic [1:0] {P_ID, P_LEN, P_IDX} put_t;

  state_t state_q;
  get_t   get_q;
  put_t   put_q;

  logic [NF-1:0] notified_q;
  logic [N-1:0]  kick_q, kick;
  logic [15:0]   avail_idx_q[N], last_avail_q[N], used_idx_q[N];
  logic [QW-1:0] cq_q;

  // The function of the chain's queue, and whether it is live.
  logic [FW-1:0] cf;
  logic          cur_live;

  assign cf       = FW'(int'(cq_q) / NQ);
  assign cur_live = live[cf];

  // The cache holds the chain in order: nread_q readable, ndesc_q in all.
  logic [15:0] head_q, next_q;
  logic [CW:0] ndesc_q, nread_q;
  logic        seen_w_q;
  logic [31:0] rlen_q, wlen_q, written_q;

  // The operation: left_q bytes still to request, from skip_q bytes into
  // descriptor idx_q; the segment from seg_addr_q has seg_left_q bytes.
  logic        write_q, err_q;
  logic [CW:0] idx_q;
  logic [31:0] skip_q, left_q, seg_left_q;
  logic [63:0] seg_addr_q;

  function automatic logic [DATA_W-1:0] rotl(input logic [DATA_W-1:0] d, input lane_t n);
    return d << {n, 3'b0} | d >> DATA_W - 8 * int'(n);
  endfunction

  function automatic logic [QW-1:0] index(input logic [N-1:0] onehot);
    index = '0;
    for (int q = 0; q < N; q++) if (onehot[q]) index = QW'(q);
  endfunction

  logic [N-1:0] active, kicked, waiting, ready, turn;
  for (genvar q = 0; q < N; q++) begin : g_q
    assign kick[q]    = notified_q[q / NQ] && notify_queue[q / NQ] == 16'(q % NQ);
    assign active[q]  = live[q / NQ] && q_enable[q];
    assign kicked[q]  = active[q] && kick_q[q];
    assign waiting[q] = active[q] && want[q] && last_avail_q[q] != avail_idx_q[q];
  end
  assign ready = kicked | waiting;

  // The queue whose turn it is, once idle.
  logic [NF-1:0] fn_ready, fn_turn;

  rr_arb #(
      .N(NF)
  ) u_fns (
      .clk,
      .rst_n,
      .req  (fn_ready & {NF{state_q == S_IDLE}}),
      .grant(fn_turn)
  );

  for (genvar f = 0; f < NF; f++) begin : g_turn
    assign fn_ready[f] = ready[f*NQ+:NQ] != '0;

    rr_arb #(
        .N(NQ)
    ) u_queues (
        .clk,
        .rst_n,
        .req  (ready[f*NQ+:NQ] & {NQ{fn_turn[f]}}),
        .grant(turn[f*NQ+:NQ])
    );
  end

  logic [15:0] size, mask, vector, last_avail, used_idx;
  logic [63:1] driver;
  logic [63:2] device;

  assign size       = q_size[cq_q];
  assign mask       = size - 16'd1;
  assign vector     = q_vector[cq_q];
  assign driver     = q_driver[cq_q];
  assign device     = q_device[cq_q];
  assign last_avail = last_avail_q[cq_q];
  assign used_idx   = used_idx_q[cq_q];

  logic [63:1] get_addr;
  logic [63:2] put_addr;

  always_comb begin
    case (get_q)
      G_AVAIL: get_addr = driver + 63'd1;
      G_HEAD:  get_addr = driver + 63'd2 + 63'(last_avail & mask);
      G_DESC:  get_addr = {q_desc[cq_q] + 60'(next_q), 3'd0};
      default: get_addr = driver;
    endcase
    case (put_q)
      P_ID:    put_addr = device + 62'd1 + {45'd0, used_idx & mask, 1'b0};
      P_LEN:   put_addr = device + 62'd2 + {45'd0, used_idx & mask, 1'b0};
      default: put_addr = device;
    endcase
  end

  // A burst stays within a 4 KiB page.
  logic [12:0] to_page, chunk;
  logic [13:0] reach;

  assign to_page = 13'h1000 - {1'b0, seg_addr_q[11:0]};
  always_comb begin
    chunk = to_page;
    if (seg_left_q < 32'(chunk)) chunk = seg_left_q[12:0];
    if (left_q < 32'(chunk)) chunk = left_q[12:0];
  end
  assign reach = 14'(seg_addr_q[LB-1:0]) + 14'(chunk) - 14'd1;

  // Requests, each a burst; one address register serves AW and AR.
  logic        rq_valid, rq_ready, rq_take, rq_write, ax_q, ax_write_q;
  logic [63:0] rq_addr;
  logic [7:0]  rq_len;
  n_t          out_q;  // bursts not yet answered

  always_comb begin
    rq_valid = cur_live && state_q inside {S_GET, S_PUT};
    rq_write = state_q == S_PUT;
    rq_addr  = state_q == S_PUT ? {put_addr, 2'b0} : {get_addr[63:2], 2'b0};
    rq_len   = '0;
    if (state_q == S_REQ) begin
      rq_valid = cur_live && !err_q;
      rq_write = write_q;
      rq_addr  = {seg_addr_q[63:2], 2'b0};
      rq_len   = 8'(reach >> LB);
    end
  end

  assign rq_ready = !ax_q && (state_q == S_GET ? out_q == '0 : out_q != n_t'(OUT));
  assign rq_take  = rq_valid && rq_ready;

  assign m_axi_awvalid = ax_q && ax_write_q;
  assign m_axi_arvalid = ax_q && !ax_write_q;
  assign m_axi_araddr  = m_axi_awaddr;
  assign m_axi_arlen   = m_axi_awlen;
  assign m_axi_awsize  = 3'(LB);
  assign m_axi_arsize  = 3'(LB);
  assign m_axi_awburst = 2'b01;  // INCR
  assign m_axi_arburst = 2'b01;
  assign m_axi_bready  = 1'b1;
  assign m_axi_rready  = 1'b1;

  assign m_axi_aruser = m_axi_awuser;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      ax_q  <= 1'b0;
      out_q <= '0;
    end else begin
      if ((m_axi_awvalid && m_axi_awready) || (m_axi_arvalid && m_axi_arready)) ax_q <= 1'b0;
      if (rq_take) begin
        ax_q         <= 1'b1;
        m_axi_awuser <= 3'(cf);
        ax_write_q   <= rq_write;
        m_axi_awaddr <= rq_addr;
        m_axi_awlen  <= rq_len;
      end
      out_q <= out_q + n_t'(rq_take) - n_t'(m_axi_bvalid) - n_t'(m_axi_rvalid && m_axi_rlast);
    end
  end

  // The operation's bursts, oldest first: moved_q bytes of the head one
  // done, beat_n more on this beat from lane beat_lane.
  typedef struct packed {
    lane_t       lane;
    logic [12:0] len;
  } burst_t;

  logic        push, pop, r_beat, w_beat;
  burst_t      burst;
  n_t          bursts;
  logic [12:0] moved_q, rest;
  lane_t       beat_lane;
  count_t      beat_n;

  assign push      = rq_take && state_q == S_REQ;
  assign beat_lane = moved_q == '0 ? burst.lane : '0;
  assign rest      = burst.len - moved_q;
  assign beat_n    = rest < 13'(B - int'(beat_lane)) ? count_t'(rest)
                                                     : count_t'(B - int'(beat_lane));
  assign pop       = (r_beat && m_axi_rlast) || (w_beat && rest == 13'(beat_n));

  // Never full: no more than OUT bursts are in flight.
  fifo #(
      .T    (burst_t),
      .DEPTH(OUT)
  ) u_bursts (
      .clk,
      .rst_n,
      .push,
      .wdata('{lane: seg_addr_q[LB-1:0], len: chunk}),
      .pop,
      .head (burst),
      .count(bursts)
  );

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      moved_q <= '0;
    end else if (pop) begin
      moved_q <= '0;
    end else if (r_beat || w_beat) begin
      moved_q <= moved_q + 13'(beat_n);
    end
  end

  // Reads: a beat rotates to follow the acc_n_q bytes in acc_q, and each
  // full beat goes out, the operation's last on its last burst's RLAST.
  logic              r_bad, r_end, flush_q;
  logic [DATA_W-1:0] acc_q, rot, merged;
  lane_t             acc_n_q;
  count_t            total;

  assign r_beat = m_axi_rvalid && state_q != S_GET_DATA;
  assign r_bad  = err_q || m_axi_rresp[1];
  assign r_end  = m_axi_rlast && bursts == n_t'(1) && state_q == S_DRAIN;
  assign rot    = rotl(m_axi_rdata, acc_n_q - beat_lane);
  assign merged = acc_q & ~(ONES << {acc_n_q, 3'b0}) | rot & ONES << {acc_n_q, 3'b0};
  assign total  = count_t'(acc_n_q) + beat_n;

  assign rs_valid = (r_beat && !r_bad && (total >= count_t'(B) || r_end)) || flush_q;
  assign rs_data  = flush_q ? acc_q : merged;

  // Writes: the stream's beats wait in w_buf_q, the oldest in w_head_q from
  // byte w_pos_q, w_have_q bytes in all; ws_left_q bytes are still to come.
  // A bus beat takes the oldest's bytes from w_pos_q, then the next's.
  logic [DATA_W-1:0] w_buf_q[2], w_src;
  logic              w_head_q, w_valid, ws_take;
  lane_t             w_pos_q;
  logic [LB+1:0]     w_have_q;
  logic [31:0]       ws_left_q;
  count_t            w_end, ws_n;

  assign w_valid = write_q && bursts != '0 && w_have_q >= (LB+2)'(beat_n);
  assign w_beat  = w_valid && m_axi_wready;
  assign w_src   = w_buf_q[w_head_q] & ONES << {w_pos_q, 3'b0} |
                   w_buf_q[!w_head_q] & ~(ONES << {w_pos_q, 3'b0});
  assign w_end   = count_t'(w_pos_q) + beat_n;
  assign ws_n    = ws_left_q < 32'(B) ? count_t'(ws_left_q) : count_t'(B);

  assign ws_ready = write_q && state_q inside {S_LOAD, S_SEEK, S_REQ, S_DRAIN} &&
                    ws_left_q != '0 && (LB+2)'(w_pos_q) + w_have_q <= (LB+2)'(B);
  assign ws_take  = ws_valid && ws_ready;

  // The used ring's fields, each DW repeated across the beat.
  logic [31:0] put_dw;

  always_comb begin
    case (put_q)
      P_ID:    put_dw = {16'd0, head_q};
      P_LEN:   put_dw = written_q;
      default: put_dw = {used_idx + 16'd1, 16'd0};
    endcase
  end

  always_comb begin
    if (state_q == S_PUT_DATA) begin
      m_axi_wvalid = 1'b1;
      m_axi_wdata  = {(B / 4){put_dw}};
      m_axi_wstrb  = B'(put_q == P_IDX ? 4'b1100 : 4'b1111) << {put_addr[LB-1:2], 2'b0};
      m_axi_wlast  = 1'b1;
    end else begin
      m_axi_wvalid = w_valid;
      m_axi_wdata  = rotl(w_src, beat_lane - w_pos_q);
      m_axi_wstrb  = {B{1'b1}} << beat_lane & ~({B{1'b1}} << (count_t'(beat_lane) + beat_n));
      m_axi_wlast  = rest == 13'(beat_n);
    end
  end

  // A ring read's beat, shifted to its field.
  logic         ring_beat;
  logic [127:0] ring;
  logic [63:0]  desc_addr;
  logic [31:0]  desc_len;
  logic [15:0]  field, desc_flags, desc_next;

  assign ring_beat  = state_q == S_GET_DATA && m_axi_rvalid;
  assign ring       = 128'(m_axi_rdata >> {get_addr[LB-1:1], 4'd0});
  assign field      = ring[15:0];
  assign desc_addr  = ring[63:0];
  assign desc_len   = ring[95:64];
  assign desc_flags = ring[111:96];
  assign desc_next  = ring[127:112];

  // The descriptor cache: each entry's address and length.
  logic          cache_we, cache_re;
  logic [CW-1:0] cache_addr;
  logic [95:0]   cache_wdata, cache_rdata;

  assign cache_we    = ring_beat && get_q == G_DESC && !m_axi_rresp[1];
  assign cache_re    = state_q == S_LOAD;
  assign cache_addr  = state_q == S_LOAD ? idx_q[CW-1:0] : ndesc_q[CW-1:0];
  assign cache_wdata = {desc_len, desc_addr};

  spram #(
      .WORDS(QSIZE),
      .W    (96)
  ) u_cache (
      .clk  (clk),
      .we   (cache_we),
      .re   (cache_re),
      .addr (cache_addr),
      .wdata(cache_wdata),
      .rdata(cache_rdata)
  );

  logic [31:0] c_len;
  logic [63:0] c_addr;
  logic [CW:0] part_end;
  logic        fail, done, past_end;

  assign c_addr   = cache_rdata[63:0];
  assign c_len    = cache_rdata[95:64];
  assign part_end = write_q ? ndesc_q : nread_q;

  always_comb begin
    fail = 1'b0;
    if (ring_beat) begin
      if (m_axi_rresp[1]) fail = 1'b1;
      else if (get_q == G_HEAD) fail = field >= size;
      else if (get_q == G_DESC)
        fail = 16'(ndesc_q) == size || desc_flags[DESC_F_INDIRECT] ||
               (desc_flags[DESC_F_NEXT] && desc_next >= size) ||
               (!desc_flags[DESC_F_WRITE] && seen_w_q);
    end
  end

  assign done     = ring_beat && !m_axi_rresp[1] && get_q == G_FLAGS;
  assign past_end = state_q == S_LOAD && idx_q == part_end;

  logic        interrupt;
  logic [15:0] cfg_vector;

  assign interrupt   = done && !field[0];  // VRING_AVAIL_F_NO_INTERRUPT
  assign cfg_vector  = config_vector[cf];
  assign needs_reset = NF'(fail) << cf;
  assign isr_queue   = NF'(interrupt) << cf;
  assign irq_valid   = (fail && cfg_vector != NO_VECTOR) || (interrupt && vector != NO_VECTOR);
  assign irq_fn      = 3'(cf);
  assign irq_vector  = fail ? cfg_vector[4:0] : vector[4:0];

  assign chain       = state_q inside {S_READY, S_LOAD, S_SEEK, S_REQ, S_DRAIN};
  assign chain_queue = 16'(cq_q);
  assign chain_rlen  = rlen_q;
  assign chain_wlen  = wlen_q;
  assign op_ready    = state_q == S_READY;
  assign op_done     = state_q == S_DRAIN && bursts == '0;
  assign op_err      = op_done && err_q;

  assign idle = state_q == S_IDLE && out_q == '0;
  assign busy = !idle || notified_q != '0 || kicked != '0 || waiting != '0;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q    <= S_IDLE;
      notified_q <= '0;
      flush_q    <= 1'b0;
      kick_q     <= '1;
      for (int q = 0; q < N; q++) begin
        avail_idx_q[q]  <= '0;
        last_avail_q[q] <= '0;
        used_idx_q[q]   <= '0;
      end
    end else begin
      notified_q <= notify;
      kick_q     <= kick_q | kick;

      flush_q <= 1'b0;
      if (r_beat) begin
        if (r_bad) err_q <= 1'b1;
        acc_q   <= total >= count_t'(B) ? rot : merged;
        acc_n_q <= total[LB-1:0];
        flush_q <= r_end && !r_bad && total > count_t'(B);
      end

      if (w_beat) begin
        w_pos_q <= w_end[LB-1:0];
        if (w_end[LB]) w_head_q <= !w_head_q;
      end
      if (ws_take) begin
        w_buf_q[w_have_q == '0 ? w_head_q : !w_head_q] <= ws_data;
        ws_left_q <= ws_left_q - 32'(ws_n);
      end
      w_have_q <= w_have_q + (ws_take ? (LB+2)'(ws_n) : '0) - (w_beat ? (LB+2)'(beat_n) : '0);

      case (state_q)
        S_IDLE: begin
          for (int q = 0; q < N; q++) begin
            if (!active[q]) begin
              kick_q[q]       <= 1'b1;
              avail_idx_q[q]  <= '0;
              last_avail_q[q] <= '0;
              used_idx_q[q]   <= '0;
            end
          end
          if (turn != '0) begin
            cq_q    <= index(turn);
            state_q <= S_GET;
            if ((turn & waiting) != '0) begin
              get_q <= G_HEAD;
            end else begin
              get_q               <= G_AVAIL;
              kick_q[index(turn)] <= kick[index(turn)];
            end
          end
        end

        S_GET: begin
          if (!cur_live) state_q <= S_IDLE;
          else if (rq_take) state_q <= S_GET_DATA;
        end

        S_GET_DATA: begin
          if (fail) begin
            state_q <= S_IDLE;
          end else if (ring_beat) begin
            case (get_q)
              G_AVAIL: begin
                avail_idx_q[cq_q] <= field;
                state_q           <= S_IDLE;
              end
              G_HEAD: begin
                head_q             <= field;
                next_q             <= field;
                ndesc_q            <= '0;
                nread_q            <= '0;
                seen_w_q           <= 1'b0;
                rlen_q             <= '0;
                wlen_q             <= '0;
                written_q          <= '0;
                last_avail_q[cq_q] <= last_avail + 16'd1;
                get_q              <= G_DESC;
                state_q            <= S_GET;
              end
              G_DESC: begin
                ndesc_q <= ndesc_q + 1'b1;
                if (desc_flags[DESC_F_WRITE]) begin
                  wlen_q   <= wlen_q + desc_len;
                  seen_w_q <= 1'b1;
                end else begin
                  rlen_q  <= rlen_q + desc_len;
                  nread_q <= nread_q + 1'b1;
                end
                next_q  <= desc_next;
                state_q <= desc_flags[DESC_F_NEXT] ? S_GET : S_READY;
              end
              default: state_q <= S_IDLE;
            endcase
          end
        end

        S_READY: begin
          if (!cur_live) begin
            state_q <= S_IDLE;
          end else if (fin) begin
            put_q   <= P_ID;
            state_q <= S_PUT;
          end else if (op_valid) begin
            write_q   <= op_write;
            err_q     <= 1'b0;
            idx_q     <= op_write ? nread_q : '0;
            skip_q    <= op_off;
            left_q    <= op_len;
            ws_left_q <= op_write ? op_len : '0;
            acc_n_q   <= '0;
            w_head_q  <= 1'b0;
            w_pos_q   <= '0;
            w_have_q  <= '0;
            state_q   <= op_len == '0 ? S_DRAIN : S_LOAD;
          end
        end

        S_LOAD: begin
          if (past_end) begin
            err_q   <= 1'b1;
            state_q <= S_DRAIN;
          end else begin
            state_q <= S_SEEK;
          end
        end

        S_SEEK: begin
          if (skip_q >= c_len) begin
            skip_q  <= skip_q - c_len;
            idx_q   <= idx_q + 1'b1;
            state_q <= S_LOAD;
          end else begin
            seg_addr_q <= c_addr + 64'(skip_q);
            seg_left_q <= c_len - skip_q;
            skip_q     <= '0;
            state_q    <= S_REQ;
          end
        end

        S_REQ: begin
          if (!cur_live || err_q) begin
            err_q   <= 1'b1;
            state_q <= S_DRAIN;
          end else if (rq_take) begin
            seg_addr_q <= seg_addr_q + 64'(chunk);
            seg_left_q <= seg_left_q - 32'(chunk);
            left_q     <= left_q - 32'(chunk);
            if (write_q) written_q <= written_q + 32'(chunk);
            if (left_q == 32'(chunk)) begin
              state_q <= S_DRAIN;
            end else if (seg_left_q == 32'(chunk)) begin
              idx_q   <= idx_q + 1'b1;
              state_q <= S_LOAD;
            end
          end
        end

        S_DRAIN: if (op_done) state_q <= S_READY;

        S_PUT: begin
          if (!cur_live) state_q <= S_IDLE;
          else if (rq_take) state_q <= S_PUT_DATA;
        end

        S_PUT_DATA: begin
          if (m_axi_wready) begin
            case (put_q)
              P_ID: begin
                put_q   <= P_LEN;
                state_q <= S_PUT;
              end
              P_LEN: begin
                put_q   <= P_IDX;
                state_q <= S_PUT;
              end
              default: begin
                used_idx_q[cq_q] <= used_idx + 16'd1;
                get_q            <= G_FLAGS;
                state_q          <= S_GET;
              end
            endcase
          end
        end

        default: state_q <= S_IDLE;
      endcase
    end
  end

endmodule
