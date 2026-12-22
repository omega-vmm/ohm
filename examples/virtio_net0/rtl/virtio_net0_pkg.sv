package virtio_net0_pkg;

  localparam int QSIZE     = virtio_net0_params_pkg::QSIZE;
  localparam int CHAINS    = virtio_net0_params_pkg::CHAINS;
  localparam int READS     = virtio_net0_params_pkg::READS;
  localparam int TX_BEATS  = virtio_net0_params_pkg::TX_BEATS;
  localparam int RX_FRAMES = virtio_net0_params_pkg::RX_FRAMES;

  localparam logic [63:0] FEATURES = virtio_pkg::F_PLATFORM;

endpackage
