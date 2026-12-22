// An operation's bursts, one operation at a time: those of its chain's
// readable part or, if WRITE, its writable one, each within a descriptor's
// buffer and a 4 KiB page. An operation of no bytes, or one that ends early,
// as its function goes down or it runs past its part, ends with a nil burst.
//
// The chain's descriptors are where virtio_ring stored them, each at its
// index in its queue's table, and are followed from one to the next as in the
// table. A driver that gives a descriptor to two chains may so change one
// under way: it is followed no further than the queue is long.
module virtio_seg
  import virtio_pkg::*;
#(
    parameter int NF,
    parameter int NQ,
    parameter int QSIZE,
    parameter bit WRITE,
    localparam int N  = NF * NQ,
    localparam int QW = N > 1 ? $clog2(N) : 1,
    localparam int CW = $clog2(QSIZE)
) (
    input  logic             clk,
    input  logic             rst_n,
    input  logic [NF-1:0]    up,

    input  logic             store_we,
    input  logic [QW+CW-1:0] store_addr,
    input  desc_t            store_desc,

    input  logic             op_valid,
    output logic             op_ready,
    input  op_t              op,

    output logic             burst_valid,
    input  logic             burst_ready,
    output burst_t           burst
);

  typedef enum logic [2:0] {S_IDLE, S_LOAD, S_DESC, S_SEEK, S_CHUNK, S_REQ, S_NIL} state_t;

  state_t        state_q;
  /* verilator lint_off UNUSEDSIGNAL */
  op_t           op_q;  // its off and len as they were
  /* verilator lint_on UNUSEDSIGNAL */
  desc_t         rdata, desc_q;
  logic          err_q, op_up, more;
  logic [CW-1:0] idx_q, steps_q;
  logic [31:0]   skip_q, left_q, seg_left_q;
  logic [63:0]   seg_addr_q;
  logic [12:0]   chunk_q, to_page, chunk;

  sdpram #(
      .WORDS((1 << QW) * QSIZE),
      .W    ($bits(desc_t))
  ) u_store (
      .clk,
      .we   (store_we),
      .waddr(store_addr),
      .wdata(store_desc),
      .re   (state_q == S_LOAD),
      .raddr({op_q.at.qid[QW-1:0], idx_q}),
      .rdata(rdata)
  );

  assign op_up    = up[int'(op_q.at.qid[QW-1:0]) / NQ];
  assign more     = desc_q.more && steps_q != CW'(QSIZE - 1);
  assign op_ready = state_q == S_IDLE;

  assign to_page = 13'h1000 - {1'b0, seg_addr_q[11:0]};
  always_comb begin
    chunk = to_page;
    if (seg_left_q < 32'(chunk)) chunk = seg_left_q[12:0];
    if (left_q < 32'(chunk)) chunk = left_q[12:0];
  end

  assign burst_valid = state_q == S_NIL || (state_q == S_REQ && op_up);
  assign burst = '{
      addr: seg_addr_q,
      len:  chunk_q,
      last: state_q == S_NIL || left_q == 32'(chunk_q),
      nil:  state_q == S_NIL,
      err:  state_q == S_NIL && err_q,
      rest: left_q,
      at:   op_q.at,
      fin:  op_q.fin,
      used: op_q.used
  };

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q <= S_IDLE;
    end else begin
      case (state_q)
        S_IDLE: begin
          op_q    <= op;
          idx_q   <= WRITE ? op.at.wfirst[CW-1:0] : op.at.head[CW-1:0];
          steps_q <= '0;
          skip_q  <= op.off;
          left_q  <= op.len;
          err_q   <= op.len != '0;
          if (op_valid) state_q <= op.len == '0 || (WRITE && !op.at.has_w) ? S_NIL : S_LOAD;
        end

        S_LOAD: state_q <= S_DESC;

        S_DESC: begin
          desc_q  <= rdata;
          state_q <= S_SEEK;
        end

        S_SEEK: begin
          seg_addr_q <= desc_q.addr + 64'(skip_q);
          seg_left_q <= desc_q.len - skip_q;
          if (!op_up || desc_q.write != WRITE) begin
            state_q <= S_NIL;
          end else if (skip_q >= desc_q.len) begin
            skip_q  <= skip_q - desc_q.len;
            idx_q   <= desc_q.next[CW-1:0];
            steps_q <= steps_q + 1'b1;
            state_q <= more ? S_LOAD : S_NIL;
          end else begin
            skip_q  <= '0;
            state_q <= S_CHUNK;
          end
        end

        S_CHUNK: begin
          chunk_q <= chunk;
          state_q <= S_REQ;
        end

        S_REQ: begin
          if (!op_up) begin
            state_q <= S_NIL;
          end else if (burst_ready) begin
            seg_addr_q <= seg_addr_q + 64'(chunk_q);
            seg_left_q <= seg_left_q - 32'(chunk_q);
            left_q     <= left_q - 32'(chunk_q);
            if (left_q == 32'(chunk_q)) begin
              state_q <= S_IDLE;
            end else if (seg_left_q == 32'(chunk_q)) begin
              idx_q   <= desc_q.next[CW-1:0];
              steps_q <= steps_q + 1'b1;
              state_q <= more ? S_LOAD : S_NIL;
            end else begin
              state_q <= S_CHUNK;
            end
          end
        end

        default: if (burst_ready) state_q <= S_IDLE;  // S_NIL
      endcase
    end
  end

endmodule
