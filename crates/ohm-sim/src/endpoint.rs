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
    /// The links held in reset.
    held: [bool; MAX_LINKS],
    clkreq: bool,
}

impl<C: Chip> Endpoint<C> {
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
            self.chip.cycle(&ChipIn::default());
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

    /// One cycle, in which `stall` holds the links both ways and the chip's
    /// CC and RQ; returns the TLP the endpoint sent on each link.
    pub fn cycle(&mut self, stall: bool) -> [Option<Vec<u32>>; MAX_LINKS] {
        let mut input = ChipIn {
            eth: self.eth.input(),
            ..ChipIn::default()
        };
        for (i, hard_ip) in self.hard_ips.iter_mut().enumerate() {
            if !self.held[i] {
                input.links[i] = hard_ip.input(stall);
            }
        }
        let out = self.chip.cycle(&input);
        self.clkreq = out.clkreq;
        self.eth.output(input.eth, out.eth, out.clkreq);
        let mut sent = [const { None }; MAX_LINKS];
        for (i, hard_ip) in self.hard_ips.iter_mut().enumerate() {
            if !self.held[i] {
                sent[i] = hard_ip.output(&input.links[i], &out.links[i], stall);
            }
        }
        sent
    }

    pub fn flush_trace(&mut self) {
        self.chip.flush_trace();
    }
}
