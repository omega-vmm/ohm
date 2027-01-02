//! A simulated chip: a PCI Express endpoint.
//!
//! `Endpoint` clocks a `Chip` behind `HardIp`, the `PCIe` hard IP, on its
//! user interface (`axis`). A chip is a shell with a `Device` on its AXI
//! ports: `bridge::AxiBridge`, `pcie_axi_bridge`, or a shell of its own. A
//! device is Rust, or an RTL `rtl::Core`, which `ohm-build` builds.
//!
//! `transaction::TransactionBridge` puts a device on its links in whole
//! packets, in the same cycles but many times faster, for one in Rust; or a
//! `model::Model`, a chip at transaction level.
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
    /// A model's 64-bit prefetchable BAR1 and BAR3, as a GPU has them,
    /// in place of BAR2; 0 for none.
    pub bar1_size: u64,
    pub bar3_size: u64,
    pub msix_vectors: u32,
    pub msix_offset: u64,
    /// SR-IOV VFs, 0 for none, numbered as `config` has them.
    pub total_vfs: u32,
    pub vf_device_id: u16,
    /// Address Translation Services in the PF and its VFs.
    pub ats: bool,
    /// Where the PCI Express capability is, and the others after it:
    /// `config::PCIE_CAP`, unless a driver looks for it elsewhere.
    pub pcie_cap: u16,
    /// The chip's own capabilities, as DWs of configuration space from
    /// `caps_at`, which it serves on `cfg_ext`.
    pub caps: &'static [u32],
}

impl Identity {
    /// Where the MSI-X capability is.
    pub const fn msix_cap(&self) -> u16 {
        self.pcie_cap + (config::MSIX_CAP - config::PCIE_CAP)
    }

    /// Where the chip's own capabilities start.
    pub const fn caps_at(&self) -> u16 {
        self.pcie_cap + (config::CAPS - config::PCIE_CAP)
    }

    /// The register that `reg` would be with the capabilities at
    /// `config::PCIE_CAP`; none if it is between there and `pcie_cap`.
    fn usual(&self, reg: u16) -> Option<u16> {
        if !(config::PCIE_CAP..0x100).contains(&reg) {
            return Some(reg);
        }
        Some(reg.checked_sub(self.pcie_cap)? + config::PCIE_CAP)
    }

    /// The 64-bit prefetchable BARs, as (number, size).
    pub fn bars64(&self) -> impl Iterator<Item = (u8, u64)> + use<> {
        [
            (1, self.bar1_size),
            (2, self.bar2_size),
            (3, self.bar3_size),
        ]
        .into_iter()
        .filter(|&(_, size)| size != 0)
    }

    /// The 64-bit BAR that `reg` is a half of, as (number, size, shift).
    pub fn bar64_at(&self, reg: u16) -> Option<(u8, u64, u32)> {
        self.bars64().find_map(|(n, size)| {
            let at = pci_spec::BAR0 + 4 * u16::from(n);
            let shift = match reg.checked_sub(at)? {
                0 => 0,
                4 => 32,
                _ => return None,
            };
            Some((n, size, shift))
        })
    }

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
