pub mod regs;

pcie_verilate::include_model!(virtio_net0_top);
pcie_bridge::impl_chip!(VirtioNet0Top, regs::IDENTITY, eth);
