use crate::chip::{Chip, ChipIn};
use crate::eth;
use std::collections::VecDeque;

/// A chip on its link, a clock cycle at a time: TLPs in, TLPs out, and the
/// frames on its Ethernet port.
#[derive(Debug)]
pub struct Endpoint<C> {
    chip: C,
    pub eth: eth::Link,
    inbound: VecDeque<Vec<u32>>,
    /// DWs of the first inbound TLP the chip has taken.
    taken: usize,
    outbound: Vec<u32>,
    clkreq: bool,
}

impl<C: Chip> Endpoint<C> {
    pub fn new(chip: C) -> Self {
        let mut ep = Self {
            chip,
            eth: eth::Link::default(),
            inbound: VecDeque::new(),
            taken: 0,
            outbound: Vec::new(),
            clkreq: false,
        };
        ep.reset();
        ep
    }

    pub const fn chip(&mut self) -> &mut C {
        &mut self.chip
    }

    /// Four cycles of reset, which lose the TLPs on the link.
    pub fn reset(&mut self) {
        for _ in 0..4 {
            self.chip.cycle(&ChipIn::default());
        }
        self.inbound.clear();
        self.taken = 0;
        self.outbound.clear();
        self.clkreq = false;
        self.eth.reset();
    }

    pub fn send(&mut self, tlp: Vec<u32>) {
        if !tlp.is_empty() {
            self.inbound.push_back(tlp);
        }
    }

    /// Whether the chip needs its clock: it asks for it, or a TLP or frame
    /// is on its way.
    pub fn busy(&self) -> bool {
        self.clkreq || !self.inbound.is_empty() || !self.outbound.is_empty() || self.eth.busy()
    }

    /// One cycle, in which `stall` holds the link both ways; returns the
    /// TLP the chip finished sending in it.
    pub fn cycle(&mut self, stall: bool) -> Option<Vec<u32>> {
        let tlp = self.inbound.front().filter(|_| !stall);
        let len = tlp.map_or(0, Vec::len);
        let input = ChipIn {
            rst_n: true,
            rx_valid: tlp.is_some(),
            rx_sop: tlp.is_some() && self.taken == 0,
            rx_eop: tlp.is_some() && self.taken == len - 1,
            rx_data: tlp.map_or(0, |t| t[self.taken]),
            tx_ready: !stall,
            eth: self.eth.input(),
        };
        let out = self.chip.cycle(&input);
        self.clkreq = out.clkreq;
        self.eth.output(input.eth, out.eth, out.clkreq);
        if input.rx_valid && out.rx_ready {
            self.taken += 1;
            if self.taken == len {
                self.inbound.pop_front();
                self.taken = 0;
            }
        }
        if !out.tx_valid || stall {
            return None;
        }
        if out.tx_sop {
            self.outbound.clear();
        }
        self.outbound.push(out.tx_data);
        out.tx_eop.then(|| std::mem::take(&mut self.outbound))
    }

    pub fn flush_trace(&mut self) {
        self.chip.flush_trace();
    }
}
