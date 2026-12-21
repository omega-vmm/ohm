package virtio_blk0_pkg;

  localparam int QSIZE   = virtio_blk0_params_pkg::QSIZE;
  localparam int SECTORS = virtio_blk0_params_pkg::SECTORS;  // of 512 bytes
  localparam int SEG_MAX = QSIZE - 2;

  localparam int DISK_BYTES = SECTORS * 512;

  localparam logic [63:0] FEATURES = virtio_pkg::F_PLATFORM
                                   | 64'h1 << 9   // VIRTIO_BLK_F_FLUSH
                                   | 64'h1 << 2;  // VIRTIO_BLK_F_SEG_MAX

  // GET_ID's 20 bytes, NUL-padded; byte i is SERIAL[19 - i].
  localparam int SERIAL_BYTES = $bits(virtio_blk0_params_pkg::SERIAL) / 8;
  localparam logic [19:0][7:0] SERIAL = {
    virtio_blk0_params_pkg::SERIAL, {(20 - SERIAL_BYTES){8'h00}}
  };

  localparam logic [31:0] T_IN     = 32'd0;
  localparam logic [31:0] T_OUT    = 32'd1;
  localparam logic [31:0] T_FLUSH  = 32'd4;
  localparam logic [31:0] T_GET_ID = 32'd8;

  localparam logic [7:0] S_OK     = 8'd0;
  localparam logic [7:0] S_IOERR  = 8'd1;
  localparam logic [7:0] S_UNSUPP = 8'd2;

endpackage
