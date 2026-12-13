package virtio_blk0_pkg;

  localparam int QSIZE   = 128;
  localparam int SECTORS = 2048;  // of 512 bytes
  localparam int SEG_MAX = QSIZE - 2;

  localparam int DISK_DWS = SECTORS * 128;
  localparam int RAM_W    = $clog2(DISK_DWS);

  localparam logic [63:0] FEATURES = virtio_pkg::F_VERSION_1
                                   | 64'h1 << 9   // VIRTIO_BLK_F_FLUSH
                                   | 64'h1 << 2;  // VIRTIO_BLK_F_SEG_MAX

  // GET_ID's 20 bytes, NUL-padded; byte i is SERIAL[19 - i].
  localparam logic [19:0][7:0] SERIAL = {"0001", 128'h0};

  localparam logic [31:0] T_IN     = 32'd0;
  localparam logic [31:0] T_OUT    = 32'd1;
  localparam logic [31:0] T_FLUSH  = 32'd4;
  localparam logic [31:0] T_GET_ID = 32'd8;

  localparam logic [7:0] S_OK     = 8'd0;
  localparam logic [7:0] S_IOERR  = 8'd1;
  localparam logic [7:0] S_UNSUPP = 8'd2;

endpackage
