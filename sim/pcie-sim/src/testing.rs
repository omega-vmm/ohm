//! The root complex with a chip, set up as tests start from.

use crate::chip::Chip;
use crate::rc::RootComplex;
use pci_host::{HOST, HOST_SIZE, IOVA};

/// An endpoint with BAR0 on.
pub fn endpoint<C: Chip>() -> RootComplex<C> {
    let mut rc = RootComplex::new(C::new(None, &[]));
    pci_host::enable_bar0(&mut rc);
    rc
}

/// An endpoint with BAR0 and bus mastering on, which reaches the host's RAM
/// at its own addresses.
pub fn master<C: Chip>() -> RootComplex<C> {
    let mut rc = endpoint();
    pci_host::enable_master(&mut rc);
    rc.memory.map_ram(HOST, HOST_SIZE);
    rc
}

/// Chip `C` out of reset, as `Function` has it: it reaches the host's RAM
/// at `IOVA`.
pub fn function<C: Chip>() -> RootComplex<C> {
    let mut rc = RootComplex::new(C::new(None, &[]));
    rc.memory.map_ram(IOVA, HOST_SIZE);
    rc
}
