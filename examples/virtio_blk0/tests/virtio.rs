use chip_server::testing::TestServer;
use pci_host::{Function, NOWHERE};
use pcie_sim::rc::RootComplex;
use pcie_sim::testing::function;
use virtio_bindings::virtio_blk::*;
use virtio_bindings::virtio_ids::VIRTIO_ID_BLOCK;
use virtio_blk0::Top;
use virtio_host::driver::blk::{Blk, SECTOR};
use virtio_host::suite::blk::{self, Disk, FEATURES};
use virtio_host::{Buf, Driver, Virtio};

/// As `virtio_blk0_pkg` has them.
const QSIZE: u16 = 128;
const SECTORS: u64 = 2048;
const SERIAL: &[u8] = b"0001";

const fn disk<F>(new: fn() -> F) -> Disk<F> {
    Disk {
        new,
        sectors: SECTORS,
        serial: SERIAL,
    }
}

const fn virtio<F: Function>(new: fn() -> F) -> Virtio<F> {
    Virtio {
        new,
        id: VIRTIO_ID_BLOCK as u16,
        features: FEATURES,
        sizes: &[QSIZE],
        nop_queue: 0,
        nop: blk::nop,
        drain: |_| (),
    }
}

const DISK: Disk<RootComplex<Top>> = disk(function);
const VIRTIO: Virtio<RootComplex<Top>> = virtio(function);

virtio_host::virtio_conformance!(VIRTIO);
virtio_host::virtio_blk_tests!(DISK);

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

/// The same suites over vfio-user, through the chip's server.
mod over_vfio_user {
    use super::*;

    const DISK: Disk<TestServer> = disk(TestServer::function::<Top>);
    const VIRTIO: Virtio<TestServer> = virtio(TestServer::function::<Top>);

    virtio_host::virtio_conformance!(VIRTIO);
    virtio_host::virtio_blk_tests!(DISK);
}
