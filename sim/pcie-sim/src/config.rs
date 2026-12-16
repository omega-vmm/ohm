//! Type 0 configuration space of a PF and its VFs, with an MSI-X table and
//! PBA per function in BAR0.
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
pub const PCIE_CAP: u16 = 0x40;
pub const MSIX_CAP: u16 = 0x80;
pub const CAPS: u16 = 0x90;
/// With VFs: ARI in every function, SR-IOV in the PF.
pub const ARI_CAP: u16 = 0x100;
pub const SRIOV_CAP: u16 = 0x110;
/// With ATS: in every function, after SR-IOV if there are VFs.
pub const ATS_CAP: u16 = 0x100;
pub const ATS_SRIOV_CAP: u16 = 0x150;
/// The Pending Bit Array, past the MSI-X table in the same page.
pub const MSIX_PBA_OFFSET: u64 = 0x800;
/// The PF and up to seven VFs; VF n is function n.
pub const MAX_FNS: usize = 8;

const BAR2: u16 = spec::BAR0 + 8;
const BAR2_HI: u16 = BAR2 + 4;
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

#[derive(Clone, Debug)]
pub struct Config {
    id: Identity,
    /// The bus number of the last Configuration Write, its Completer ID.
    pub bus: u8,
    command: u32,
    cacheline: u8,
    bar0: u32,
    bar2: u64,
    intline: u8,
    devctl: u32,
    linkctl: u32,
    sriov_ctl: u32,
    num_vfs: u32,
    page_size: u32,
    vf_bar0: u32,
    stu: u8,
    fns: [Function; MAX_FNS],
    /// `cfg_msix_table_size`
    pub msix_table_size: [u8; MAX_FNS],
}

impl Config {
    pub fn new(id: Identity) -> Self {
        let mut config = Self {
            id,
            bus: 0,
            command: 0,
            cacheline: 0,
            bar0: 0,
            bar2: 0,
            intline: 0,
            devctl: 0x0000_2810,
            linkctl: 0,
            sriov_ctl: 0,
            num_vfs: 0,
            page_size: 1,
            vf_bar0: 0,
            stu: 0,
            fns: Default::default(),
            msix_table_size: [0; MAX_FNS],
        };
        for f in 0..MAX_FNS {
            config.reset_function(f);
        }
        config
    }

    fn reset_function(&mut self, f: usize) {
        self.fns[f] = Function {
            msix: Msix::new(self.id.msix_vectors as usize),
            ..Function::default()
        };
    }

    pub const fn identity(&self) -> &Identity {
        &self.id
    }

    const fn has_sriov(&self) -> bool {
        self.id.total_vfs != 0
    }

    const fn ats_cap(&self) -> u16 {
        if self.has_sriov() {
            ATS_SRIOV_CAP
        } else {
            ATS_CAP
        }
    }

    pub fn num_vfs(&self) -> usize {
        if self.sriov_ctl & sriov::VF_ENABLE == 0 {
            0
        } else {
            self.num_vfs.min(self.id.total_vfs) as usize
        }
    }

    pub fn is_present(&self, f: usize) -> bool {
        f == 0 || (f < MAX_FNS && f <= self.num_vfs())
    }

    pub const fn memory_enable(&self) -> bool {
        self.command & spec::CMD_MEM != 0
    }

    pub fn vf_memory_enable(&self) -> bool {
        self.num_vfs() != 0 && self.sriov_ctl & sriov::VF_MEM != 0
    }

    pub const fn bar0(&self) -> u32 {
        self.bar0
    }

    pub const fn bar2(&self) -> u64 {
        self.bar2
    }

    pub const fn vf_bar0(&self) -> u32 {
        self.vf_bar0
    }

    pub const fn bus_master(&self, f: usize) -> bool {
        if f == 0 {
            self.command & spec::CMD_BUS_MASTER != 0
        } else {
            self.fns[f].bus_master
        }
    }

    pub const fn ats_enable(&self, f: usize) -> bool {
        self.fns[f].ats_enable
    }

    /// `cfg_max_payload`: Device Control's Max Payload Size, up to what
    /// Device Capabilities supports.
    pub const fn max_payload(&self) -> u8 {
        let mps = (self.devctl >> 5 & 7) as u8;
        if mps > MPSS_512 as u8 {
            MPSS_512 as u8
        } else {
            mps
        }
    }

    /// `cfg_max_read_req`: Device Control's Max Read Request Size.
    pub const fn max_read_req(&self) -> u8 {
        (self.devctl >> 12 & 7) as u8
    }

    pub const fn flr(&self, f: usize) -> bool {
        self.fns[f].flr
    }

    /// `cfg_function_status`: for each function, I/O Space, Memory Space
    /// and Bus Master Enable, and Interrupt Disable.
    pub fn function_status(&self) -> u32 {
        (0..MAX_FNS).fold(0, |status, f| {
            let bits = if f == 0 {
                self.command & (COMMAND_IO | spec::CMD_MEM | spec::CMD_BUS_MASTER)
                    | u32::from(self.command & COMMAND_INTX_DISABLE != 0) << 3
            } else if self.is_present(f) {
                u32::from(self.vf_memory_enable()) << 1 | u32::from(self.fns[f].bus_master) << 2
            } else {
                0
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

    /// Whether the chip serves `reg` of every function, on `cfg_ext`.
    pub fn is_extended(&self, reg: u16) -> bool {
        !self.id.caps.is_empty() && (CAPS..0x100).contains(&reg)
    }

    pub fn read(&self, f: usize, reg: u16) -> u32 {
        let pf = f == 0;
        let id = &self.id;
        let msix = id.msix_vectors != 0;
        let caps_next = if id.caps.is_empty() { 0 } else { CAPS };
        let ats_next = if id.ats { self.ats_cap() } else { 0 };
        let func = &self.fns[f];
        if !pf {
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
                spec::HEADER | spec::BAR0 | BAR2 | BAR2_HI | spec::INTERRUPT | DEVCTL => return 0,
                DEVCAP => return FLR_CAPABLE | ROLE_BASED_ERROR,
                _ => {}
            }
        }
        match reg {
            spec::ID => id.id(),
            spec::COMMAND => spec::STATUS_CAP_LIST | self.command,
            spec::CLASS => id.class(),
            spec::HEADER => u32::from(self.cacheline),
            spec::BAR0 => self.bar0,
            BAR2 if id.bar2_size != 0 => self.bar2 as u32 | BAR_PREFETCHABLE | spec::BAR_64,
            BAR2_HI => (self.bar2 >> 32) as u32,
            spec::SUBSYSTEM => id.subsystem(),
            spec::CAP_PTR => u32::from(PCIE_CAP),
            spec::INTERRUPT => u32::from(self.intline),
            PCIE_CAP => {
                let next = if msix { MSIX_CAP } else { caps_next };
                PCIE_CAP_VERSION << 16 | u32::from(next) << 8 | u32::from(spec::CAP_PCIE)
            }
            DEVCAP => ROLE_BASED_ERROR | MPSS_512,
            DEVCTL => self.devctl,
            LINKCAP => 0x0000_0011,
            LINKCTL => 0x0011_0000 | self.linkctl,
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
            ARI_CAP if self.has_sriov() => {
                let next = if pf { SRIOV_CAP } else { ats_next };
                ext_cap_header(spec::EXT_CAP_ARI, next)
            }
            _ if self.has_sriov() && (SRIOV_CAP..SRIOV_CAP + sriov::LEN).contains(&reg) => {
                if pf {
                    self.read_sriov(reg - SRIOV_CAP, ats_next)
                } else {
                    0
                }
            }
            _ if id.ats && reg == self.ats_cap() => ext_cap_header(spec::EXT_CAP_ATS, 0),
            _ if id.ats && reg == self.ats_cap() + ats::CAP => {
                let enable = if func.ats_enable { ats::ENABLE } else { 0 };
                let stu = if pf { self.stu } else { 0 };
                enable | u32::from(stu) << 16 | ats::PAGE_ALIGNED_REQUEST
            }
            _ => 0,
        }
    }

    /// Register `reg` of the PF's SR-IOV capability.
    fn read_sriov(&self, reg: u16, next: u16) -> u32 {
        let id = &self.id;
        match reg {
            0 => ext_cap_header(spec::EXT_CAP_SRIOV, next),
            sriov::CTRL => self.sriov_ctl,
            sriov::VFS => id.total_vfs << 16 | id.total_vfs,
            sriov::NUM_VFS => self.num_vfs,
            // First VF Offset and VF Stride: VF n is function n.
            sriov::ROUTING => 0x0001_0001,
            sriov::VF_DEVICE => u32::from(id.vf_device_id) << 16,
            // Supported Page Sizes: 4 KiB.
            sriov::PAGE_SIZES => 1,
            sriov::PAGE_SIZE => self.page_size,
            sriov::VF_BAR0 => self.vf_bar0,
            _ => 0,
        }
    }

    pub fn write(&mut self, f: usize, reg: u16, be: u8, data: u32) {
        let msix = self.id.msix_vectors != 0;
        let ats_ctrl = self.id.ats && reg == self.ats_cap() + ats::CAP;
        let func = &mut self.fns[f];
        match reg {
            spec::COMMAND if f != 0 && be & 1 != 0 => {
                func.bus_master = data & spec::CMD_BUS_MASTER != 0;
            }
            DEVCTL if f != 0 && be & 2 != 0 => func.flr = data & INITIATE_FLR != 0,
            MSIX_CAP if msix && be & 8 != 0 => {
                func.msix_enable = data & msix::ENABLE != 0;
                func.msix_mask = data & msix::FUNCTION_MASK != 0;
            }
            _ if ats_ctrl && be & 8 != 0 => func.ats_enable = data & ats::ENABLE != 0,
            _ => {}
        }
        if f != 0 {
            return;
        }
        let bar0_rw = !(self.id.bar0_size as u32 - 1);
        match reg {
            spec::COMMAND => self.command = merge(self.command, data, be, COMMAND_RW),
            spec::HEADER if be & 1 != 0 => self.cacheline = data as u8,
            spec::BAR0 => self.bar0 = merge(self.bar0, data, be, bar0_rw),
            BAR2 | BAR2_HI if self.id.bar2_size != 0 => {
                let rw = !(self.id.bar2_size - 1);
                let shift = if reg == BAR2 { 0 } else { 32 };
                let old = (self.bar2 >> shift) as u32;
                let new = merge(old, data, be, (rw >> shift) as u32);
                self.bar2 = self.bar2 & !(0xffff_ffff << shift) | u64::from(new) << shift;
            }
            spec::INTERRUPT if be & 1 != 0 => self.intline = data as u8,
            DEVCTL => self.devctl = merge(self.devctl, data, be, DEVCTL_RW),
            LINKCTL => self.linkctl = merge(self.linkctl, data, be, LINKCTL_RW),
            _ if ats_ctrl && be & 4 != 0 => self.stu = ((data & ats::STU) >> 16) as u8,
            _ if self.has_sriov() => match reg.wrapping_sub(SRIOV_CAP) {
                sriov::CTRL => self.sriov_ctl = merge(self.sriov_ctl, data, be, SRIOV_CTL_RW),
                sriov::NUM_VFS => self.num_vfs = merge(self.num_vfs, data, be, 0xffff),
                sriov::PAGE_SIZE => self.page_size = merge(self.page_size, data, be, 1),
                sriov::VF_BAR0 => self.vf_bar0 = merge(self.vf_bar0, data, be, bar0_rw),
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
