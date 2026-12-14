pub mod regs;

pcie_verilate::include_model!(virtio_blk0_top);
pcie_sim::impl_chip!(VirtioBlk0Top, regs::IDENTITY);
