use std::collections::BTreeMap;
use std::io;

/// The host's RAM, in regions by address.
#[derive(Debug, Default)]
pub struct Memory {
    regions: BTreeMap<u64, Vec<u8>>,
}

impl Memory {
    /// Maps `size` bytes of zeroed RAM at `addr`, in place of any region
    /// there.
    pub fn map_ram(&mut self, addr: u64, size: u64) {
        let end = addr.saturating_add(size);
        let overlapping: Vec<u64> = (self.regions.range(..end).rev())
            .take_while(|&(&at, r)| at + r.len() as u64 > addr)
            .map(|(&at, _)| at)
            .collect();
        for at in overlapping {
            self.regions.remove(&at);
        }
        self.regions.insert(addr, vec![0; size as usize]);
    }

    /// The bytes at `addr`, `len` long, if one region holds them all.
    fn find(&mut self, addr: u64, len: usize) -> io::Result<&mut [u8]> {
        let end = addr.checked_add(len as u64);
        self.regions
            .range_mut(..=addr)
            .next_back()
            .filter(|&(&at, ref r)| end.is_some_and(|end| end <= at + r.len() as u64))
            .map(|(&at, r)| {
                let at = (addr - at) as usize;
                &mut r[at..at + len]
            })
            .ok_or_else(|| io::Error::other(format!("{len} bytes at {addr:#x} are not mapped")))
    }

    pub fn read(&mut self, addr: u64, buf: &mut [u8]) -> io::Result<()> {
        buf.copy_from_slice(self.find(addr, buf.len())?);
        Ok(())
    }

    pub fn write(&mut self, addr: u64, data: &[u8]) -> io::Result<()> {
        self.find(addr, data.len())?.copy_from_slice(data);
        Ok(())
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
        mem.map_ram(0x1800, 0x1000);
        assert!(mem.read(0x1000, &mut b).is_err(), "replaced");
        assert!(mem.read(0x2800, &mut b).is_err(), "replaced");
        mem.read(0x1800, &mut b).unwrap();
        assert_eq!(b, [0; 4]);
    }
}
