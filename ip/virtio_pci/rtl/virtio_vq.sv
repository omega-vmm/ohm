// Split virtqueues, one descriptor chain at a time.
//
// A queue's available index is read when it comes up and on each notify
// pulse; notify_queue holds the queue from the next cycle. Chains are taken
// from the queues in want, lowest first, and opened with the total lengths of
// their readable and writable parts. Each operation moves op_len bytes from
// op_off within one part: taken on op_ready, ended by op_done, with op_err if
// a read fails or it runs past the part. rs_* and ws_* pack bytes four to a
// DW from the low byte, the last DW partial; rs_* has no ready. fin writes
// the used element (length: bytes written) and used index, then rereads the
// avail flags to decide on an interrupt.
//
// A head or next index past the queue, a chain longer than the queue, an
// indirect descriptor, a readable descriptor after a writable one, or a
// failed ring read sets needs_reset, raises the configuration vector and
// stops the queues.
module virtio_vq
  import virtio_pkg::*;
#(
    parameter int NQ,
    parameter int QSIZE
) (
    input  logic          clk,
    input  logic          rst_n,

    input  logic          live,
    input  logic [NQ-1:0] q_enable,
    input  logic [15:0]   q_size[NQ],
    input  logic [15:0]   q_vector[NQ],
    input  logic [63:4]   q_desc[NQ],
    input  logic [63:1]   q_driver[NQ],
    input  logic [63:2]   q_device[NQ],
    input  logic [15:0]   config_vector,
    input  logic          notify,
    input  logic [15:0]   notify_queue,
    output logic          needs_reset,
    output logic          isr_queue,

    output logic          m_axi_awvalid,
    input  logic          m_axi_awready,
    output logic [63:0]   m_axi_awaddr,
    output logic [7:0]    m_axi_awlen,
    output logic [2:0]    m_axi_awsize,
    output logic [1:0]    m_axi_awburst,
    output logic          m_axi_wvalid,
    input  logic          m_axi_wready,
    output logic [31:0]   m_axi_wdata,
    output logic [3:0]    m_axi_wstrb,
    output logic          m_axi_wlast,
    input  logic          m_axi_bvalid,
    output logic          m_axi_bready,
    output logic          m_axi_arvalid,
    input  logic          m_axi_arready,
    output logic [63:0]   m_axi_araddr,
    output logic [7:0]    m_axi_arlen,
    output logic [2:0]    m_axi_arsize,
    output logic [1:0]    m_axi_arburst,
    input  logic          m_axi_rvalid,
    output logic          m_axi_rready,
    input  logic [31:0]   m_axi_rdata,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [1:0]    m_axi_rresp,  // SLVERR or DECERR
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic          m_axi_rlast,
    output logic          irq_valid,
    output logic [4:0]    irq_vector,

    input  logic [NQ-1:0] want,
    output logic          chain,
    output logic [15:0]   chain_queue,
    output logic [31:0]   chain_rlen,
    output logic [31:0]   chain_wlen,
    output logic          op_ready,
    input  logic          op_valid,
    input  logic          op_write,
    input  logic [31:0]   op_off,
    input  logic [31:0]   op_len,
    input  logic          fin,
    output logic          op_done,
    output logic          op_err,
    output logic          rs_valid,
    output logic [31:0]   rs_data,
    input  logic          ws_valid,
    output logic          ws_ready,
    input  logic [31:0]   ws_data,

    output logic          idle,
    output logic          busy
);

  localparam int QW = NQ > 1 ? $clog2(NQ) : 1;
  localparam int CW = $clog2(QSIZE);

  // The ring and buffer accesses, a request of rq_len DWs at a time, each
  // a burst on m_axi_*: a write's data on wd_*, a read's on rd_*, rd_err
  // with rd_last ending a failed read.
  logic        rq_valid, rq_ready, rq_we, wd_valid, wd_ready, rd_valid, rd_last, rd_err;
  logic [63:2] rq_addr;
  logic [5:0]  rq_len;
  logic [3:0]  rq_first_be, rq_last_be;
  logic [31:0] wd_data, rd_data;

  typedef enum logic [3:0] {
    S_IDLE,
    S_GET,
    S_GET_DATA,
    S_READY,
    S_LOAD,
    S_SEEK,
    S_REQ,
    S_RD,
    S_WR,
    S_FLUSH,
    S_PUT,
    S_PUT_DATA
  } state_t;

  typedef enum logic [1:0] {G_AVAIL, G_HEAD, G_DESC, G_FLAGS} get_t;
  typedef enum logic [1:0] {P_ID, P_LEN, P_IDX} put_t;

  state_t state_q;
  get_t   get_q;
  put_t   put_q;

  logic          notified_q;
  logic [NQ-1:0] kick_q, kick;
  logic [15:0]   avail_idx_q[NQ], last_avail_q[NQ], used_idx_q[NQ];
  logic [QW-1:0] cq_q;
  logic [31:0]   buf_q[3];
  logic [1:0]    beat_q;

  // The cache holds the chain in order: nread_q readable, ndesc_q in all.
  logic [15:0] head_q, next_q;
  logic [CW:0] ndesc_q, nread_q;
  logic        seen_w_q;
  logic [31:0] rlen_q, wlen_q, written_q;

  // The operation: left_q bytes still to go from offset off_q, in descriptor
  // idx_q, which begins at offset base_q of its part.
  logic        write_q;
  logic [CW:0] idx_q;
  logic [31:0] base_q, off_q, left_q;
  logic [1:0]  ld_q;
  logic [63:0] d_addr_q, seg_addr_q;
  logic [31:0] d_len_q, seg_left_q, s_left_q;
  logic [7:0]  chunk_left_q;
  logic [1:0]  tail_q;

  // Bytes between the bus and the stream, lowest first.
  logic [63:0] acc_q;
  logic [3:0]  acc_n_q;

  logic [NQ-1:0] active, kicked, waiting;
  for (genvar q = 0; q < NQ; q++) begin : g_q
    assign kick[q]    = notified_q && notify_queue == 16'(q);
    assign active[q]  = live && q_enable[q];
    assign kicked[q]  = active[q] && kick_q[q];
    assign waiting[q] = active[q] && want[q] && last_avail_q[q] != avail_idx_q[q];
  end

  function automatic logic [QW-1:0] lowest(input logic [NQ-1:0] v);
    lowest = '0;
    for (int q = NQ - 1; q >= 0; q--) if (v[q]) lowest = QW'(q);
  endfunction

  function automatic logic [31:0] low_bytes(input logic [31:0] d, input logic [2:0] n);
    return n[2] ? d : d & ~(32'hffffffff << {n[1:0], 3'b0});
  endfunction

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

  // A request stays within a 128-byte line.
  logic [7:0] to_line, chunk, span_end;
  logic [5:0] span;
  logic [3:0] first_be, last_be;

  assign to_line  = 8'd128 - {1'b0, seg_addr_q[6:0]};
  always_comb begin
    chunk = to_line;
    if (seg_left_q < 32'(chunk)) chunk = seg_left_q[7:0];
    if (left_q < 32'(chunk)) chunk = left_q[7:0];
  end
  assign span_end = {6'd0, seg_addr_q[1:0]} + chunk - 8'd1;
  assign span     = span_end[7:2] + 6'd1;
  assign first_be = 4'hf << seg_addr_q[1:0];
  assign last_be  = 4'hf >> (2'd3 - span_end[1:0]);

  logic [63:1] head_addr;
  logic [63:2] used_addr;

  assign head_addr = driver + 63'd2 + 63'(last_avail & mask);
  assign used_addr = device + 62'd1 + {45'd0, used_idx & mask, 1'b0} + 62'(put_q == P_LEN);

  always_comb begin
    rq_valid    = 1'b0;
    rq_we       = 1'b0;
    rq_addr     = seg_addr_q[63:2];
    rq_len      = 6'd1;
    rq_first_be = 4'hf;
    rq_last_be  = 4'hf;
    case (state_q)
      S_GET: begin
        rq_valid = live;
        case (get_q)
          G_HEAD: rq_addr = head_addr[63:2];
          G_DESC: begin
            rq_addr = {q_desc[cq_q] + 60'(next_q), 2'd0};
            rq_len  = 6'd4;
          end
          default: begin
            rq_addr = driver[63:2];
            rq_len  = driver[1] ? 6'd2 : 6'd1;
          end
        endcase
      end
      S_REQ: begin
        rq_valid    = live;
        rq_we       = write_q;
        rq_len      = span;
        rq_first_be = span == 6'd1 ? first_be & last_be : first_be;
        rq_last_be  = last_be;
      end
      S_PUT: begin
        rq_valid = live;
        rq_we    = 1'b1;
        if (put_q == P_IDX) begin
          rq_addr     = device;
          rq_first_be = 4'b1100;
        end else begin
          rq_addr = used_addr;
        end
      end
      default: ;
    endcase
  end

  logic rq_take;
  assign rq_take = rq_valid && rq_ready;

  // A beat of an operation moves cnt bytes, up to the next DW.
  logic [2:0] lane_left, cnt;
  logic       rd_beat, wd_ok, wd_take, ws_take, beat;
  logic       chunk_end, seg_end, op_end;

  assign lane_left = 3'd4 - {1'b0, seg_addr_q[1:0]};
  assign cnt       = 8'(lane_left) < chunk_left_q ? lane_left : chunk_left_q[2:0];
  assign rd_beat   = state_q == S_RD && rd_valid && !rd_err;
  assign beat      = rd_beat || wd_take;
  assign chunk_end = chunk_left_q == 8'(cnt);
  assign seg_end   = seg_left_q == 32'(cnt);
  assign op_end    = left_q == 32'(cnt);

  logic [63:0] merged;
  logic [3:0]  merged_n;

  assign merged   = acc_q | {32'd0, low_bytes(rd_data >> {seg_addr_q[1:0], 3'b0}, cnt)} <<
                    {acc_n_q, 3'b0};
  assign merged_n = acc_n_q + {1'b0, cnt};

  assign rs_valid = (rd_beat && merged_n >= 4'd4) || (state_q == S_FLUSH && acc_n_q != '0);
  assign rs_data  = state_q == S_FLUSH ? acc_q[31:0] : merged[31:0];

  logic        wop;
  logic [2:0]  in_n, out_n;
  logic [63:0] drained;
  logic [3:0]  drained_n;

  assign wop       = write_q && state_q inside {S_LOAD, S_SEEK, S_REQ, S_WR};
  assign ws_ready  = wop && s_left_q != '0 && acc_n_q <= 4'd4;
  assign ws_take   = ws_valid && ws_ready;
  assign wd_ok     = state_q == S_WR && acc_n_q >= {1'b0, cnt};
  assign wd_take   = wd_ok && wd_ready;
  assign in_n      = s_left_q == 32'd1 && tail_q != '0 ? {1'b0, tail_q} : 3'd4;
  assign out_n     = wd_take ? cnt : 3'd0;
  assign drained   = acc_q >> {out_n, 3'b0};
  assign drained_n = acc_n_q - {1'b0, out_n};

  assign wd_valid  = wd_ok || state_q == S_PUT_DATA;

  always_comb begin
    wd_data = acc_q[31:0] << {seg_addr_q[1:0], 3'b0};
    if (state_q == S_PUT_DATA) begin
      case (put_q)
        P_ID:    wd_data = {16'd0, head_q};
        P_LEN:   wd_data = written_q;
        default: wd_data = {used_idx + 16'd1, 16'd0};
      endcase
    end
  end

  logic [31:0] rel;
  logic [CW:0] part_end;

  assign rel      = off_q - base_q;
  assign part_end = write_q ? ndesc_q : nread_q;

  // The descriptor cache: each entry's address and length, in the first
  // three of its four words.
  logic          cache_we, cache_re;
  logic [CW+1:0] cache_addr;
  logic [31:0]   cache_rdata;

  assign cache_we   = state_q == S_GET_DATA && get_q == G_DESC && rd_valid && !rd_err &&
                      beat_q != 2'd3;
  assign cache_re   = state_q == S_LOAD && ld_q != 2'd3;
  assign cache_addr = state_q == S_LOAD ? {idx_q[CW-1:0], ld_q} : {ndesc_q[CW-1:0], beat_q};

  spram #(
      .WORDS(QSIZE * 4)
  ) u_cache (
      .clk  (clk),
      .we   (cache_we),
      .re   (cache_re),
      .addr (cache_addr),
      .wdata(rd_data),
      .rdata(cache_rdata)
  );

  // Decoded from the last DW of a ring read.
  logic        no_irq;
  logic [15:0] avail_idx, ring_entry, desc_flags, desc_next;

  assign no_irq     = driver[1] ? buf_q[0][16] : rd_data[0];
  assign avail_idx  = driver[1] ? rd_data[15:0] : rd_data[31:16];
  assign ring_entry = head_addr[1] ? rd_data[31:16] : rd_data[15:0];
  assign desc_flags = rd_data[15:0];
  assign desc_next  = rd_data[31:16];

  logic ring_last, fail, done, past_end;

  assign ring_last = state_q == S_GET_DATA && rd_valid && rd_last;

  always_comb begin
    fail = 1'b0;
    if (ring_last) begin
      if (rd_err) fail = 1'b1;
      else if (get_q == G_HEAD) fail = ring_entry >= size;
      else if (get_q == G_DESC)
        fail = 16'(ndesc_q) == size || desc_flags[DESC_F_INDIRECT] ||
               (desc_flags[DESC_F_NEXT] && desc_next >= size) ||
               (!desc_flags[DESC_F_WRITE] && seen_w_q);
    end
  end

  assign done     = ring_last && !rd_err && get_q == G_FLAGS;
  assign past_end = state_q == S_LOAD && ld_q == 2'd0 && idx_q == part_end;

  assign needs_reset = fail;
  assign isr_queue   = done && !no_irq;
  assign irq_valid   = (fail && config_vector != NO_VECTOR) || (isr_queue && vector != NO_VECTOR);
  assign irq_vector  = fail ? config_vector[4:0] : vector[4:0];

  assign chain       = state_q inside {S_READY, S_LOAD, S_SEEK, S_REQ, S_RD, S_WR, S_FLUSH};
  assign chain_queue = 16'(cq_q);
  assign chain_rlen  = rlen_q;
  assign chain_wlen  = wlen_q;
  assign op_ready    = state_q == S_READY;
  assign op_err      = past_end || (state_q == S_RD && rd_valid && rd_err);
  assign op_done     = op_err || state_q == S_FLUSH ||
                       (wd_take && chunk_end && op_end);

  // A request is taken once the last one's address is and the last write's
  // response is back, so the used ring and interrupts follow the data they
  // signal. A failed read ends at RLAST, its beats after the error unseen.
  logic       a_q, a_we_q, b_q, r_err_q, w_head_q;
  logic [5:0] a_len_q, w_left_q;
  logic [3:0] w_first_q, w_last_q;

  assign rq_ready = !a_q && !b_q;

  assign m_axi_awvalid = a_q && a_we_q;
  assign m_axi_arvalid = a_q && !a_we_q;
  assign m_axi_awlen   = 8'(a_len_q) - 8'd1;
  assign m_axi_arlen   = m_axi_awlen;
  assign m_axi_awsize  = 3'd2;
  assign m_axi_arsize  = 3'd2;
  assign m_axi_awburst = 2'b01;
  assign m_axi_arburst = 2'b01;

  assign wd_ready     = m_axi_wready;
  assign m_axi_wvalid = wd_valid;
  assign m_axi_wdata  = wd_data;
  assign m_axi_wlast  = w_left_q == 6'd1;
  assign m_axi_wstrb  = w_head_q ? w_first_q : m_axi_wlast ? w_last_q : 4'hf;
  assign m_axi_bready = 1'b1;

  assign m_axi_rready = 1'b1;
  assign rd_err       = m_axi_rresp[1] || r_err_q;
  assign rd_valid     = m_axi_rvalid && (m_axi_rlast || !rd_err);
  assign rd_last      = m_axi_rlast;
  assign rd_data      = m_axi_rdata;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      a_q     <= 1'b0;
      b_q     <= 1'b0;
      r_err_q <= 1'b0;
    end else begin
      if (m_axi_awvalid && m_axi_awready) begin
        a_q <= 1'b0;
        b_q <= 1'b1;
      end
      if (m_axi_arvalid && m_axi_arready) a_q <= 1'b0;
      if (m_axi_bvalid) b_q <= 1'b0;
      if (rq_take) begin
        a_q          <= 1'b1;
        a_we_q       <= rq_we;
        a_len_q      <= rq_len;
        m_axi_awaddr <= {rq_addr, 2'b00};
        m_axi_araddr <= {rq_addr, 2'b00};
        w_left_q     <= rq_len;
        w_head_q     <= 1'b1;
        w_first_q    <= rq_first_be;
        w_last_q     <= rq_last_be;
      end
      if (m_axi_wvalid && m_axi_wready) begin
        w_left_q <= w_left_q - 6'd1;
        w_head_q <= 1'b0;
      end
      if (m_axi_rvalid) r_err_q <= rd_err && !m_axi_rlast;
    end
  end

  assign idle = state_q == S_IDLE;
  assign busy = !idle || notified_q || kicked != '0 || waiting != '0 || a_q || b_q;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q    <= S_IDLE;
      notified_q <= 1'b0;
      kick_q     <= '1;
      for (int q = 0; q < NQ; q++) begin
        avail_idx_q[q]  <= '0;
        last_avail_q[q] <= '0;
        used_idx_q[q]   <= '0;
      end
    end else begin
      notified_q <= notify;
      kick_q     <= kick_q | kick;

      if (beat) begin
        seg_addr_q   <= seg_addr_q + 64'(cnt);
        seg_left_q   <= seg_left_q - 32'(cnt);
        left_q       <= left_q - 32'(cnt);
        off_q        <= off_q + 32'(cnt);
        chunk_left_q <= chunk_left_q - 8'(cnt);
      end
      if (wd_take) written_q <= written_q + 32'(cnt);
      if (rd_beat) begin
        acc_q   <= merged_n >= 4'd4 ? merged >> 32 : merged;
        acc_n_q <= merged_n >= 4'd4 ? merged_n - 4'd4 : merged_n;
      end else if (wop) begin
        acc_q   <= ws_take ? drained | {32'd0, low_bytes(ws_data, in_n)} << {drained_n, 3'b0}
                           : drained;
        acc_n_q <= drained_n + (ws_take ? {1'b0, in_n} : 4'd0);
      end
      if (ws_take) s_left_q <= s_left_q - 32'd1;

      case (state_q)
        S_IDLE: begin
          for (int q = 0; q < NQ; q++) begin
            if (!active[q]) begin
              kick_q[q]       <= 1'b1;
              avail_idx_q[q]  <= '0;
              last_avail_q[q] <= '0;
              used_idx_q[q]   <= '0;
            end
          end
          if (kicked != '0) begin
            cq_q                   <= lowest(kicked);
            kick_q[lowest(kicked)] <= kick[lowest(kicked)];
            get_q                  <= G_AVAIL;
            state_q                <= S_GET;
          end else if (waiting != '0) begin
            cq_q    <= lowest(waiting);
            get_q   <= G_HEAD;
            state_q <= S_GET;
          end
        end

        S_GET: begin
          if (!live) state_q <= S_IDLE;
          else if (rq_take) begin
            beat_q  <= '0;
            state_q <= S_GET_DATA;
          end
        end

        S_GET_DATA: begin
          if (rd_valid && beat_q != 2'd3) begin
            buf_q[beat_q] <= rd_data;
            beat_q        <= beat_q + 2'd1;
          end
          if (fail) begin
            state_q <= S_IDLE;
          end else if (ring_last) begin
            case (get_q)
              G_HEAD: begin
                head_q             <= ring_entry;
                next_q             <= ring_entry;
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
                  wlen_q   <= wlen_q + buf_q[2];
                  seen_w_q <= 1'b1;
                end else begin
                  rlen_q  <= rlen_q + buf_q[2];
                  nread_q <= nread_q + 1'b1;
                end
                next_q  <= desc_next;
                state_q <= desc_flags[DESC_F_NEXT] ? S_GET : S_READY;
              end
              default: begin
                avail_idx_q[cq_q] <= avail_idx;
                state_q           <= S_IDLE;
              end
            endcase
          end
        end

        S_READY: begin
          if (!live) begin
            state_q <= S_IDLE;
          end else if (fin) begin
            put_q   <= P_ID;
            state_q <= S_PUT;
          end else if (op_valid) begin
            write_q  <= op_write;
            idx_q    <= op_write ? nread_q : '0;
            base_q   <= '0;
            off_q    <= op_off;
            left_q   <= op_len;
            s_left_q <= op_write ? (op_len + 32'd3) >> 2 : '0;
            tail_q   <= op_len[1:0];
            acc_q    <= '0;
            acc_n_q  <= '0;
            ld_q     <= '0;
            state_q  <= op_len == '0 ? S_FLUSH : S_LOAD;
          end
        end

        S_LOAD: begin
          ld_q <= ld_q + 2'd1;
          case (ld_q)
            2'd0: if (past_end) state_q <= S_READY;
            2'd1: d_addr_q[31:0]  <= cache_rdata;
            2'd2: d_addr_q[63:32] <= cache_rdata;
            default: begin
              d_len_q <= cache_rdata;
              state_q <= S_SEEK;
            end
          endcase
        end

        S_SEEK: begin
          if (rel >= d_len_q) begin
            idx_q   <= idx_q + 1'b1;
            base_q  <= base_q + d_len_q;
            ld_q    <= '0;
            state_q <= S_LOAD;
          end else begin
            seg_addr_q <= d_addr_q + 64'(rel);
            seg_left_q <= d_len_q - rel;
            state_q    <= S_REQ;
          end
        end

        S_REQ: begin
          if (!live) state_q <= S_IDLE;
          else if (rq_take) begin
            chunk_left_q <= chunk;
            state_q      <= write_q ? S_WR : S_RD;
          end
        end

        S_RD, S_WR: begin
          if (op_err) begin
            state_q <= S_READY;
          end else if ((state_q == S_RD && rd_beat && rd_last) || (wd_take && chunk_end)) begin
            if (op_end) begin
              state_q <= write_q ? S_READY : S_FLUSH;
            end else if (seg_end) begin
              idx_q   <= idx_q + 1'b1;
              base_q  <= base_q + d_len_q;
              ld_q    <= '0;
              state_q <= S_LOAD;
            end else begin
              state_q <= S_REQ;
            end
          end
        end

        S_FLUSH: state_q <= S_READY;

        S_PUT: begin
          if (!live) state_q <= S_IDLE;
          else if (rq_take) state_q <= S_PUT_DATA;
        end

        S_PUT_DATA: begin
          if (wd_ready) begin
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
