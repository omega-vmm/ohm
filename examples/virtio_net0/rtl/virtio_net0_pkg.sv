package virtio_net0_pkg;

  localparam int QSIZE = 128;
  localparam int RXQ   = 0;
  localparam int TXQ   = 1;

  localparam logic [63:0] FEATURES = virtio_pkg::F_VERSION_1;

  localparam int HDR_LEN   = 12;  // struct virtio_net_hdr_mrg_rxbuf
  localparam int FRAME_MAX = 1514;
  localparam int FRAME_DWS = (FRAME_MAX + 3) / 4;
  localparam int RAM_W     = $clog2(FRAME_DWS);

endpackage
