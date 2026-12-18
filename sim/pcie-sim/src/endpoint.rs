//! A chip on its links: a hard IP on each, the chip, and its Ethernet
//! port.

use crate::chip::{Chip, ChipIn, MAX_LINKS};
use crate::eth;
use crate::hard_ip::HardIp;

#[derive(Debug)]
pub struct Endpoint<C> {
    chip: C,
    pub eth: eth::Link,
    hard_ips: Vec<HardIp>,
    clkreq: bool,
}

impl<C: Chip> Endpoint<C> {
    pub fn new(chip: C) -> Self {
        const { assert!(!C::LINKS.is_empty() && C::LINKS.len() <= MAX_LINKS) };
        let mut ep = Self {
            chip,
            eth: eth::Link::default(),
            hard_ips: C::LINKS.iter().map(|&pfs| HardIp::new(pfs)).collect(),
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
            self.chip.cycle(&ChipIn::default());
        }
        self.hard_ips.iter_mut().for_each(HardIp::reset);
        self.eth.reset();
        self.clkreq = false;
    }

    /// Four cycles of reset on `link`, which lose the TLPs on it, while the
    /// others hold theirs.
    pub fn reset_link(&mut self, link: usize) {
        for _ in 0..4 {
            self.clock(true, Some(link));
        }
        self.hard_ips[link].reset();
    }

    pub fn send(&mut self, link: usize, tlp: Vec<u32>) {
        self.hard_ips[link].send(tlp);
    }

    /// Whether the chip needs its clock: it asks for it, or a hard IP or a
    /// frame has work for it.
    pub fn busy(&self) -> bool {
        self.clkreq || self.hard_ips.iter().any(HardIp::busy) || self.eth.busy()
    }

    /// One cycle, in which `stall` holds the links both ways and the chip's
    /// CC and RQ; returns the TLP the endpoint sent on each link.
    pub fn cycle(&mut self, stall: bool) -> [Option<Vec<u32>>; MAX_LINKS] {
        self.clock(stall, None)
    }

    fn clock(&mut self, stall: bool, reset: Option<usize>) -> [Option<Vec<u32>>; MAX_LINKS] {
        let mut input = ChipIn {
            eth: self.eth.input(),
            ..ChipIn::default()
        };
        for (i, hard_ip) in self.hard_ips.iter_mut().enumerate() {
            if reset != Some(i) {
                input.links[i] = hard_ip.input(stall);
            }
        }
        let out = self.chip.cycle(&input);
        self.clkreq = out.clkreq;
        self.eth.output(input.eth, out.eth, out.clkreq);
        let mut sent = [const { None }; MAX_LINKS];
        for (i, hard_ip) in self.hard_ips.iter_mut().enumerate() {
            if reset != Some(i) {
                sent[i] = hard_ip.output(&input.links[i], &out.links[i], stall);
            }
        }
        sent
    }

    pub fn flush_trace(&mut self) {
        self.chip.flush_trace();
    }
}
