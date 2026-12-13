use pcie_bridge::testing::pattern;
use std::collections::HashMap;
use virtio_bindings::virtio_config::VIRTIO_F_VERSION_1;
use virtio_bindings::virtio_net::virtio_net_hdr_v1;
use virtio_bindings::virtio_ring::VRING_AVAIL_F_NO_INTERRUPT;
use virtio_net0::VirtioNet0Top;
use virtio_pci::conformance::Virtio;
use virtio_pci::*;

const QSIZE: u16 = 128;
const RXQ: u16 = 0;
const TXQ: u16 = 1;

const HDR_LEN: usize = size_of::<virtio_net_hdr_v1>();
const FEATURES: u64 = 1 << VIRTIO_F_VERSION_1;
/// A receive buffer as Linux posts them without mergeable buffers.
const RX_BUF: usize = HDR_LEN + 1518;
const FRAME_MAX: usize = 1514;

const VIRTIO: Virtio<VirtioNet0Top> = Virtio {
    features: FEATURES,
    queues: 2,
    qsize: QSIZE,
    nop_queue: TXQ,
    nop: |d| {
        let b = [&[0; HDR_LEN][..], &[0xff; 60]].concat();
        (vec![d.data(&b, 0)], 0)
    },
};

virtio_pci::virtio_conformance!(VIRTIO);

fn frame(seed: u64, len: usize) -> Vec<u8> {
    pattern(seed, len)
}

struct Net {
    d: Driver<VirtioNet0Top>,
    rx: HashMap<u16, Vec<Buf>>,
}

impl Net {
    fn new() -> Net {
        Net {
            d: Driver::ready(FEATURES),
            rx: HashMap::new(),
        }
    }

    fn post_chain(&mut self, bufs: Vec<Buf>) {
        let head = self.d.add(RXQ, &bufs);
        self.rx.insert(head, bufs);
        self.d.kick(RXQ);
    }

    fn post(&mut self, n: usize) {
        for _ in 0..n {
            let buf = self.d.buffer(RX_BUF, true);
            self.post_chain(vec![buf]);
        }
    }

    /// The frames that come out on the wire.
    fn send(&mut self, frame: &[u8]) -> Vec<Vec<u8>> {
        let b = [&[0; HDR_LEN][..], frame].concat();
        let buf = self.d.data(&b, 2);
        assert_eq!(self.d.run(TXQ, &[buf]), 0);
        self.d.rc.link.take()
    }

    fn arrive(&mut self, frame: &[u8]) {
        self.d.rc.link.push(frame.to_vec());
        self.d.rc.run();
    }

    fn recv(&mut self) -> Option<Vec<u8>> {
        let (id, len) = self.d.take_used(RXQ)?;
        let bufs = self.rx.remove(&(id as u16)).expect("a posted chain");
        let mut b: Vec<u8> = bufs
            .iter()
            .flat_map(|buf| self.d.mem(buf.addr, buf.len as usize))
            .collect();
        b.truncate(len as usize);
        assert!(b.len() >= HDR_LEN, "used length {len}");
        let num_buffers_1 = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0];
        assert_eq!(b[..HDR_LEN], num_buffers_1);
        Some(b.split_off(HDR_LEN))
    }
}

const SIZES: [usize; 8] = [14, 15, 16, 17, 60, 61, 1000, FRAME_MAX];

#[test]
fn device_configuration_is_zero() {
    let mut d = Driver::<VirtioNet0Top>::new(FEATURES);
    assert_eq!(d.device_cfg(0, 8), 0);
}

#[test]
fn frames_go_out() {
    let mut n = Net::new();
    for (i, len) in SIZES.into_iter().enumerate() {
        let f = frame(i as u64, len);
        assert_eq!(n.send(&f), [f], "{len} bytes");
    }
}

#[test]
fn frames_come_in() {
    let mut n = Net::new();
    for (i, len) in SIZES.into_iter().enumerate() {
        let f = frame(i as u64, len);
        n.post(1);
        n.arrive(&f);
        assert_eq!(n.recv(), Some(f), "{len} bytes");
    }
}

#[test]
fn one_notification_sends_every_frame_in_order() {
    let mut n = Net::new();
    let frames: Vec<Vec<u8>> = (0..5).map(|i| frame(i, 60 + i as usize)).collect();
    for f in &frames {
        let b = [&[0; HDR_LEN][..], f].concat();
        let buf = n.d.data(&b, 0);
        n.d.add(TXQ, &[buf]);
    }
    n.d.kick(TXQ);
    assert_eq!(n.d.rc.link.take(), frames);
}

#[test]
fn runts_and_giants_are_dropped() {
    let mut n = Net::new();
    for len in [0, 13, FRAME_MAX + 1] {
        assert_eq!(
            n.send(&frame(1, len)),
            [] as [Vec<u8>; 0],
            "{len} bytes out"
        );
    }
    n.post(1);
    for len in [13, FRAME_MAX + 1, 4000] {
        n.arrive(&frame(2, len));
        assert_eq!(n.recv(), None, "{len} bytes in");
    }
    let f = frame(3, 64);
    n.arrive(&f);
    assert_eq!(n.recv(), Some(f));
}

#[test]
fn frames_may_span_descriptors_at_any_byte() {
    let mut n = Net::new();
    let f = frame(4, 300);
    let hdr = n.d.data(&[0; HDR_LEN], 3);
    let pieces = [
        n.d.data(&f[..5], 1),
        n.d.data(&f[5..40], 2),
        n.d.data(&f[40..], 3),
    ];
    assert_eq!(n.d.run(TXQ, &[hdr, pieces[0], pieces[1], pieces[2]]), 0);
    assert_eq!(n.d.rc.link.take(), std::slice::from_ref(&f));

    let into = n.d.alloc(RX_BUF as u64 + 8, 4) + 1;
    let rx = [(0, 7), (7, 30), (37, RX_BUF - 37)].map(|(at, len)| Buf {
        addr: into + at,
        len: len as u32,
        write: true,
    });
    n.post_chain(rx.to_vec());
    n.arrive(&f);
    assert_eq!(n.recv(), Some(f));
}

#[test]
fn a_frame_waits_for_a_receive_buffer_and_the_next_is_dropped() {
    let mut n = Net::new();
    let (first, second) = (frame(5, 100), frame(6, 100));
    n.arrive(&first);
    n.arrive(&second);
    n.post(2);
    assert_eq!(n.recv(), Some(first));
    assert_eq!(n.recv(), None);
}

#[test]
fn a_short_receive_buffer_drops_the_frame() {
    let mut n = Net::new();
    let f = frame(7, 100);
    let short = n.d.buffer(HDR_LEN + f.len() - 1, true);
    n.post_chain(vec![short]);
    n.arrive(&f);
    assert_eq!(n.d.take_used(RXQ), Some((0, 0)), "returned empty");
    n.rx.clear();
    n.post(1);
    assert_eq!(n.recv(), None, "the frame is gone");
    n.arrive(&f);
    assert_eq!(n.recv(), Some(f));
}

#[test]
fn receive_interrupts_follow_the_flags_at_completion() {
    let mut n = Net::new();
    let vector = u32::from(RXQ) + 1;
    n.d.set_avail_flags(RXQ, VRING_AVAIL_F_NO_INTERRUPT);
    n.post(2);
    n.arrive(&frame(8, 60));
    assert!(n.recv().is_some());
    assert_eq!(n.d.rc.take_msis(), [0u32; 0]);

    n.d.set_avail_flags(RXQ, 0);
    n.arrive(&frame(9, 60));
    assert!(n.recv().is_some());
    assert_eq!(n.d.rc.take_msis(), [vector]);
}

#[test]
fn two_devices_on_one_wire() {
    let (mut a, mut b) = (Net::new(), Net::new());
    b.post(1);
    a.post(1);
    let f = frame(10, 98);
    for out in a.send(&f) {
        b.arrive(&out);
    }
    assert_eq!(b.recv(), Some(f.clone()));
    for out in b.send(&f) {
        a.arrive(&out);
    }
    assert_eq!(a.recv(), Some(f));
}
