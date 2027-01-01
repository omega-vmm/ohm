//! A chip as a model at transaction level (TLM): what it does, and in time
//! how long it takes, with no clock of its own.
//!
//! A `Model` is written before the chip's RTL, or beside it, and passes the
//! same tests. `Modeled` makes it a `Device`, for `TransactionBridge`, on
//! which what crosses a link takes the time it does on `AxiBridge`. A model
//! that answers at once is untimed; one that answers when its `Events` come
//! due is loosely timed.
//!
//! One with an Ethernet port has whole frames on it, each once its last byte
//! is in. On the wire a frame takes the time it does for RTL, `ETH_BEAT` bytes
//! a cycle.

use crate::Links;
use crate::bridge::{Bus, Device};
use crate::chip::{EthIn, EthOut};
use crate::eth::Port;
use std::collections::BTreeMap;
use std::ops::{Add, Sub};
use std::path::Path;

/// A time from the start of the simulation, or between two, to the
/// picosecond.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Time(u64);

impl Time {
    pub const ZERO: Self = Self(0);

    pub const fn ps(ps: u64) -> Self {
        Self(ps)
    }

    pub const fn ns(ns: u64) -> Self {
        Self(ns * 1000)
    }

    pub const fn us(us: u64) -> Self {
        Self::ns(us * 1000)
    }

    pub const fn as_ps(self) -> u64 {
        self.0
    }
}

impl Add for Time {
    type Output = Self;

    fn add(self, rhs: Self) -> Self {
        Self(self.0 + rhs.0)
    }
}

impl Sub for Time {
    type Output = Self;

    fn sub(self, rhs: Self) -> Self {
        Self(self.0 - rhs.0)
    }
}

/// A cycle of the links' user clock, at 250 MHz: the resolution of the times
/// a model runs at.
pub const CYCLE: Time = Time::ns(4);

/// What a model is to do, each at its time, those of one time in turn.
#[derive(Debug)]
pub struct Events<T> {
    events: BTreeMap<(Time, u64), T>,
    count: u64,
}

impl<T> Default for Events<T> {
    fn default() -> Self {
        Self {
            events: BTreeMap::new(),
            count: 0,
        }
    }
}

impl<T> Events<T> {
    pub fn at(&mut self, time: Time, event: T) {
        self.events.insert((time, self.count), event);
        self.count += 1;
    }

    /// Takes the first event due by `now`.
    pub fn take(&mut self, now: Time) -> Option<T> {
        let first = self.events.first_entry()?;
        (first.key().0 <= now).then(|| first.remove())
    }

    /// The time of the first, which `Model::run` returns.
    pub fn next(&self) -> Option<Time> {
        self.events.first_key_value().map(|(&(time, _), _)| time)
    }
}

/// A chip's model.
pub trait Model: std::fmt::Debug + Sized + 'static {
    /// The PFs on each link.
    const LINKS: Links;

    /// It has an Ethernet port, as its `[chip]` says.
    const ETH: bool = false;

    /// The model, with `plusargs` such as `+name=value`.
    fn new(plusargs: &[&str]) -> Self;

    /// Does what there is to do at `now` on the bus of each link, which may
    /// be in reset, and says when it has more to do if nothing else arrives,
    /// if it has. It may run sooner than that. It need not say so to wait for
    /// a burst's response.
    fn run(&mut self, now: Time, links: &mut [Bus]) -> Option<Time>;

    /// Takes a frame from the Ethernet port, before `run` at the same time.
    /// None comes while every link is in reset.
    fn receive(&mut self, _now: Time, _frame: Vec<u8>) {}

    /// The next frame to send on the Ethernet port, asked for after `run`
    /// until there is none. It goes once those before it have.
    fn transmit(&mut self) -> Option<Vec<u8>> {
        None
    }
}

/// `Model` `M` as a `Device`, busy for as long as it has more to do.
#[derive(Debug)]
pub struct Modeled<M> {
    pub model: M,
    now: Time,
    next: Option<Time>,
    eth: Port,
}

impl<M: Model> Device for Modeled<M> {
    const LINKS: Links = M::LINKS;
    const ETH: bool = M::ETH;

    fn new(_trace: Option<&Path>, plusargs: &[&str]) -> Self {
        Self {
            model: M::new(plusargs),
            now: Time::ZERO,
            next: None,
            eth: Port::default(),
        }
    }

    fn cycle(&mut self, links: &mut [Bus], eth: EthIn) -> EthOut {
        // The chip's own reset cuts off the frames on the wire.
        let up = M::ETH && !links.iter().all(Bus::in_reset);
        if !up {
            self.eth = Port::default();
        } else if let Some(frame) = self.eth.receive(&eth) {
            self.model.receive(self.now, frame);
        }
        self.next = self.model.run(self.now, links);
        let mut out = EthOut::default();
        if up {
            while let Some(frame) = self.model.transmit() {
                self.eth.send(frame);
            }
            out = self.eth.output();
            if self.eth.sending() {
                self.next = Some(self.now);
            }
        }
        for bus in links {
            bus.busy = self.next.is_some();
        }
        self.now = self.now + CYCLE;
        out
    }

    fn wait(&self) -> u64 {
        self.next.map_or(u64::MAX, |next| {
            let left = next.as_ps().saturating_sub(self.now.as_ps());
            left.div_ceil(CYCLE.as_ps())
        })
    }

    fn skip(&mut self, cycles: u64) {
        self.now = self.now + Time::ps(cycles * CYCLE.as_ps());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::axi::Op;
    use crate::bridge::{Access, Bar};

    /// Answers each access 20 ns after it takes it.
    #[derive(Debug)]
    struct Slow(Events<()>);

    impl Model for Slow {
        const LINKS: Links = &[&[]];

        fn new(_plusargs: &[&str]) -> Self {
            Self(Events::default())
        }

        fn run(&mut self, now: Time, links: &mut [Bus]) -> Option<Time> {
            while links[0].access().is_some() {
                self.0.at(now + Time::ns(20), ());
            }
            while self.0.take(now).is_some() {
                links[0].respond(Ok(vec![1]));
            }
            self.0.next()
        }
    }

    #[test]
    fn a_model_is_busy_until_the_time_it_gives() {
        let mut device = Modeled::<Slow>::new(None, &[]);
        let mut links = [Bus::default()];
        device.cycle(&mut links, EthIn::default());
        assert!(!links[0].busy);
        links[0].offer(Access {
            bar: Bar::Bar0,
            func: 0,
            offset: 0,
            op: Op::Read(1),
        });
        for step in 0..5 {
            device.cycle(&mut links, EthIn::default());
            assert!(links[0].busy, "step {step}");
            assert_eq!(device.wait(), 4 - step, "step {step}");
            assert_eq!(links[0].take_result(), None, "step {step}");
        }
        device.cycle(&mut links, EthIn::default());
        assert!(!links[0].busy);
        assert_eq!(links[0].take_result(), Some(Ok(vec![1])));
    }
}
