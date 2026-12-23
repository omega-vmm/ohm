//! A host as wide as a chip's own bus, to measure the chip by.
//!
//! A bridge is on a link of 64 bits a cycle, with 32 read requests
//! outstanding, and a chip meant for a wider one waits for it. `Wide` is a
//! device whose bursts on link 0, once `run` has given it the host's
//! memory, are answered from that itself, over a `Link`: as many as the chip
//! has under way, as fast as the link and its bus take them. All else still
//! goes by the bridge.
//!
//! A `Link` has its rate and latency in time and not in cycles, as a faster
//! clock makes no host faster. `run` is told the clock's period.

use crate::mem::Memory;
use crate::rc::RootComplex;
use ohm_sim::Links;
use ohm_sim::axi::{AxiError, Burst, Op, Response};
use ohm_sim::bridge::{AxiBridge, Bus, Device};
use ohm_sim::chip::{EthIn, EthOut};
use ohm_sim::endpoint::Simulated;
use ohm_sim::transaction::TransactionBridge;
use std::collections::VecDeque;
use std::path::Path;

#[derive(Debug)]
pub struct Wide<D> {
    device: D,
    host: Option<Host>,
    /// The device is busy, and not only its host.
    busy: bool,
}

/// The way to a host's memory. Times are in ps.
#[derive(Clone, Copy, Debug)]
pub struct Link {
    /// Bytes a microsecond, each way.
    pub rate: u64,
    /// From when a read's request is sent to its first data.
    pub latency: u64,
    /// The bytes of reads asked for that a device may have yet to take. A PCI
    /// Express endpoint has a buffer for all it asks for, as completions may
    /// not wait on the link: its hard IP's, of so many. Reads past it wait.
    pub buffer: u64,
    /// Has reads take from half of that to twice, by this, and so come in
    /// another order than they were made, but for those of one ID.
    pub jitter: Option<u64>,
}

impl Link {
    /// PCI Express 4.0 x16, to a server's memory.
    pub const GEN4_X16: Self = Self {
        rate: 31_500,
        latency: 500_000,
        buffer: 32 << 10,
        jitter: None,
    };
    /// A TLP's header, and what frames it, in bytes.
    const HEADER: u64 = 24;
    /// The most data in a TLP.
    const PAYLOAD: u64 = 256;
    /// The bytes of writes that wait for the link, before a device's must.
    const HELD: u64 = 4096;

    /// One of any rate, whose data is only `latency` away: what limits a chip
    /// on it is its own.
    pub const fn ideal(latency: u64) -> Self {
        Self {
            rate: u64::MAX,
            latency,
            buffer: u64::MAX,
            jitter: None,
        }
    }

    /// How long `data` bytes are on it, in as many TLPs as they need.
    const fn time(&self, data: u64) -> u64 {
        let more = data.saturating_sub(1) / Self::PAYLOAD;
        self.sent(data + (1 + more) * Self::HEADER)
    }

    /// How long `bytes` are, headers and all.
    const fn sent(&self, bytes: u64) -> u64 {
        bytes * 1_000_000 / self.rate
    }
}

/// A host's memory, and what is on the way to it and from it.
#[derive(Debug)]
struct Host {
    memory: Memory,
    link: Link,
    /// The clock's.
    period: u64,
    /// The bytes of a beat on the device's bus.
    beat: u64,
    now: u64,
    /// When the link will have sent all it has to the host, and from it.
    up: u64,
    down: u64,
    /// Reads that wait for room in the buffer.
    held: VecDeque<Burst>,
    /// Reads at the host, each with when its data is ready and its bytes.
    asked: Vec<(u64, u64, Response)>,
    /// Reads on their way back, each with when the device has the first beat,
    /// and its bytes.
    coming: VecDeque<(u64, u64, Response)>,
    /// Writes on their way, each with when it is sent.
    writes: VecDeque<(u64, Response)>,
    random: u64,
}

impl Host {
    fn new(memory: Memory, link: Link, period: u64, width: usize) -> Self {
        Self {
            memory,
            link,
            period,
            beat: 4 * width as u64,
            now: 0,
            up: 0,
            down: 0,
            held: VecDeque::new(),
            asked: Vec::new(),
            coming: VecDeque::new(),
            writes: VecDeque::new(),
            random: link.jitter.unwrap_or(0) | 1,
        }
    }

    /// A cycle: takes the bursts on `bus`, and answers those that are due.
    fn serve(&mut self, bus: &mut Bus) {
        self.now += self.period;
        while let Some(burst) = bus.take_burst() {
            if burst.op.is_write() {
                self.take(burst);
            } else {
                self.held.push_back(burst);
            }
        }
        self.ask(bus.unread);
        self.send();
        while let Some((_, response)) = self.writes.pop_front_if(|w| w.0 <= self.now) {
            bus.complete(response);
        }
        while let Some((_, _, response)) = self.coming.pop_front_if(|r| r.0 <= self.now) {
            bus.complete(response);
        }
        bus.hold_writes = self.up > self.now + self.link.sent(Link::HELD);
        bus.busy |= self.busy();
    }

    fn busy(&self) -> bool {
        !(self.held.is_empty()
            && self.asked.is_empty()
            && self.coming.is_empty()
            && self.writes.is_empty())
    }

    /// Makes the reads that the buffer has room for, `unread` bytes in it, or
    /// one, if it is empty.
    fn ask(&mut self, unread: u64) {
        let asked: u64 = self.asked.iter().map(|a| a.1).sum();
        let coming: u64 = self.coming.iter().map(|c| c.1).sum();
        let mut full = unread + asked + coming;
        while let Some(burst) = self.held.pop_front_if(|b| match b.op {
            Op::Read(dws) => full == 0 || full + 4 * dws as u64 <= self.link.buffer,
            Op::Write { .. } => true,
        }) {
            if let Op::Read(dws) = burst.op {
                full += 4 * dws as u64;
            }
            self.take(burst);
        }
    }

    /// The cycles of `serve` before the next that does something, if no
    /// burst comes.
    fn wait(&self) -> u64 {
        let asked = self.asked.iter().map(|a| a.0);
        let coming = self.coming.front().map(|r| r.0);
        let writes = self.writes.front().map(|w| w.0);
        // When the device may write again, if it is held.
        let held = self.up.saturating_sub(self.link.sent(Link::HELD));
        let next = (asked.chain(coming).chain(writes))
            .chain((held > self.now).then_some(held))
            .min();
        next.map_or(u64::MAX, |at| {
            let cycles = at.saturating_sub(self.now).div_ceil(self.period);
            cycles.saturating_sub(1)
        })
    }

    /// Puts `burst` on the link, and does it.
    fn take(&mut self, burst: Burst) {
        let start = self.up.max(self.now);
        let (id, write) = (burst.id, burst.op.is_write());
        let respond = |result: Result<_, _>| Response {
            id,
            write,
            result: result.map_err(|_| AxiError::Slave),
        };
        match burst.op {
            Op::Read(dws) => {
                self.up = start + self.link.time(0);
                let mut ready = self.up + self.latency();
                for (at, _, before) in &self.asked {
                    if before.id == id {
                        ready = ready.max(*at);
                    }
                }
                let mut bytes = vec![0; 4 * dws];
                let read = self.memory.read(burst.addr, &mut bytes).map(|()| {
                    let dw = |b: &[u8]| u32::from_le_bytes(b.try_into().unwrap());
                    bytes.chunks(4).map(dw).collect()
                });
                self.asked.push((ready, 4 * dws as u64, respond(read)));
            }
            Op::Write { data, strb } => {
                self.up = start + self.link.time(4 * data.len() as u64);
                let mut bytes = data.iter().zip(strb).enumerate().flat_map(|(i, (d, s))| {
                    let at = burst.addr + 4 * i as u64;
                    (0..4_u64)
                        .zip(d.to_le_bytes())
                        .filter(move |(b, _)| s >> b & 1 != 0)
                        .map(move |(b, byte)| (at + b, byte))
                });
                let done = bytes
                    .try_for_each(|(at, b)| self.memory.write(at, &[b]))
                    .map(|()| Vec::new());
                self.writes.push_back((self.up, respond(done)));
            }
        }
    }

    /// Puts the reads whose data is ready on the link back.
    fn send(&mut self) {
        let mut ready: Vec<_> = self.asked.extract_if(.., |a| a.0 <= self.now).collect();
        // Of the same time, in the order they were made.
        ready.sort_by_key(|a| a.0);
        for (at, bytes, response) in ready {
            let first = self.down.max(at);
            self.down = first + self.link.time(bytes);
            // A beat each cycle from when it has the first, so that the last
            // is not before the link has brought it.
            let beats = bytes.div_ceil(self.beat) * self.period;
            let from = first.max(self.down.saturating_sub(beats));
            self.coming.push_back((from, bytes, response));
        }
    }

    const fn latency(&mut self) -> u64 {
        if self.link.jitter.is_none() {
            return self.link.latency;
        }
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        self.link.latency * (512 + self.random % 1536) / 1024
    }
}

impl<D: Device> Device for Wide<D> {
    const LINKS: Links = D::LINKS;
    const ETH: bool = D::ETH;

    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self {
        Self {
            device: D::new(trace, plusargs),
            host: None,
            busy: false,
        }
    }

    fn cycle(&mut self, links: &mut [Bus], eth: EthIn) -> EthOut {
        let out = self.device.cycle(links, eth);
        self.busy = links.iter().any(|bus| bus.busy);
        if let Some(host) = &mut self.host {
            host.serve(&mut links[0]);
        }
        out
    }

    fn width(&self) -> usize {
        self.device.width()
    }

    fn wait(&self) -> u64 {
        let device = if self.busy {
            self.device.wait()
        } else {
            u64::MAX
        };
        device.min(self.host.as_ref().map_or(u64::MAX, Host::wait))
    }

    fn skip(&mut self, cycles: u64) {
        self.device.skip(cycles);
        if let Some(host) = &mut self.host {
            host.now += cycles * host.period;
        }
    }

    fn flush_trace(&mut self) {
        self.device.flush_trace();
    }
}

/// A chip on a bridge in Rust, and the device it has there.
pub trait Bridged: Simulated {
    type Device: Device;
    /// Its bridge, with another device.
    type With<D: Device>: Bridged<Device = D>;

    fn device(&mut self) -> &mut Self::Device;
}

impl<D: Device> Bridged for AxiBridge<D> {
    type Device = D;
    type With<E: Device> = AxiBridge<E>;

    fn device(&mut self) -> &mut D {
        &mut self.device
    }
}

impl<D: Device> Bridged for TransactionBridge<D> {
    type Device = D;
    type With<E: Device> = TransactionBridge<E>;

    fn device(&mut self) -> &mut D {
        &mut self.device
    }
}

/// Chip `C` with its device in a `Wide`.
pub type On<C> = <C as Bridged>::With<Wide<<C as Bridged>::Device>>;

/// Has the host at link 0 answer the device itself, over `link`, during
/// `run`, which has the memory of that link no other way. A cycle is
/// `period` ps.
pub fn run<C, D, T, F>(rc: &mut RootComplex<C>, link: Link, period: u64, run: F) -> T
where
    C: Bridged<Device = Wide<D>>,
    D: Device,
    F: FnOnce(&mut RootComplex<C>) -> T,
{
    let memory = std::mem::take(&mut rc.upstream().memory);
    let wide = rc.chip().device();
    wide.host = Some(Host::new(memory, link, period, wide.device.width()));
    let out = run(rc);
    let host = rc.chip().device().host.take().unwrap();
    assert!(!host.busy(), "the device still has bursts under way");
    rc.upstream().memory = host.memory;
    out
}

#[cfg(test)]
mod tests {
    use super::{Host, Link};
    use crate::mem::Memory;
    use ohm_sim::axi::{Burst, Op};

    fn host(link: Link, width: usize) -> Host {
        Host::new(Memory::default(), link, 1000, width)
    }

    fn read(host: &mut Host, id: u16, bytes: usize) {
        host.take(Burst {
            id,
            user: 0,
            addr: 0,
            op: Op::Read(bytes / 4),
        });
    }

    /// When the device has the first beat of each read, in the order they come.
    fn come(host: &mut Host) -> Vec<(u64, u16)> {
        host.now = 1 << 40;
        host.send();
        host.coming.iter().map(|(at, _, r)| (*at, r.id)).collect()
    }

    #[test]
    fn a_link_carries_no_more_than_its_rate() {
        let mut host = host(Link::GEN4_X16, 16);
        for id in 0..100 {
            read(&mut host, id, 4096);
        }
        let end = come(&mut host).last().unwrap().0 + 64_000;
        let floor = Link::GEN4_X16.sent(100 * 4096);
        assert!((floor..floor * 6 / 5 + 600_000).contains(&end));
    }

    #[test]
    fn an_ideal_link_is_its_latency_alone() {
        let mut host = host(Link::ideal(5000), 16);
        for id in 0..3 {
            read(&mut host, id, 4096);
        }
        assert_eq!(come(&mut host), [(5000, 0), (5000, 1), (5000, 2)]);
    }

    /// Of a bus slower than the link, and of one faster, which waits for it.
    #[test]
    fn a_beat_is_not_before_the_link_has_brought_it() {
        let link = Link::GEN4_X16;
        let ready = link.time(0) + link.latency;
        for (width, wait) in [(4, 0), (16, link.time(4096) - 64_000)] {
            let mut host = host(link, width);
            read(&mut host, 0, 4096);
            assert_eq!(come(&mut host), [(ready + wait, 0)]);
        }
    }

    #[test]
    fn reads_wait_for_room_in_the_buffer() {
        let link = Link {
            buffer: 8192,
            ..Link::GEN4_X16
        };
        let mut host = host(link, 16);
        for id in 0..4 {
            host.held.push_back(Burst {
                id,
                user: 0,
                addr: 0,
                op: Op::Read(1024),
            });
        }
        host.ask(4096);
        assert_eq!((host.asked.len(), host.held.len()), (1, 3));
        host.ask(0);
        assert_eq!((host.asked.len(), host.held.len()), (2, 2));
    }

    #[test]
    fn jitter_keeps_the_order_of_an_id() {
        let mut host = host(
            Link {
                jitter: Some(7),
                ..Link::GEN4_X16
            },
            16,
        );
        // The size tells one from another of its ID.
        for i in 1..=64 {
            read(&mut host, u16::from(i % 2 == 1), 64 * i);
        }
        host.now = 1 << 40;
        let mut asked: Vec<_> = host.asked.iter().map(|a| (a.0, a.2.id, a.1)).collect();
        asked.sort_by_key(|a| a.0);
        for id in 0..2 {
            assert!(asked.iter().filter(|a| a.1 == id).is_sorted_by_key(|a| a.2));
        }
        assert!(!asked.iter().is_sorted_by_key(|a| a.2));
    }
}
