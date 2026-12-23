//! Tests of chips: a simulated root complex to put a chip under, a chip's
//! server on a PCI Express link, and the conformance tests every chip
//! passes.
//!
//! `RootComplex` drives a chip's endpoint with TLPs, serves each link's DMA
//! from its `Memory` and keeps what the chip asked of it; `Port` is a
//! function of a chip as its driver has it. `PcieLink` is the chip's
//! server on a thread of its own, at the far end of a link. `App` is the
//! device that tests of the AXI bridges drive. `wide` is a host to measure a
//! chip's rate by, `metric` reports it to `ohm grade`, `seed` gives a
//! test data that a candidate has not seen, and `sandboxed` runs a
//! candidate's compiler.

mod app;
#[doc(hidden)]
pub mod conformance;
mod grade;
mod link;
pub mod mem;
pub mod rc;
mod sandbox;
pub mod wide;

pub use app::{App, AppReq, Dma, IDENTITY, SECOND};
pub use grade::{metric, period_ps, seed};
pub use link::PcieLink;
pub use sandbox::sandboxed;

use ohm_sim::endpoint::Simulated;
use pci_host::{HOST_SIZE, IOVA};
use rc::{Port, RootComplex};

/// An endpoint with BAR0 on.
pub fn endpoint<C: Simulated>() -> RootComplex<C> {
    let mut rc = RootComplex::new(C::new(None, &[]));
    pci_host::enable_bar0(&mut rc);
    rc
}

/// An endpoint with BAR0 and bus mastering on, which reaches the host's RAM
/// at `IOVA`, where `Function` puts it.
pub fn master<C: Simulated>() -> RootComplex<C> {
    let mut rc = function();
    pci_host::enable_bar0(&mut rc);
    pci_host::enable_master(&mut rc);
    rc
}

/// Chip `C` out of reset, as `Function` has it: on each link, it reaches
/// the RAM of the link's host at `IOVA`.
pub fn function<C: Simulated>() -> RootComplex<C> {
    let mut rc = RootComplex::new(C::new(None, &[]));
    for link in 0..C::LINKS.len() {
        rc.select(link);
        rc.upstream().memory.map_ram(IOVA, HOST_SIZE);
    }
    rc.select(0);
    rc
}

/// `ports`, the VFs of each link's first PF enabled; `Port::function` gives each.
pub fn vfs<C: Simulated>() -> Vec<Port<C>> {
    let mut ports = ports::<C>();
    for (port, pfs) in ports.iter_mut().zip(C::LINKS) {
        if pfs[0].total_vfs != 0 {
            let n = pfs[0].total_vfs.try_into().expect("up to 7 VFs");
            pci_host::enable_vfs(port, n);
        }
    }
    ports
}

/// `function`, a port on each link.
pub fn ports<C: Simulated>() -> Vec<Port<C>> {
    Port::all(function())
}
