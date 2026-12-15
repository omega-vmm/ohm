package nvme0_pkg;

  localparam int NQ        = 4;     // queue pairs a controller has, the admin pair included
  localparam int NS_BLOCKS = 2048;  // of 512 bytes, in each controller's namespace
  localparam int MDTS      = 5;     // largest transfer: 2^5 pages

  typedef logic [2:0] fn_t;

  localparam int QW       = $clog2(NQ);
  localparam int NS_BYTES = NS_BLOCKS * 512;

  typedef enum logic [2:0] {
    ID_CTRL,
    ID_NS,
    ID_NS_LIST,
    ID_PRI_CAP,
    ID_SEC_LIST,
    ID_ZERO
  } ident_t;

  localparam logic [7:0] CNS_NS       = 8'h00;
  localparam logic [7:0] CNS_CTRL     = 8'h01;
  localparam logic [7:0] CNS_NS_LIST  = 8'h02;
  localparam logic [7:0] CNS_PRI_CAP  = 8'h14;
  localparam logic [7:0] CNS_SEC_LIST = 8'h15;

  localparam logic [7:0] ADM_DELETE_SQ = 8'h00;
  localparam logic [7:0] ADM_CREATE_SQ = 8'h01;
  localparam logic [7:0] ADM_GET_LOG   = 8'h02;
  localparam logic [7:0] ADM_DELETE_CQ = 8'h04;
  localparam logic [7:0] ADM_CREATE_CQ = 8'h05;
  localparam logic [7:0] ADM_IDENTIFY  = 8'h06;
  localparam logic [7:0] ADM_SET_FEAT  = 8'h09;
  localparam logic [7:0] ADM_GET_FEAT  = 8'h0a;
  localparam logic [7:0] ADM_ASYNC_EVT = 8'h0c;
  localparam logic [7:0] ADM_VIRT_MGMT = 8'h1c;

  // Virtualization Management actions
  localparam logic [3:0] VM_PRI_ALLOC   = 4'h1;
  localparam logic [3:0] VM_SEC_OFFLINE = 4'h7;
  localparam logic [3:0] VM_SEC_ASSIGN  = 4'h8;
  localparam logic [3:0] VM_SEC_ONLINE  = 4'h9;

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
  localparam logic [10:0] SC_CTRL_ID       = {3'd1, 8'h1f};
  localparam logic [10:0] SC_SEC_STATE     = {3'd1, 8'h20};
  localparam logic [10:0] SC_NUM_RES       = {3'd1, 8'h21};
  localparam logic [10:0] SC_RES_ID        = {3'd1, 8'h22};

  function automatic logic [31:0] bswap32(input logic [31:0] x);
    return {x[7:0], x[15:8], x[23:16], x[31:24]};
  endfunction

endpackage
