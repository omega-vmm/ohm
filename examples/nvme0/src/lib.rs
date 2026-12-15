pub mod regs;

verilate::include_model!(nvme0);
pcie_sim::impl_core!(Nvme0, regs::IDENTITY);

/// `nvme0` on the bridge in Rust.
pub type Nvme0Top = pcie_sim::bridge::AxiBridge<pcie_sim::rtl::RtlDevice<Nvme0>>;
