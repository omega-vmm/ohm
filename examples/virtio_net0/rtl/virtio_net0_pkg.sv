package virtio_net0_pkg;

  localparam int QSIZE = virtio_net0_params_pkg::QSIZE;

  localparam logic [63:0] FEATURES = virtio_pkg::F_PLATFORM;

endpackage
