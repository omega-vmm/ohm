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
//
// Without its function's Bus Master Enable a queue begins no read: what it was
// notified of waits, and is read once that is set. A read already begun when it
// is cleared fails, as any may.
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
    input  logic [NF-1:0]            bus_master,
    input  logic [N-1:0]             on,
    input  logic [15:0]              q_size[N],
    input  logic [15:0]              q_mask[N],  // its size, less one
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
  logic [N-1:0] kick_q, flags_q, heads, ready, ready_q, turn, turn_q, off_q;
  logic [N-1:0] for_heads_q;  // turn_q, if it is heads that are read
  logic [15:0]  avail_q[N], next_q[N], freed_q[N];

  for (genvar q = 0; q < N; q++) begin : g_q
    assign heads[q] = next_q[q] != avail_q[q] && next_q[q] - freed_q[q] < 16'(CHAINS);
    assign ready[q] = on[q] && bus_master[q/NQ] && (kick_q[q] || flags_q[q] || heads[q]);
  end

  // The queues' reads: whose turn it is, then what it has, then of what and
  // where, then of how many heads: the least of those of the beat, those
  // left, the chains free and those to the ring's end. Q_WAIT is for ready_q
  // to follow.
  typedef enum logic [2:0] {Q_PICK, Q_LOAD, Q_CALC, Q_MIN, Q_LEAST, Q_REQ, Q_WAIT} pick_t;

  pick_t         pick_q;
  get_t          get_q;
  logic          q_on_q, q_req_q;
  logic [16:0]   into_q;  // the halfword of the available ring to read
  logic [QW-1:0] q_q;
  logic [63:1]   q_addr_q, driver_q;
  logic [15:0]   avail_at_q, next_at_q, freed_at_q, mask_q, at_q;
  logic [15:0]   left_q, room_q, ring_q, beat_n, few_q;
  logic [HW:0]   some_q, n_q;
  logic [NF-1:0] fn_ready, fn_turn;
  step_t         t_q;  // a chain's step, and its table
  logic [63:4]   t_table_q;
  logic [63:0]   ring_at, step_at;

  rr_arb #(
      .N(NF)
  ) u_fns (
      .clk,
      .rst_n,
      .req  (fn_ready & {NF{pick_q == Q_PICK}}),
      .grant(fn_turn)
  );

  for (genvar f = 0; f < NF; f++) begin : g_turn
    assign fn_ready[f] = ready_q[f*NQ+:NQ] != '0;

    rr_arb #(
        .N(NQ)
    ) u_queues (
        .clk,
        .rst_n,
        .req  (ready_q[f*NQ+:NQ] & {NQ{fn_turn[f]}}),
        .grant(turn[f*NQ+:NQ])
    );
  end

  // Each a cycle behind what it adds: as Q_MIN has it, and t_sum_q says.
  virtio_plus u_ring_at (
      .clk,
      .a  ({1'b0, driver_q}),
      .b  (32'(into_q)),
      .sum(ring_at)
  );

  virtio_plus u_step_at (
      .clk,
      .a  ({4'd0, t_table_q}),
      .b  (32'(t_q.idx)),
      .sum(step_at)
  );

  assign beat_n = 16'(B / 2) - 16'(ring_at[LB-2:0]);

  // The chains' reads: each step waits its turn in a FIFO that has room for
  // every chain's.
  logic        step_push, step_some, step_v, step_pop, s_v_q, s_up_q, s_drop, s_load, t_v_q, t_sum_q;
  step_t       step_in, push_step_q, step, s_q;
  logic        push_q;  // step_push and step_in, a cycle late
  logic [63:4] s_addr_q;

  virtio_fifo #(
      .W    ($bits(step_t)),
      .DEPTH((1 << QW) * CHAINS)
  ) u_steps (
      .clk,
      .rst_n,
      .push (push_q),
      .wdata(push_step_q),
      /* verilator lint_off PINCONNECTEMPTY */
      .full (),
      /* verilator lint_on PINCONNECTEMPTY */
      .some (step_some),
      .valid(step_v),
      .head (step),
      .pop  (step_pop)
  );

  // A step of a function that is down has nothing to read.
  assign s_drop = s_v_q && !s_up_q;

  // One or the other, in turn, while the FIFO has room for its beat.
  logic                       q_req, take, take_s, last_s_q, room;
  logic [$clog2(READS+1)-1:0] open_q;
  read_t                      read_in, rd;
  logic                       rd_v, rd_pop, beat_v, beat_err;
  logic [DATA_W-1:0]          beat;

  assign q_req    = q_req_q;
  assign ar_valid = room && (q_req || (s_v_q && s_up_q));
  assign take_s   = s_v_q && s_up_q && (!q_req || !last_s_q);
  assign take     = ar_valid && ar_ready;
  assign ar_addr  = take_s ? {s_addr_q, 4'd0} : {q_addr_q[63:2], 2'd0};
  assign ar_fn    = 3'(fn(take_s ? s_q.qid : q_q));
  assign s_load   = t_v_q && t_sum_q && (!s_v_q || s_drop || (take && take_s));
  assign step_pop = step_v && (!t_v_q || s_load);

  always_comb begin
    read_in = '{
        get:   get_q,
        qid: q_q,
        slot:  next_at_q[SW-1:0],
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
  logic           avail_we_q;  // an available index read
  logic [QW-1:0]  avail_of_q;
  logic [15:0]    avail_in_q;
  logic           first_q;  // it starts here
  logic           is_heads_q, is_desc_q;  // what the oldest beat is
  logic           long_q;  // the chain has all its queue may already
  logic [127:0]   item_q;
  walk_t          walk_q, walk, walked_to;
  desc_t          desc;
  logic           indirect;
  // What the queue of the oldest beat has, as of a cycle before.
  logic [15:0]    size, vector, cfg_vector;
  logic           rd_up_q;
  walk_t          walk_in, slot_walk;
  logic [15:0]    field;
  logic [15:0]    near_q[1<<DW];  // the index so many after idx_q
  logic [(1<<DW)-1:0] here_q, hit;  // it would be in the beat, and is the next
  logic [DW-1:0]  ahead;
  logic [FW-1:0]  rf;
  logic           doing, good, bad, in_beat, chain_end, chain_on, item_last;

  assign rf    = fn(rd.qid);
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

  // As the item is taken from the beat: a chain's first, one after others, or
  // another of the same beat.
  always_comb begin
    walk_in = walk_q;
    if (load_q) walk_in = slot_walk;
    else if (first_q) walk_in = '{head: rd.idx, wfirst: '0, has_w: 1'b0, count: '0, rlen: '0, wlen: '0};
  end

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
    if (is_heads_q && field >= size) bad = 1'b1;
    if (is_desc_q && (long_q || indirect || (desc.more && desc.next >= size) ||
                      (!desc.write && walk.has_w))) bad = 1'b1;
  end

  // Whether the descriptor after this one came in the same beat.
  always_comb begin
    hit   = '0;
    ahead = '0;
    for (int i = 1; i < 1 << DW; i++) begin
      hit[i] = desc.next == near_q[i] && here_q[i];
      if (hit[i]) ahead |= DW'(i);
    end
  end

  assign in_beat = hit != '0;

  assign good      = doing && rd_up_q && !bad;
  assign chain_end = good && is_desc_q && !desc.more;
  assign chain_on  = good && is_desc_q && desc.more && !in_beat;
  // One that is bad brings its function down before another of its beat is
  // looked at, which is then the last, whatever it is.
  assign item_last = is_heads_q ? n_left_q == (HW+1)'(1)
                                       : !(rd_up_q && is_desc_q && desc.more && in_beat);
  assign rd_pop    = doing && item_last;

  assign step_push = chain_on || (good && is_heads_q);
  assign step_in = '{
      qid: rd.qid,
      slot:  slot_q,
      idx:   rd.get == G_HEADS ? field[CW-1:0] : desc.next[CW-1:0],
      first: rd.get == G_HEADS
  };

  // What is kept of it is kept a cycle late: a chain is given, or its next
  // step's beat comes, after that.
  logic             slot_we_q;
  logic [QW+SW-1:0] slot_at_q;
  walk_t            slot_in_q;
  logic             ended_q;
  logic             gone_q;  // the chain at taken_q is given out

  always_ff @(posedge clk) begin
    store_we   <= rst_n && good && is_desc_q;
    store_addr <= {rd.qid, idx_q};
    store_desc <= desc;
    slot_we_q  <= rst_n && good && is_desc_q && !(desc.more && in_beat);
    ended_q    <= rst_n && chain_end;
    slot_at_q  <= {rd.qid, slot_q};
    slot_in_q  <= walked_to;
  end

  // Each chain's slot: while it is read, how far; then, for what takes it.
  logic          walk_re;
  logic [QW+SW-1:0] taken_q;

  assign walk_re   = take_q == P_IDLE && rd_v && beat_v && rd.get == G_DESC && !rd.first;
  assign slot_busy = walk_re;

  sdpram #(
      .WORDS((1 << QW) * CHAINS),
      .W    ($bits(walk_t))
  ) u_slots (
      .clk,
      .we   (slot_we_q),
      .waddr(slot_at_q),
      .wdata(slot_in_q),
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

  assign broke      = doing && rd_up_q && bad;
  assign interrupt  = good && rd.get == G_FLAGS && !field[0];  // VRING_AVAIL_F_NO_INTERRUPT

  always_ff @(posedge clk) begin
    size       <= q_size[rd.qid];
    vector     <= q_vector[rd.qid];
    cfg_vector <= config_vector[rf];
    rd_up_q    <= up[rf] && !fail[rf];
    irq_fn     <= 3'(rf);
    irq_vector <= broke ? cfg_vector[4:0] : vector[4:0];
    if (!rst_n) begin
      fail      <= '0;
      isr_queue <= '0;
      irq_valid <= 1'b0;
    end else begin
      fail      <= NF'(broke) << rf;
      isr_queue <= NF'(interrupt) << rf;
      irq_valid <= (broke && cfg_vector != NO_VECTOR) || (interrupt && vector != NO_VECTOR);
    end
  end

  // A read of a queue counts from its request until its beat is taken, and a
  // chain from its head until it is read or dropped.
  always_comb begin
    began_read  = NF'(take && !take_s) << fn(q_q);
    began_chain = NF'(good && is_heads_q) << rf;
    ended       = NF'(rd_pop && !chain_on) << rf;
    dropped     = NF'(s_drop) << fn(s_q.qid);
  end

  assign work = ready != '0 || pick_q != Q_PICK || step_some || push_q || avail_we_q || ended_q || store_we || t_v_q || s_v_q || open_q != '0 ||
                fail != '0 || isr_queue != '0 || irq_valid;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      pick_q   <= Q_PICK;
      take_q   <= P_IDLE;
      q_req_q  <= 1'b0;
      push_q   <= 1'b0;
      gone_q   <= 1'b0;
      avail_we_q <= 1'b0;
      s_v_q    <= 1'b0;
      t_v_q    <= 1'b0;
      t_sum_q  <= 1'b0;
      last_s_q <= 1'b0;
      open_q   <= '0;
      room     <= 1'b0;
      walked   <= '0;
      kick_q   <= '1;
      flags_q  <= '0;
      for (int q = 0; q < N; q++) begin
        avail_q[q] <= '0;
        next_q[q]  <= '0;
        freed_q[q] <= '0;
      end
    end else begin
      room   <= open_q < ($clog2(READS+1))'(READS - 1) ||
                (open_q == ($clog2(READS+1))'(READS - 1) && !take);
      open_q <= open_q + ($clog2(READS+1))'(take) - ($clog2(READS+1))'(rd_pop);
      // A cycle late, which its queue's next is chosen after.
      gone_q <= slot_re && !walk_re;
      if (gone_q) walked[taken_q[SW+:QW]][taken_q[SW-1:0]] <= 1'b0;
      ready_q <= ready;
      q_on_q <= on[q_q];
      off_q  <= ~on;
      s_up_q <= s_load ? up[fn(t_q.qid)] : up[fn(s_q.qid)];
      if (slot_re && !walk_re) taken_q <= slot_addr;

      // The queues' reads.
      case (pick_q)
        Q_PICK: begin
          q_q    <= index(turn);
          turn_q <= turn;
          if (turn != '0) pick_q <= Q_LOAD;
        end
        Q_LOAD: begin
          get_q      <= flags_q[q_q] ? G_FLAGS : kick_q[q_q] ? G_AVAIL : G_HEADS;
          avail_at_q <= avail_q[q_q];
          next_at_q  <= next_q[q_q];
          freed_at_q <= freed_q[q_q];
          mask_q     <= q_mask[q_q];
          at_q       <= next_q[q_q] & q_mask[q_q];
          into_q     <= flags_q[q_q] ? '0 : kick_q[q_q] ? 17'd1 : 17'(next_q[q_q] & q_mask[q_q]) + 17'd2;
          driver_q   <= q_driver[q_q];
          pick_q     <= Q_CALC;
        end
        Q_CALC: begin
          left_q <= avail_at_q - next_at_q;
          room_q <= 16'(CHAINS) - (next_at_q - freed_at_q);
          ring_q <= mask_q - at_q + 16'd1;
          for_heads_q <= get_q == G_HEADS ? turn_q : '0;
          pick_q <= Q_MIN;
        end
        Q_MIN: begin
          q_addr_q <= ring_at[62:0];
          some_q <= left_q < beat_n ? left_q[HW:0] : beat_n[HW:0];
          few_q  <= room_q < ring_q ? room_q : ring_q;
          pick_q <= Q_LEAST;
        end
        Q_LEAST: begin
          n_q     <= few_q < 16'(some_q) ? few_q[HW:0] : some_q;
          q_req_q <= q_on_q;
          pick_q  <= Q_REQ;
        end
        Q_REQ: begin
          if (!q_on_q || (take && !take_s)) begin
            pick_q  <= Q_WAIT;
            q_req_q <= 1'b0;
          end
          if (take && !take_s) begin
            case (get_q)
              G_FLAGS: flags_q <= flags_q & ~turn_q;
              G_AVAIL: kick_q <= kick_q & ~turn_q;
              default: ;  // next_q, below
            endcase
          end
        end
        default: pick_q <= Q_PICK;
      endcase

      // The chains' reads.
      if (take) last_s_q <= take_s;
      t_sum_q <= t_v_q && !s_load;
      if (step_pop) begin
        t_v_q     <= 1'b1;
        t_q       <= step;
        t_table_q <= q_desc[step.qid];
      end else if (s_load) begin
        t_v_q <= 1'b0;
      end
      if (s_load) begin
        s_v_q    <= 1'b1;
        s_q      <= t_q;
        s_addr_q <= step_at[59:0];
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
          first_q  <= rd.first;
          is_heads_q <= rd.get == G_HEADS;
          is_desc_q  <= rd.get == G_DESC;
          if (rd_v && beat_v) take_q <= P_ITEM;
        end
        P_ITEM: begin
          item_q <= 128'(beat >> {lane_q, 4'd0});
          for (int i = 0; i < 1 << DW; i++) begin
            near_q[i] <= 16'(idx_q) + 16'(i);
            here_q[i] <= i + int'(lane_q[HW-1:3]) < 1 << DW;
          end
          load_q  <= 1'b0;
          first_q <= 1'b0;
          walk_q <= walk_in;
          long_q <= 16'(walk_in.count) >= size || walk_in.count == (CW+1)'(QSIZE);
          take_q <= P_DO;
        end
        default: begin
          walk_q   <= walked_to;
          n_left_q <= n_left_q - 1'b1;
          if (is_heads_q) begin
            slot_q <= slot_q + 1'b1;
            lane_q <= lane_q + 1'b1;
          end else begin
            idx_q  <= desc.next[CW-1:0];
            lane_q <= lane_q + {ahead, 3'd0};
          end
          take_q <= item_last ? P_IDLE : P_ITEM;
        end
      endcase
      push_q      <= step_push;
      push_step_q <= step_in;
      avail_we_q  <= good && rd.get == G_AVAIL;
      avail_of_q <= rd.qid;
      avail_in_q  <= field;
      if (avail_we_q) avail_q[avail_of_q] <= avail_in_q;
      if (ended_q) walked[slot_at_q[SW+:QW]][slot_at_q[SW-1:0]] <= 1'b1;

      for (int q = 0; q < N; q++) begin
        if (take && !take_s && for_heads_q[q]) next_q[q] <= next_at_q + 16'(n_q);
        if (kick[q]) kick_q[q] <= 1'b1;
        if (published[q]) flags_q[q] <= 1'b1;
        if (freed[q]) freed_q[q] <= freed_q[q] + 16'd1;
        if (off_q[q]) begin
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

  logic unused;
  assign unused = ^{ring_at[63], step_at[63:60]};

endmodule
