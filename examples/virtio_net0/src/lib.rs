pub mod regs;

omega_verilate::include_model!(virtio_net0_top);
pcie_sim::impl_chip!(VirtioNet0Top, regs::IDENTITY, eth);
