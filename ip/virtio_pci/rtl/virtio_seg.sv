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
  desc_t         rdata;
  logic          write_q, more_q;  // of the descriptor
  logic [CW-1:0] next_q;
  logic          err_q, op_up_q, more, last_q, ends_q;
  logic [CW-1:0] idx_q, steps_q;
  logic [31:0]   skip_q, left_q, seg_left_q;
  logic [63:0]   seg_addr_q, at;
  logic [63:0]   page;  // the one after, from S_CHUNK's on
  logic [32:0]   past_q;  // of a descriptor, negative if within it
  logic [12:0]   chunk_q, to_page_q;
  logic          last, ends;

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

  virtio_plus u_at (
      .clk,
      .a  (rdata.addr),
      .b  (skip_q),
      .sum(at)
  );

  virtio_inc u_page (
      .clk,
      .v  ({12'd0, seg_addr_q[63:12]}),
      .sum(page)
  );

  assign more     = more_q && steps_q != CW'(QSIZE - 1);
  assign op_ready = state_q == S_IDLE;

  assign last    = left_q <= seg_left_q && left_q <= 32'(to_page_q);
  assign ends    = seg_left_q <= 32'(to_page_q);

  assign burst_valid = state_q == S_NIL || (state_q == S_REQ && op_up_q);
  assign burst = '{
      addr: seg_addr_q,
      len:  chunk_q,
      last: state_q == S_NIL || last_q,
      nil:  state_q == S_NIL,
      err:  state_q == S_NIL && err_q,
      rest: left_q,
      at:   op_q.at,
      fin:  op_q.fin,
      used: op_q.used
  };

  always_ff @(posedge clk) begin
    op_up_q <= up[int'(op_q.at.qid[QW-1:0]) / NQ];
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
          write_q    <= rdata.write;
          more_q     <= rdata.more;
          next_q     <= rdata.next[CW-1:0];
          seg_left_q <= rdata.len - skip_q;
          past_q     <= {1'b0, skip_q} - {1'b0, rdata.len};
          state_q    <= S_SEEK;
        end

        S_SEEK: begin
          seg_addr_q <= at;
          to_page_q  <= 13'h1000 - {1'b0, at[11:0]};
          if (!op_up_q || write_q != WRITE) begin
            state_q <= S_NIL;
          end else if (!past_q[32]) begin
            skip_q  <= past_q[31:0];
            idx_q   <= next_q;
            steps_q <= steps_q + 1'b1;
            state_q <= more ? S_LOAD : S_NIL;
          end else begin
            skip_q  <= '0;
            state_q <= S_CHUNK;
          end
        end

        S_CHUNK: begin
          chunk_q <= last ? left_q[12:0] : ends ? seg_left_q[12:0] : to_page_q;
          last_q  <= last;
          ends_q  <= ends;
          state_q <= S_REQ;
        end

        S_REQ: begin
          if (!op_up_q) begin
            state_q <= S_NIL;
          end else if (burst_ready) begin
            to_page_q  <= 13'h1000;
            seg_addr_q <= {page[51:0], 12'd0};  // as it goes on only past a page's end
            seg_left_q <= seg_left_q - 32'(chunk_q);
            left_q     <= left_q - 32'(chunk_q);
            if (last_q) begin
              state_q <= S_IDLE;
            end else if (ends_q) begin
              idx_q   <= next_q;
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

  logic unused;
  assign unused = ^page[63:52];

endmodule
