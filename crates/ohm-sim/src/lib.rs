//! A simulated chip: a PCI Express endpoint.
//!
//! `Endpoint` clocks a `Chip` behind `HardIp`, the `PCIe` hard IP, on its
//! user interface (`axis`). A chip is a shell with a `Device` on its AXI
//! ports: `bridge::AxiBridge`, `pcie_axi_bridge`, or a shell of its own. A
//! device is Rust, or an RTL `rtl::Core`, which `ohm-build` builds.
//!
//! `transaction::TransactionBridge` puts a device on its links without a
//! clock, many times faster, for one in Rust whose cycles nobody counts; or
//! a `model::Model`, a chip at transaction level.
//!
//! A chip may have several links, each to a hard IP of its own; `eth::Link`
//! carries the frames of its Ethernet port. `ohm-test` puts a chip under a
//! simulated root complex.

pub mod atc;
pub mod axi;
pub mod axis;
pub mod bridge;
pub mod chip;
pub mod config;
pub mod endpoint;
pub mod eth;
pub mod hard_ip;
pub mod model;
pub mod rtl;
pub mod transaction;

/// The PFs on each of a chip's links, link 0's first.
pub type Links = &'static [&'static [Identity]];

/// A PF, as its configuration space presents it.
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
    /// SR-IOV VFs, 0 for none, numbered as `config` has them.
    pub total_vfs: u32,
    pub vf_device_id: u16,
    /// Address Translation Services in the PF and its VFs.
    pub ats: bool,
    /// The chip's own capabilities, as DWs of configuration space from
    /// `config::CAPS`, which it serves on `cfg_ext`.
    pub caps: &'static [u32],
}

impl Identity {
    /// The Vendor ID and Device ID, as configuration DW `ID` holds them.
    pub const fn id(&self) -> u32 {
        (self.device_id as u32) << 16 | self.vendor_id as u32
    }

    /// The Class Code and Revision ID, as DW `CLASS` holds them.
    pub const fn class(&self) -> u32 {
        self.class_code << 8 | self.revision as u32
    }

    /// The Subsystem Vendor ID and Subsystem ID, as DW `SUBSYSTEM` holds
    /// them.
    pub const fn subsystem(&self) -> u32 {
        (self.subsys_id as u32) << 16 | self.subsys_vendor_id as u32
    }
}
