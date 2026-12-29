//! A simulated chip's server: `link` runs the chip at the end of its PCI
//! Express links, and `server::main` is a chip's program.

pub mod link;
pub mod server;
pub mod uplink;

pub use server::main;
