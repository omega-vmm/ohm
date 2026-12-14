//! A chip's RTL model in a simulated root complex: `Chip`, what a
//! Verilated model implements; `RootComplex`, which drives it with TLPs and
//! serves its DMA from `Memory`; and the frames on its Ethernet `Link`.

pub mod chip;
pub mod eth;
pub mod mem;
pub mod rc;
pub mod testing;
pub mod tlp;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    pub vendor_id: u16,
    pub device_id: u16,
    pub revision: u8,
    pub class_code: u32,
    pub subsys_vendor_id: u16,
    pub subsys_id: u16,
    pub bar0_size: u64,
    pub msix_vectors: u32,
    pub msix_offset: u64,
    /// The chip's own capabilities, as DWs of configuration space.
    pub caps: &'static [u32],
}
