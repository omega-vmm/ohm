//! A chip as a model at transaction level (TLM): what it does, and in time
//! how long it takes, with no clock of its own.
//!
//! A `Model` is written before the chip's RTL, or beside it, and passes the
//! same tests. `Modeled` makes it a `Device`, for `TransactionBridge`. The
//! link is untimed as yet: what crosses it takes no time but the step it
//! is in, each a `STEP`.

use crate::Links;
use crate::bridge::{Bus, Device};
use crate::chip::{EthIn, EthOut};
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

/// How far time goes in each step: a cycle of a 250 MHz clock.
pub const STEP: Time = Time::ns(4);

/// A chip's model.
pub trait Model: std::fmt::Debug + Sized + 'static {
    /// The PFs on each link.
    const LINKS: Links;

    /// The model, with `plusargs` such as `+name=value`.
    fn new(plusargs: &[&str]) -> Self;

    /// Does what there is to do at `now` on the bus of each link, which may
    /// be in reset, and says when it has more to do if nothing else arrives,
    /// if it has. It may run sooner than that.
    fn run(&mut self, now: Time, links: &mut [Bus]) -> Option<Time>;
}

/// `Model` `M` as a `Device`, busy for as long as it has more to do.
#[derive(Debug)]
pub struct Modeled<M> {
    pub model: M,
    now: Time,
}

impl<M: Model> Device for Modeled<M> {
    const LINKS: Links = M::LINKS;

    fn new(_trace: Option<&Path>, plusargs: &[&str]) -> Self {
        Self {
            model: M::new(plusargs),
            now: Time::ZERO,
        }
    }

    fn cycle(&mut self, links: &mut [Bus], _eth: EthIn) -> EthOut {
        let next = self.model.run(self.now, links);
        for bus in links {
            bus.busy = next.is_some();
        }
        self.now = self.now + STEP;
        EthOut::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::axi::Op;
    use crate::bridge::{Access, Bar};

    /// Answers each access 20 ns after it takes it.
    #[derive(Debug)]
    struct Slow(Option<Time>);

    impl Model for Slow {
        const LINKS: Links = &[&[]];

        fn new(_plusargs: &[&str]) -> Self {
            Self(None)
        }

        fn run(&mut self, now: Time, links: &mut [Bus]) -> Option<Time> {
            if links[0].access().is_some() {
                self.0 = Some(now + Time::ns(20));
            }
            if self.0.is_some_and(|t| t <= now) {
                self.0 = None;
                links[0].respond(Ok(vec![1]));
            }
            self.0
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
            assert_eq!(links[0].take_result(), None, "step {step}");
        }
        device.cycle(&mut links, EthIn::default());
        assert!(!links[0].busy);
        assert_eq!(links[0].take_result(), Some(Ok(vec![1])));
    }
}
