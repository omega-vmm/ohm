use ohm_test::function;
use ohm_test::rc::RootComplex;
use pci_testing::pattern;
use virtio_bindings::virtio_ids::VIRTIO_ID_NET;
use virtio_testing::driver::net::{FRAME_MAX, HDR_LEN, Net, RXQ, TXQ};
use virtio_testing::suite::net::{self, FEATURES};
use virtio_testing::{Driver, Virtio};
use virtio_net0::Top;
use virtio_net0::params::{QSIZE, RX_FRAMES};

type Chip = RootComplex<Top>;

const VIRTIO: Virtio<Chip> = Virtio {
    new: function,
    id: VIRTIO_ID_NET as u16,
    features: FEATURES,
    sizes: &[QSIZE as u16; 2],
    nop_queue: TXQ,
    nop: net::nop,
    drain: |rc| drop(rc.eth().take()),
};

virtio_testing::virtio_conformance!(VIRTIO);
virtio_testing::virtio_net_tests!(function::<Top>);

fn net() -> Net<Chip> {
    Net::new(function())
}

#[test]
fn device_configuration_is_zero() {
    let mut d = Driver::new(function::<Top>());
    assert_eq!(d.device_cfg(0, 8), 0);
}

#[test]
fn runts_and_giants_are_dropped() {
    let mut n = net();
    for len in [0, 13, FRAME_MAX + 1] {
        assert!(n.send(&pattern(1, len)).is_empty(), "{len} bytes out");
    }
    n.post(1);
    for len in [13, FRAME_MAX + 1, 4000] {
        n.arrive(&pattern(2, len));
        assert_eq!(n.recv(), None, "{len} bytes in");
    }
    let f = pattern(3, 64);
    n.arrive(&f);
    assert_eq!(n.recv(), Some(f));
}

#[test]
fn frames_wait_for_receive_buffers_and_those_past_its_room_are_dropped() {
    let mut n = net();
    let frames: Vec<_> = (0..=RX_FRAMES).map(|i| pattern(i, 100)).collect();
    for f in &frames {
        n.arrive(f);
    }
    n.post(frames.len());
    for f in &frames[..usize::try_from(RX_FRAMES).unwrap()] {
        assert_eq!(n.recv().as_ref(), Some(f));
    }
    assert_eq!(n.recv(), None);
}

#[test]
fn a_short_receive_buffer_drops_the_frame() {
    let mut n = net();
    let f = pattern(7, 100);
    let short = n.d.buffer(HDR_LEN + f.len() - 1, true);
    n.post_chain(vec![short]);
    n.arrive(&f);
    assert_eq!(n.d.take_used(RXQ), Some((0, 0)), "returned empty");
    n.rx[0].clear();
    n.post(1);
    assert_eq!(n.recv(), None, "the frame is gone");
    n.arrive(&f);
    assert_eq!(n.recv(), Some(f));
}
