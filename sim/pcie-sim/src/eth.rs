use crate::chip::{EthIn, EthOut};
use log::debug;
use std::collections::VecDeque;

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
        let n = (frame.len() - self.at).min(4);
        let mut dw = [0; 4];
        dw[..n].copy_from_slice(&frame[self.at..self.at + n]);
        EthIn {
            rx_valid: true,
            rx_last: self.at + n == frame.len(),
            rx_bytes: n as u8,
            rx_data: u32::from_le_bytes(dw),
        }
    }

    pub(crate) fn output(&mut self, input: &EthIn, out: &EthOut, clkreq: bool) {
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
            let n = usize::from(out.tx_bytes).min(4);
            self.partial.extend(&out.tx_data.to_le_bytes()[..n]);
            if out.tx_last {
                self.outbound.push(std::mem::take(&mut self.partial));
            }
        }
    }
}
