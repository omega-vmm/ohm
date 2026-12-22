// The RDL's external COMMON block, addressed by DW.
//
// FEATURES_OK sticks only if the driver took nothing more than FEATURES and
// took F_REQUIRED. An MSI-X vector the device does not have reads
// back as NO_VECTOR. Writing 0 to device_status resets the device once its
// virtqueues are idle; until then device_status reads as before.
module virtio_common
  import virtio_pkg::*;
#(
    parameter int          NQ,
    parameter int          QSIZE,
    parameter logic [63:0] FEATURES,
    parameter int          VECTORS
) (
    input  logic        clk,
    input  logic        rst_n,

    input  logic        req,
    input  logic [3:0]  dw,
    input  logic        req_is_wr,
    input  logic [31:0] wr_data,
    input  logic [31:0] wr_biten,
    output logic        rd_ack,
    output logic [31:0] rd_data,
    output logic        wr_ack,

    input  logic          vq_idle,
    input  logic          needs_reset,
    output logic          resetting,
    output logic          dev_reset,
    output logic          live,
    output logic [15:0]   config_vector,
    output logic [NQ-1:0] q_enable,
    output logic [15:0]   q_size[NQ],
    output logic [15:0]   q_vector[NQ],
    output logic [63:4]   q_desc[NQ],
    output logic [63:1]   q_driver[NQ],
    output logic [63:2]   q_device[NQ]
);

  localparam int QW = NQ > 1 ? $clog2(NQ) : 1;

  localparam logic [3:0] R_DFSELECT = 4'd0, R_DF = 4'd1, R_GFSELECT = 4'd2, R_GF = 4'd3,
                         R_MSIX = 4'd4, R_STATUS = 4'd5, R_QSIZE = 4'd6, R_QENABLE = 4'd7,
                         R_QDESC = 4'd8, R_QDRIVER = 4'd10, R_QDEVICE = 4'd12;

  logic [31:0]   dfselect_q, gfselect_q;
  logic [63:0]   gf_q;
  logic [7:0]    status_q;
  logic [15:0]   config_vector_q, qselect_q;
  logic          resetting_q, idle_q;
  logic [NQ-1:0] qenable_q;
  logic [15:0]   qsize_q[NQ], qvector_q[NQ];
  logic [63:0]   qdesc_q[NQ], qdriver_q[NQ], qdevice_q[NQ];

  logic          qv;
  logic [QW-1:0] qi;
  logic [31:0]   cur, wv;
  // An access, carried out the cycle after it comes, on what was there.
  logic          req_q, is_wr_q, features_ok_q;
  logic [3:0]    dw_q;
  logic [31:0]   cur_q, wr_data_q, wr_biten_q;

  assign qv = qselect_q < 16'(NQ);
  assign qi = qselect_q[QW-1:0];

  function automatic logic [31:0] half(input logic [63:0] v, input logic [31:0] sel);
    return sel == 32'd0 ? v[31:0] : sel == 32'd1 ? v[63:32] : '0;
  endfunction

  function automatic logic [15:0] vector(input logic [15:0] v);
    return int'(v) < VECTORS ? v : NO_VECTOR;
  endfunction

  always_comb begin
    cur = '0;
    case (dw)
      R_DFSELECT: cur = dfselect_q;
      R_DF:       cur = half(FEATURES, dfselect_q);
      R_GFSELECT: cur = gfselect_q;
      R_GF:       cur = half(gf_q, gfselect_q);
      R_MSIX:     cur = {16'(NQ), config_vector_q};
      R_STATUS:   cur = {qselect_q, 8'd0, status_q};
      default: ;
    endcase
    if (qv) begin
      case (dw)
        R_QSIZE:       cur = {qvector_q[qi], qsize_q[qi]};
        R_QENABLE:     cur = {31'd0, qenable_q[qi]};
        R_QDESC:       cur = qdesc_q[qi][31:0];
        R_QDESC + 1:   cur = qdesc_q[qi][63:32];
        R_QDRIVER:     cur = qdriver_q[qi][31:0];
        R_QDRIVER + 1: cur = qdriver_q[qi][63:32];
        R_QDEVICE:     cur = qdevice_q[qi][31:0];
        R_QDEVICE + 1: cur = qdevice_q[qi][63:32];
        default: ;
      endcase
    end
  end

  logic       we, features_ok;
  logic [7:0] driver_status;

  assign we      = req_q && is_wr_q;
  assign wv      = cur_q & ~wr_biten_q | wr_data_q & wr_biten_q;
  assign rd_ack  = req_q && !is_wr_q;
  assign rd_data = cur_q;

  always_ff @(posedge clk) begin
    req_q         <= rst_n && req;
    is_wr_q       <= req_is_wr;
    dw_q          <= dw;
    cur_q         <= cur;
    wr_data_q     <= wr_data;
    wr_biten_q    <= wr_biten;
    features_ok_q <= features_ok;
    idle_q        <= rst_n && vq_idle;
  end

  assign wr_ack  = we;

  assign features_ok   = (gf_q & ~FEATURES) == '0 && (gf_q & F_REQUIRED) == F_REQUIRED;
  assign driver_status = wv[7:0] & ~NEEDS_RESET & ~(features_ok_q ? 8'h0 : FEATURES_OK) |
                         status_q & NEEDS_RESET;
  assign dev_reset     = resetting_q && idle_q;

  always_ff @(posedge clk) begin
    if (!rst_n || dev_reset) begin
      dfselect_q      <= '0;
      gfselect_q      <= '0;
      gf_q            <= '0;
      status_q        <= '0;
      config_vector_q <= NO_VECTOR;
      qselect_q       <= '0;
      qenable_q       <= '0;
      resetting_q     <= 1'b0;
      for (int q = 0; q < NQ; q++) begin
        qsize_q[q]   <= 16'(QSIZE);
        qvector_q[q] <= NO_VECTOR;
        qdesc_q[q]   <= '0;
        qdriver_q[q] <= '0;
        qdevice_q[q] <= '0;
      end
    end else begin
      if (needs_reset) status_q <= status_q | NEEDS_RESET;
      if (we) begin
        case (dw_q)
          R_DFSELECT: dfselect_q <= wv;
          R_GFSELECT: gfselect_q <= wv;
          R_GF: begin
            if (gfselect_q == 32'd0) gf_q[31:0]  <= wv;
            if (gfselect_q == 32'd1) gf_q[63:32] <= wv;
          end
          R_MSIX: config_vector_q <= vector(wv[15:0]);
          R_STATUS: begin
            qselect_q <= wv[31:16];
            if (wr_biten_q[7:0] != '0) begin
              if (wv[7:0] == '0) resetting_q <= 1'b1;
              else status_q <= driver_status;
            end
          end
          default: ;
        endcase
        if (qv) begin
          case (dw_q)
            R_QSIZE: begin
              qsize_q[qi]   <= wv[15:0];
              qvector_q[qi] <= vector(wv[31:16]);
            end
            R_QENABLE:     qenable_q[qi]        <= wv[0];
            R_QDESC:       qdesc_q[qi][31:0]    <= wv;
            R_QDESC + 1:   qdesc_q[qi][63:32]   <= wv;
            R_QDRIVER:     qdriver_q[qi][31:0]  <= wv;
            R_QDRIVER + 1: qdriver_q[qi][63:32] <= wv;
            R_QDEVICE:     qdevice_q[qi][31:0]  <= wv;
            R_QDEVICE + 1: qdevice_q[qi][63:32] <= wv;
            default: ;
          endcase
        end
      end
    end
  end

  assign live          = (status_q & (DRIVER_OK | NEEDS_RESET)) == DRIVER_OK && !resetting_q;
  assign resetting     = resetting_q;
  assign config_vector = config_vector_q;
  assign q_enable      = qenable_q;

  for (genvar q = 0; q < NQ; q++) begin : g_q
    assign q_size[q]   = qsize_q[q];
    assign q_vector[q] = qvector_q[q];
    assign q_desc[q]   = qdesc_q[q][63:4];
    assign q_driver[q] = qdriver_q[q][63:1];
    assign q_device[q] = qdevice_q[q][63:2];
  end

endmodule
