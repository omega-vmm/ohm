use log::{Level, debug, info, log_enabled, warn};
use omega_host::{Function, MSI_WINDOW, set_msix_entry};
use pcie_sim::Identity;
use pcie_sim::chip::Chip;
use pcie_sim::rc::RootComplex;
use pcie_spec::BAR0;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use vfio_bindings::bindings::vfio::{
    VFIO_IRQ_INFO_EVENTFD, VFIO_IRQ_INFO_NORESIZE, VFIO_IRQ_SET_ACTION_TRIGGER,
    VFIO_IRQ_SET_DATA_EVENTFD, VFIO_IRQ_SET_DATA_NONE, VFIO_PCI_BAR0_REGION_INDEX,
    VFIO_PCI_CONFIG_REGION_INDEX, VFIO_PCI_MSIX_IRQ_INDEX, VFIO_PCI_NUM_IRQS, VFIO_PCI_NUM_REGIONS,
    VFIO_REGION_INFO_FLAG_READ, VFIO_REGION_INFO_FLAG_WRITE, vfio_region_info,
};
use vfio_user::{DmaMapFlags, DmaUnmapFlags, IrqInfo, Server, ServerBackend, ServerRegion};

pub const CONFIG_REGION: u32 = VFIO_PCI_CONFIG_REGION_INDEX;
pub const BAR0_REGION: u32 = VFIO_PCI_BAR0_REGION_INDEX;

pub const CONFIG_SIZE: u64 = 4096;
pub const MSIX_IRQ: u32 = VFIO_PCI_MSIX_IRQ_INDEX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Region {
    Config,
    Bar0,
}

#[derive(Debug)]
pub struct Backend<C> {
    rc: RootComplex<C>,
    /// The hypervisor keeps the guest's BAR addresses to itself, so MRd/MWr
    /// go to whatever the endpoint's BAR0 register holds.
    bar0: Option<u64>,
    /// The hypervisor also keeps the MSI-X table to itself, so the device's
    /// own table is filled in here: every vector at the bottom of the MSI
    /// window, with its number as data.
    msix: Vec<Option<File>>,
}

/// Split [offset, offset + len) into (dword, first byte in dword, byte count).
fn dword_pieces(offset: u64, len: usize) -> impl Iterator<Item = (u64, usize, usize)> {
    let end = offset + len as u64;
    let mut pos = offset;
    std::iter::from_fn(move || {
        if pos >= end {
            return None;
        }
        let byte = (pos & 3) as usize;
        let n = (4 - byte).min((end - pos) as usize);
        let piece = (pos & !3, byte, n);
        pos += n as u64;
        Some(piece)
    })
}

const fn byte_enable(byte: usize, n: usize) -> u8 {
    ((1_u8 << n) - 1) << byte
}

fn log_access(dir: &str, region: Region, offset: u64, data: &[u8]) {
    if !log_enabled!(Level::Info) {
        return;
    }
    let n = data.len().min(8);
    let mut v = [0_u8; 8];
    v[..n].copy_from_slice(&data[..n]);
    let v = u64::from_le_bytes(v);
    let name = match region {
        Region::Config => "config",
        Region::Bar0 => "bar0",
    };
    info!("{dir} {name}[{offset:#05x}] {v:#0w$x}", w = 2 + 2 * n);
}

impl<C: Chip> Backend<C> {
    pub fn new(chip: C) -> Self {
        Self {
            rc: RootComplex::new(chip),
            bar0: None,
            msix: Vec::new(),
        }
    }

    pub fn receive(&mut self, frame: Vec<u8>) {
        self.rc.link.push(frame);
        self.rc.run();
        self.deliver_msis();
    }

    pub fn sent(&mut self) -> Vec<Vec<u8>> {
        self.rc.link.take()
    }

    fn deliver_msis(&mut self) {
        for vector in self.rc.take_msis() {
            match self.msix.get_mut(vector as usize) {
                Some(Some(fd)) => {
                    debug!("MSI-X vector {vector}");
                    if let Err(e) = fd.write_all(&1_u64.to_ne_bytes()) {
                        warn!("signalling MSI-X vector {vector}: {e}");
                    }
                }
                _ => warn!("MSI-X vector {vector} has no eventfd"),
            }
        }
    }

    fn set_msix(&mut self, flags: u32, start: u32, count: u32, fds: Vec<File>) -> io::Result<()> {
        let (start, count) = (start as usize, count as usize);
        if flags == VFIO_IRQ_SET_DATA_NONE | VFIO_IRQ_SET_ACTION_TRIGGER && count == 0 {
            self.msix.clear();
            return Ok(());
        }
        if flags != VFIO_IRQ_SET_DATA_EVENTFD | VFIO_IRQ_SET_ACTION_TRIGGER || fds.len() != count {
            return Err(io::Error::other(format!(
                "unsupported MSI-X set_irqs flags {flags:#x}"
            )));
        }
        if start + count > C::IDENTITY.msix_vectors as usize {
            return Err(io::Error::other("MSI-X vectors out of range"));
        }
        if self.msix.len() < start + count {
            self.msix.resize_with(start + count, || None);
        }
        let table = self.bar0_base() + C::IDENTITY.msix_offset;
        for (i, fd) in (start..).zip(fds) {
            self.msix[i] = Some(fd);
            let v = i as u32;
            set_msix_entry(&mut self.rc, table, v, MSI_WINDOW.start, v, false);
        }
        Ok(())
    }

    fn bar0_base(&mut self) -> u64 {
        *self.bar0.get_or_insert_with(|| {
            let bar = u64::from(self.rc.cfg_read(BAR0)) & !0xf;
            debug!("endpoint BAR0 = {bar:#x}");
            bar
        })
    }

    fn region(index: u32, offset: u64, len: usize) -> io::Result<Region> {
        let (region, size) = match index {
            CONFIG_REGION => (Region::Config, CONFIG_SIZE),
            BAR0_REGION => (Region::Bar0, C::IDENTITY.bar0_size),
            _ => return Err(io::Error::other(format!("no such region {index}"))),
        };
        if offset.checked_add(len as u64).is_none_or(|end| end > size) {
            return Err(io::Error::other("access beyond end of region"));
        }
        Ok(region)
    }
}

impl<C: Chip> ServerBackend for Backend<C> {
    fn region_read(&mut self, index: u32, offset: u64, data: &mut [u8]) -> io::Result<()> {
        let region = Self::region(index, offset, data.len())?;
        let mut i = 0;
        for (dw_off, byte, n) in dword_pieces(offset, data.len()) {
            let value = match region {
                Region::Config => self.rc.cfg_read(dw_off as u16),
                Region::Bar0 => {
                    let addr = self.bar0_base() + dw_off;
                    self.rc.mem_read(addr, byte_enable(byte, n))
                }
            };
            data[i..i + n].copy_from_slice(&value.to_le_bytes()[byte..byte + n]);
            i += n;
        }
        log_access("read  ->", region, offset, data);
        self.deliver_msis();
        Ok(())
    }

    fn region_write(&mut self, index: u32, offset: u64, data: &[u8]) -> io::Result<()> {
        let region = Self::region(index, offset, data.len())?;
        let mut i = 0;
        for (dw_off, byte, n) in dword_pieces(offset, data.len()) {
            let mut bytes = [0_u8; 4];
            bytes[byte..byte + n].copy_from_slice(&data[i..i + n]);
            let value = u32::from_le_bytes(bytes);
            let be = byte_enable(byte, n);
            match region {
                Region::Config => {
                    let reg = dw_off as u16;
                    self.rc.cfg_write(reg, be, value);
                    if reg == BAR0 {
                        self.bar0 = None;
                    }
                }
                Region::Bar0 => {
                    let addr = self.bar0_base() + dw_off;
                    self.rc.mem_write(addr, be, value);
                }
            }
            i += n;
        }
        log_access("write <-", region, offset, data);
        self.deliver_msis();
        Ok(())
    }

    fn dma_map(
        &mut self,
        flags: DmaMapFlags,
        offset: u64,
        address: u64,
        size: u64,
        fd: Option<File>,
    ) -> io::Result<()> {
        debug!("dma_map {flags:?} iova {address:#x} size {size:#x} offset {offset:#x}");
        let fd = fd.ok_or_else(|| io::Error::other("DMA without a file descriptor"))?;
        let writable = flags.contains(DmaMapFlags::WRITE);
        self.rc.memory.map_file(address, size, fd, offset, writable)
    }

    fn dma_unmap(&mut self, flags: DmaUnmapFlags, address: u64, size: u64) -> io::Result<()> {
        debug!("dma_unmap {flags:?} iova {address:#x} size {size:#x}");
        self.rc.memory.unmap(address, size);
        Ok(())
    }

    fn reset(&mut self) -> io::Result<()> {
        info!("device reset");
        self.rc.reset();
        self.bar0 = None;
        self.msix.clear();
        Ok(())
    }

    fn set_irqs(
        &mut self,
        index: u32,
        flags: u32,
        start: u32,
        count: u32,
        fds: Vec<File>,
    ) -> io::Result<()> {
        debug!("set_irqs index {index} flags {flags:#x} start {start} count {count}");
        if index != MSIX_IRQ {
            return Err(io::Error::other(format!("no interrupts of index {index}")));
        }
        self.set_msix(flags, start, count, fds)?;
        self.deliver_msis();
        Ok(())
    }
}

pub fn listen(socket: &Path, id: &Identity) -> Result<Server, vfio_user::Error> {
    let regions = (0..VFIO_PCI_NUM_REGIONS)
        .map(|index| {
            let mut info = vfio_region_info {
                argsz: size_of::<vfio_region_info>() as u32,
                index,
                ..Default::default()
            };
            let size = match index {
                CONFIG_REGION => CONFIG_SIZE,
                BAR0_REGION => id.bar0_size,
                _ => 0,
            };
            if size != 0 {
                info.size = size;
                info.flags = VFIO_REGION_INFO_FLAG_READ | VFIO_REGION_INFO_FLAG_WRITE;
            }
            ServerRegion {
                region_info: info,
                sparse_areas: Vec::new(),
                mmap_fd: None,
            }
        })
        .collect();
    let irqs = (0..VFIO_PCI_NUM_IRQS)
        .map(|index| match index {
            MSIX_IRQ => IrqInfo {
                index,
                count: id.msix_vectors,
                flags: VFIO_IRQ_INFO_EVENTFD | VFIO_IRQ_INFO_NORESIZE,
            },
            _ => IrqInfo {
                index,
                count: 0,
                flags: 0,
            },
        })
        .collect();
    let resettable = true;
    Server::new(socket, resettable, irqs, regions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_unaligned_accesses() {
        let p: Vec<_> = dword_pieces(0x2, 4).collect();
        assert_eq!(p, vec![(0x0, 2, 2), (0x4, 0, 2)]);
        assert_eq!(byte_enable(2, 2), 0b1100);
        assert_eq!(byte_enable(0, 4), 0b1111);
        let p: Vec<_> = dword_pieces(0x8, 8).collect();
        assert_eq!(p, vec![(0x8, 0, 4), (0xc, 0, 4)]);
    }
}
