`include "axil_demux.svh"

// The wires between virtio_pci and its NF functions' register blocks, of
// REGS_W address bits; and function f's block, of addrmap `regs`, on them.

`define VIRTIO_PCI_WIRES \
    `AXIL_DEMUX_MASTERS(NF, REGS_W); \
    logic [NF-1:0]       common_req, common_req_is_wr, common_rd_ack, common_wr_ack; \
    logic [NF-1:0][3:0]  common_dw; \
    logic [NF-1:0][31:0] common_wr_data, common_wr_biten, common_rd_data; \
    logic [NF-1:0]       notify, isr_queue, isr_config, dev_reset; \
    logic [NF-1:0][15:0] notify_queue

`define VIRTIO_PCI_REGS(regs, f) \
    regs``_pkg::regs``__in_t  hwif_in; \
    regs``_pkg::regs``__out_t hwif_out; \
    regs u_regs ( \
        .clk, \
        .rst(!rst_n || !fn_active[f]), \
        `AXIL_DEMUX_REGS(f), \
        .hwif_in, \
        .hwif_out \
    ); \
    assign common_req[f]            = hwif_out.COMMON.req; \
    assign common_dw[f]             = hwif_out.COMMON.addr[5:2]; \
    assign common_req_is_wr[f]      = hwif_out.COMMON.req_is_wr; \
    assign common_wr_data[f]        = hwif_out.COMMON.wr_data; \
    assign common_wr_biten[f]       = hwif_out.COMMON.wr_biten; \
    assign hwif_in.COMMON.rd_ack    = common_rd_ack[f]; \
    assign hwif_in.COMMON.rd_data   = common_rd_data[f]; \
    assign hwif_in.COMMON.wr_ack    = common_wr_ack[f]; \
    assign notify[f]                = hwif_out.NOTIFY.QUEUE.swmod; \
    assign notify_queue[f]          = hwif_out.NOTIFY.QUEUE.value; \
    assign hwif_in.ISR.QUEUE.hwset  = isr_queue[f]; \
    assign hwif_in.ISR.CONFIG.hwset = isr_config[f]; \
    assign hwif_in.ISR.QUEUE.hwclr  = dev_reset[f]; \
    assign hwif_in.ISR.CONFIG.hwclr = dev_reset[f]
