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

  // A chain in flight, for the operations on it: its queue, its place among
  // the queue's chains, its first descriptor, and its first writable one,
  // if it has one.
  typedef struct packed {
    logic [15:0] qid;
    logic [15:0] slot;
    logic [15:0] head;
    logic [15:0] wfirst;
    logic        has_w;
  } ref_t;

  // A chain, with the total lengths of its readable and writable parts.
  typedef struct packed {
    ref_t        at;
    logic [31:0] rlen;
    logic [31:0] wlen;
  } chain_t;

  // An operation: len bytes from off within a chain's readable part or its
  // writable one. With fin it is the chain's last, which is then used, with
  // length used, or 0 if the operation fails.
  typedef struct packed {
    ref_t        at;
    logic [31:0] off;
    logic [31:0] len;
    logic        fin;
    logic [31:0] used;
  } op_t;

  // A descriptor as the engine keeps it.
  typedef struct packed {
    logic        write;
    logic        more;
    logic [15:0] next;
    logic [31:0] len;
    logic [63:0] addr;
  } desc_t;

  // A burst of an operation: len bytes from addr. The operation's last has
  // last. One with nil is no burst, but the end of an operation that has no
  // more, rest bytes short if err.
  typedef struct packed {
    logic [63:0] addr;
    logic [12:0] len;
    logic        last;
    logic        nil;
    logic        err;
    logic [31:0] rest;
    ref_t        at;
    logic        fin;
    logic [31:0] used;
  } burst_t;

  // One more than v, in 16-bit pieces that wait for no carry.
  function automatic logic [63:0] inc(input logic [63:0] v);
    inc[15:0]  = v[15:0] + 16'd1;
    inc[31:16] = v[15:0] == '1 ? v[31:16] + 16'd1 : v[31:16];
    inc[47:32] = v[31:0] == '1 ? v[47:32] + 16'd1 : v[47:32];
    inc[63:48] = v[47:0] == '1 ? v[63:48] + 16'd1 : v[63:48];
  endfunction

endpackage
