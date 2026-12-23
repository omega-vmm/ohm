//! A chip on its links: a hard IP on each, the chip, and its Ethernet
//! port.

use crate::Links;
use crate::chip::{Chip, ChipIn, EthIn, EthOut, MAX_LINKS};
use crate::eth;
use crate::hard_ip::HardIp;
use std::path::Path;

/// What sits on the links' hard IPs: a `Chip`, clocked on their user
/// interface, or a `transaction::TransactionBridge`.
pub trait Simulated: std::fmt::Debug + Sized + 'static {
    /// The PFs on each link.
    const LINKS: Links;

    const ETH: bool;

    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self;

    /// A step with every link in reset.
    fn reset(&mut self);

    /// A step, a clock cycle of a `Chip`, in which the links `held` are in
    /// reset, and `stall` holds the others both ways and the chip's CC and
    /// RQ.
    fn step(
        &mut self,
        hard_ips: &mut [HardIp],
        held: [bool; MAX_LINKS],
        stall: bool,
        eth: EthIn,
    ) -> Step;

    fn flush_trace(&mut self);
}

/// What a step did.
#[derive(Debug, Default)]
pub struct Step {
    /// The TLPs sent, each with its link.
    pub sent: Vec<(usize, Vec<u32>)>,
    /// The chip has work in progress and needs its clock.
    pub clkreq: bool,
    pub eth: EthOut,
}

impl<C: Chip> Simulated for C {
    const LINKS: Links = <C as Chip>::LINKS;
    const ETH: bool = <C as Chip>::ETH;

    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self {
        Chip::new(trace, plusargs)
    }

    fn reset(&mut self) {
        self.cycle(&ChipIn::default());
    }

    fn step(
        &mut self,
        hard_ips: &mut [HardIp],
        held: [bool; MAX_LINKS],
        stall: bool,
        eth: EthIn,
    ) -> Step {
        let mut input = ChipIn {
            eth,
            ..ChipIn::default()
        };
        for (i, hard_ip) in hard_ips.iter_mut().enumerate() {
            if !held[i] {
                input.links[i] = hard_ip.input(stall);
            }
        }
        let out = self.cycle(&input);
        let mut sent = Vec::new();
        for (i, hard_ip) in hard_ips.iter_mut().enumerate() {
            if !held[i]
                && let Some(tlp) = hard_ip.output(&input.links[i], &out.links[i], stall)
            {
                sent.push((i, tlp));
            }
        }
        Step {
            sent,
            clkreq: out.clkreq,
            eth: out.eth,
        }
    }

    fn flush_trace(&mut self) {
        Chip::flush_trace(self);
    }
}

#[derive(Debug)]
pub struct Endpoint<C> {
    chip: C,
    pub eth: eth::Link,
    hard_ips: Vec<HardIp>,
    /// The links held in reset.
    held: [bool; MAX_LINKS],
    clkreq: bool,
}

impl<C: Simulated> Endpoint<C> {
    pub fn new(chip: C) -> Self {
        const { assert!(!C::LINKS.is_empty() && C::LINKS.len() <= MAX_LINKS) };
        let mut ep = Self {
            chip,
            eth: eth::Link::default(),
            hard_ips: C::LINKS.iter().map(|&pfs| HardIp::new(pfs)).collect(),
            held: [false; MAX_LINKS],
            clkreq: false,
        };
        ep.reset();
        ep
    }

    pub const fn chip(&mut self) -> &mut C {
        &mut self.chip
    }

    /// Four cycles of reset on every link, which lose the TLPs on them.
    pub fn reset(&mut self) {
        for _ in 0..4 {
            self.chip.reset();
        }
        self.hard_ips.iter_mut().for_each(HardIp::reset);
        self.eth.reset();
        self.held = [false; MAX_LINKS];
        self.clkreq = false;
    }

    /// Four cycles of reset on `link`, which lose the TLPs on it, while the
    /// others hold theirs.
    pub fn reset_link(&mut self, link: usize) {
        self.hold_link(link);
        for _ in 0..4 {
            self.cycle(true);
        }
        self.release_link(link);
    }

    /// Holds `link` in reset, which loses the TLPs on it and those sent
    /// until `release_link`, while the others run: as a host's PERST# does,
    /// for as long as the host takes.
    pub fn hold_link(&mut self, link: usize) {
        self.hard_ips[link].reset();
        self.held[link] = true;
    }

    pub const fn release_link(&mut self, link: usize) {
        self.held[link] = false;
    }

    pub fn send(&mut self, link: usize, tlp: Vec<u32>) {
        if !self.held[link] {
            self.hard_ips[link].send(tlp);
        }
    }

    /// Whether the chip needs its clock: it asks for it, or a hard IP or a
    /// frame has work for it.
    pub fn busy(&self) -> bool {
        self.clkreq || self.hard_ips.iter().any(HardIp::busy) || self.eth.busy()
    }

    /// One step, a clock cycle of a `Chip`, in which `stall` holds the links
    /// both ways and the chip's CC and RQ; returns the TLPs the endpoint
    /// sent, each with its link.
    pub fn cycle(&mut self, stall: bool) -> Vec<(usize, Vec<u32>)> {
        let eth = self.eth.input();
        let step = (self.chip).step(&mut self.hard_ips, self.held, stall, eth);
        self.clkreq = step.clkreq;
        self.eth.output(eth, step.eth, step.clkreq);
        step.sent
    }

    pub fn flush_trace(&mut self) {
        self.chip.flush_trace();
    }
}
