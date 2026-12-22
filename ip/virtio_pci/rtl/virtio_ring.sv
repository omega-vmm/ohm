// What the engine reads of its queues: the available index, once a queue is
// on and after each notify; the heads up to it, as many at once as a beat
// holds and the queue has chains free; each chain's descriptors; and the
// available flags, once a used index is out, to decide on an interrupt.
//
// Each read is a beat, up to READS under way, answered in order into a FIFO,
// and taken from it an item, a head or a descriptor, at a time. So chains are
// read many at once, each a descriptor after another. The beat a descriptor
// comes in holds those after it, and the chain is followed through it before
// another is read. A chain read is put in slots, in its place among its
// queue's CHAINS, those of available indices alike modulo CHAINS; its
// descriptors go out on store_*, each at its index in its queue's table.
//
// Reads of queues and of descriptors take turns, and so do functions and each
// one's queues. A chain's step waits behind one of each other chain's.
//
// A head or next index past the queue, a chain longer than it, an indirect
// descriptor, a readable descriptor after a writable one, or a failed read is
// a failure of the function, on fail. What comes for a function not up is
// dropped.
module virtio_ring
  import virtio_pkg::*;
#(
    parameter int NF,
    parameter int NQ,
    parameter int QSIZE,
    parameter int CHAINS,
    parameter int READS,
    parameter int DATA_W,
    localparam int N  = NF * NQ,
    localparam int QW = N > 1 ? $clog2(N) : 1,
    localparam int SW = $clog2(CHAINS),
    localparam int CW = $clog2(QSIZE)
) (
    input  logic                     clk,
    input  logic                     rst_n,

    input  logic [NF-1:0]            up,
    input  logic [N-1:0]             on,
    input  logic [15:0]              q_size[N],
    input  logic [15:0]              q_vector[N],
    input  logic [63:4]              q_desc[N],
    input  logic [63:1]              q_driver[N],
    input  logic [NF-1:0][15:0]      config_vector,
    input  logic [N-1:0]             kick,
    input  logic [N-1:0]             published,  // a used index is out
    input  logic [N-1:0]             freed,      // a chain is used

    output logic [NF-1:0]            fail,
    output logic [NF-1:0]            isr_queue,
    output logic                     irq_valid,
    output pcie_pkg::fn_t            irq_fn,
    output logic [4:0]               irq_vector,

    output logic                     ar_valid,
    input  logic                     ar_ready,
    output logic [63:0]              ar_addr,
    output pcie_pkg::fn_t            ar_fn,
    input  logic                     r_valid,
    input  logic [DATA_W-1:0]        r_data,
    input  logic                     r_err,

    // The chains read, and each one's; none is read while slot_busy.
    output logic [N-1:0][CHAINS-1:0] walked,
    input  logic [N-1:0][CHAINS-1:0] taken,
    output logic                     slot_busy,
    input  logic                     slot_re,
    input  logic [QW+SW-1:0]         slot_addr,
    output chain_t                   slot_chain,

    output logic                     store_we,
    output logic [QW+CW-1:0]         store_addr,
    output desc_t                    store_desc,

    // Work begun and ended, for the functions' counts, and whether there is
    // any.
    output logic [NF-1:0]            began_read,
    output logic [NF-1:0]            began_chain,
    output logic [NF-1:0]            ended,
    output logic [NF-1:0]            dropped,
    output logic                     work
);

  localparam int B  = DATA_W / 8;
  localparam int LB = $clog2(B);
  localparam int HW = LB - 1;  // a halfword of a beat
  localparam int FW = NF > 1 ? $clog2(NF) : 1;
  localparam int DW = LB - 4;  // a descriptor of a beat

  typedef enum logic [1:0] {G_AVAIL, G_HEADS, G_DESC, G_FLAGS} get_t;

  // A read: of n heads from the chain in slot, or of the descriptor idx of
  // that chain, its first if so.
  typedef struct packed {
    get_t          get;
    logic [QW-1:0] qid;
    logic [SW-1:0] slot;
    logic [CW-1:0] idx;
    logic          first;
    logic [HW-1:0] lane;
    logic [HW:0]   n;
  } read_t;

  // A chain's next step.
  typedef struct packed {
    logic [QW-1:0] qid;
    logic [SW-1:0] slot;
    logic [CW-1:0] idx;
    logic          first;
  } step_t;

  // A chain as far as it is read.
  typedef struct packed {
    logic [CW-1:0] head;
    logic [CW-1:0] wfirst;
    logic          has_w;
    logic [CW:0]   count;
    logic [31:0]   rlen;
    logic [31:0]   wlen;
  } walk_t;

  function automatic logic [FW-1:0] fn(input logic [QW-1:0] q);
    return FW'(int'(q) / NQ);
  endfunction

  function automatic logic [QW-1:0] index(input logic [N-1:0] onehot);
    index = '0;
    for (int q = 0; q < N; q++) if (onehot[q]) index |= QW'(q);
  endfunction

  // Each qid: the available index as last read, the next head to read, and
  // the chains used.
  logic [N-1:0] kick_q, flags_q, heads, ready, turn;
  logic [15:0]  avail_q[N], next_q[N], freed_q[N];

  for (genvar q = 0; q < N; q++) begin : g_q
    assign heads[q] = next_q[q] != avail_q[q] && next_q[q] - freed_q[q] < 16'(CHAINS);
    assign ready[q] = on[q] && (kick_q[q] || flags_q[q] || heads[q]);
  end

  // The queues' reads: whose turn it is, then of what, then where.
  typedef enum logic [1:0] {Q_PICK, Q_CALC, Q_MIN, Q_REQ} pick_t;

  pick_t         pick_q;
  get_t          get_q, get;
  logic [QW-1:0] q_q;
  logic [63:1]   q_addr_q;
  logic [15:0]   left_q, room_q, ring_q, at;
  logic [HW:0]   n, n_q;
  logic [NF-1:0] fn_ready, fn_turn;

  rr_arb #(
      .N(NF)
  ) u_fns (
      .clk,
      .rst_n,
      .req  (fn_ready & {NF{pick_q == Q_PICK}}),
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

  assign at  = next_q[q_q] & (q_size[q_q] - 16'd1);
  assign get = flags_q[q_q] ? G_FLAGS : kick_q[q_q] ? G_AVAIL : G_HEADS;

  always_comb begin
    logic [15:0] m;
    m = 16'(B / 2) - 16'(q_addr_q[LB-1:1]);
    if (left_q < m) m = left_q;
    if (room_q < m) m = room_q;
    if (ring_q < m) m = ring_q;
    n = m[HW:0];
  end

  // The chains' reads: each step waits its turn in a FIFO that has room for
  // every chain's.
  logic        step_push, step_some, step_v, step_pop, s_v_q, s_up, s_drop;
  step_t       step_in, step, s_q;
  logic [63:4] s_addr_q;

  virtio_fifo #(
      .W    ($bits(step_t)),
      .DEPTH((1 << QW) * CHAINS)
  ) u_steps (
      .clk,
      .rst_n,
      .push (step_push),
      .wdata(step_in),
      /* verilator lint_off PINCONNECTEMPTY */
      .full (),
      /* verilator lint_on PINCONNECTEMPTY */
      .some (step_some),
      .valid(step_v),
      .head (step),
      .pop  (step_pop)
  );

  // A step of a function that is down has nothing to read.
  assign s_up   = up[fn(s_q.qid)];
  assign s_drop = s_v_q && !s_up;

  // One or the other, in turn, while the FIFO has room for its beat.
  logic                       q_req, take, take_s, last_s_q, room;
  logic [$clog2(READS+1)-1:0] open_q;
  read_t                      read_in, rd;
  logic                       rd_v, rd_pop, beat_v, beat_err;
  logic [DATA_W-1:0]          beat;

  assign q_req    = pick_q == Q_REQ && on[q_q];
  assign room     = open_q != ($clog2(READS+1))'(READS);
  assign ar_valid = room && (q_req || (s_v_q && s_up));
  assign take_s   = s_v_q && s_up && (!q_req || !last_s_q);
  assign take     = ar_valid && ar_ready;
  assign ar_addr  = take_s ? {s_addr_q, 4'd0} : {q_addr_q[63:2], 2'd0};
  assign ar_fn    = 3'(fn(take_s ? s_q.qid : q_q));
  assign step_pop = step_v && (!s_v_q || s_drop || (take && take_s));

  always_comb begin
    read_in = '{
        get:   get_q,
        qid: q_q,
        slot:  next_q[q_q][SW-1:0],
        idx:   '0,
        first: 1'b0,
        lane:  q_addr_q[LB-1:1],
        n:     n_q
    };
    if (take_s) begin
      read_in.get   = G_DESC;
      read_in.qid = s_q.qid;
      read_in.slot  = s_q.slot;
      read_in.idx   = s_q.idx;
      read_in.first = s_q.first;
      read_in.lane  = {s_addr_q[LB-1:4], 3'd0};
      read_in.n     = '0;
    end
  end

  virtio_fifo #(
      .W    ($bits(read_t)),
      .DEPTH(READS)
  ) u_reads (
      .clk,
      .rst_n,
      .push (take),
      .wdata(read_in),
      /* verilator lint_off PINCONNECTEMPTY */
      .full (),
      .some (),
      /* verilator lint_on PINCONNECTEMPTY */
      .valid(rd_v),
      .head (rd),
      .pop  (rd_pop)
  );

  virtio_fifo #(
      .W    (1 + DATA_W),
      .DEPTH(READS)
  ) u_beats (
      .clk,
      .rst_n,
      .push (r_valid),
      .wdata({r_err, r_data}),
      /* verilator lint_off PINCONNECTEMPTY */
      .full (),
      .some (),
      /* verilator lint_on PINCONNECTEMPTY */
      .valid(beat_v),
      .head ({beat_err, beat}),
      .pop  (rd_pop)
  );

  // The oldest beat, an item in two cycles: its bytes, then what they say.
  typedef enum logic [1:0] {P_IDLE, P_ITEM, P_DO} take_t;

  take_t          take_q;
  logic [HW-1:0]  lane_q;
  logic [HW:0]    n_left_q;
  logic [SW-1:0]  slot_q;
  logic [CW-1:0]  idx_q;
  logic           load_q;  // the chain so far comes from its slot
  logic [127:0]   item_q;
  walk_t          walk_q, walk, walked_to;
  desc_t          desc;
  logic           indirect;
  logic [15:0]    size, field, ahead;
  logic [FW-1:0]  rf;
  logic           doing, good, bad, in_beat, chain_end, chain_on, item_last;

  assign rf    = fn(rd.qid);
  assign size  = q_size[rd.qid];
  assign field = item_q[15:0];
  assign desc = '{
      addr:  item_q[63:0],
      len:   item_q[95:64],
      write: item_q[96 + DESC_F_WRITE],
      more:  item_q[96 + DESC_F_NEXT],
      next:  item_q[127:112]
  };
  assign indirect = item_q[96 + DESC_F_INDIRECT];
  assign walk     = walk_q;

  always_comb begin
    walked_to       = walk;
    walked_to.count = walk.count + 1'b1;
    if (desc.write) begin
      walked_to.wlen  = walk.wlen + desc.len;
      walked_to.has_w = 1'b1;
      if (!walk.has_w) walked_to.wfirst = idx_q;
    end else begin
      walked_to.rlen = walk.rlen + desc.len;
    end
  end

  assign doing = take_q == P_DO;

  always_comb begin
    bad = beat_err;
    case (rd.get)
      G_HEADS: if (field >= size) bad = 1'b1;
      G_DESC:
      if (16'(walk.count) >= size || walk.count == (CW+1)'(QSIZE) || indirect ||
          (desc.more && desc.next >= size) || (!desc.write && walk.has_w)) bad = 1'b1;
      default: ;
    endcase
  end

  // Whether the descriptor after this one came in the same beat.
  assign ahead   = desc.next - 16'(idx_q);
  assign in_beat = desc.next > 16'(idx_q) && ahead < 16'(1 << DW) - 16'(lane_q[HW-1:3]);

  assign good      = doing && up[rf] && !bad;
  assign chain_end = good && rd.get == G_DESC && !desc.more;
  assign chain_on  = good && rd.get == G_DESC && desc.more && !in_beat;
  assign item_last = rd.get == G_HEADS ? n_left_q == (HW+1)'(1)
                                       : !(good && rd.get == G_DESC && desc.more && in_beat);
  assign rd_pop    = doing && item_last;

  assign step_push = chain_on || (good && rd.get == G_HEADS);
  assign step_in = '{
      qid: rd.qid,
      slot:  slot_q,
      idx:   rd.get == G_HEADS ? field[CW-1:0] : desc.next[CW-1:0],
      first: rd.get == G_HEADS
  };

  assign store_we   = good && rd.get == G_DESC;
  assign store_addr = {rd.qid, idx_q};
  assign store_desc = desc;

  // Each chain's slot: while it is read, how far; then, for what takes it.
  walk_t         slot_walk;
  logic          walk_re;
  logic [QW+SW-1:0] taken_q;

  assign walk_re   = take_q == P_IDLE && rd_v && beat_v && rd.get == G_DESC && !rd.first;
  assign slot_busy = walk_re;

  sdpram #(
      .WORDS((1 << QW) * CHAINS),
      .W    ($bits(walk_t))
  ) u_slots (
      .clk,
      .we   (chain_end || chain_on),
      .waddr({rd.qid, slot_q}),
      .wdata(walked_to),
      .re   (walk_re || slot_re),
      .raddr(walk_re ? {rd.qid, rd.slot} : slot_addr),
      .rdata(slot_walk)
  );

  assign slot_chain = '{
      at: '{
          qid:  16'(taken_q[SW+:QW]),
          slot:   16'(taken_q[SW-1:0]),
          head:   16'(slot_walk.head),
          wfirst: 16'(slot_walk.wfirst),
          has_w:  slot_walk.has_w
      },
      rlen: slot_walk.rlen,
      wlen: slot_walk.wlen
  };

  // One event at most, as one item is taken at a time.
  logic        interrupt, broke;
  logic [15:0] vector, cfg_vector;

  assign broke      = doing && up[rf] && bad;
  assign interrupt  = good && rd.get == G_FLAGS && !field[0];  // VRING_AVAIL_F_NO_INTERRUPT
  assign vector     = q_vector[rd.qid];
  assign cfg_vector = config_vector[rf];
  assign fail       = NF'(broke) << rf;
  assign isr_queue  = NF'(interrupt) << rf;
  assign irq_valid  = (broke && cfg_vector != NO_VECTOR) || (interrupt && vector != NO_VECTOR);
  assign irq_fn     = 3'(rf);
  assign irq_vector = broke ? cfg_vector[4:0] : vector[4:0];

  // A read of a queue counts from its request until its beat is taken, and a
  // chain from its head until it is read or dropped.
  always_comb begin
    began_read  = NF'(take && !take_s) << fn(q_q);
    began_chain = NF'(good && rd.get == G_HEADS) << rf;
    ended       = NF'(rd_pop && !chain_on) << rf;
    dropped     = NF'(s_drop) << fn(s_q.qid);
  end

  assign work = ready != '0 || pick_q != Q_PICK || step_some || s_v_q || open_q != '0;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      pick_q   <= Q_PICK;
      take_q   <= P_IDLE;
      s_v_q    <= 1'b0;
      last_s_q <= 1'b0;
      open_q   <= '0;
      walked   <= '0;
      kick_q   <= '1;
      flags_q  <= '0;
      for (int q = 0; q < N; q++) begin
        avail_q[q] <= '0;
        next_q[q]  <= '0;
        freed_q[q] <= '0;
      end
    end else begin
      open_q <= open_q + ($clog2(READS+1))'(take) - ($clog2(READS+1))'(rd_pop);
      walked <= walked & ~taken;
      if (slot_re && !walk_re) taken_q <= slot_addr;

      // The queues' reads.
      case (pick_q)
        Q_PICK: begin
          q_q <= index(turn);
          if (turn != '0) pick_q <= Q_CALC;
        end
        Q_CALC: begin
          get_q  <= get;
          left_q <= avail_q[q_q] - next_q[q_q];
          room_q <= 16'(CHAINS) - (next_q[q_q] - freed_q[q_q]);
          ring_q <= q_size[q_q] - at;
          case (get)
            G_FLAGS: q_addr_q <= q_driver[q_q];
            G_AVAIL: q_addr_q <= q_driver[q_q] + 63'd1;
            default: q_addr_q <= q_driver[q_q] + 63'd2 + 63'(at);
          endcase
          pick_q <= Q_MIN;
        end
        Q_MIN: begin
          n_q    <= n;
          pick_q <= Q_REQ;
        end
        Q_REQ: begin
          if (!on[q_q]) begin
            pick_q <= Q_PICK;
          end else if (take && !take_s) begin
            pick_q <= Q_PICK;
            case (get_q)
              G_FLAGS: flags_q[q_q] <= 1'b0;
              G_AVAIL: kick_q[q_q] <= 1'b0;
              default: next_q[q_q] <= next_q[q_q] + 16'(n_q);
            endcase
          end
        end
      endcase

      // The chains' reads.
      if (take) last_s_q <= take_s;
      if (step_pop) begin
        s_v_q    <= 1'b1;
        s_q      <= step;
        s_addr_q <= q_desc[step.qid] + 60'(step.idx);
      end else if (s_drop || (take && take_s)) begin
        s_v_q <= 1'b0;
      end

      // What comes back.
      case (take_q)
        P_IDLE: begin
          lane_q   <= rd.lane;
          n_left_q <= rd.n;
          slot_q   <= rd.slot;
          idx_q    <= rd.idx;
          load_q   <= !rd.first;
          if (rd_v && beat_v) take_q <= P_ITEM;
        end
        P_ITEM: begin
          item_q <= 128'(beat >> {lane_q, 4'd0});
          load_q <= 1'b0;
          if (load_q) walk_q <= slot_walk;
          else if (rd.first && idx_q == rd.idx && lane_q == rd.lane)
            walk_q <= '{head: rd.idx, wfirst: '0, has_w: 1'b0, count: '0, rlen: '0, wlen: '0};
          take_q <= P_DO;
        end
        default: begin
          walk_q   <= walked_to;
          n_left_q <= n_left_q - 1'b1;
          if (rd.get == G_HEADS) begin
            slot_q <= slot_q + 1'b1;
            lane_q <= lane_q + 1'b1;
          end else begin
            idx_q  <= desc.next[CW-1:0];
            lane_q <= lane_q + {ahead[DW-1:0], 3'd0};
          end
          take_q <= item_last ? P_IDLE : P_ITEM;
        end
      endcase
      if (good && rd.get == G_AVAIL) avail_q[rd.qid] <= field;
      if (chain_end) walked[rd.qid][slot_q] <= 1'b1;

      for (int q = 0; q < N; q++) begin
        if (kick[q]) kick_q[q] <= 1'b1;
        if (published[q]) flags_q[q] <= 1'b1;
        if (freed[q]) freed_q[q] <= freed_q[q] + 16'd1;
        if (!on[q]) begin
          kick_q[q]  <= 1'b1;
          flags_q[q] <= 1'b0;
          walked[q]  <= '0;
          avail_q[q] <= '0;
          next_q[q]  <= '0;
          freed_q[q] <= '0;
        end
      end
    end
  end

endmodule
