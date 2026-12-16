package virtio_pkg;

  localparam logic [63:0] F_VERSION_1       = 64'h1 << 32;
  localparam logic [63:0] F_ACCESS_PLATFORM = 64'h1 << 33;
  localparam logic [63:0] F_ORDER_PLATFORM  = 64'h1 << 36;
  localparam logic [63:0] F_SR_IOV          = 64'h1 << 37;
  // Offered by every chip, a PCIe device: its DMA crosses the platform,
  // IOMMU and all, and is ordered as a hardware device's.
  localparam logic [63:0] F_PLATFORM = F_VERSION_1 | F_ACCESS_PLATFORM | F_ORDER_PLATFORM;
  // What FEATURES_OK needs, as virtio 1.4 6.2 lets a device ask.
  localparam logic [63:0] F_REQUIRED = F_VERSION_1 | F_ACCESS_PLATFORM;

  localparam logic [7:0] DRIVER_OK   = 8'h04;
  localparam logic [7:0] FEATURES_OK = 8'h08;
  localparam logic [7:0] NEEDS_RESET = 8'h40;

  localparam logic [15:0] NO_VECTOR = 16'hffff;

  localparam int DESC_F_NEXT     = 0;
  localparam int DESC_F_WRITE    = 1;
  localparam int DESC_F_INDIRECT = 2;

endpackage
