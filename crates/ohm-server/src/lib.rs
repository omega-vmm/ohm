//! A simulated chip's server: `link` runs the chip at the end of its PCI
//! Express links, and `server::main` is a chip's program.

pub mod link;
pub mod server;

pub use server::main;
#[cfg(feature = "testing")]
pub mod testing;
