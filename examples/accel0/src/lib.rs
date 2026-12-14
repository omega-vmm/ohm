pub mod regs;

omega_verilate::include_model!(accel0_top);
pcie_sim::impl_chip!(Accel0Top, regs::IDENTITY);
