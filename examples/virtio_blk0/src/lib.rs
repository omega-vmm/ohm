pub mod regs;

pcie_verilate::include_model!(virtio_blk0_top);
pcie_bridge::impl_chip!(VirtioBlk0Top, regs::IDENTITY);
