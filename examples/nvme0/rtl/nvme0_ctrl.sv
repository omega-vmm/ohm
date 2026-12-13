// Takes commands one at a time, round robin across the submission queues,
// and posts each completion followed by its queue's MSI-X vector.
//
// Admin: Identify (controller, namespace 1, active namespace list), Create
// and Delete I/O SQ and CQ, Set and Get Features (Number of Queues), Get Log
// Page (the mandatory logs, all zero), and Asynchronous Event Request, which
// is never completed. I/O: Read, Write and Flush, through PRP1, PRP2 and PRP
// lists.
//
// Clearing CC.EN stops at the next DMA request and clears every queue. A
// failed SQE fetch sets CSTS.CFS until then.
module nvme0_ctrl
  import nvme0_pkg::*;
#(
    parameter logic [15:0] VID,
    parameter logic [15:0] SSVID,
    parameter int          VECTORS
) (
    input  logic          clk,
    input  logic          rst_n,

    input  logic          cc_en,
    input  logic [15:0]   mqes,
    input  logic [11:0]   asqs,
    input  logic [11:0]   acqs,
    input  logic [63:12]  asq,
    input  logic [63:12]  acq,
    input  logic [15:0]   sq_tail[NQ],
    input  logic [15:0]   cq_head[NQ],
    output logic [NQ-1:0] sq_db_clr,
    output logic [NQ-1:0] cq_db_clr,
    output logic          rdy,
    output logic          cfs,

    output logic          rq_valid,
    input  logic          rq_ready,
    output logic          rq_we,
    output logic [63:2]   rq_addr,
    output logic [5:0]    rq_len,
    output logic          wd_valid,
    input  logic          wd_ready,
    output logic [31:0]   wd_data,
    input  logic          rd_valid,
    input  logic          rd_last,
    input  logic          rd_err,
    input  logic [31:0]   rd_data,
    output logic          msix_req,
    output logic [4:0]    msix_vector,

    output logic             ram_we,
    output logic             ram_re,
    output logic [RAM_W-1:0] ram_addr,
    output logic [31:0]      ram_wdata,
    input  logic [31:0]      ram_rdata,

    output logic          busy
);

  typedef enum logic [3:0] {
    C_IDLE,
    C_FETCH,
    C_FETCH_DATA,
    C_EXEC,
    C_XFER,
    C_XFER_DATA,
    C_PRP,
    C_PRP_DATA,
    C_CQE,
    C_CQE_DATA
  } state_t;
  state_t state_q;

  // Sizes are entries - 1, bases are 4 KiB pages.
  logic [NQ-1:0] sq_valid_q, cq_valid_q, cq_phase_q, cq_ien_q;
  logic [63:12]  sq_base_q[NQ], cq_base_q[NQ];
  logic [15:0]   sq_size_q[NQ], cq_size_q[NQ], sq_head_q[NQ], cq_tail_q[NQ];
  logic [QW-1:0] sq_cq_q[NQ];
  logic [4:0]    cq_iv_q[NQ];
  logic          rdy_q, cfs_q;
  logic [QW-1:0] rr_q;

  logic [31:0]   sqe_q[16];
  logic [3:0]    beat_q;
  logic [QW-1:0] qid_q;
  logic [10:0]   status_q;
  logic [31:0]   result_q;

  logic [7:0]  opcode;
  logic [15:0] cid;
  logic [31:0] nsid, cdw10, cdw11;
  logic [63:0] prp1, slba;
  logic [63:2] prp2;
  logic [15:0] nlb;

  assign opcode = sqe_q[0][7:0];
  assign cid    = sqe_q[0][31:16];
  assign nsid   = sqe_q[1];
  assign prp1   = {sqe_q[7], sqe_q[6]};
  assign prp2   = {sqe_q[9], sqe_q[8][31:2]};
  assign cdw10  = sqe_q[10];
  assign cdw11  = sqe_q[11];
  assign slba   = {cdw11, cdw10};
  assign nlb    = sqe_q[12][15:0];

  // left_q bytes to or from host memory at addr_q, which has page_left_q
  // bytes left in its page; the next page is PRP2 itself or the PRP list
  // entry at list_q.
  logic             to_host_q, from_ram_q, prp2_page_q;
  ident_t           ident_q;
  logic [RAM_W-1:0] ram_ptr_q;
  logic [9:0]       id_ptr_q;
  logic [17:0]      left_q;
  logic [12:0]      page_left_q;
  logic [63:2]      addr_q;
  logic [63:3]      list_q;
  logic [5:0]       chunk_q, fetched_q, sent_q;
  logic             ram_v_q;
  logic [31:2]      entry_lo_q;

  logic [NQ-1:0] has_cmd;
  logic          pick_valid;
  logic [QW-1:0] pick;

  always_comb begin
    pick_valid = 1'b0;
    pick       = '0;
    for (int i = 0; i < NQ; i++) has_cmd[i] = sq_valid_q[i] && sq_head_q[i] != sq_tail[i];
    for (int k = NQ - 1; k >= 0; k--) begin
      if (has_cmd[QW'(int'(rr_q) + k)]) begin
        pick_valid = 1'b1;
        pick       = QW'(int'(rr_q) + k);
      end
    end
  end

  function automatic logic [15:0] wrap_inc(input logic [15:0] i, input logic [15:0] size);
    return i == size ? '0 : i + 16'd1;
  endfunction

  logic [15:0]   arg_q, arg_size, arg_cq, arg_iv;
  logic [QW-1:0] q;
  logic          q_ok, size_ok, sq_uses_q, admin;
  logic          xfer, held;
  logic [10:0]   status;
  logic [31:0]   result;
  logic [17:0]   xfer_bytes;
  logic [31:0]   log_dws;

  assign arg_q    = cdw10[15:0];
  assign arg_size = cdw10[31:16];
  assign arg_cq   = cdw11[31:16];
  assign arg_iv   = cdw11[31:16];
  assign q        = arg_q[QW-1:0];
  assign q_ok     = arg_q != '0 && int'(arg_q) < NQ;
  assign size_ok  = arg_size != '0 && arg_size <= mqes;
  assign admin    = qid_q == '0;
  assign log_dws  = {cdw11[15:0], cdw10[31:16]};

  always_comb begin
    sq_uses_q = 1'b0;
    for (int i = 0; i < NQ; i++) if (sq_valid_q[i] && sq_cq_q[i] == q) sq_uses_q = 1'b1;
  end

  always_comb begin
    status     = SC_SUCCESS;
    result     = '0;
    xfer       = 1'b0;
    held       = 1'b0;
    xfer_bytes = 18'd4096;
    if (admin) begin
      case (opcode)
        ADM_IDENTIFY:  if (cdw10[7:0] > 8'd2) status = SC_INVALID_FIELD;
                       else xfer = 1'b1;
        ADM_CREATE_CQ: if (!q_ok || cq_valid_q[q]) status = SC_INVALID_QID;
                       else if (!size_ok) status = SC_INVALID_QSIZE;
                       else if (!cdw11[0]) status = SC_INVALID_FIELD;
                       else if (cdw11[1] && int'(arg_iv) >= VECTORS) status = SC_INVALID_IV;
        ADM_CREATE_SQ: if (!q_ok || sq_valid_q[q]) status = SC_INVALID_QID;
                       else if (!size_ok) status = SC_INVALID_QSIZE;
                       else if (!cdw11[0]) status = SC_INVALID_FIELD;
                       else if (arg_cq == '0 || int'(arg_cq) >= NQ || !cq_valid_q[arg_cq[QW-1:0]])
                         status = SC_INVALID_CQ;
        ADM_DELETE_SQ: if (!q_ok || !sq_valid_q[q]) status = SC_INVALID_QID;
        ADM_DELETE_CQ: if (!q_ok || !cq_valid_q[q]) status = SC_INVALID_QID;
                       else if (sq_uses_q) status = SC_QUEUE_DELETE;
        ADM_SET_FEAT, ADM_GET_FEAT:
          if (cdw10[7:0] == FEAT_NUM_QUEUES) result = {16'(NQ - 2), 16'(NQ - 2)};
          else if (!(opcode == ADM_SET_FEAT && cdw10[7:0] == FEAT_ASYNC_EVT))
            status = SC_INVALID_FIELD;
        ADM_GET_LOG: begin
          xfer_bytes = 18'({log_dws[9:0], 2'b00} + 12'd4);
          if (!(cdw10[7:0] inside {8'h01, 8'h02, 8'h03})) status = SC_INVALID_LOG;
          else if (log_dws >= 32'd1024) status = SC_INVALID_FIELD;
          else xfer = 1'b1;
        end
        ADM_ASYNC_EVT: held = 1'b1;
        default:       status = SC_INVALID_OP;
      endcase
    end else begin
      case (opcode)
        IO_FLUSH: if (nsid != 32'd1 && nsid != '1) status = SC_INVALID_NS;
        IO_READ, IO_WRITE: begin
          xfer_bytes = 18'({nlb, 9'h0} + 25'h200);
          if (nsid != 32'd1) status = SC_INVALID_NS;
          else if (int'(nlb) >= 1 << (MDTS + 3)) status = SC_INVALID_FIELD;
          else if (slba >= 64'(NS_BLOCKS) || 64'(nlb) >= 64'(NS_BLOCKS) - slba)
            status = SC_LBA_RANGE;
          else xfer = 1'b1;
        end
        default: status = SC_INVALID_OP;
      endcase
    end
  end

  ident_t      ident;
  logic [31:0] ident_data;

  always_comb begin
    ident = ID_ZERO;
    if (opcode == ADM_IDENTIFY) begin
      case (cdw10[1:0])
        2'd0:    ident = nsid == 32'd1 ? ID_NS : ID_ZERO;
        2'd1:    ident = ID_CTRL;
        default: ident = nsid == '0 ? ID_NS_LIST : ID_ZERO;
      endcase
    end
  end

  nvme0_identify #(
      .VID  (VID),
      .SSVID(SSVID)
  ) u_identify (
      .page(ident_q),
      .dw  (id_ptr_q),
      .data(ident_data)
  );

  logic exec_ok;
  assign exec_ok = state_q == C_EXEC && status == SC_SUCCESS;

  always_comb begin
    sq_db_clr = {NQ{!cc_en}};
    cq_db_clr = {NQ{!cc_en}};
    if (exec_ok && admin && opcode == ADM_CREATE_SQ) sq_db_clr[q] = 1'b1;
    if (exec_ok && admin && opcode == ADM_CREATE_CQ) cq_db_clr[q] = 1'b1;
  end

  logic [17:0]   chunk_bytes;
  logic [63:2]   entry;
  logic [QW-1:0] cq;
  logic [15:0]   cq_next;
  logic          cq_full;
  logic          rq_take, wd_take, chunk_done, fetch;

  always_comb begin
    chunk_bytes = 18'd128;
    if (18'(page_left_q) < chunk_bytes) chunk_bytes = 18'(page_left_q);
    if (left_q < chunk_bytes) chunk_bytes = left_q;
  end

  assign entry       = {rd_data, entry_lo_q};
  assign cq          = sq_cq_q[qid_q];
  assign cq_next     = wrap_inc(cq_tail_q[cq], cq_size_q[cq]);
  assign cq_full     = cq_next == cq_head[cq];

  always_comb begin
    rq_valid = 1'b0;
    rq_we    = 1'b0;
    rq_addr  = addr_q;
    rq_len   = 6'(chunk_bytes >> 2);
    case (state_q)
      C_FETCH: begin
        rq_valid = cc_en;
        rq_addr  = {sq_base_q[qid_q], 10'h0} + 62'({sq_head_q[qid_q], 4'h0});
        rq_len   = 6'd16;
      end
      C_XFER: begin
        rq_valid = cc_en && left_q != '0 && page_left_q != '0;
        rq_we    = to_host_q;
      end
      C_PRP: begin
        rq_valid = cc_en;
        rq_addr  = {list_q, 1'b0};
        rq_len   = 6'd2;
      end
      C_CQE: begin
        rq_valid = cc_en && !cq_full;
        rq_we    = 1'b1;
        rq_addr  = {cq_base_q[cq], 10'h0} + 62'({cq_tail_q[cq], 2'h0});
        rq_len   = 6'd4;
      end
      default: ;
    endcase
  end

  always_comb begin
    wd_valid = 1'b0;
    wd_data  = '0;
    if (state_q == C_XFER_DATA && to_host_q) begin
      wd_valid = from_ram_q ? ram_v_q : 1'b1;
      wd_data  = from_ram_q ? ram_rdata : ident_data;
    end else if (state_q == C_CQE_DATA) begin
      wd_valid = 1'b1;
      case (sent_q[1:0])
        2'd0: wd_data = result_q;
        2'd1: wd_data = '0;
        2'd2: wd_data = {16'(qid_q), sq_head_q[qid_q]};
        2'd3: wd_data = {status_q != SC_SUCCESS, 3'b0, status_q, cq_phase_q[cq], cid};
      endcase
    end
  end

  assign rq_take    = rq_valid && rq_ready;
  assign wd_take    = wd_valid && wd_ready;
  assign fetch      = state_q == C_XFER_DATA && to_host_q && from_ram_q &&
                      fetched_q != chunk_q && (!ram_v_q || wd_ready);
  assign chunk_done = state_q == C_XFER_DATA &&
                      (to_host_q ? wd_take && sent_q + 6'd1 == chunk_q : rd_valid && rd_last);

  assign ram_re    = fetch;
  assign ram_we    = state_q == C_XFER_DATA && !to_host_q && rd_valid && !rd_err;
  assign ram_addr  = ram_ptr_q;
  assign ram_wdata = rd_data;

  assign msix_req    = state_q == C_CQE_DATA && wd_take && sent_q == 6'd3 && cq_ien_q[cq];
  assign msix_vector = cq_iv_q[cq];

  assign rdy  = rdy_q;
  assign cfs  = cfs_q;
  // Waiting for room in a completion queue needs a doorbell write first.
  assign busy = (state_q != C_IDLE && !(state_q == C_CQE && cq_full)) || cc_en != rdy_q ||
                (rdy_q && !cfs_q && pick_valid);

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q    <= C_IDLE;
      sq_valid_q <= '0;
      cq_valid_q <= '0;
      rdy_q      <= 1'b0;
      cfs_q      <= 1'b0;
      rr_q       <= '0;
      ram_v_q    <= 1'b0;
    end else begin
      case (state_q)
        C_IDLE: begin
          if (!cc_en) begin
            rdy_q      <= 1'b0;
            cfs_q      <= 1'b0;
            sq_valid_q <= '0;
            cq_valid_q <= '0;
          end else if (!rdy_q) begin
            sq_base_q[0]  <= asq;
            sq_size_q[0]  <= 16'(asqs);
            sq_head_q[0]  <= '0;
            sq_cq_q[0]    <= '0;
            cq_base_q[0]  <= acq;
            cq_size_q[0]  <= 16'(acqs);
            cq_tail_q[0]  <= '0;
            cq_phase_q[0] <= 1'b1;
            cq_ien_q[0]   <= 1'b1;
            cq_iv_q[0]    <= '0;
            sq_valid_q    <= NQ'(1);
            cq_valid_q    <= NQ'(1);
            rdy_q         <= 1'b1;
          end else if (pick_valid && !cfs_q) begin
            qid_q   <= pick;
            rr_q    <= pick + QW'(1);
            state_q <= C_FETCH;
          end
        end

        C_FETCH: begin
          if (!cc_en) state_q <= C_IDLE;
          else if (rq_take) begin
            beat_q  <= '0;
            state_q <= C_FETCH_DATA;
          end
        end

        C_FETCH_DATA: begin
          if (rd_valid) begin
            sqe_q[beat_q] <= rd_data;
            beat_q        <= beat_q + 4'd1;
            if (rd_last) begin
              if (rd_err) begin
                cfs_q   <= 1'b1;
                state_q <= C_IDLE;
              end else begin
                sq_head_q[qid_q] <= wrap_inc(sq_head_q[qid_q], sq_size_q[qid_q]);
                state_q          <= C_EXEC;
              end
            end
          end
        end

        C_EXEC: begin
          status_q <= status;
          result_q <= result;
          state_q  <= held ? C_IDLE : xfer ? C_XFER : C_CQE;
          if (status == SC_SUCCESS && admin) begin
            case (opcode)
              ADM_CREATE_CQ: begin
                cq_base_q[q]  <= prp1[63:12];
                cq_size_q[q]  <= arg_size;
                cq_tail_q[q]  <= '0;
                cq_phase_q[q] <= 1'b1;
                cq_ien_q[q]   <= cdw11[1];
                cq_iv_q[q]    <= arg_iv[4:0];
                cq_valid_q[q] <= 1'b1;
              end
              ADM_CREATE_SQ: begin
                sq_base_q[q]  <= prp1[63:12];
                sq_size_q[q]  <= arg_size;
                sq_head_q[q]  <= '0;
                sq_cq_q[q]    <= arg_cq[QW-1:0];
                sq_valid_q[q] <= 1'b1;
              end
              ADM_DELETE_SQ: sq_valid_q[q] <= 1'b0;
              ADM_DELETE_CQ: cq_valid_q[q] <= 1'b0;
              default: ;
            endcase
          end
          to_host_q   <= !(opcode == IO_WRITE && !admin);
          from_ram_q  <= !admin;
          ident_q     <= ident;
          id_ptr_q    <= '0;
          ram_ptr_q   <= RAM_W'(slba << 7);
          left_q      <= xfer_bytes;
          addr_q      <= prp1[63:2];
          page_left_q <= 13'h1000 - 13'(prp1[11:0]);
          prp2_page_q <= (19'(xfer_bytes) <= 19'h2000 - 19'(prp1[11:0]));
          list_q      <= prp2[63:3];
        end

        C_XFER: begin
          if (!cc_en) begin
            state_q <= C_IDLE;
          end else if (left_q == '0) begin
            state_q <= C_CQE;
          end else if (page_left_q == '0) begin
            if (prp2_page_q) begin
              addr_q      <= prp2;
              page_left_q <= 13'h1000;
            end else begin
              state_q <= C_PRP;
            end
          end else if (rq_take) begin
            chunk_q   <= rq_len;
            fetched_q <= '0;
            sent_q    <= '0;
            state_q   <= C_XFER_DATA;
          end
        end

        C_XFER_DATA: begin
          if (fetch) begin
            ram_ptr_q <= ram_ptr_q + 1'b1;
            fetched_q <= fetched_q + 6'd1;
          end
          if (to_host_q && !from_ram_q && wd_take) id_ptr_q <= id_ptr_q + 10'd1;
          if (ram_we) ram_ptr_q <= ram_ptr_q + 1'b1;
          if (fetch) ram_v_q <= 1'b1;
          else if (wd_take) ram_v_q <= 1'b0;
          if (wd_take) sent_q <= sent_q + 6'd1;
          if (chunk_done) begin
            if (!to_host_q && rd_err) begin
              status_q <= SC_DATA_XFER;
              state_q  <= C_CQE;
            end else begin
              addr_q      <= addr_q + 62'(chunk_q);
              page_left_q <= page_left_q - {5'h0, chunk_q, 2'b00};
              left_q      <= left_q - {10'h0, chunk_q, 2'b00};
              state_q     <= C_XFER;
            end
          end
        end

        C_PRP: begin
          if (!cc_en) state_q <= C_IDLE;
          else if (rq_take) state_q <= C_PRP_DATA;
        end

        C_PRP_DATA: begin
          if (rd_valid) begin
            entry_lo_q <= rd_data[31:2];
            if (rd_last) begin
              if (rd_err) begin
                status_q <= SC_DATA_XFER;
                state_q  <= C_CQE;
              end else if (list_q[11:3] == '1 && left_q > 18'h1000) begin
                list_q  <= entry[63:3];
                state_q <= C_PRP;
              end else begin
                addr_q      <= entry;
                page_left_q <= 13'h1000;
                list_q      <= list_q + 61'd1;
                state_q     <= C_XFER;
              end
            end
          end
        end

        C_CQE: begin
          if (!cc_en) state_q <= C_IDLE;
          else if (rq_take) begin
            sent_q  <= '0;
            state_q <= C_CQE_DATA;
          end
        end

        C_CQE_DATA: begin
          if (wd_take) begin
            sent_q <= sent_q + 6'd1;
            if (sent_q == 6'd3) begin
              cq_tail_q[cq] <= cq_next;
              if (cq_next == '0) cq_phase_q[cq] <= !cq_phase_q[cq];
              state_q <= C_IDLE;
            end
          end
        end

        default: state_q <= C_IDLE;
      endcase
    end
  end

endmodule
