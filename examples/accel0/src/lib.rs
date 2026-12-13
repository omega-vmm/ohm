pub mod regs;

pcie_verilate::include_model!(accel0_top);
pcie_bridge::impl_chip!(Accel0Top, regs::IDENTITY);
