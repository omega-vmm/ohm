//! The AXI bridge at transaction level (TLM): a `Device` on its links'
//! TLPs without the beats between, to simulate one in Rust many times
//! faster.
//!
//! `TransactionBridge` has the hard IP, completer and requester that a chip
//! on `AxiBridge` has, but hands whole packets between them, where that
//! sends each beat by beat on the user interface (`axis`). A packet still
//! takes as many cycles as it has beats, so the device and the host see
//! each thing in the very cycle they do on `AxiBridge`; but the cycles in
//! which all there is to do is wait go by at once.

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

    fn step(
        &mut self,
        hard_ips: &mut [HardIp],
        held: [bool; MAX_LINKS],
        stall: bool,
        eth: EthIn,
    ) -> Step {
        let links = hard_ips.len();
        let mut cfgs = [None; MAX_LINKS];
        for (i, hard_ip) in hard_ips.iter_mut().enumerate() {
            let bus = &mut self.buses[i];
            if held[i] {
                (*bus, self.bridges[i]) = Default::default();
                continue;
            }
            hard_ip.arrive(stall);
            let cfg = hard_ip.cfg_request();
            bus.set_state(true, fn_active(D::LINKS[i], &cfg));
            bus.config_in(&cfg);
            cfgs[i] = Some(cfg);
        }
        let mut step = Step {
            eth: (self.device).cycle(&mut self.buses[..links], eth),
            wait: u64::MAX,
            ..Step::default()
        };
        for (i, hard_ip) in hard_ips.iter_mut().enumerate() {
            let Some(cfg) = cfgs[i] else {
                step.wait = 0;
                continue;
            };
            let passed = self.bridges[i].pass(&mut self.buses[i], hard_ip, &cfg, stall);
            step.clkreq |= passed.busy;
            step.wait = step.wait.min(passed.wait);
            step.sent.extend(passed.sent.map(|tlp| (i, tlp)));
        }
        if D::ETH && step.clkreq {
            step.wait = 0;
        } else if self.buses[..links].iter().any(|b| b.busy) {
            step.wait = step.wait.min(self.device.wait());
        }
        step
    }

    fn skip(&mut self, hard_ips: &mut [HardIp], cycles: u64) {
        for (bridge, hard_ip) in self.bridges.iter_mut().zip(hard_ips) {
            bridge.skip(hard_ip, cycles);
        }
        self.device.skip(cycles);
    }

    fn flush_trace(&mut self) {
        self.device.flush_trace();
    }
}
