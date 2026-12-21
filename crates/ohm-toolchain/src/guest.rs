//! The chips' overlay of omega-vmm's guest image: a cpio archive the guest
//! unpacks over its own, with `ohm-guest`, the agent `ohm dev` talks to,
//! and kernel modules that load after the image's own.

use crate::{ToolchainError, io};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// Starts `ohm-guest dev`, which loads the drivers `ohm dev` sends and
/// removes the devices it swaps.
const AGENT: &str = "#!/bin/sh\nohm-guest dev </dev/null >/dev/null 2>&1 &\n";

/// Writes the overlay to `out`: `ohm_guest`, `modules`, and `files` in
/// `/bin`.
pub fn overlay(
    out: &Path,
    ohm_guest: &Path,
    modules: &[PathBuf],
    files: &[PathBuf],
) -> Result<(), ToolchainError> {
    let mut cpio = Cpio::default();
    for dir in ["bin", "lib", "lib/modules", "etc", "etc/init.d"] {
        cpio.entry(dir, 0o040_755, &[]);
    }
    cpio.entry("bin/ohm-guest", 0o100_755, &read(ohm_guest)?);
    for module in modules {
        let name = module.file_name().unwrap_or_default().to_string_lossy();
        cpio.entry(&format!("lib/modules/{name}"), 0o100_644, &read(module)?);
    }
    for file in files {
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        cpio.entry(&format!("bin/{name}"), 0o100_755, &read(file)?);
    }
    cpio.entry("etc/init.d/ohm-dev", 0o100_755, AGENT.as_bytes());
    let bytes = cpio.finish();
    if let Some(dir) = out.parent() {
        fs::create_dir_all(dir).map_err(io(dir))?;
    }
    if fs::read(out).is_ok_and(|have| have == bytes) {
        return Ok(());
    }
    fs::write(out, bytes).map_err(io(out))
}

fn read(path: &Path) -> Result<Vec<u8>, ToolchainError> {
    fs::read(path).map_err(io(path))
}

/// An archive in the "new ASCII" cpio format the kernel unpacks.
#[derive(Default)]
struct Cpio {
    bytes: Vec<u8>,
    inode: u32,
}

impl Cpio {
    fn entry(&mut self, name: &str, mode: u32, data: &[u8]) {
        self.inode += 1;
        let fields = [
            self.inode,
            mode,
            0,
            0,
            1,
            0,
            u32::try_from(data.len()).expect("a file under 4 GiB"),
            0,
            0,
            0,
            0,
            u32::try_from(name.len() + 1).expect("a short name"),
            0,
        ];
        self.bytes.extend_from_slice(b"070701");
        for field in fields {
            write!(self.bytes, "{field:08x}").expect("writing to a Vec");
        }
        self.bytes.extend_from_slice(name.as_bytes());
        self.bytes.push(0);
        self.pad();
        self.bytes.extend_from_slice(data);
        self.pad();
    }

    fn pad(&mut self) {
        while !self.bytes.len().is_multiple_of(4) {
            self.bytes.push(0);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.entry("TRAILER!!!", 0, &[]);
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::Cpio;

    #[test]
    fn entries_are_newc_and_aligned() {
        let mut cpio = Cpio::default();
        cpio.entry("bin", 0o040_755, &[]);
        cpio.entry("bin/x", 0o100_755, b"hello");
        let bytes = cpio.finish();
        assert!(bytes.starts_with(b"070701"));
        assert_eq!(bytes.len() % 4, 0);
        // The header, 110 bytes, and "bin\0", padded to 4 bytes.
        let second = (110 + "bin\0".len()).next_multiple_of(4);
        assert_eq!(&bytes[second..second + 6], b"070701");
        // Its size, then its name's, in the 7th and 12th fields.
        assert_eq!(&bytes[second + 6 + 6 * 8..second + 6 + 7 * 8], b"00000005");
        assert_eq!(
            &bytes[second + 6 + 11 * 8..second + 6 + 12 * 8],
            b"00000006"
        );
        let trailer = b"TRAILER!!!\0";
        assert!(bytes.windows(trailer.len()).any(|w| w == trailer));
    }
}
