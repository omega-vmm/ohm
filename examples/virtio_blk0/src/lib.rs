pub mod regs;

verilate::include_model!(virtio_blk0);
pcie_sim::impl_core!(VirtioBlk0, regs::IDENTITY);

/// `virtio_blk0` on the bridge in Rust.
pub type VirtioBlk0Top = pcie_sim::bridge::AxiBridge<pcie_sim::rtl::RtlDevice<VirtioBlk0>>;
