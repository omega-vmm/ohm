//! The AXI bridge at transaction level (TLM): a `Device` on its links'
//! TLPs without a clock, to simulate a device in Rust many times faster.
//!
//! `TransactionBridge` has the hard IP, completer and requester that a chip
//! on `AxiBridge` has, but hands whole packets between them, where that
//! sends each beat by beat on the user interface (`axis`). A device sees
//! the same `Bus` and the host the same TLPs, though not when: it is
//! untimed, and a step does what takes the clocked bridge many cycles.

use crate::Links;
use crate::bridge::{Bridge, Bus, Device, fn_active};
use crate::chip::{EthIn, MAX_LINKS};
use crate::endpoint::{Simulated, Step};
use crate::hard_ip::HardIp;
use std::path::Path;

/// Device `D` on its links, a step at a time.
#[derive(Debug)]
pub struct TransactionBridge<D> {
    pub device: D,
    buses: [Bus; MAX_LINKS],
    bridges: [Bridge; MAX_LINKS],
}

impl<D: Device> Simulated for TransactionBridge<D> {
    const LINKS: Links = D::LINKS;
    const ETH: bool = D::ETH;

    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self {
        const { assert!(D::LINKS.len() <= MAX_LINKS) };
        Self {
            device: D::new(trace, plusargs),
            buses: Default::default(),
            bridges: Default::default(),
        }
    }

    fn reset(&mut self) {
        (self.buses, self.bridges) = Default::default();
        (self.device).cycle(&mut self.buses[..D::LINKS.len()], EthIn::default());
    }

    /// The TLPs the link has for the device reach it, it has a cycle, and
    /// what it did goes on the link.
    fn step(
        &mut self,
        hard_ips: &mut [HardIp],
        held: [bool; MAX_LINKS],
        stall: bool,
        eth: EthIn,
    ) -> Step {
        let mut cfgs = [None; MAX_LINKS];
        for (i, hard_ip) in hard_ips.iter_mut().enumerate() {
            let (bus, bridge) = (&mut self.buses[i], &mut self.bridges[i]);
            if held[i] {
                (*bus, *bridge) = Default::default();
                continue;
            }
            let cfg = bridge.receive(bus, hard_ip, stall);
            bus.set_state(true, fn_active(D::LINKS[i], &cfg));
            bus.config_in(&cfg);
            cfgs[i] = Some(cfg);
        }
        let mut step = Step {
            eth: (self.device).cycle(&mut self.buses[..hard_ips.len()], eth),
            ..Step::default()
        };
        for (i, hard_ip) in hard_ips.iter_mut().enumerate() {
            let Some(cfg) = cfgs[i] else { continue };
            let (bus, bridge) = (&mut self.buses[i], &mut self.bridges[i]);
            bridge.send(bus, hard_ip, &cfg, stall);
            step.clkreq |= bridge.busy(bus);
            if !stall {
                step.sent.extend(hard_ip.sent().map(|tlp| (i, tlp)));
            }
        }
        step
    }

    fn flush_trace(&mut self) {
        self.device.flush_trace();
    }
}
