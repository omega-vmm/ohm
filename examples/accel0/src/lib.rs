pub mod regs;

verilate::include_model!(accel0);
pcie_sim::impl_core!(Accel0, regs::IDENTITY);

/// `accel0` on the bridge in Rust.
pub type Accel0Top = pcie_sim::bridge::AxiBridge<pcie_sim::rtl::RtlDevice<Accel0>>;
