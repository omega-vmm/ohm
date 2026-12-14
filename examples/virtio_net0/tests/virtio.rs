use omega_host::pattern;
use pcie_sim::rc::RootComplex;
use pcie_sim::testing::function;
use virtio_bindings::virtio_ids::VIRTIO_ID_NET;
use virtio_net0::VirtioNet0Top;
use virtio_pci::driver::net::{FRAME_MAX, HDR_LEN, Net, RXQ, TXQ};
use virtio_pci::suite::net::{self, FEATURES};
use virtio_pci::{Driver, Virtio};

type Chip = RootComplex<VirtioNet0Top>;

const VIRTIO: Virtio<Chip> = Virtio {
    new: function,
    id: VIRTIO_ID_NET as u16,
    features: FEATURES,
    sizes: &[128; 2],
    nop_queue: TXQ,
    nop: net::nop,
    drain: |rc| drop(rc.link.take()),
};

virtio_pci::virtio_conformance!(VIRTIO);
virtio_pci::virtio_net_tests!(function::<VirtioNet0Top>);

fn net() -> Net<Chip> {
    Net::new(function())
}

#[test]
fn device_configuration_is_zero() {
    let mut d = Driver::new(function::<VirtioNet0Top>());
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
fn a_frame_waits_for_a_receive_buffer_and_the_next_is_dropped() {
    let mut n = net();
    let (first, second) = (pattern(5, 100), pattern(6, 100));
    n.arrive(&first);
    n.arrive(&second);
    n.post(2);
    assert_eq!(n.recv(), Some(first));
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
    n.rx.clear();
    n.post(1);
    assert_eq!(n.recv(), None, "the frame is gone");
    n.arrive(&f);
    assert_eq!(n.recv(), Some(f));
}
