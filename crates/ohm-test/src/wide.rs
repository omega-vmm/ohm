//! A host as wide as a chip's own bus, to measure the chip by.
//!
//! `AxiBridge` is on a link of 64 bits a cycle, with 32 read requests
//! outstanding, and a chip meant for a wider one waits for it. `Wide` is a
//! device whose bursts on link 0, once `run` has given it the host's
//! memory, are answered from that itself, reads a latency after they are
//! made: as many as the chip has under way, as fast as its bus takes them.
//! All else still goes by the bridge.

use crate::mem::Memory;
use crate::rc::RootComplex;
use ohm_sim::Links;
use ohm_sim::axi::{AxiError, Op, Response};
use ohm_sim::bridge::{AxiBridge, Bus, Device};
use ohm_sim::chip::{EthIn, EthOut};
use std::collections::VecDeque;
use std::path::Path;

#[derive(Debug)]
pub struct Wide<D> {
    device: D,
    host: Option<Host>,
}

#[derive(Debug)]
struct Host {
    memory: Memory,
    latency: u64,
    cycle: u64,
    /// The reads' responses to come, each with its cycle.
    reads: VecDeque<(u64, Response)>,
}

impl Host {
    fn serve(&mut self, bus: &mut Bus) {
        self.cycle += 1;
        while let Some(burst) = bus.take_burst() {
            let write = burst.op.is_write();
            let result = match burst.op {
                Op::Read(dws) => {
                    let mut bytes = vec![0; 4 * dws];
                    self.memory.read(burst.addr, &mut bytes).map(|()| {
                        let dw = |b: &[u8]| u32::from_le_bytes(b.try_into().unwrap());
                        bytes.chunks(4).map(dw).collect()
                    })
                }
                Op::Write { data, strb } => {
                    let mut bytes = data.iter().zip(strb).enumerate().flat_map(|(i, (d, s))| {
                        let at = burst.addr + 4 * i as u64;
                        (0..4_u64)
                            .zip(d.to_le_bytes())
                            .filter(move |(b, _)| s >> b & 1 != 0)
                            .map(move |(b, byte)| (at + b, byte))
                    });
                    bytes
                        .try_for_each(|(at, b)| self.memory.write(at, &[b]))
                        .map(|()| Vec::new())
                }
            };
            let response = Response {
                id: burst.id,
                write,
                result: result.map_err(|_| AxiError::Slave),
            };
            if write {
                bus.complete(response);
            } else {
                self.reads.push_back((self.cycle + self.latency, response));
            }
        }
        while let Some((_, response)) = self.reads.pop_front_if(|r| r.0 <= self.cycle) {
            bus.complete(response);
        }
        bus.busy |= !self.reads.is_empty();
    }
}

impl<D: Device> Device for Wide<D> {
    const LINKS: Links = D::LINKS;
    const ETH: bool = D::ETH;

    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self {
        Self {
            device: D::new(trace, plusargs),
            host: None,
        }
    }

    fn cycle(&mut self, links: &mut [Bus], eth: EthIn) -> EthOut {
        let out = self.device.cycle(links, eth);
        if let Some(host) = &mut self.host {
            host.serve(&mut links[0]);
        }
        out
    }

    fn flush_trace(&mut self) {
        self.device.flush_trace();
    }
}

/// A chip on `AxiBridge`, and the device it has there.
pub trait Bridged {
    type Device: Device;
}

impl<D: Device> Bridged for AxiBridge<D> {
    type Device = D;
}

/// Chip `C` with its device in a `Wide`.
pub type On<C> = AxiBridge<Wide<<C as Bridged>::Device>>;

/// Has the host at link 0 answer the device itself, reads after `latency`
/// cycles, during `run`, which has the memory of that link no other way.
pub fn run<D: Device, T, F>(rc: &mut RootComplex<AxiBridge<Wide<D>>>, latency: u64, run: F) -> T
where
    F: FnOnce(&mut RootComplex<AxiBridge<Wide<D>>>) -> T,
{
    let memory = std::mem::take(&mut rc.upstream().memory);
    rc.chip().device.host = Some(Host {
        memory,
        latency,
        cycle: 0,
        reads: VecDeque::new(),
    });
    let out = run(rc);
    let host = rc.chip().device.host.take().unwrap();
    assert!(host.reads.is_empty(), "the device still reads");
    rc.upstream().memory = host.memory;
    out
}
