pub mod regs;

verilate::include_model!(virtio_net0);
pcie_sim::impl_core!(VirtioNet0, regs::IDENTITY, eth);

/// `virtio_net0` on the bridge in Rust.
pub type VirtioNet0Top = pcie_sim::bridge::AxiBridge<pcie_sim::rtl::RtlDevice<VirtioNet0>>;
