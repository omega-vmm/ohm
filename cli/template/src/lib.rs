//! `mychip`, a device written in Rust, on the AXI bridge: `SUM` reads as
//! `OP_A` plus `OP_B`. `crate::regs` and `crate::IDENTITY` are generated
//! from `regs.rdl` and `ohm.toml`.

use crate::regs::{OP_A, OP_B, SUM};
use pcie_sim::Identity;
use pcie_sim::axi::Op;
use pcie_sim::bridge::{Bus, Device};
use pcie_sim::chip::{EthIn, EthOut};
use std::path::Path;

/// The device: its registers.
#[derive(Debug, Default)]
pub struct Mychip {
    op_a: u32,
    op_b: u32,
}

impl Device for Mychip {
    const IDENTITY: Identity = crate::IDENTITY;

    fn new(_trace: Option<&Path>, _plusargs: &[&str]) -> Self {
        Self::default()
    }

    /// One clock cycle: answers each access to BAR0.
    fn cycle(&mut self, links: &mut [Bus], _eth: EthIn) -> EthOut {
        let bus = &mut links[0];
        if bus.in_reset() {
            *self = Self::default();
            return EthOut::default();
        }
        while let Some(access) = bus.access() {
            if let Op::Write { data, strb } = &access.op
                && strb.first() == Some(&0xf)
            {
                match access.offset {
                    OP_A => self.op_a = data[0],
                    OP_B => self.op_b = data[0],
                    _ => {}
                }
            }
            let value = match access.offset {
                OP_A => self.op_a,
                OP_B => self.op_b,
                SUM => self.op_a.wrapping_add(self.op_b),
                _ => 0,
            };
            bus.respond(Ok(vec![value]));
        }
        EthOut::default()
    }
}
