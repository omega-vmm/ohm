package nvme0_pkg;

  localparam int NQ        = 4;     // queue pairs, the admin pair included
  localparam int NS_BLOCKS = 2048;  // of 512 bytes
  localparam int MDTS      = 5;     // largest transfer: 2^5 pages

  localparam int QW    = $clog2(NQ);
  localparam int RAM_W = $clog2(NS_BLOCKS * 128);

  typedef enum logic [1:0] {
    ID_CTRL,
    ID_NS,
    ID_NS_LIST,
    ID_ZERO
  } ident_t;

  localparam logic [7:0] ADM_DELETE_SQ = 8'h00;
  localparam logic [7:0] ADM_CREATE_SQ = 8'h01;
  localparam logic [7:0] ADM_GET_LOG   = 8'h02;
  localparam logic [7:0] ADM_DELETE_CQ = 8'h04;
  localparam logic [7:0] ADM_CREATE_CQ = 8'h05;
  localparam logic [7:0] ADM_IDENTIFY  = 8'h06;
  localparam logic [7:0] ADM_SET_FEAT  = 8'h09;
  localparam logic [7:0] ADM_GET_FEAT  = 8'h0a;
  localparam logic [7:0] ADM_ASYNC_EVT = 8'h0c;

  localparam logic [7:0] IO_FLUSH = 8'h00;
  localparam logic [7:0] IO_WRITE = 8'h01;
  localparam logic [7:0] IO_READ  = 8'h02;

  localparam logic [7:0] FEAT_NUM_QUEUES = 8'h07;
  localparam logic [7:0] FEAT_ASYNC_EVT  = 8'h0b;

  // {SCT, SC}
  localparam logic [10:0] SC_SUCCESS       = {3'd0, 8'h00};
  localparam logic [10:0] SC_INVALID_OP    = {3'd0, 8'h01};
  localparam logic [10:0] SC_INVALID_FIELD = {3'd0, 8'h02};
  localparam logic [10:0] SC_DATA_XFER     = {3'd0, 8'h04};
  localparam logic [10:0] SC_INVALID_NS    = {3'd0, 8'h0b};
  localparam logic [10:0] SC_LBA_RANGE     = {3'd0, 8'h80};
  localparam logic [10:0] SC_INVALID_CQ    = {3'd1, 8'h00};
  localparam logic [10:0] SC_INVALID_QID   = {3'd1, 8'h01};
  localparam logic [10:0] SC_INVALID_QSIZE = {3'd1, 8'h02};
  localparam logic [10:0] SC_INVALID_IV    = {3'd1, 8'h08};
  localparam logic [10:0] SC_INVALID_LOG   = {3'd1, 8'h09};
  localparam logic [10:0] SC_QUEUE_DELETE  = {3'd1, 8'h0c};

endpackage
