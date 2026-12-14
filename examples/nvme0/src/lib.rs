pub mod regs;

omega_verilate::include_model!(nvme0_top);
pcie_sim::impl_chip!(Nvme0Top, regs::IDENTITY);
