package virtio_pkg;

  localparam logic [63:0] F_VERSION_1 = 64'h1 << 32;

  localparam logic [7:0] DRIVER_OK   = 8'h04;
  localparam logic [7:0] FEATURES_OK = 8'h08;
  localparam logic [7:0] NEEDS_RESET = 8'h40;

  localparam logic [15:0] NO_VECTOR = 16'hffff;

  localparam int DESC_F_NEXT     = 0;
  localparam int DESC_F_WRITE    = 1;
  localparam int DESC_F_INDIRECT = 2;

endpackage
