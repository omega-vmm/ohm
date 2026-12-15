//! A chip's RTL model in a simulated root complex: `Chip`, what a
//! Verilated model implements; `Endpoint`, which clocks it on its link;
//! `RootComplex`, which drives it with TLPs and serves its DMA from
//! `Memory`; and the frames on its Ethernet `Link`.

pub mod chip;
pub mod endpoint;
pub mod eth;
pub mod mem;
pub mod rc;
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
    /// The chip's own capabilities, as DWs of configuration space.
    pub caps: &'static [u32],
}
