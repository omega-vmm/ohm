use ohm_test::rc::RootComplex;
use ohm_test::function;
use pci_testing::{Function, NOWHERE};
use virtio_bindings::virtio_blk::*;
use virtio_bindings::virtio_ids::VIRTIO_ID_BLOCK;
use virtio_blk0::Top;
use virtio_blk0::params::{QSIZE, SECTORS, SERIAL};
use virtio_testing::driver::blk::{Blk, SECTOR};
use virtio_testing::suite::blk::{self, Disk, FEATURES};
use virtio_testing::{Buf, Driver, Virtio};

const fn disk<F>(new: fn() -> F) -> Disk<F> {
    Disk {
        new,
        sectors: SECTORS,
        serial: SERIAL.as_bytes(),
    }
}

const fn virtio<F: Function>(new: fn() -> F) -> Virtio<F> {
    Virtio {
        new,
        id: VIRTIO_ID_BLOCK as u16,
        features: FEATURES,
        sizes: &[QSIZE as u16],
        nop_queue: 0,
        nop: blk::nop,
        drain: |_| (),
    }
}

const DISK: Disk<RootComplex<Top>> = disk(function);
const VIRTIO: Virtio<RootComplex<Top>> = virtio(function);

virtio_testing::virtio_conformance!(VIRTIO);
virtio_testing::virtio_blk_tests!(DISK);

#[test]
fn writes_to_nowhere_are_posted() {
    let mut d = Driver::ready(function::<Top>(), FEATURES);
    let nowhere = Buf {
        addr: NOWHERE,
        len: SECTOR as u32,
        write: true,
    };
    let (status, _) = d.request(VIRTIO_BLK_T_IN, 0, &[nowhere]);
    assert_eq!(status, VIRTIO_BLK_S_OK);
}
