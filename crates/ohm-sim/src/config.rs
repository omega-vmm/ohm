//! Type 0 configuration space of a link's PFs and their VFs, with an MSI-X
//! table and PBA per function in BAR0.
//!
//! The PFs are functions 0 and on, then come the VFs of each in turn. More
//! than one PF makes a Multi-Function Device, each of whose functions has
//! an ACS capability without a peer-to-peer control, as none reaches
//! another but through the link.
//!
//! A VF has the PF's identity and capabilities, but its own Bus Master
//! Enable, MSI-X control, ATS Enable and FLR; its memory decoding is the
//! PF's VF MSE, and its Smallest Translation Unit the PF's. A function
//! returns to its reset state while it is not present and when its FLR
//! is done.

use crate::Identity;
use pci_spec::{self as spec, ats, msix, pcie, sriov};
use pcie_link::tlp::byte_mask;

/// Where the endpoint puts its capabilities: PCI Express, MSI-X, then the
/// chip's own, which it serves on `cfg_ext`, up to 0x100.
///
/// An `Identity` may have the first further on, and then the others as far
/// after it.
pub const PCIE_CAP: u16 = 0x40;
pub const MSIX_CAP: u16 = 0x80;
pub const CAPS: u16 = 0x90;
/// The furthest the first may be: MSI-X then ends before 0x100.
pub const PCIE_CAP_MAX: u16 = 0x100 - (CAPS - PCIE_CAP);
/// With VFs or more PFs: ARI in every function, SR-IOV in a PF of VFs.
pub const ARI_CAP: u16 = 0x100;
pub const SRIOV_CAP: u16 = 0x110;
/// With ATS: first, or after ARI and SR-IOV.
pub const ATS_CAP: u16 = 0x100;
pub const ATS_ARI_CAP: u16 = 0x150;
/// With more PFs: in every function.
pub const ACS_CAP: u16 = 0x160;
/// The Pending Bit Array, past the MSI-X table in the same page.
pub const MSIX_PBA_OFFSET: u64 = 0x800;
/// The PFs and VFs of a link, at most.
pub const MAX_FNS: usize = 8;

/// BAR1 to BAR5, which VFs have not.
const BAR1: u16 = spec::BAR0 + 4;
const DEVCAP: u16 = PCIE_CAP + pcie::DEVCAP;
const DEVCTL: u16 = PCIE_CAP + pcie::DEVCTL;
const LINKCAP: u16 = PCIE_CAP + pcie::LINKCAP;
const LINKCTL: u16 = PCIE_CAP + pcie::LINKCTL;
const LINKCAP2: u16 = PCIE_CAP + pcie::LINKCAP2;
const LINKCTL2: u16 = PCIE_CAP + pcie::LINKCTL2;
const MSIX_TABLE: u16 = MSIX_CAP + msix::TABLE;
const MSIX_PBA: u16 = MSIX_CAP + msix::PBA;

const COMMAND_RW: u32 = 0x0000_0546;
const DEVCTL_RW: u32 = 0x0000_79ff;
const LINKCTL_RW: u32 = 0x0000_00cb;
const SRIOV_CTL_RW: u32 = 0x0000_0019;
const COMMAND_IO: u32 = 1 << 0;
const COMMAND_INTX_DISABLE: u32 = 1 << 10;
const BAR_PREFETCHABLE: u32 = 1 << 3;
/// Device Capabilities: Max Payload Size Supported of 512 bytes, Role-Based
/// Error Reporting, and in a VF Function Level Reset Capability.
const MPSS_512: u32 = 0b010;
const ROLE_BASED_ERROR: u32 = 1 << 15;
const FLR_CAPABLE: u32 = 1 << 28;
/// Device Control's Initiate Function Level Reset.
const INITIATE_FLR: u32 = 1 << 15;
/// Link Capabilities 2 and Link Control 2: 2.5 GT/s.
const SUPPORTED_SPEEDS: u32 = 1 << 1;
const TARGET_SPEED: u32 = 1;
/// The version of each capability header.
const PCIE_CAP_VERSION: u32 = 2;
const EXT_CAP_VERSION: u32 = 1;
/// ARI Capability, its Next Function Number in bits 15:8.
const ARI_NEXT: u16 = ARI_CAP + 4;

/// The number of the first VF of PF `pf` of `pfs`.
pub fn first_vf(pfs: &[Identity], pf: usize) -> usize {
    let before: u32 = pfs[..pf].iter().map(|p| p.total_vfs).sum();
    pfs.len() + before as usize
}

/// The PF that function `f` of `pfs` is, or is a VF of, and then which VF,
/// from 0.
pub fn locate(pfs: &[Identity], f: usize) -> Option<(usize, Option<usize>)> {
    if f < pfs.len() {
        return Some((f, None));
    }
    (0..pfs.len()).find_map(|pf| {
        let vf = f.checked_sub(first_vf(pfs, pf))?;
        (vf < pfs[pf].total_vfs as usize).then_some((pf, Some(vf)))
    })
}

const fn merge(old: u32, data: u32, be: u8, writable: u32) -> u32 {
    let m = writable & byte_mask(be);
    old & !m | data & m
}

const fn ext_cap_header(id: u16, next: u16) -> u32 {
    (next as u32) << 20 | EXT_CAP_VERSION << 16 | id as u32
}

#[derive(Clone, Debug, Default)]
struct Msix {
    addr: Vec<u64>,
    data: Vec<u32>,
    mask: u64,
    pending: u64,
}

impl Msix {
    fn new(vectors: usize) -> Self {
        Self {
            addr: vec![0; vectors],
            data: vec![0; vectors],
            mask: (1 << vectors) - 1,
            pending: 0,
        }
    }

    fn read(&self, dw: usize) -> u32 {
        if dw & 0x200 != 0 {
            return if dw == 0x200 { self.pending as u32 } else { 0 };
        }
        let (entry, word) = (dw >> 2, dw & 3);
        if entry >= self.addr.len() {
            return 0;
        }
        match word {
            0 => self.addr[entry] as u32,
            1 => (self.addr[entry] >> 32) as u32,
            2 => self.data[entry],
            _ => (self.mask >> entry & 1) as u32,
        }
    }

    fn write(&mut self, dw: usize, be: u8, data: u32) {
        let (entry, word) = (dw >> 2, dw & 3);
        if dw & 0x200 != 0 || entry >= self.addr.len() {
            return;
        }
        let addr = &mut self.addr[entry];
        match word {
            0 => *addr = *addr & !0xffff_ffff | u64::from(merge(*addr as u32, data, be, !3)),
            1 => {
                *addr = *addr & 0xffff_ffff
                    | u64::from(merge((*addr >> 32) as u32, data, be, !0)) << 32;
            }
            2 => self.data[entry] = merge(self.data[entry], data, be, !0),
            _ if be & 1 != 0 => {
                self.mask = self.mask & !(1 << entry) | u64::from(data & 1) << entry;
            }
            _ => {}
        }
    }
}

#[derive(Clone, Debug, Default)]
#[expect(clippy::struct_excessive_bools, reason = "a register bit each")]
struct Function {
    bus_master: bool,
    msix_enable: bool,
    msix_mask: bool,
    ats_enable: bool,
    flr: bool,
    msix: Msix,
}

/// An MSI-X message: a DW of `data` to `addr`, from function `func`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MsixMessage {
    pub func: u8,
    pub addr: u64,
    pub data: u32,
}

/// A PF's registers beyond those every function has.
#[derive(Clone, Debug)]
struct Physical {
    command: u32,
    cacheline: u8,
    bar0: u32,
    /// The 64-bit BARs, by number.
    bars64: [u64; 4],
    intline: u8,
    devctl: u32,
    linkctl: u32,
    sriov_ctl: u32,
    num_vfs: u32,
    page_size: u32,
    vf_bar0: u32,
    stu: u8,
}

impl Physical {
    const RESET: Self = Self {
        command: 0,
        cacheline: 0,
        bar0: 0,
        bars64: [0; 4],
        intline: 0,
        devctl: 0x0000_2810,
        linkctl: 0,
        sriov_ctl: 0,
        num_vfs: 0,
        page_size: 1,
        vf_bar0: 0,
        stu: 0,
    };
}

#[derive(Clone, Debug)]
pub struct Config {
    pfs: &'static [Identity],
    /// The bus number of the last Configuration Write, its Completer ID.
    pub bus: u8,
    physical: Vec<Physical>,
    fns: [Function; MAX_FNS],
    /// `cfg_msix_table_size`
    pub msix_table_size: [u8; MAX_FNS],
}

impl Config {
    /// The space of `pfs`, the link's PFs.
    ///
    /// # Panics
    ///
    /// If they and their VFs are more than `MAX_FNS`, if their BAR0s differ
    /// in size, as a chip has each at {function, offset}, or if one but the
    /// first has a 64-bit BAR, which a chip has at its offset alone, or if
    /// two 64-bit BARs overlap, or if the capabilities do not fit where one
    /// has them.
    pub fn new(pfs: &'static [Identity]) -> Self {
        assert!(first_vf(pfs, pfs.len()) <= MAX_FNS, "too many functions");
        for pf in &pfs[1..] {
            assert_eq!(pf.bar0_size, pfs[0].bar0_size, "BAR0 sizes differ");
            assert_eq!(pf.bars64().count(), 0, "a 64-bit BAR of a PF but the first");
        }
        for pf in pfs {
            let at = pf.pcie_cap;
            assert!(
                at.is_multiple_of(4) && (PCIE_CAP..=PCIE_CAP_MAX).contains(&at),
                "no room for the capabilities at {at:#x}"
            );
        }
        let numbers: Vec<u8> = pfs[0].bars64().map(|(n, _)| n).collect();
        assert!(
            numbers.windows(2).all(|n| n[1] >= n[0] + 2),
            "64-bit BARs overlap"
        );
        let mut config = Self {
            pfs,
            bus: 0,
            physical: vec![Physical::RESET; pfs.len()],
            fns: Default::default(),
            msix_table_size: [0; MAX_FNS],
        };
        for f in 0..MAX_FNS {
            config.reset_function(f);
        }
        config
    }

    fn reset_function(&mut self, f: usize) {
        let vectors = locate(self.pfs, f).map_or(0, |(pf, _)| self.pfs[pf].msix_vectors);
        self.fns[f] = Function {
            msix: Msix::new(vectors as usize),
            ..Function::default()
        };
    }

    pub const fn pfs(&self) -> &'static [Identity] {
        self.pfs
    }

    /// The PF that function `f` is, or is a VF of, and then which.
    fn locate(&self, f: usize) -> (usize, Option<usize>) {
        locate(self.pfs, f).expect("a function of the link")
    }

    /// Function `f`'s identity, a VF's being its PF's.
    pub fn identity(&self, f: usize) -> &'static Identity {
        &self.pfs[self.locate(f).0]
    }

    fn has_ari(&self) -> bool {
        self.pfs.len() > 1 || self.pfs[0].total_vfs != 0
    }

    fn ats_cap(&self) -> u16 {
        if self.has_ari() { ATS_ARI_CAP } else { ATS_CAP }
    }

    /// The extended capabilities of function `f`, as (id, offset).
    fn ext_caps(&self, f: usize) -> impl Iterator<Item = (u16, u16)> {
        let (pf, vf) = self.locate(f);
        let id = &self.pfs[pf];
        [
            (self.has_ari(), spec::EXT_CAP_ARI, ARI_CAP),
            (
                vf.is_none() && id.total_vfs != 0,
                spec::EXT_CAP_SRIOV,
                SRIOV_CAP,
            ),
            (id.ats, spec::EXT_CAP_ATS, self.ats_cap()),
            (self.pfs.len() > 1, spec::EXT_CAP_ACS, ACS_CAP),
        ]
        .into_iter()
        .filter_map(|(present, id, at)| present.then_some((id, at)))
    }

    /// The VFs PF `pf` has enabled.
    fn num_vfs(&self, pf: usize) -> usize {
        let p = &self.physical[pf];
        if p.sriov_ctl & sriov::VF_ENABLE == 0 {
            0
        } else {
            p.num_vfs.min(self.pfs[pf].total_vfs) as usize
        }
    }

    pub fn is_present(&self, f: usize) -> bool {
        locate(self.pfs, f).is_some_and(|(pf, vf)| vf.is_none_or(|n| n < self.num_vfs(pf)))
    }

    /// Whether function `f` is a VF, enabled.
    pub fn is_vf(&self, f: usize) -> bool {
        f >= self.pfs.len() && self.is_present(f)
    }

    /// The function whose BAR `addr` is in, and the BAR's number.
    pub fn decode(&self, addr: u64) -> Option<(u8, u8)> {
        self.physical.iter().enumerate().find_map(|(pf, p)| {
            let id = &self.pfs[pf];
            let within = |bar: u64, size: u64| addr & !(size - 1) == bar;
            if p.command & spec::CMD_MEM != 0 {
                if within(p.bar0.into(), id.bar0_size) {
                    return Some((pf as u8, 0));
                }
                let hit = |&(n, size): &(u8, u64)| within(p.bars64[usize::from(n)], size);
                if let Some((n, _)) = id.bars64().find(hit) {
                    return Some((pf as u8, n));
                }
            }
            let vf = addr.checked_sub(p.vf_bar0.into())? / id.bar0_size;
            (p.sriov_ctl & sriov::VF_MEM != 0 && vf < self.num_vfs(pf) as u64)
                .then(|| ((first_vf(self.pfs, pf) as u64 + vf) as u8, 0))
        })
    }

    pub fn bus_master(&self, f: usize) -> bool {
        self.physical.get(f).map_or(self.fns[f].bus_master, |p| {
            p.command & spec::CMD_BUS_MASTER != 0
        })
    }

    pub const fn ats_enable(&self, f: usize) -> bool {
        self.fns[f].ats_enable
    }

    /// `cfg_max_payload`: the first PF's Max Payload Size, which is every
    /// function's in an ARI Device, up to what Device Capabilities supports.
    pub fn max_payload(&self) -> u8 {
        (self.physical[0].devctl >> 5 & 7).min(MPSS_512) as u8
    }

    /// `cfg_max_read_req`: the least Max Read Request Size of the PFs'
    /// Device Control.
    pub fn max_read_req(&self) -> u8 {
        let least = self.physical.iter().map(|p| p.devctl >> 12 & 7).min();
        least.unwrap_or(0) as u8
    }

    pub const fn flr(&self, f: usize) -> bool {
        self.fns[f].flr
    }

    /// `cfg_function_status`: for each function, I/O Space, Memory Space
    /// and Bus Master Enable, and Interrupt Disable.
    pub fn function_status(&self) -> u32 {
        (0..MAX_FNS).fold(0, |status, f| {
            if !self.is_present(f) {
                return status;
            }
            let (pf, vf) = self.locate(f);
            let p = &self.physical[pf];
            let bits = if vf.is_none() {
                p.command & (COMMAND_IO | spec::CMD_MEM | spec::CMD_BUS_MASTER)
                    | u32::from(p.command & COMMAND_INTX_DISABLE != 0) << 3
            } else {
                u32::from(p.sriov_ctl & sriov::VF_MEM != 0) << 1
                    | u32::from(self.fns[f].bus_master) << 2
            };
            status | bits << (4 * f)
        })
    }

    /// Returns the functions that are not present to their reset state,
    /// and drops the pending vectors of those with MSI-X disabled.
    pub fn update(&mut self) {
        for f in 0..MAX_FNS {
            if !self.is_present(f) {
                self.reset_function(f);
            }
            let func = &mut self.fns[f];
            if !func.msix_enable {
                func.msix.pending = 0;
            }
        }
    }

    pub fn flr_done(&mut self, f: usize) {
        if self.fns[f].flr {
            self.reset_function(f);
        }
    }

    /// Whether the chip serves `reg` of function `f`, on `cfg_ext`.
    pub fn is_extended(&self, f: usize, reg: u16) -> bool {
        let id = self.identity(f);
        !id.caps.is_empty() && (id.caps_at()..0x100).contains(&reg)
    }

    pub fn read(&self, f: usize, reg: u16) -> u32 {
        let (pf, vf) = self.locate(f);
        let (id, p) = (&self.pfs[pf], &self.physical[pf]);
        let msix = id.msix_vectors != 0;
        let Some(reg) = id.usual(reg) else { return 0 };
        let caps_next = if id.caps.is_empty() { 0 } else { id.caps_at() };
        let func = &self.fns[f];
        if let Some((cap, _)) = self.ext_caps(f).find(|&(_, at)| at == reg) {
            let next = self.ext_caps(f).map(|(_, at)| at).find(|&at| at > reg);
            return ext_cap_header(cap, next.unwrap_or(0));
        }
        if vf.is_some() {
            match reg {
                spec::ID => return !0,
                spec::COMMAND => {
                    let bus_master = if func.bus_master {
                        spec::CMD_BUS_MASTER
                    } else {
                        0
                    };
                    return spec::STATUS_CAP_LIST | bus_master;
                }
                spec::HEADER | spec::BAR0 | BAR1..=spec::BAR5 | spec::INTERRUPT | DEVCTL => {
                    return 0;
                }
                DEVCAP => return FLR_CAPABLE | ROLE_BASED_ERROR,
                _ => {}
            }
        }
        match reg {
            spec::ID => id.id(),
            spec::COMMAND => spec::STATUS_CAP_LIST | p.command,
            spec::CLASS => id.class(),
            spec::HEADER => {
                let multi = if self.pfs.len() > 1 {
                    spec::MULTI_FUNCTION
                } else {
                    0
                };
                multi | u32::from(p.cacheline)
            }
            spec::BAR0 => p.bar0,
            BAR1..=spec::BAR5 => match id.bar64_at(reg) {
                Some((n, _, 0)) => {
                    p.bars64[usize::from(n)] as u32 | BAR_PREFETCHABLE | spec::BAR_64
                }
                Some((n, _, shift)) => (p.bars64[usize::from(n)] >> shift) as u32,
                None => 0,
            },
            spec::SUBSYSTEM => id.subsystem(),
            spec::CAP_PTR => u32::from(id.pcie_cap),
            spec::INTERRUPT => u32::from(p.intline),
            PCIE_CAP => {
                let next = if msix { id.msix_cap() } else { caps_next };
                PCIE_CAP_VERSION << 16 | u32::from(next) << 8 | u32::from(spec::CAP_PCIE)
            }
            DEVCAP => ROLE_BASED_ERROR | MPSS_512,
            DEVCTL => p.devctl,
            LINKCAP => 0x0000_0011,
            LINKCTL => 0x0011_0000 | p.linkctl,
            LINKCAP2 => SUPPORTED_SPEEDS,
            LINKCTL2 => TARGET_SPEED,
            MSIX_CAP if msix => {
                let size = match u32::from(self.msix_table_size[f]) {
                    0 => id.msix_vectors,
                    n => n.min(id.msix_vectors),
                };
                let enable = if func.msix_enable { msix::ENABLE } else { 0 };
                let mask = if func.msix_mask {
                    msix::FUNCTION_MASK
                } else {
                    0
                };
                enable
                    | mask
                    | (size - 1) << 16
                    | u32::from(caps_next) << 8
                    | u32::from(spec::CAP_MSIX)
            }
            MSIX_TABLE if msix => id.msix_offset as u32,
            MSIX_PBA if msix => id.msix_offset as u32 + MSIX_PBA_OFFSET as u32,
            // Next Function Number: the PFs, which end in 0.
            ARI_NEXT if self.has_ari() && vf.is_none() && pf + 1 < self.pfs.len() => {
                (pf as u32 + 1) << 8
            }
            _ if vf.is_none()
                && id.total_vfs != 0
                && (SRIOV_CAP..SRIOV_CAP + sriov::LEN).contains(&reg) =>
            {
                self.read_sriov(pf, reg - SRIOV_CAP)
            }
            _ if id.ats && reg == self.ats_cap() + ats::CAP => {
                let enable = if func.ats_enable { ats::ENABLE } else { 0 };
                let stu = if vf.is_none() { p.stu } else { 0 };
                enable | u32::from(stu) << 16 | ats::PAGE_ALIGNED_REQUEST
            }
            _ => 0,
        }
    }

    /// Register `reg` of PF `pf`'s SR-IOV capability.
    fn read_sriov(&self, pf: usize, reg: u16) -> u32 {
        let (id, p) = (&self.pfs[pf], &self.physical[pf]);
        match reg {
            sriov::CTRL => p.sriov_ctl,
            sriov::VFS => id.total_vfs << 16 | id.total_vfs,
            sriov::NUM_VFS => p.num_vfs,
            // First VF Offset, from the PF, and a VF Stride of 1.
            sriov::ROUTING => 1 << 16 | (first_vf(self.pfs, pf) - pf) as u32,
            sriov::VF_DEVICE => u32::from(id.vf_device_id) << 16,
            // Supported Page Sizes: 4 KiB.
            sriov::PAGE_SIZES => 1,
            sriov::PAGE_SIZE => p.page_size,
            sriov::VF_BAR0 => p.vf_bar0,
            _ => 0,
        }
    }

    pub fn write(&mut self, f: usize, reg: u16, be: u8, data: u32) {
        let (pf, vf) = self.locate(f);
        let id = &self.pfs[pf];
        let Some(reg) = id.usual(reg) else { return };
        let msix = id.msix_vectors != 0;
        let ats_ctrl = id.ats && reg == self.ats_cap() + ats::CAP;
        let func = &mut self.fns[f];
        match reg {
            spec::COMMAND if vf.is_some() && be & 1 != 0 => {
                func.bus_master = data & spec::CMD_BUS_MASTER != 0;
            }
            DEVCTL if vf.is_some() && be & 2 != 0 => func.flr = data & INITIATE_FLR != 0,
            MSIX_CAP if msix && be & 8 != 0 => {
                func.msix_enable = data & msix::ENABLE != 0;
                func.msix_mask = data & msix::FUNCTION_MASK != 0;
            }
            _ if ats_ctrl && be & 8 != 0 => func.ats_enable = data & ats::ENABLE != 0,
            _ => {}
        }
        if vf.is_some() {
            return;
        }
        let p = &mut self.physical[pf];
        let bar0_rw = !(id.bar0_size as u32 - 1);
        match reg {
            spec::COMMAND => p.command = merge(p.command, data, be, COMMAND_RW),
            spec::HEADER if be & 1 != 0 => p.cacheline = data as u8,
            spec::BAR0 => p.bar0 = merge(p.bar0, data, be, bar0_rw),
            BAR1..=spec::BAR5 => {
                if let Some((n, size, shift)) = id.bar64_at(reg) {
                    let bar = &mut p.bars64[usize::from(n)];
                    let rw = !(size - 1);
                    let new = merge((*bar >> shift) as u32, data, be, (rw >> shift) as u32);
                    *bar = *bar & !(0xffff_ffff << shift) | u64::from(new) << shift;
                }
            }
            spec::INTERRUPT if be & 1 != 0 => p.intline = data as u8,
            DEVCTL => p.devctl = merge(p.devctl, data, be, DEVCTL_RW),
            LINKCTL => p.linkctl = merge(p.linkctl, data, be, LINKCTL_RW),
            _ if ats_ctrl && be & 4 != 0 => p.stu = ((data & ats::STU) >> 16) as u8,
            _ if id.total_vfs != 0 => match reg.wrapping_sub(SRIOV_CAP) {
                sriov::CTRL => p.sriov_ctl = merge(p.sriov_ctl, data, be, SRIOV_CTL_RW),
                sriov::NUM_VFS => p.num_vfs = merge(p.num_vfs, data, be, 0xffff),
                sriov::PAGE_SIZE => p.page_size = merge(p.page_size, data, be, 1),
                sriov::VF_BAR0 => p.vf_bar0 = merge(p.vf_bar0, data, be, bar0_rw),
                _ => {}
            },
            _ => {}
        }
    }

    pub fn msix_read(&self, f: usize, dw: usize) -> u32 {
        self.fns[f].msix.read(dw)
    }

    pub fn msix_write(&mut self, f: usize, dw: usize, be: u8, data: u32) {
        self.fns[f].msix.write(dw, be, data);
    }

    /// `cfg_interrupt_msix_int`: makes `vector` of function `f` pending,
    /// unless its MSI-X is disabled.
    pub const fn interrupt(&mut self, f: usize, vector: usize) {
        let func = &mut self.fns[f];
        if func.msix_enable && vector < func.msix.addr.len() {
            func.msix.pending |= 1 << vector;
        }
    }

    /// The message of the lowest unmasked pending vector, with its function's
    /// Bus Master Enable; which it takes. None unless one is ready.
    pub fn take_message(&mut self) -> Option<(MsixMessage, bool)> {
        let f = (0..MAX_FNS).find(|&f| {
            let func = &self.fns[f];
            func.msix_enable && !func.msix_mask && func.msix.pending & !func.msix.mask != 0
        })?;
        let bus_master = self.bus_master(f);
        let msix = &mut self.fns[f].msix;
        let v = (msix.pending & !msix.mask).trailing_zeros() as usize;
        msix.pending &= !(1 << v);
        let msg = MsixMessage {
            func: f as u8,
            addr: msix.addr[v] & !3,
            data: msix.data[v],
        };
        Some((msg, bus_master))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const USUAL: Identity = Identity {
        vendor_id: 0x1234,
        device_id: 1,
        revision: 0,
        class_code: 0xff_0000,
        subsys_vendor_id: 0x1234,
        subsys_id: 1,
        bar0_size: 0x2000,
        bar2_size: 0,
        bar1_size: 0,
        bar3_size: 0,
        msix_vectors: 1,
        msix_offset: 0x1000,
        total_vfs: 1,
        vf_device_id: 2,
        ats: true,
        pcie_cap: PCIE_CAP,
        caps: &[0x0008_0009, 0xdead_beef],
    };
    const MOVED: Identity = Identity {
        pcie_cap: 0x60,
        ..USUAL
    };

    /// Each register of `f`, once `DEVCTL` and MSI-X's control are written.
    fn registers(pfs: &'static [Identity], f: usize) -> Vec<u32> {
        let mut config = Config::new(pfs);
        let id = pfs[0];
        config.write(f, id.pcie_cap + pcie::DEVCTL, 0x1, 0x7);
        config.write(f, id.msix_cap(), 0x8, msix::ENABLE);
        (0..0x200).step_by(4).map(|r| config.read(f, r)).collect()
    }

    #[test]
    fn the_capabilities_move_together() {
        const AT: usize = PCIE_CAP as usize / 4;
        const BY: usize = 0x20 / 4;
        const END: usize = 0x100 / 4;
        for f in [0, 1] {
            let (usual, moved) = (registers(&[USUAL], f), registers(&[MOVED], f));
            assert_eq!(moved[spec::CAP_PTR as usize / 4], 0x60);
            assert_eq!(moved[AT..AT + BY], [0; BY], "before them");
            // But for where each says that the next is.
            let mut want = usual[AT..END - BY].to_vec();
            for cap in [PCIE_CAP, MSIX_CAP] {
                want[usize::from(cap - PCIE_CAP) / 4] += 0x20 << 8;
            }
            assert_eq!(moved[AT + BY..END], want);
            assert_eq!(moved[END..], usual[END..], "extended ones");
        }
        let config = Config::new(&[MOVED]);
        assert!(!config.is_extended(0, 0xac) && config.is_extended(0, 0xb0));
    }
}
