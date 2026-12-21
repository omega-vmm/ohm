//! `[chip]` of a chip's `ohm.toml`: what it is, beyond its registers and
//! logic.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Manifest {
    /// The chip has an Ethernet port, `eth_*`.
    #[serde(default)]
    pub ethernet: bool,
    /// The guest's check of the chip: a command line of `e2e-guest`, for a
    /// chip of a standard class, or `chip-guest`.
    pub e2e: Option<String>,
    /// The chip's Linux driver: a directory, from the chip's, of a kernel
    /// module named as it is, built by its Makefile. `ohm dev` loads each
    /// build of it in the guest in place of the last.
    pub driver: Option<PathBuf>,
    /// Link 0's function.
    pub pcie: Pcie,
    /// The chip's other links, 1 and on in order of name, each a function
    /// on a hard IP of its own. A link's name prefixes its core's ports,
    /// and names `<name>.rdl`, its registers.
    #[serde(default)]
    pub link: BTreeMap<String, Link>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Link {
    /// The check of the guest on the link, which boots before link 0's.
    pub e2e: Option<String>,
    /// The guest's OS.
    #[serde(default)]
    pub os: Os,
    pub pcie: Pcie,
}

/// The OS of a guest.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Os {
    /// The guest image's: Linux, busybox, `e2e-guest` and `chip-guest`.
    #[default]
    Guest,
    /// Ubuntu's cloud image, with the out-of-tree drivers, `e2e-guest`
    /// and `chip-guest` from a seed disk.
    Ubuntu,
}

/// A PCI Express function of the chip, as its configuration space presents
/// it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Pcie {
    pub vendor_id: u16,
    pub device_id: u16,
    #[serde(default)]
    pub revision_id: u8,
    pub class_code: u32,
    /// The Vendor ID if unset.
    pub subsystem_vendor_id: Option<u16>,
    /// The Device ID if unset.
    pub subsystem_id: Option<u16>,
    /// BAR0's size: the registers, then the MSI-X table.
    pub bar0: u64,
    /// The PF's 64-bit prefetchable BAR2, of memory the chip keeps.
    #[serde(default)]
    pub bar2: u64,
    pub msix: Option<Msix>,
    pub sriov: Option<Sriov>,
    /// Address Translation Services in every function.
    #[serde(default)]
    pub ats: bool,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Msix {
    pub vectors: u32,
    /// Where in BAR0 the table is: a 4 KiB page after the registers.
    pub table_offset: u64,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Sriov {
    pub total_vfs: u32,
    pub vf_device_id: u16,
}

impl Pcie {
    pub fn msix_vectors(&self) -> u32 {
        self.msix.map_or(0, |m| m.vectors)
    }

    pub fn total_vfs(&self) -> u32 {
        self.sriov.map_or(0, |s| s.total_vfs)
    }

    /// Checks what the hard IP can present, given registers `regs` bytes long.
    pub(crate) fn check(&self, regs: u64) -> Result<(), String> {
        let size = self.bar0;
        if size < 0x1000 || !size.is_power_of_two() {
            return Err(format!(
                "bar0 = {size:#x} is not a power of two of 4 KiB or more"
            ));
        }
        if self.bar2 != 0 && (self.bar2 < 0x1000 || !self.bar2.is_power_of_two()) {
            return Err(format!(
                "bar2 = {:#x} is not a power of two of 4 KiB or more",
                self.bar2
            ));
        }
        if regs > size {
            return Err(format!(
                "the registers ({regs:#x} bytes) do not fit in bar0 ({size:#x})"
            ));
        }
        if self.class_code >= 1 << 24 {
            return Err(format!(
                "class-code = {:#x} is wider than 24 bits",
                self.class_code
            ));
        }
        if let Some(Msix {
            vectors,
            table_offset: offset,
        }) = self.msix
        {
            if !(1..=32).contains(&vectors) {
                return Err(format!("msix.vectors = {vectors} is not 1 to 32"));
            }
            if offset % 0x1000 != 0 || offset + 0x1000 > size || offset < regs {
                return Err(format!(
                    "msix.table-offset = {offset:#x} is not a 4 KiB page of bar0 after the registers"
                ));
            }
        }
        if let Some(Sriov { total_vfs, .. }) = self.sriov
            && !(1..=7).contains(&total_vfs)
        {
            return Err(format!("sriov.total-vfs = {total_vfs} is not 1 to 7"));
        }
        Ok(())
    }
}
