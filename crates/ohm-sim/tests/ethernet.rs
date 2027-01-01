//! A model's Ethernet port: whole frames, which take their time on the wire.

use ohm_sim::Links;
use ohm_sim::bridge::{AxiBridge, Bus, Device as _};
use ohm_sim::endpoint::Simulated;
use ohm_sim::model::{CYCLE, Events, Model, Modeled, Time};
use ohm_sim::transaction::TransactionBridge;
use ohm_test::App;
use pci_testing::pattern;
use std::collections::VecDeque;

const DELAY: Time = Time::us(1);

/// Sends each frame back, backwards, `DELAY` after it has it.
#[derive(Debug, Default)]
struct Echo {
    events: Events<Vec<u8>>,
    out: VecDeque<Vec<u8>>,
}

impl Model for Echo {
    const LINKS: Links = App::LINKS;
    const ETH: bool = true;

    fn new(_plusargs: &[&str]) -> Self {
        Self::default()
    }

    fn run(&mut self, now: Time, links: &mut [Bus]) -> Option<Time> {
        if links[0].in_reset() {
            *self = Self::default();
        }
        while let Some(frame) = self.events.take(now) {
            self.out.push_back(frame);
        }
        self.events.next()
    }

    fn receive(&mut self, now: Time, mut frame: Vec<u8>) {
        frame.reverse();
        self.events.at(now + DELAY, frame);
    }

    fn transmit(&mut self) -> Option<Vec<u8>> {
        self.out.pop_front()
    }
}

fn backwards(frame: &[u8]) -> Vec<u8> {
    frame.iter().rev().copied().collect()
}

fn frames_cross<C: Simulated>() {
    let mut rc = ohm_test::endpoint::<C>();
    for len in [1, 3, 14, 63, 64, 65, 128, 1514, 9000] {
        let frame = pattern(len as u64, len);
        let start = rc.time();
        rc.eth().push(frame.clone());
        rc.run();
        assert_eq!(rc.eth().take(), [backwards(&frame)], "{len} bytes");
        // Its beats in, the delay from the last, and its beats out from then.
        let beats = 2 * len.div_ceil(64) as u64 - 1;
        let took = rc.time() - start;
        assert_eq!(took, DELAY + Time::ps(beats * CYCLE.as_ps()), "{len} bytes");
    }

    let frames: Vec<_> = (0..20).map(|i| pattern(i, 60 + 97 * i as usize)).collect();
    for frame in &frames {
        rc.eth().push(frame.clone());
    }
    rc.run();
    let want: Vec<_> = frames.iter().map(|f| backwards(f)).collect();
    assert_eq!(rc.eth().take(), want, "many at once, in order");
}

#[test]
fn a_model_has_whole_frames_in_the_time_they_take() {
    frames_cross::<TransactionBridge<Modeled<Echo>>>();
    frames_cross::<AxiBridge<Modeled<Echo>>>();
}

/// Cuts a frame off after any of its beats, in and out.
#[test]
fn a_reset_leaves_no_part_of_a_frame() {
    let (frame, next) = (pattern(1, 640), pattern(2, 200));
    let mut came = 0;
    for at in (1..12).chain(255..275) {
        let mut rc = ohm_test::endpoint::<TransactionBridge<Modeled<Echo>>>();
        rc.eth().push(frame.clone());
        rc.run_for(at);
        rc.reset();
        rc.run();
        rc.eth().push(next.clone());
        rc.run();
        let got = rc.eth().take();
        let (last, first) = got.split_last().unwrap();
        assert_eq!(*last, backwards(&next), "reset at {at}");
        // One still on its way in starts again after the reset, whole.
        assert!(first.len() <= 1, "reset at {at}");
        assert!(
            first.iter().all(|f| *f == backwards(&frame)),
            "reset at {at}"
        );
        came += first.len();
    }
    assert!(came > 0, "none came whole");
}
