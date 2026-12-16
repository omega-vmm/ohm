// The ports of a chip's core on a PCIe shell (pcie_axi_bridge, or
// pcie_sim's in Rust): `include this file, then declare the groups the core
// uses, with parameters BAR0_W, BAR2_W and DATA_W as they need. Each
// function's bit or field n is function n's, the PF then its VFs.
//
//   module mychip #(parameter int BAR0_W = mychip_pcie_pkg::BAR0_W) (
//       input logic clk,
//       input logic rst_n,
//       `PCIE_BAR0
//   );
//
// PCIE_BAR0, which every core has, is BAR0 on the AXI4-Lite slave s_axil_*,
// at {function, offset}. PCIE_BAR2, the PF's, is on the AXI4 slave s_axi_*,
// and PCIE_DMA on the AXI4 master m_axi_*, with the function in AxUSER:
// INCR bursts DATA_W bits wide, up to 512, with 16-bit IDs, many
// outstanding, those of one ID answered in order. A burst may start at any
// DW, its lanes below inactive, and stays within 4 KiB. The shell makes BAR2
// bursts in the order PCIe keeps, a read once the writes before it are
// answered, and answers a DMA write once its requests are sent, so an
// interrupt raised after its B follows them.
//
// PCIE_MSIX raises MSI-X vectors; PCIE_CFG_EXT serves configuration
// registers past the hard IP's; PCIE_ETH is an Ethernet port, frames as
// streams of DWs. A core may also have:
//
//   input  logic [7:0]  fn_active            the functions out of reset and FLR
//   output logic [47:0] cfg_msix_table_size  each function's MSI-X Table Size,
//                                            0 for the configured one
//   output logic        busy                 its clock request
//
// The shell ties off what a core leaves out.

`define PCIE_BAR0 \
    input  logic                 s_axil_awvalid, \
    output logic                 s_axil_awready, \
    input  logic [BAR0_W+2:0]    s_axil_awaddr,  \
    input  logic                 s_axil_wvalid,  \
    output logic                 s_axil_wready,  \
    input  logic [31:0]          s_axil_wdata,   \
    input  logic [3:0]           s_axil_wstrb,   \
    output logic                 s_axil_bvalid,  \
    input  logic                 s_axil_bready,  \
    output logic [1:0]           s_axil_bresp,   \
    input  logic                 s_axil_arvalid, \
    output logic                 s_axil_arready, \
    input  logic [BAR0_W+2:0]    s_axil_araddr,  \
    output logic                 s_axil_rvalid,  \
    input  logic                 s_axil_rready,  \
    output logic [31:0]          s_axil_rdata,   \
    output logic [1:0]           s_axil_rresp

`define PCIE_BAR2 \
    input  logic                 s_axi_awvalid, \
    output logic                 s_axi_awready, \
    input  logic [15:0]          s_axi_awid,    \
    input  logic [BAR2_W-1:0]    s_axi_awaddr,  \
    input  logic [7:0]           s_axi_awlen,   \
    input  logic [2:0]           s_axi_awsize,  \
    input  logic [1:0]           s_axi_awburst, \
    input  logic                 s_axi_wvalid,  \
    output logic                 s_axi_wready,  \
    input  logic [DATA_W-1:0]    s_axi_wdata,   \
    input  logic [DATA_W/8-1:0]  s_axi_wstrb,   \
    input  logic                 s_axi_wlast,   \
    output logic                 s_axi_bvalid,  \
    input  logic                 s_axi_bready,  \
    output logic [15:0]          s_axi_bid,     \
    output logic [1:0]           s_axi_bresp,   \
    input  logic                 s_axi_arvalid, \
    output logic                 s_axi_arready, \
    input  logic [15:0]          s_axi_arid,    \
    input  logic [BAR2_W-1:0]    s_axi_araddr,  \
    input  logic [7:0]           s_axi_arlen,   \
    input  logic [2:0]           s_axi_arsize,  \
    input  logic [1:0]           s_axi_arburst, \
    output logic                 s_axi_rvalid,  \
    input  logic                 s_axi_rready,  \
    output logic [15:0]          s_axi_rid,     \
    output logic [DATA_W-1:0]    s_axi_rdata,   \
    output logic [1:0]           s_axi_rresp,   \
    output logic                 s_axi_rlast

`define PCIE_DMA \
    output logic                 m_axi_awvalid, \
    input  logic                 m_axi_awready, \
    output logic [15:0]          m_axi_awid,    \
    output logic [63:0]          m_axi_awaddr,  \
    output logic [7:0]           m_axi_awlen,   \
    output logic [2:0]           m_axi_awsize,  \
    output logic [1:0]           m_axi_awburst, \
    output logic [2:0]           m_axi_awuser,  \
    output logic                 m_axi_wvalid,  \
    input  logic                 m_axi_wready,  \
    output logic [DATA_W-1:0]    m_axi_wdata,   \
    output logic [DATA_W/8-1:0]  m_axi_wstrb,   \
    output logic                 m_axi_wlast,   \
    input  logic                 m_axi_bvalid,  \
    output logic                 m_axi_bready,  \
    input  logic [15:0]          m_axi_bid,     \
    input  logic [1:0]           m_axi_bresp,   \
    output logic                 m_axi_arvalid, \
    input  logic                 m_axi_arready, \
    output logic [15:0]          m_axi_arid,    \
    output logic [63:0]          m_axi_araddr,  \
    output logic [7:0]           m_axi_arlen,   \
    output logic [2:0]           m_axi_arsize,  \
    output logic [1:0]           m_axi_arburst, \
    output logic [2:0]           m_axi_aruser,  \
    input  logic                 m_axi_rvalid,  \
    output logic                 m_axi_rready,  \
    input  logic [15:0]          m_axi_rid,     \
    input  logic [DATA_W-1:0]    m_axi_rdata,   \
    input  logic [1:0]           m_axi_rresp,   \
    input  logic                 m_axi_rlast

`define PCIE_MSIX \
    output logic                 irq_valid, \
    output logic [2:0]           irq_fn,    \
    output logic [4:0]           irq_vector

`define PCIE_CFG_EXT \
    input  logic                 cfg_ext_read_received,     \
    input  logic                 cfg_ext_write_received,    \
    input  logic [9:0]           cfg_ext_register_number,   \
    input  logic [7:0]           cfg_ext_function_number,   \
    input  logic [31:0]          cfg_ext_write_data,        \
    input  logic [3:0]           cfg_ext_write_byte_enable, \
    output logic [31:0]          cfg_ext_read_data,         \
    output logic                 cfg_ext_read_data_valid

`define PCIE_ETH \
    input  logic              eth_rx_valid, \
    input  logic              eth_rx_last,  \
    input  logic [2:0]        eth_rx_bytes, \
    input  logic [31:0]       eth_rx_data,  \
    output logic              eth_rx_ready, \
    output logic              eth_tx_valid, \
    output logic              eth_tx_last,  \
    output logic [2:0]        eth_tx_bytes, \
    output logic [31:0]       eth_tx_data
