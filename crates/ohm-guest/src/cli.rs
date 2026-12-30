//! `ohm-guest`'s command line.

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
    /// omega-vmm's guest-agent, as ohm runs commands by it.
    Agent,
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

pub(crate) fn main() -> ExitCode {
    let result = match Args::parse().test {
        Test::Accel => crate::accel::run(),
        Test::Agent => crate::agent::run(),
        Test::P2p { ats } => crate::p2p::run(ats),
        Test::Registry => crate::registry::run(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            println!("{}", Line::Fail(format_args!("{e:#}")));
            ExitCode::FAILURE
        }
    }
}
