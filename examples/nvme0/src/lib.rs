pub mod regs;

pcie_verilate::include_model!(nvme0_top);
pcie_bridge::impl_chip!(Nvme0Top, regs::IDENTITY);
