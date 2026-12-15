package virtio_net0_pkg;

  localparam int QSIZE = 128;
  localparam int RXQ   = 0;
  localparam int TXQ   = 1;

  localparam logic [63:0] FEATURES = virtio_pkg::F_PLATFORM;

  localparam int HDR_LEN   = 12;  // struct virtio_net_hdr_mrg_rxbuf
  localparam int FRAME_MAX = 1514;
  // A buffer's DWs: a received frame follows the place of its header.
  localparam int BUF_DWS   = (HDR_LEN + FRAME_MAX + 3) / 4;
  localparam int DW_W      = $clog2(BUF_DWS);

endpackage
