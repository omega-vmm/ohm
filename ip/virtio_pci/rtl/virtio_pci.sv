// A virtio PCI device but for its register block and device function. The
// chip's register block, from virtio_pci.rdl, serves app_*, passes its COMMON
// block to common_* and its NOTIFY writes to notify_*, and sets its ISR bits
// from isr_queue and isr_config, clearing them on dev_reset. The function
// takes chains as in virtio_vq and holds the clock with fn_busy.
module virtio_pci #(
    parameter pcie_ep_pkg::ep_cfg_t CFG,
    parameter int                   APP_W,
    parameter int                   NQ,
    parameter int                   QSIZE,
    parameter logic [63:0]          FEATURES
) (
    input  logic        clk,
    input  logic        rst_n,

    input  logic        rx_valid,
    input  logic        rx_sop,
    input  logic        rx_eop,
    input  logic [31:0] rx_data,
    output logic        rx_ready,

    output logic        tx_valid,
    output logic        tx_sop,
    output logic        tx_eop,
    output logic [31:0] tx_data,
    input  logic        tx_ready,

    output logic        clkreq,

    output logic             app_req,
    output logic             app_req_is_wr,
    output logic [APP_W-1:0] app_addr,
    output logic [31:0]      app_wr_data,
    output logic [31:0]      app_wr_biten,
    input  logic             app_rd_ack,
    input  logic             app_rd_err,
    input  logic [31:0]      app_rd_data,
    input  logic             app_wr_ack,
    input  logic             app_wr_err,

    input  logic        common_req,
    input  logic [3:0]  common_dw,
    input  logic        common_req_is_wr,
    input  logic [31:0] common_wr_data,
    input  logic [31:0] common_wr_biten,
    output logic        common_rd_ack,
    output logic [31:0] common_rd_data,
    output logic        common_wr_ack,
    input  logic        notify,
    input  logic [15:0] notify_queue,
    output logic        isr_queue,
    output logic        isr_config,
    output logic        dev_reset,

    input  logic          fn_busy,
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
    input  logic [31:0]   ws_data
);

  logic        rq_valid, rq_ready, rq_we, wd_valid, wd_ready;
  logic [63:2] rq_addr;
  logic [5:0]  rq_len;
  logic [3:0]  rq_first_be, rq_last_be;
  logic [31:0] wd_data, rd_data;
  logic        rd_valid, rd_last, rd_err, msix_req;
  logic [4:0]  msix_vector;
  logic        vq_idle, vq_busy, resetting;

  pcie_ep #(
      .CFG  (CFG),
      .APP_W(APP_W)
  ) u_pcie_ep (
      .clk          (clk),
      .rst_n        (rst_n),
      .rx_valid     (rx_valid),
      .rx_sop       (rx_sop),
      .rx_eop       (rx_eop),
      .rx_data      (rx_data),
      .rx_ready     (rx_ready),
      .tx_valid     (tx_valid),
      .tx_sop       (tx_sop),
      .tx_eop       (tx_eop),
      .tx_data      (tx_data),
      .tx_ready     (tx_ready),
      .app_req      (app_req),
      /* verilator lint_off PINCONNECTEMPTY */
      .app_fn       (),
      /* verilator lint_on PINCONNECTEMPTY */
      .app_req_is_wr(app_req_is_wr),
      .app_addr     (app_addr),
      .app_wr_data  (app_wr_data),
      .app_wr_biten (app_wr_biten),
      .app_rd_ack   (app_rd_ack),
      .app_rd_err   (app_rd_err),
      .app_rd_data  (app_rd_data),
      .app_wr_ack   (app_wr_ack),
      .app_wr_err   (app_wr_err),
      /* verilator lint_off PINCONNECTEMPTY */
      .mem_req      (),
      .mem_we       (),
      .mem_addr     (),
      .mem_wr_data  (),
      .mem_wr_biten (),
      /* verilator lint_on PINCONNECTEMPTY */
      .mem_ack      (1'b0),
      .mem_rd_data  ('0),
      .rq_valid     (rq_valid),
      .rq_ready     (rq_ready),
      .rq_fn        ('0),
      .rq_we        (rq_we),
      .rq_addr      (rq_addr),
      .rq_len       (rq_len),
      .rq_first_be  (rq_first_be),
      .rq_last_be   (rq_last_be),
      .wd_valid     (wd_valid),
      .wd_ready     (wd_ready),
      .wd_data      (wd_data),
      .rd_valid     (rd_valid),
      .rd_last      (rd_last),
      .rd_err       (rd_err),
      .rd_data      (rd_data),
      .msix_req     (msix_req),
      .msix_fn      ('0),
      .msix_vector  (msix_vector),
      /* verilator lint_off PINCONNECTEMPTY */
      .fn_active    (),
      /* verilator lint_on PINCONNECTEMPTY */
      .msix_vectors ({pcie_ep_pkg::MAX_FNS{CFG.msix_vectors}}),
      .app_clkreq   (vq_busy || resetting || fn_busy),
      .clkreq       (clkreq)
  );

  logic          live, needs_reset;
  logic [NQ-1:0] q_enable;
  logic [15:0]   config_vector, q_size[NQ], q_vector[NQ];
  logic [63:4]   q_desc[NQ];
  logic [63:1]   q_driver[NQ];
  logic [63:2]   q_device[NQ];

  assign isr_config = needs_reset;

  virtio_common #(
      .NQ      (NQ),
      .QSIZE   (QSIZE),
      .FEATURES(FEATURES),
      .VECTORS (int'(CFG.msix_vectors))
  ) u_common (
      .clk          (clk),
      .rst_n        (rst_n),
      .req          (common_req),
      .dw           (common_dw),
      .req_is_wr    (common_req_is_wr),
      .wr_data      (common_wr_data),
      .wr_biten     (common_wr_biten),
      .rd_ack       (common_rd_ack),
      .rd_data      (common_rd_data),
      .wr_ack       (common_wr_ack),
      .vq_idle      (vq_idle),
      .needs_reset  (needs_reset),
      .resetting    (resetting),
      .dev_reset    (dev_reset),
      .live         (live),
      .config_vector(config_vector),
      .q_enable     (q_enable),
      .q_size       (q_size),
      .q_vector     (q_vector),
      .q_desc       (q_desc),
      .q_driver     (q_driver),
      .q_device     (q_device)
  );

  virtio_vq #(
      .NQ   (NQ),
      .QSIZE(QSIZE)
  ) u_vq (
      .clk          (clk),
      .rst_n        (rst_n),
      .live         (live),
      .q_enable     (q_enable),
      .q_size       (q_size),
      .q_vector     (q_vector),
      .q_desc       (q_desc),
      .q_driver     (q_driver),
      .q_device     (q_device),
      .config_vector(config_vector),
      .notify       (notify),
      .notify_queue (notify_queue),
      .needs_reset  (needs_reset),
      .isr_queue    (isr_queue),
      .rq_valid     (rq_valid),
      .rq_ready     (rq_ready),
      .rq_we        (rq_we),
      .rq_addr      (rq_addr),
      .rq_len       (rq_len),
      .rq_first_be  (rq_first_be),
      .rq_last_be   (rq_last_be),
      .wd_valid     (wd_valid),
      .wd_ready     (wd_ready),
      .wd_data      (wd_data),
      .rd_valid     (rd_valid),
      .rd_last      (rd_last),
      .rd_err       (rd_err),
      .rd_data      (rd_data),
      .msix_req     (msix_req),
      .msix_vector  (msix_vector),
      .want         (want),
      .chain        (chain),
      .chain_queue  (chain_queue),
      .chain_rlen   (chain_rlen),
      .chain_wlen   (chain_wlen),
      .op_ready     (op_ready),
      .op_valid     (op_valid),
      .op_write     (op_write),
      .op_off       (op_off),
      .op_len       (op_len),
      .fin          (fin),
      .op_done      (op_done),
      .op_err       (op_err),
      .rs_valid     (rs_valid),
      .rs_data      (rs_data),
      .ws_valid     (ws_valid),
      .ws_ready     (ws_ready),
      .ws_data      (ws_data),
      .idle         (vq_idle),
      .busy         (vq_busy)
  );

endmodule
