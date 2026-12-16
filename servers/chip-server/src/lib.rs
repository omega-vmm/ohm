//! A simulated chip's server: `link` runs the chip at the end of a PCI
//! Express link; `backend` turns a vfio-user client's region accesses, DMA
//! mappings and interrupt eventfds into a root complex's; and
//! `server::main` is a chip's program.

pub mod backend;
mod frames;
pub mod link;
pub mod server;

pub use server::main;
#[cfg(feature = "testing")]
pub mod testing;
