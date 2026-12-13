pub mod backend;
pub mod cfg;
pub mod chip;
pub mod eth;
pub mod mem;
pub mod rc;
pub mod server;
pub mod tap;
#[cfg(feature = "testing")]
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
    /// Config DWs from `cfg::CAPS` on: the chip's own capabilities.
    pub caps: &'static [u32],
}
