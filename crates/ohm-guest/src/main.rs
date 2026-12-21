//! `ohm-guest TEST`: the guest's checks of devices of this repository's
//! own: a chip of no standard class, through its driver, and the VMM's PCI
//! Express hierarchy, `fabric` and `p2p`, with chips in it. And `ohm-guest
//! agent`, ohm's agent in a guest, and `ohm-guest registry`, the host's
//! registry in a guest on Ubuntu.

mod accel;
mod agent;
mod dpu;
mod fabric;
mod p2p;
mod registry;

use clap::{Parser, Subcommand};
use e2e_protocol::Line;
use std::process::ExitCode;

#[derive(Parser, Debug)]
struct Args {
    #[command(subcommand)]
    test: Test,
}

#[derive(Subcommand, Debug)]
enum Test {
    /// accel0 through the accel driver.
    Accel,
    /// dpu0, from the host's side or the DPU's.
    Dpu {
        #[arg(value_enum)]
        function: dpu::Function,
    },
    /// ohm's agent: loads drivers, removes devices before they are swapped,
    /// writes files and runs commands, as ohm asks, until the guest powers
    /// off.
    Agent,
    /// SR-IOV and hot-plug on accel0s behind switches.
    Fabric,
    /// Peer-to-peer DMA between two NVM Express controllers' namespaces and
    /// Controller Memory Buffers.
    P2p {
        /// The controllers have ATS on: an IOMMU translates for them.
        #[arg(long)]
        ats: bool,
    },
    /// The host's registry, at the guest's port 5000, for k3s.
    Registry,
}

fn main() -> ExitCode {
    let result = match Args::parse().test {
        Test::Accel => accel::run(),
        Test::Dpu { function } => dpu::run(function),
        Test::Agent => agent::run(),
        Test::Fabric => fabric::run(),
        Test::P2p { ats } => p2p::run(ats),
        Test::Registry => registry::run(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            println!("{}", Line::Fail(format_args!("{e:#}")));
            ExitCode::FAILURE
        }
    }
}
