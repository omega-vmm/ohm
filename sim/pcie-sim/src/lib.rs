//! A chip in a simulated root complex.
//!
//! `Endpoint`, the `PCIe` hard IP, clocks a `Chip` on its user interface
//! (`axis`). A chip is RTL with those ports (`impl_chip!`), or a shell with
//! a `Device` on its AXI ports: `bridge::AxiBridge`, or a shell of its own.
//! A device is Rust, or an RTL `rtl::Core`, which `chip-build` builds.
//! `RootComplex` drives the endpoint with TLPs and serves its DMA from
//! `Memory`; `Link` carries the frames of the chip's Ethernet port.

pub mod atc;
pub mod axi;
pub mod axis;
pub mod bridge;
pub mod chip;
pub mod config;
pub mod conformance;
pub mod endpoint;
pub mod eth;
pub mod mem;
pub mod rc;
pub mod rtl;
pub mod testing;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    pub vendor_id: u16,
    pub device_id: u16,
    pub revision: u8,
    pub class_code: u32,
    pub subsys_vendor_id: u16,
    pub subsys_id: u16,
    pub bar0_size: u64,
    /// The PF's 64-bit prefetchable BAR2, 0 for none.
    pub bar2_size: u64,
    pub msix_vectors: u32,
    pub msix_offset: u64,
    /// SR-IOV VFs, 0 for none; VF n is function n.
    pub total_vfs: u32,
    pub vf_device_id: u16,
    /// Address Translation Services in every function.
    pub ats: bool,
    /// The chip's own capabilities, as DWs of configuration space from
    /// `config::CAPS`, which it serves on `cfg_ext`.
    pub caps: &'static [u32],
}
