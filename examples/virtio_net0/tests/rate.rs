//! How fast frames go, by a host as wide as the chip's bus (`ohm_test::wide`)
//! whose memory is some way off.

use ohm_test::function;
use ohm_test::rc::RootComplex;
use ohm_test::wide::{self, Link, On};
use pci_testing::{BAR0, pattern};
use pcie_link::tlp::Request;
use virtio_testing::driver::net::{HDR_LEN, Net, TXQ};
use virtio_net0::Top;
use virtio_net0::params::{CHAINS, QSIZE};

type Chip = RootComplex<On<Top>>;

/// The notification of queue `q`, to put on the link with others.
fn doorbell(net: &mut Net<Chip>, q: u16) -> Request {
    let at = BAR0 + net.d.notify_offset(q);
    let lane = at & 3;
    Request::mem_wr(at & !3, 0x3 << lane, u32::from(q) << (8 * lane))
}

/// The cycles a memory is off, and the clock's period in ps, of 1 GHz.
const LATENCY: u64 = 500;
const PERIOD: u64 = 1000;
const LINK: Link = Link::ideal(LATENCY * PERIOD);

/// A frame goes each way in the cycles 400 Gb/s has for one at 1 GHz, or, of
/// a chip of few chains, as often as those let it: each is under way for the
/// reads of its head, its descriptor and its frame, one after another, and
/// those it waits behind for room.
#[test]
fn frames_flow_each_way_at_once() {
    const LEN: usize = 1514;
    let pace = 31.max(6 * LATENCY / CHAINS);
    let mut net = Net::<Chip>::new(function());
    net.post(QSIZE as usize);
    let frames: Vec<_> = (0..QSIZE).map(|i| pattern(i, LEN)).collect();
    for f in &frames {
        let buf = net.d.data(&[&[0; HDR_LEN][..], f].concat(), 0);
        net.d.add(TXQ, &[buf]);
    }
    let kick = doorbell(&mut net, TXQ);
    let (sent, at) = wide::run(&mut net.d.dev, LINK, PERIOD, |rc| {
        rc.queue(&kick);
        let (mut sent, mut at) = (Vec::new(), Vec::new());
        let mut cycle = 0;
        let mut coming = frames.iter();
        while coming.len() > 0 || rc.busy() {
            if cycle % pace == 0
                && let Some(f) = coming.next()
            {
                rc.eth().push(f.clone());
            }
            rc.run_for(1);
            cycle += 1;
            let out = rc.eth().take();
            at.extend(out.iter().map(|_| cycle));
            sent.extend(out);
        }
        (sent, at)
    });
    assert_eq!(sent, frames);
    let got: Vec<_> = std::iter::from_fn(|| net.recv()).collect();
    assert_eq!(got.len(), frames.len(), "none lost, {pace} cycles apart");
    assert_eq!(got, frames);
    // Once they flow, as the first half has gone.
    let half = at.len() / 2;
    let took = at[at.len() - 1] - at[half - 1];
    let most = pace * half as u64;
    assert!(
        took <= most,
        "{half} frames sent in {took} cycles, not {most}"
    );
}

/// Frames of a beat, whose chains end one right after another, both ways at
/// once: none is lost, sent or received.
#[test]
fn short_frames_flow_each_way_at_once() {
    const LEN: usize = 60;
    let pace = 12.max(6 * LATENCY / CHAINS);
    let mut net = Net::<Chip>::new(function());
    net.post(QSIZE as usize);
    let frames: Vec<_> = (0..QSIZE).map(|i| pattern(i, LEN)).collect();
    for f in &frames {
        let buf = net.d.data(&[&[0; HDR_LEN][..], f].concat(), 0);
        net.d.add(TXQ, &[buf]);
    }
    let kick = doorbell(&mut net, TXQ);
    let sent = wide::run(&mut net.d.dev, LINK, PERIOD, |rc| {
        rc.queue(&kick);
        let mut sent = Vec::new();
        let mut cycle = 0;
        let mut coming = frames.iter();
        while coming.len() > 0 || rc.busy() {
            if cycle % pace == 0
                && let Some(f) = coming.next()
            {
                rc.eth().push(f.clone());
            }
            rc.run_for(1);
            cycle += 1;
            sent.extend(rc.eth().take());
        }
        sent
    });
    assert_eq!(sent, frames);
    let got: Vec<_> = std::iter::from_fn(|| net.recv()).collect();
    assert_eq!(got, frames);
}

/// A used ring is at any DW (virtio 1.4, 2.7), so its elements end and begin
/// at any of a beat's: the used elements of frames sent together are each
/// where they should be, wherever it is.
#[test]
fn a_used_ring_at_any_dw_has_its_elements() {
    let mut net = Net::<Chip>::new(function());
    for dw in 0..16 {
        net.d.reset();
        for q in 0..net.d.vqs.len() {
            net.d.vqs[q] = net.d.ring(net.d.vqs[q].size);
            net.d.vqs[q].used += 4 * dw;
        }
        net.d.start(net.d.features);
        let frames: Vec<_> = (0..40).map(|i| pattern(i, 60 + i as usize)).collect();
        let heads: Vec<_> = frames
            .iter()
            .map(|f| {
                let buf = net.d.data(&[&[0; HDR_LEN][..], f].concat(), 0);
                (u32::from(net.d.add(TXQ, &[buf])), 0)
            })
            .collect();
        let kick = doorbell(&mut net, TXQ);
        let sent = wide::run(&mut net.d.dev, LINK, PERIOD, |rc| {
            rc.queue(&kick);
            rc.run_for(1);
            while rc.busy() {
                rc.run_for(1);
            }
            rc.eth().take()
        });
        assert_eq!(sent, frames, "used ring at DW {dw}");
        let used: Vec<_> = std::iter::from_fn(|| net.d.take_used(TXQ)).collect();
        assert_eq!(used, heads, "used ring at DW {dw}");
    }
}
