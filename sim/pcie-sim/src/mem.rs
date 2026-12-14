use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::sync::Arc;

/// The regions the client mapped for DMA, by address.
#[derive(Debug, Default)]
pub struct Memory {
    regions: BTreeMap<u64, Region>,
}

#[derive(Debug)]
struct Region {
    size: u64,
    writable: bool,
    backing: Backing,
}

#[derive(Debug)]
enum Backing {
    File {
        file: Arc<File>,
        /// Device and inode, to tell the same file sent again.
        id: (u64, u64),
        offset: u64,
    },
    Ram(Vec<u8>),
}

impl Memory {
    /// A client behind an IOMMU maps guest RAM a page at a time, sending
    /// the same file each time: the regions share one descriptor.
    pub fn map_file(
        &mut self,
        addr: u64,
        size: u64,
        file: File,
        offset: u64,
        writable: bool,
    ) -> io::Result<()> {
        let meta = file.metadata()?;
        let id = (meta.dev(), meta.ino());
        let open = self.regions.values().find_map(|r| {
            let Backing::File {
                file, id: other, ..
            } = &r.backing
            else {
                return None;
            };
            (*other == id).then(|| Arc::clone(file))
        });
        let file = open.unwrap_or_else(|| Arc::new(file));
        self.insert(addr, size, writable, Backing::File { file, id, offset });
        Ok(())
    }

    pub fn map_ram(&mut self, addr: u64, size: u64) {
        self.insert(addr, size, true, Backing::Ram(vec![0; size as usize]));
    }

    fn insert(&mut self, addr: u64, size: u64, writable: bool, backing: Backing) {
        self.unmap(addr, size);
        let region = Region {
            size,
            writable,
            backing,
        };
        self.regions.insert(addr, region);
    }

    /// Removes every region that overlaps [addr, addr + size).
    pub fn unmap(&mut self, addr: u64, size: u64) {
        let end = addr.saturating_add(size);
        let overlapping: Vec<u64> = (self.regions.range(..end).rev())
            .take_while(|&(&at, r)| at + r.size > addr)
            .map(|(&at, _)| at)
            .collect();
        for at in overlapping {
            self.regions.remove(&at);
        }
    }

    fn find(&mut self, addr: u64, len: usize) -> io::Result<(&mut Region, u64)> {
        let end = addr.checked_add(len as u64);
        self.regions
            .range_mut(..=addr)
            .next_back()
            .filter(|&(&at, ref r)| end.is_some_and(|end| end <= at + r.size))
            .map(|(&at, r)| (r, addr - at))
            .ok_or_else(|| io::Error::other(format!("{len} bytes at {addr:#x} are not mapped")))
    }

    pub fn read(&mut self, addr: u64, buf: &mut [u8]) -> io::Result<()> {
        let (region, at) = self.find(addr, buf.len())?;
        match &region.backing {
            Backing::File { file, offset, .. } => file.read_exact_at(buf, offset + at),
            Backing::Ram(ram) => {
                buf.copy_from_slice(&ram[at as usize..at as usize + buf.len()]);
                Ok(())
            }
        }
    }

    pub fn write(&mut self, addr: u64, data: &[u8]) -> io::Result<()> {
        let (region, at) = self.find(addr, data.len())?;
        if !region.writable {
            return Err(io::Error::other(format!("{addr:#x} is mapped read only")));
        }
        match &mut region.backing {
            Backing::File { file, offset, .. } => file.write_all_at(data, *offset + at),
            Backing::Ram(ram) => {
                ram[at as usize..at as usize + data.len()].copy_from_slice(data);
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accesses_stay_within_one_region() {
        let mut mem = Memory::default();
        mem.map_ram(0x1000, 0x1000);
        mem.map_ram(0x2000, 0x1000);
        mem.write(0x1ffc, &[1, 2, 3, 4]).unwrap();
        let mut b = [0; 4];
        mem.read(0x1ffc, &mut b).unwrap();
        assert_eq!(b, [1, 2, 3, 4]);
        assert!(mem.read(0x1ffe, &mut b).is_err(), "spans two regions");
        assert!(mem.read(0x3000, &mut b).is_err(), "unmapped");
        mem.unmap(0x1000, 1);
        assert!(mem.read(0x1ffc, &mut b).is_err(), "unmapped region");
        assert!(mem.read(0x2000, &mut b).is_ok());
    }

    #[test]
    fn regions_share_a_file() {
        let path = std::env::temp_dir().join(format!("bridge-mem-{}", std::process::id()));
        let file = File::create_new(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        file.set_len(0x3000).unwrap();
        let mut mem = Memory::default();
        mem.map_file(0x10_0000, 0x1000, file.try_clone().unwrap(), 0x2000, true)
            .unwrap();
        mem.map_file(0x20_0000, 0x1000, file.try_clone().unwrap(), 0, false)
            .unwrap();
        let files: Vec<_> = (mem.regions.values())
            .map(|r| match &r.backing {
                Backing::File { file, .. } => Arc::as_ptr(file),
                Backing::Ram(_) => panic!(),
            })
            .collect();
        assert_eq!(files[0], files[1]);
        mem.write(0x10_0010, &[7]).unwrap();
        let mut b = [0];
        file.read_exact_at(&mut b, 0x2010).unwrap();
        assert_eq!(b, [7]);
        assert!(mem.write(0x20_0000, &[1]).is_err(), "read only");
        mem.read(0x20_0000, &mut b).unwrap();
    }
}
