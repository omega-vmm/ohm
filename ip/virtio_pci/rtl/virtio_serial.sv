// The engine (virtio_vq) for a device that takes a chain at a time. While
// chain is up the device has one, of queue chain_queue; each operation, taken
// on op_ready, moves op_len bytes from op_off within the chain's readable
// part or its writable one, and ends with op_done, and op_err if it failed;
// fin, taken on op_ready, ends the chain, its used length the bytes written.
// chain falls then, or as the chain's function goes down, when the device
// drops what it was doing, and what it had under way is ended here. op_done
// comes after an operation's last beat.
//
// want is the queues it would take a chain of, while it has none. Beats and
// ends of other queues, on an engine it shares, are passed over.
module virtio_serial
  import virtio_pkg::*;
#(
    parameter int NF,
    parameter int NQ,
    parameter int DATA_W,
    localparam int N = NF * NQ
) (
    input  logic              clk,
    input  logic              rst_n,

    input  logic [NF-1:0]     up,
    output logic [N-1:0]      vq_want,
    input  logic              vq_chain_valid,
    input  chain_t            vq_chain,
    output logic              r_op_valid,
    input  logic              r_op_ready,
    output op_t               r_op,
    input  logic              vq_rs_valid,
    input  logic              rs_end,
    input  logic              rs_err,
    input  logic [15:0]       rs_queue,
    output logic              w_op_valid,
    input  logic              w_op_ready,
    output op_t               w_op,
    output logic              vq_ws_valid,
    input  logic              vq_ws_ready,
    output logic [DATA_W-1:0] vq_ws_data,
    input  logic              ws_end,
    input  logic              ws_err,
    input  logic [15:0]       ws_queue,

    input  logic [N-1:0]      want,
    output logic              chain,
    output logic [15:0]       chain_queue,
    output logic [31:0]       chain_rlen,
    output logic [31:0]       chain_wlen,
    output logic              op_ready,
    input  logic              op_valid,
    input  logic              op_write,
    input  logic [31:0]       op_off,
    input  logic [31:0]       op_len,
    input  logic              fin,
    output logic              op_done,
    output logic              op_err,
    output logic              rs_valid,
    input  logic              ws_valid,
    output logic              ws_ready,
    input  logic [DATA_W-1:0] ws_data
);

  localparam int B = DATA_W / 8;

  typedef enum logic [2:0] {L_IDLE, L_READY, L_ASK, L_MOVE, L_FIN} state_t;

  state_t      state_q;
  chain_t      chain_q;
  logic        gone_q, write_q, ours, ends, done_q, err_q;
  logic [31:0] off_q, len_q, written_q, beats_q;

  assign vq_want     = want & {N{state_q == L_IDLE && !vq_chain_valid}};
  assign chain       = state_q != L_IDLE && state_q != L_FIN && !gone_q;
  assign chain_queue = chain_q.at.qid;
  assign chain_rlen  = chain_q.rlen;
  assign chain_wlen  = chain_q.wlen;
  assign op_ready    = state_q == L_READY && !gone_q;

  assign r_op_valid = state_q == L_ASK && !write_q;
  assign w_op_valid = (state_q == L_ASK && write_q) || state_q == L_FIN;
  assign r_op = '{at: chain_q.at, off: off_q, len: len_q, fin: 1'b0, used: '0};
  assign w_op = '{
      at:   chain_q.at,
      off:  off_q,
      len:  state_q == L_FIN ? '0 : len_q,
      fin:  state_q == L_FIN,
      used: written_q
  };

  assign ours     = (write_q ? ws_queue : rs_queue) == chain_q.at.qid;
  assign ends     = state_q == L_MOVE && ours && (write_q ? ws_end : rs_end);
  assign op_done  = done_q && !gone_q;
  assign op_err   = err_q;
  assign rs_valid = vq_rs_valid && state_q == L_MOVE && !write_q && !gone_q &&
                    rs_queue == chain_q.at.qid;

  // The bytes of an operation whose device has dropped it still go.
  assign vq_ws_valid = state_q == L_MOVE && write_q && beats_q != '0 && (ws_valid || gone_q);
  assign vq_ws_data  = ws_data;
  assign ws_ready    = vq_ws_ready && state_q == L_MOVE && write_q && beats_q != '0;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q <= L_IDLE;
      gone_q  <= 1'b0;
      done_q  <= 1'b0;
    end else begin
      done_q <= ends;
      if (ends) err_q <= write_q ? ws_err : rs_err;
      if (state_q != L_IDLE && !up[int'(chain_q.at.qid) / NQ]) gone_q <= 1'b1;
      if (vq_ws_valid && vq_ws_ready) beats_q <= beats_q - 32'd1;

      case (state_q)
        L_IDLE: begin
          gone_q    <= 1'b0;
          written_q <= '0;
          if (vq_chain_valid) begin
            chain_q <= vq_chain;
            state_q <= L_READY;
          end
        end

        L_READY: begin
          write_q <= op_write;
          off_q   <= op_off;
          len_q   <= op_len;
          beats_q <= op_write ? (op_len + 32'(B - 1)) >> $clog2(B) : '0;
          if (gone_q || fin) state_q <= L_FIN;
          else if (op_valid) state_q <= L_ASK;
        end

        L_ASK: if (write_q ? w_op_ready : r_op_ready) state_q <= L_MOVE;

        L_MOVE: begin
          if (done_q) begin
            state_q <= L_READY;
            if (write_q && !err_q) written_q <= written_q + len_q;
          end
        end

        default: if (w_op_ready) state_q <= L_IDLE;  // L_FIN
      endcase
    end
  end

endmodule
