// NC controllers, one per function, served by one engine: it takes commands
// one at a time, round robin across every controller's submission queues,
// and posts each completion followed by its queue's MSI-X vector. Queue g
// of the flat arrays is queue g % NQ of controller g / NQ.
//
// Its DMA is an AXI4 master of DATA_W-bit beats, the function in AxUSER and
// an ID for each use (axi_id_t). An SQE is one beat. Data moves a page a
// burst, as many bursts in flight as the shell takes, between the host and
// rows of the namespace RAM or of Identify data; PRP list entries come a
// beat at a time. Pages are whole beats, so each DW of a transfer keeps its
// lane on the bus from page to page, PRP1's offset in its beat: each row is
// made of two beats, and each beat of two rows, the one before in prev_q.
// A completion is written once the data's bursts are answered, and its
// vector raised at its own response, so that both follow the data.
//
// Admin: Identify (controller, the controller's namespace, active namespace
// list, and to the primary its capabilities and secondary controller list),
// Create and Delete I/O SQ and CQ, Set and Get Features (Number of Queues),
// Get Log Page (the mandatory logs, all zero), Asynchronous Event Request,
// which is never completed, and to the primary Virtualization Management.
// I/O: Read, Write and Flush, through PRP1, PRP2 and PRP lists.
//
// Controller 0 is the primary, with NQ queue pairs and VECTORS vectors of
// its own. The rest are secondaries, offline, with no resources, until the
// primary assigns them some and brings them online; ctl_rst resets one as
// it goes online or offline. An offline secondary reports CSTS.CFS and
// never becomes ready.
//
// Clearing a controller's CC.EN stops its command at the next DMA request
// and clears its queues. A failed SQE fetch sets its CSTS.CFS until then.
module nvme0_ctrl
  import nvme0_pkg::*;
#(
    parameter logic [15:0] VID,
    parameter logic [15:0] SSVID,
    parameter int          VECTORS,
    parameter int          NC,
    parameter int          DATA_W,
    parameter int          RAM_W = $clog2(NC * NS_BYTES / (DATA_W / 8))
) (
    input  logic                clk,
    input  logic                rst_n,

    input  logic [NC-1:0]       cc_en,
    input  logic [15:0]         mqes,
    input  logic [11:0]         asqs[NC],
    input  logic [11:0]         acqs[NC],
    input  logic [63:12]        asq[NC],
    input  logic [63:12]        acq[NC],
    input  logic [15:0]         sq_tail[NC*NQ],
    input  logic [15:0]         cq_head[NC*NQ],
    output logic [NC*NQ-1:0]    sq_db_clr,
    output logic [NC*NQ-1:0]    cq_db_clr,
    output logic [NC-1:0]       rdy,
    output logic [NC-1:0]       cfs,
    output logic [NC-1:0]       ctl_rst,
    output logic [15:0]         vectors[NC],

    output logic                m_axi_awvalid,
    input  logic                m_axi_awready,
    output logic [15:0]         m_axi_awid,
    output logic [63:0]         m_axi_awaddr,
    output logic [7:0]          m_axi_awlen,
    output logic [2:0]          m_axi_awsize,
    output logic [1:0]          m_axi_awburst,
    output fn_t                 m_axi_awuser,
    output logic                m_axi_wvalid,
    input  logic                m_axi_wready,
    output logic [DATA_W-1:0]   m_axi_wdata,
    output logic [DATA_W/8-1:0] m_axi_wstrb,
    output logic                m_axi_wlast,
    input  logic                m_axi_bvalid,
    output logic                m_axi_bready,
    input  logic [15:0]         m_axi_bid,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [1:0]          m_axi_bresp,  // a write is posted
    /* verilator lint_on UNUSEDSIGNAL */
    output logic                m_axi_arvalid,
    input  logic                m_axi_arready,
    output logic [15:0]         m_axi_arid,
    output logic [63:0]         m_axi_araddr,
    output logic [7:0]          m_axi_arlen,
    output logic [2:0]          m_axi_arsize,
    output logic [1:0]          m_axi_arburst,
    output fn_t                 m_axi_aruser,
    input  logic                m_axi_rvalid,
    output logic                m_axi_rready,
    input  logic [15:0]         m_axi_rid,
    input  logic [DATA_W-1:0]   m_axi_rdata,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [1:0]          m_axi_rresp,  // OKAY or SLVERR
    /* verilator lint_on UNUSEDSIGNAL */
    input  logic                m_axi_rlast,

    output logic                irq_valid,
    output fn_t                 irq_fn,
    output logic [4:0]          irq_vector,

    output logic                ram_we,
    output logic                ram_re,
    output logic [RAM_W-1:0]    ram_addr,
    output logic [DATA_W-1:0]   ram_wdata,
    input  logic [DATA_W-1:0]   ram_rdata,

    output logic                busy
);

  typedef enum logic [3:0] {
    C_IDLE,
    C_FETCH,
    C_FETCH_DATA,
    C_EXEC,
    C_XFER,
    C_PRP_DATA,
    C_DRAIN,
    C_CQE,
    C_CQE_DATA
  } state_t;
  state_t state_q;

  typedef enum logic [15:0] {
    AXI_SQE,
    AXI_PRP,
    AXI_DATA,
    AXI_CQE
  } axi_id_t;

  if (DATA_W != 512) begin : g_check_width
    $error("an SQE is a beat: DATA_W is %0d, not 512", DATA_W);
  end

  localparam int CW = NC > 1 ? $clog2(NC) : 1;
  localparam int GW = CW + QW;
  localparam int NT = NC * NQ;

  localparam int DWS        = DATA_W / 32;
  localparam int LW         = $clog2(DWS);
  localparam int BW         = LW + 2;
  localparam int NS_ROWS    = NS_BYTES / (DATA_W / 8);
  localparam int BLOCK_ROWS = 512 / (DATA_W / 8);

  typedef logic [DWS-1:0][31:0] beat_t;

  // Sizes are entries - 1, bases are 4 KiB pages.
  logic [NT-1:0] sq_valid_q, cq_valid_q, cq_phase_q, cq_ien_q;
  logic [63:12]  sq_base_q[NT], cq_base_q[NT];
  logic [15:0]   sq_size_q[NT], cq_size_q[NT], sq_head_q[NT], cq_tail_q[NT];
  logic [QW-1:0] sq_cq_q[NT];
  logic [4:0]    cq_iv_q[NT];
  logic [NC-1:0] rdy_q, cfs_q;
  logic [GW:0]   rr_q;  // NT for queue 0 next

  // Each controller's queue pairs and vectors, and whether it is online.
  logic [NC-1:0] online_q, ctl_rst_q;
  logic [15:0]   nvq_q[NC], nvi_q[NC];

  logic [31:0]   sqe_q[16];
  logic [GW-1:0] cur_q;  // the command's queue
  logic [CW-1:0] ctl;
  logic [QW-1:0] qid;
  logic [10:0]   status_q;
  logic [31:0]   result_q;

  assign ctl = cur_q[GW-1:QW];
  assign qid = cur_q[QW-1:0];

  logic [7:0]  opcode;
  logic [15:0] cid;
  logic [31:0] nsid, cdw10, cdw11;
  logic [63:0] prp1, slba;
  logic [63:3] prp2;
  logic [15:0] nlb;

  assign opcode = sqe_q[0][7:0];
  assign cid    = sqe_q[0][31:16];
  assign nsid   = sqe_q[1];
  assign prp1   = {sqe_q[7], sqe_q[6]};
  assign prp2   = {sqe_q[9], sqe_q[8][31:3]};
  assign cdw10  = sqe_q[10];
  assign cdw11  = sqe_q[11];
  assign slba   = {cdw11, cdw10};
  assign nlb    = sqe_q[12][15:0];

  // The bursts still to request: left_q bytes from addr_q, which has
  // page_left_q bytes left in its page; the next page is PRP2 itself or
  // the PRP list entry at list_q, in list_row_q if list_v_q. pend_q data
  // bursts are unanswered, and wpend_q writes are owed their W beats.
  logic                       to_host_q, from_ram_q, prp2_page_q, list_v_q, err_q;
  ident_t                     ident_q;
  logic [17:0]                left_q;
  logic [12:0]                page_left_q;
  logic [63:2]                addr_q;
  logic [63:3]                list_q;
  logic [DATA_W/64-1:0][63:0] list_row_q;
  logic [5:0]                 pend_q, wpend_q;

  // The data: beats_q beats on the bus, from PRP1's lane of the first to
  // the lane before end_q of the last, beat_q the next to write; rows_q
  // rows, fetched_q of them read so far, the last in the RAM's or
  // Identify's read data if row_v_q. A beat from the host completes a row,
  // but the first if PRP1's lane is not 0.
  logic [LW-1:0]    lane, end_q;
  logic [11:0]      beats_q, beat_q, rows_q, fetched_q;
  logic [11-BW:0]   page_beat;
  logic             last_beat, first_q, row_v_q;
  beat_t            prev_q;
  logic [RAM_W-1:0] ram_ptr_q;

  assign lane      = prp1[BW-1:2];
  assign page_beat = prp1[11:BW] + beat_q[11-BW:0];
  assign last_beat = beat_q == beats_q - 12'd1;

  // The burst, until the slave takes it.
  logic        ax_q, ax_we_q;
  axi_id_t     ax_id_q;
  logic [63:2] ax_addr_q;
  logic [7:0]  ax_len_q;

  logic [NT-1:0] has_cmd;
  logic          pick_valid;
  logic [GW-1:0] pick;

  // The first queue from rr_q on with a command, else the first of all.
  always_comb begin
    pick_valid = 1'b0;
    pick       = '0;
    for (int i = 0; i < NT; i++) begin
      has_cmd[i] = sq_valid_q[i] && sq_head_q[i] != sq_tail[i] &&
                   cc_en[i/NQ] && rdy_q[i/NQ] && !cfs_q[i/NQ];
    end
    for (int i = NT - 1; i >= 0; i--) begin
      if (has_cmd[i]) begin
        pick_valid = 1'b1;
        pick       = GW'(i);
      end
    end
    for (int i = NT - 1; i >= 0; i--) if (has_cmd[i] && i >= int'(rr_q)) pick = GW'(i);
  end

  function automatic logic [15:0] wrap_inc(input logic [15:0] i, input logic [15:0] size);
    return i == size ? '0 : i + 16'd1;
  endfunction

  logic [15:0]   arg_q, arg_size, arg_cq, arg_iv, nvq, nvi;
  logic [GW-1:0] q;
  logic          q_ok, size_ok, sq_uses_q, admin, primary;
  logic          xfer, held;
  logic [10:0]   status;
  logic [31:0]   result;
  logic [17:0]   xfer_bytes;
  logic [15:0]   xfer_dws;
  logic [31:0]   log_dws, own_ns;

  assign arg_q    = cdw10[15:0];
  assign arg_size = cdw10[31:16];
  assign arg_cq   = cdw11[31:16];
  assign arg_iv   = cdw11[31:16];
  assign nvq      = nvq_q[ctl];
  assign nvi      = nvi_q[ctl];
  assign q        = {ctl, arg_q[QW-1:0]};
  assign q_ok     = arg_q != '0 && arg_q < nvq;
  assign size_ok  = arg_size != '0 && arg_size <= mqes;
  assign admin    = qid == '0;
  assign primary  = ctl == '0;
  assign log_dws  = {cdw11[15:0], cdw10[31:16]};
  assign own_ns   = 32'(ctl) + 32'd1;

  always_comb begin
    sq_uses_q = 1'b0;
    for (int i = 0; i < NQ; i++) begin
      if (sq_valid_q[{ctl, QW'(i)}] && sq_cq_q[{ctl, QW'(i)}] == q[QW-1:0]) sq_uses_q = 1'b1;
    end
  end

  // Virtualization Management of secondary vm_ctl.
  logic [3:0]    vm_act;
  logic [2:0]    vm_rt;
  logic [15:0]   vm_cntlid, vm_nr;
  logic [CW-1:0] vm_ctl;
  logic          vm_sec, vm_online, vm_offline;

  assign vm_act     = cdw10[3:0];
  assign vm_rt      = cdw10[10:8];
  assign vm_cntlid  = cdw10[31:16];
  assign vm_nr      = cdw11[15:0];
  assign vm_ctl     = vm_cntlid[CW-1:0];
  assign vm_sec     = vm_cntlid != '0 && vm_cntlid < 16'(NC);
  assign vm_online  = vm_act == VM_SEC_ONLINE && !online_q[vm_ctl];
  assign vm_offline = vm_act == VM_SEC_OFFLINE && online_q[vm_ctl];

  always_comb begin
    status     = SC_SUCCESS;
    result     = '0;
    xfer       = 1'b0;
    held       = 1'b0;
    xfer_bytes = 18'd4096;
    if (admin) begin
      case (opcode)
        ADM_IDENTIFY:  if (cdw10[7:0] <= CNS_NS_LIST ||
                           (primary && cdw10[7:0] inside {CNS_PRI_CAP, CNS_SEC_LIST}))
                         xfer = 1'b1;
                       else status = SC_INVALID_FIELD;
        ADM_CREATE_CQ: if (!q_ok || cq_valid_q[q]) status = SC_INVALID_QID;
                       else if (!size_ok) status = SC_INVALID_QSIZE;
                       else if (!cdw11[0]) status = SC_INVALID_FIELD;
                       else if (cdw11[1] && arg_iv >= nvi) status = SC_INVALID_IV;
        ADM_CREATE_SQ: if (!q_ok || sq_valid_q[q]) status = SC_INVALID_QID;
                       else if (!size_ok) status = SC_INVALID_QSIZE;
                       else if (!cdw11[0]) status = SC_INVALID_FIELD;
                       else if (arg_cq == '0 || arg_cq >= nvq || !cq_valid_q[{ctl, arg_cq[QW-1:0]}])
                         status = SC_INVALID_CQ;
        ADM_DELETE_SQ: if (!q_ok || !sq_valid_q[q]) status = SC_INVALID_QID;
        ADM_DELETE_CQ: if (!q_ok || !cq_valid_q[q]) status = SC_INVALID_QID;
                       else if (sq_uses_q) status = SC_QUEUE_DELETE;
        ADM_SET_FEAT, ADM_GET_FEAT:
          if (cdw10[7:0] == FEAT_NUM_QUEUES) result = {nvq - 16'd2, nvq - 16'd2};
          else if (!(opcode == ADM_SET_FEAT && cdw10[7:0] == FEAT_ASYNC_EVT))
            status = SC_INVALID_FIELD;
        ADM_GET_LOG: begin
          xfer_bytes = 18'({log_dws[9:0], 2'b00} + 12'd4);
          if (!(cdw10[7:0] inside {8'h01, 8'h02, 8'h03})) status = SC_INVALID_LOG;
          else if (log_dws >= 32'd1024) status = SC_INVALID_FIELD;
          else xfer = 1'b1;
        end
        ADM_ASYNC_EVT: held = 1'b1;
        // The primary has no flexible resources, and gets none: secondaries
        // take them all.
        ADM_VIRT_MGMT:
          if (!primary) status = SC_INVALID_OP;
          else if (vm_rt > 3'd1) status = SC_RES_ID;
          else if (vm_act == VM_PRI_ALLOC) begin
            if (vm_cntlid != '0) status = SC_CTRL_ID;
            else if (vm_nr != '0) status = SC_NUM_RES;
          end else if (!(vm_act inside {VM_SEC_OFFLINE, VM_SEC_ASSIGN, VM_SEC_ONLINE}))
            status = SC_INVALID_FIELD;
          else if (!vm_sec) status = SC_CTRL_ID;
          else if (vm_act == VM_SEC_ASSIGN) begin
            if (online_q[vm_ctl]) status = SC_SEC_STATE;
            else if (vm_nr > (vm_rt[0] ? 16'(VECTORS) : 16'(NQ))) status = SC_NUM_RES;
            else result = 32'(vm_nr);
          end else if (vm_act == VM_SEC_ONLINE &&
                       (nvq_q[vm_ctl] < 16'd2 || nvi_q[vm_ctl] == '0))
            status = SC_SEC_STATE;
        default:       status = SC_INVALID_OP;
      endcase
    end else begin
      case (opcode)
        IO_FLUSH: if (nsid != own_ns && nsid != '1) status = SC_INVALID_NS;
        IO_READ, IO_WRITE: begin
          xfer_bytes = 18'({nlb, 9'h0} + 25'h200);
          if (nsid != own_ns) status = SC_INVALID_NS;
          else if (int'(nlb) >= 1 << (MDTS + 3)) status = SC_INVALID_FIELD;
          else if (slba >= 64'(NS_BLOCKS) || 64'(nlb) >= 64'(NS_BLOCKS) - slba)
            status = SC_LBA_RANGE;
          else xfer = 1'b1;
        end
        default: status = SC_INVALID_OP;
      endcase
    end
  end

  assign xfer_dws = xfer ? xfer_bytes[17:2] : '0;

  ident_t ident;

  always_comb begin
    ident = ID_ZERO;
    if (opcode == ADM_IDENTIFY) begin
      case (cdw10[7:0])
        CNS_NS:       ident = nsid == own_ns ? ID_NS : ID_ZERO;
        CNS_CTRL:     ident = ID_CTRL;
        CNS_NS_LIST:  ident = nsid < own_ns ? ID_NS_LIST : ID_ZERO;
        CNS_PRI_CAP:  ident = ID_PRI_CAP;
        CNS_SEC_LIST: ident = ID_SEC_LIST;
        default:      ;
      endcase
    end
  end

  // The row of Identify data last fetched.
  logic [9-LW:0] ident_ptr;
  beat_t         ident_row;

  assign ident_ptr = fetched_q[9-LW:0] - 1'b1;

  for (genvar k = 0; k < DWS; k++) begin : g_identify
    nvme0_identify #(
        .VID    (VID),
        .SSVID  (SSVID),
        .VECTORS(VECTORS),
        .NC     (NC)
    ) u_identify (
        .page  (ident_q),
        .dw    ({ident_ptr, LW'(k)}),
        .cntlid(16'(ctl)),
        .cntid (cdw10[31:16]),
        .online(online_q),
        .nvq   (nvq_q),
        .nvi   (nvi_q),
        .data  (ident_row[k])
    );
  end

  logic exec_ok;
  assign exec_ok = state_q == C_EXEC && status == SC_SUCCESS;

  always_comb begin
    for (int i = 0; i < NT; i++) begin
      sq_db_clr[i] = !cc_en[i/NQ];
      cq_db_clr[i] = !cc_en[i/NQ];
    end
    if (exec_ok && admin && opcode == ADM_CREATE_SQ) sq_db_clr[q] = 1'b1;
    if (exec_ok && admin && opcode == ADM_CREATE_CQ) cq_db_clr[q] = 1'b1;
  end

  logic          en, xfer_go, ax_take, ax_free, issue, list_fetch;
  logic [12:0]   seg;
  logic [63:3]   entry;
  logic [GW-1:0] cq;
  logic [15:0]   cq_next;
  logic          cq_full;
  logic          rq_valid, rq_we;
  axi_id_t       rq_id;
  logic [63:2]   rq_addr;
  logic [7:0]    rq_len;

  assign en      = cc_en[ctl];
  assign xfer_go = en && !err_q && left_q != '0;
  assign ax_take = (m_axi_awvalid && m_axi_awready) || (m_axi_arvalid && m_axi_arready);
  assign ax_free = !ax_q || ax_take;
  assign seg     = left_q < 18'(page_left_q) ? 13'(left_q) : page_left_q;
  assign entry   = list_row_q[list_q[BW-1:3]][63:3];
  assign cq      = {ctl, sq_cq_q[cur_q]};
  assign cq_next = wrap_inc(cq_tail_q[cq], cq_size_q[cq]);
  assign cq_full = cq_next == cq_head[cq];

  // A data burst to the end of the page or the data, or the row of the
  // PRP list from list_q.
  assign issue      = state_q == C_XFER && xfer_go && page_left_q != '0 && ax_free;
  assign list_fetch = state_q == C_XFER && xfer_go && page_left_q == '0 && !prp2_page_q &&
                      !list_v_q && ax_free;

  always_comb begin
    rq_valid = 1'b0;
    rq_we    = 1'b0;
    rq_id    = AXI_DATA;
    rq_addr  = addr_q;
    rq_len   = 8'((13'({addr_q[BW-1:2], 2'b00}) + seg - 13'd1) >> BW);
    case (state_q)
      C_FETCH: begin
        rq_valid = en;
        rq_id    = AXI_SQE;
        rq_addr  = {sq_base_q[cur_q], 10'h0} + 62'({sq_head_q[cur_q], 4'h0});
        rq_len   = '0;
      end
      C_XFER: begin
        rq_valid = issue || list_fetch;
        rq_we    = issue && to_host_q;
        if (list_fetch) begin
          rq_id   = AXI_PRP;
          rq_addr = {list_q, 1'b0};
          rq_len  = '0;
        end
      end
      C_CQE: begin
        rq_valid = en && !cq_full;
        rq_we    = 1'b1;
        rq_id    = AXI_CQE;
        rq_addr  = {cq_base_q[cq], 10'h0} + 62'({cq_tail_q[cq], 2'h0});
        rq_len   = '0;
      end
      default: ;
    endcase
  end

  logic           r_sqe, r_prp, r_data, b_data, b_cqe, cqe_w, w_take, w_data_take, fetch;
  logic [DWS-1:0] lanes;
  beat_t          src;
  logic [127:0]   cqe;

  assign r_sqe  = m_axi_rvalid && m_axi_rid == AXI_SQE;
  assign r_prp  = m_axi_rvalid && m_axi_rid == AXI_PRP;
  assign r_data = m_axi_rvalid && m_axi_rid == AXI_DATA;
  assign b_data = m_axi_bvalid && m_axi_bid == AXI_DATA;
  assign b_cqe  = m_axi_bvalid && m_axi_bid == AXI_CQE;

  assign cqe_w       = state_q == C_CQE_DATA;
  assign w_take      = m_axi_wvalid && m_axi_wready;
  assign w_data_take = w_take && !cqe_w;
  assign fetch       = to_host_q && fetched_q != rows_q && (!row_v_q || w_data_take);
  assign src         = from_ram_q ? ram_rdata : ident_row;
  assign cqe         = {{status_q != SC_SUCCESS, 3'b0, status_q, cq_phase_q[cq], cid},
                        {16'(qid), sq_head_q[cur_q]}, 32'h0, result_q};

  always_comb begin
    lanes = '1;
    if (cqe_w) begin
      lanes = DWS'(4'hf) << {cq_tail_q[cq][LW-3:0], 2'b00};
    end else begin
      if (beat_q == '0) lanes &= '1 << lane;
      if (last_beat && end_q != '0) lanes &= ~('1 << end_q);
    end
  end

  always_comb begin
    for (int k = 0; k < DWS; k++) m_axi_wstrb[4*k+:4] = {4{lanes[k]}};
  end

  // The beat from the row and the one before it, a row from the beat and
  // the one before it.
  logic [2*DATA_W-1:0] w_pair, r_pair;

  assign w_pair = {src, prev_q};
  assign r_pair = {m_axi_rdata, prev_q};

  assign ram_re    = fetch && from_ram_q;
  assign ram_we    = r_data && !m_axi_rresp[1] && !(first_q && lane != '0);
  assign ram_addr  = ram_ptr_q;
  assign ram_wdata = r_pair[32*(lane == '0 ? DWS : int'(lane))+:DATA_W];

  assign m_axi_awvalid = ax_q && ax_we_q;
  assign m_axi_arvalid = ax_q && !ax_we_q;
  assign m_axi_awid    = ax_id_q;
  assign m_axi_arid    = ax_id_q;
  assign m_axi_awaddr  = {ax_addr_q, 2'b00};
  assign m_axi_araddr  = {ax_addr_q, 2'b00};
  assign m_axi_awlen   = ax_len_q;
  assign m_axi_arlen   = ax_len_q;
  assign m_axi_awsize  = 3'(BW);
  assign m_axi_arsize  = 3'(BW);
  assign m_axi_awburst = 2'b01;
  assign m_axi_arburst = 2'b01;
  assign m_axi_awuser  = fn_t'(ctl);
  assign m_axi_aruser  = fn_t'(ctl);
  // Past the last row, a beat needs only the row before.
  assign m_axi_wvalid  = wpend_q != '0 && (cqe_w || row_v_q || fetched_q == rows_q);
  assign m_axi_wdata   = cqe_w ? {DATA_W / 128{cqe}} : w_pair[32*(DWS-int'(lane))+:DATA_W];
  assign m_axi_wlast   = cqe_w || &page_beat || last_beat;
  assign m_axi_bready  = 1'b1;
  assign m_axi_rready  = 1'b1;

  assign irq_valid  = cqe_w && b_cqe && cq_ien_q[cq];
  assign irq_fn     = fn_t'(ctl);
  assign irq_vector = cq_iv_q[cq];

  assign rdy     = rdy_q;
  assign cfs     = cfs_q | ~online_q;
  assign ctl_rst = ctl_rst_q;
  assign vectors = nvi_q;
  // Waiting for room in a completion queue needs a doorbell write first.
  assign busy = (state_q != C_IDLE && !(state_q == C_CQE && cq_full)) ||
                (cc_en & online_q) != rdy_q || pick_valid;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q    <= C_IDLE;
      sq_valid_q <= '0;
      cq_valid_q <= '0;
      rdy_q      <= '0;
      cfs_q      <= '0;
      rr_q       <= '0;
      ax_q       <= 1'b0;
      pend_q     <= '0;
      wpend_q    <= '0;
      rows_q     <= '0;
      fetched_q  <= '0;
      online_q   <= NC'(1);
      ctl_rst_q  <= '0;
      for (int c = 0; c < NC; c++) begin
        nvq_q[c] <= c == 0 ? 16'(NQ) : '0;
        nvi_q[c] <= c == 0 ? 16'(VECTORS) : '0;
      end
    end else begin
      ctl_rst_q <= '0;
      if (ax_take) ax_q <= 1'b0;
      if (rq_valid) begin
        ax_q      <= 1'b1;
        ax_we_q   <= rq_we;
        ax_id_q   <= rq_id;
        ax_addr_q <= rq_addr;
        ax_len_q  <= rq_len;
      end
      pend_q  <= pend_q + 6'(ax_take && ax_id_q == AXI_DATA) - 6'(b_data) -
                 6'(r_data && m_axi_rlast);
      wpend_q <= wpend_q + 6'(ax_take && ax_we_q) - 6'(w_take && m_axi_wlast);

      if (fetch) begin
        fetched_q <= fetched_q + 12'd1;
        row_v_q   <= 1'b1;
      end else if (w_data_take) begin
        row_v_q <= 1'b0;
      end
      if (w_data_take) begin
        prev_q <= src;
        beat_q <= beat_q + 12'd1;
      end
      if (r_data) begin
        prev_q  <= m_axi_rdata;
        first_q <= 1'b0;
        if (m_axi_rresp[1]) err_q <= 1'b1;
      end
      if (ram_re || ram_we) ram_ptr_q <= ram_ptr_q + 1'b1;

      case (state_q)
        C_IDLE: begin
          if (pick_valid) begin
            cur_q   <= pick;
            rr_q    <= (GW + 1)'(pick) + 1'b1;
            state_q <= C_FETCH;
          end
        end

        C_FETCH: state_q <= en ? C_FETCH_DATA : C_IDLE;

        C_FETCH_DATA: begin
          if (r_sqe) begin
            for (int k = 0; k < 16; k++) sqe_q[k] <= m_axi_rdata[32*k+:32];
            if (m_axi_rresp[1]) begin
              cfs_q[ctl] <= 1'b1;
              state_q    <= C_IDLE;
            end else begin
              sq_head_q[cur_q] <= wrap_inc(sq_head_q[cur_q], sq_size_q[cur_q]);
              state_q          <= C_EXEC;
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
              ADM_VIRT_MGMT: begin
                if (vm_act == VM_SEC_ASSIGN && vm_rt[0]) nvi_q[vm_ctl] <= vm_nr;
                if (vm_act == VM_SEC_ASSIGN && !vm_rt[0]) nvq_q[vm_ctl] <= vm_nr;
                if (vm_act == VM_SEC_ONLINE) online_q[vm_ctl] <= 1'b1;
                if (vm_act == VM_SEC_OFFLINE) begin
                  online_q[vm_ctl] <= 1'b0;
                  nvq_q[vm_ctl]    <= '0;
                  nvi_q[vm_ctl]    <= '0;
                end
                if (vm_online || vm_offline) ctl_rst_q[vm_ctl] <= 1'b1;
              end
              default: ;
            endcase
          end
          to_host_q   <= !(opcode == IO_WRITE && !admin);
          from_ram_q  <= !admin;
          ident_q     <= ident;
          left_q      <= xfer_bytes;
          addr_q      <= prp1[63:2];
          page_left_q <= 13'h1000 - 13'(prp1[11:0]);
          prp2_page_q <= (19'(xfer_bytes) <= 19'h2000 - 19'(prp1[11:0]));
          list_q      <= prp2;
          list_v_q    <= 1'b0;
          err_q       <= 1'b0;
          end_q       <= lane + LW'(xfer_dws);
          beats_q     <= 12'((16'(lane) + xfer_dws + 16'(DWS - 1)) >> LW);
          rows_q      <= 12'((xfer_dws + 16'(DWS - 1)) >> LW);
          beat_q      <= '0;
          fetched_q   <= '0;
          row_v_q     <= 1'b0;
          first_q     <= 1'b1;
          ram_ptr_q   <= RAM_W'(ctl) * RAM_W'(NS_ROWS) + RAM_W'(slba) * RAM_W'(BLOCK_ROWS);
        end

        C_XFER: begin
          if (!xfer_go) begin
            state_q <= C_DRAIN;
          end else if (issue) begin
            addr_q      <= addr_q + 62'(seg >> 2);
            left_q      <= left_q - 18'(seg);
            page_left_q <= page_left_q - seg;
          end else if (list_fetch) begin
            state_q <= C_PRP_DATA;
          end else if (page_left_q == '0) begin
            if (prp2_page_q) begin
              addr_q      <= {prp2[63:12], 10'h0};
              page_left_q <= 13'h1000;
            end else if (list_v_q && list_q[11:3] == '1 && left_q > 18'h1000) begin
              list_q   <= entry;
              list_v_q <= 1'b0;
            end else if (list_v_q) begin
              addr_q      <= {entry[63:12], 10'h0};
              page_left_q <= 13'h1000;
              list_q      <= list_q + 61'd1;
              if (&list_q[BW-1:3]) list_v_q <= 1'b0;
            end
          end
        end

        C_PRP_DATA: begin
          if (r_prp) begin
            if (m_axi_rresp[1]) err_q <= 1'b1;
            list_row_q <= m_axi_rdata;
            list_v_q   <= 1'b1;
            state_q    <= C_XFER;
          end
        end

        C_DRAIN: begin
          if (!ax_q && pend_q == '0) begin
            if (err_q) status_q <= SC_DATA_XFER;
            state_q <= C_CQE;
          end
        end

        C_CQE: begin
          if (!en) state_q <= C_IDLE;
          else if (!cq_full) state_q <= C_CQE_DATA;
        end

        C_CQE_DATA: begin
          if (b_cqe) begin
            cq_tail_q[cq] <= cq_next;
            if (cq_next == '0) cq_phase_q[cq] <= !cq_phase_q[cq];
            state_q <= C_IDLE;
          end
        end

        default: state_q <= C_IDLE;
      endcase

      // A controller's enable, when the engine is not at its command.
      for (int c = 0; c < NC; c++) begin
        if (state_q == C_IDLE || ctl != CW'(c)) begin
          if (!cc_en[c]) begin
            rdy_q[c] <= 1'b0;
            cfs_q[c] <= 1'b0;
            for (int i = 0; i < NQ; i++) begin
              sq_valid_q[c*NQ+i] <= 1'b0;
              cq_valid_q[c*NQ+i] <= 1'b0;
            end
          end else if (!rdy_q[c] && online_q[c]) begin
            sq_base_q[c*NQ]  <= asq[c];
            sq_size_q[c*NQ]  <= 16'(asqs[c]);
            sq_head_q[c*NQ]  <= '0;
            sq_cq_q[c*NQ]    <= '0;
            cq_base_q[c*NQ]  <= acq[c];
            cq_size_q[c*NQ]  <= 16'(acqs[c]);
            cq_tail_q[c*NQ]  <= '0;
            cq_phase_q[c*NQ] <= 1'b1;
            cq_ien_q[c*NQ]   <= 1'b1;
            cq_iv_q[c*NQ]    <= '0;
            sq_valid_q[c*NQ] <= 1'b1;
            cq_valid_q[c*NQ] <= 1'b1;
            rdy_q[c]         <= 1'b1;
          end
        end
      end
    end
  end

endmodule
