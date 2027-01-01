use crate::axi::Beat;
use crate::chip::{ETH_BEAT, EthIn, EthOut};
use log::debug;
use std::collections::VecDeque;

/// The beat of `frame` from byte `at`, and how many bytes it carries.
fn beat(frame: &[u8], at: usize) -> (usize, Beat) {
    let n = (frame.len() - at).min(ETH_BEAT);
    let mut data = Beat::default();
    for (dw, b) in data.iter_mut().zip(frame[at..at + n].chunks(4)) {
        let mut le = [0; 4];
        le[..b.len()].copy_from_slice(b);
        *dw = u32::from_le_bytes(le);
    }
    (n, data)
}

/// Adds the first `n` bytes of beat `data` to `frame`.
fn add(frame: &mut Vec<u8>, n: u8, data: &Beat) {
    let n = usize::from(n).min(ETH_BEAT);
    frame.extend(data.iter().flat_map(|dw| dw.to_le_bytes()).take(n));
}

/// The wire at the device's Ethernet port. A frame that reaches the device
/// when it is idle and will not take it is dropped, as a wire would.
#[derive(Debug, Default)]
pub struct Link {
    inbound: VecDeque<Vec<u8>>,
    outbound: Vec<Vec<u8>>,
    at: usize,
    partial: Vec<u8>,
}

impl Link {
    pub fn push(&mut self, frame: Vec<u8>) {
        if !frame.is_empty() {
            self.inbound.push_back(frame);
        }
    }

    pub fn take(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.outbound)
    }

    pub(crate) fn busy(&self) -> bool {
        !self.inbound.is_empty() || !self.partial.is_empty()
    }

    pub(crate) fn reset(&mut self) {
        self.at = 0;
        self.partial.clear();
    }

    pub(crate) fn input(&self) -> EthIn {
        let Some(frame) = self.inbound.front() else {
            return EthIn::default();
        };
        let (n, rx_data) = beat(frame, self.at);
        EthIn {
            rx_valid: true,
            rx_last: self.at + n == frame.len(),
            rx_bytes: n as u8,
            rx_data,
        }
    }

    pub(crate) fn output(&mut self, input: EthIn, out: EthOut, clkreq: bool) {
        if input.rx_valid && out.rx_ready {
            self.at += usize::from(input.rx_bytes);
            if input.rx_last {
                self.inbound.pop_front();
                self.at = 0;
            }
        } else if input.rx_valid && self.at == 0 && !clkreq {
            debug!("frame dropped: the device does not take it");
            self.inbound.pop_front();
        }
        if out.tx_valid {
            add(&mut self.partial, out.tx_bytes, &out.tx_data);
            if out.tx_last {
                self.outbound.push(std::mem::take(&mut self.partial));
            }
        }
    }
}

/// The device's end of the wire, for one that has whole frames: a beat each
/// way a cycle, and always ready.
#[derive(Debug, Default)]
pub(crate) struct Port {
    partial: Vec<u8>,
    outbound: VecDeque<Vec<u8>>,
    at: usize,
}

impl Port {
    /// The frame that the beat of `input`, if there is one, ends.
    pub(crate) fn receive(&mut self, input: &EthIn) -> Option<Vec<u8>> {
        if !input.rx_valid {
            return None;
        }
        add(&mut self.partial, input.rx_bytes, &input.rx_data);
        input.rx_last.then(|| std::mem::take(&mut self.partial))
    }

    pub(crate) fn send(&mut self, frame: Vec<u8>) {
        if !frame.is_empty() {
            self.outbound.push_back(frame);
        }
    }

    /// Whether it has frames to send.
    pub(crate) fn sending(&self) -> bool {
        !self.outbound.is_empty()
    }

    /// The next beat to send, if there is one.
    pub(crate) fn output(&mut self) -> EthOut {
        let mut out = EthOut {
            rx_ready: true,
            ..EthOut::default()
        };
        if let Some(frame) = self.outbound.front() {
            let (n, data) = beat(frame, self.at);
            self.at += n;
            (out.tx_valid, out.tx_bytes, out.tx_data) = (true, n as u8, data);
            out.tx_last = self.at == frame.len();
            if out.tx_last {
                self.outbound.pop_front();
                self.at = 0;
            }
        }
        out
    }
}
