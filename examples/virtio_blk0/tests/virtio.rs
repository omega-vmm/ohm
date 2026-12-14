use omega_host::NOWHERE;
use pcie_sim::testing::function;
use vfio_user_chip::testing::TestServer;
use virtio_bindings::virtio_blk::*;
use virtio_bindings::virtio_ids::VIRTIO_ID_BLOCK;
use virtio_blk0::VirtioBlk0Top;
use virtio_pci::driver::blk::{Blk, SECTOR};
use virtio_pci::suite::blk::{self, Disk, FEATURES};
use virtio_pci::{Buf, Driver, Virtio};

/// As `virtio_blk0_pkg` has them.
const QSIZE: u16 = 128;
const SECTORS: u64 = 2048;
const SERIAL: &[u8] = b"0001";

const DISK: Disk<pcie_sim::rc::RootComplex<VirtioBlk0Top>> = Disk {
    new: function,
    sectors: SECTORS,
    serial: SERIAL,
};

const VIRTIO: Virtio<pcie_sim::rc::RootComplex<VirtioBlk0Top>> = Virtio {
    new: function,
    id: VIRTIO_ID_BLOCK as u16,
    features: FEATURES,
    sizes: &[QSIZE],
    nop_queue: 0,
    nop: blk::nop,
    drain: |_| (),
};

virtio_pci::virtio_conformance!(VIRTIO);
virtio_pci::virtio_blk_tests!(DISK);

#[test]
fn writes_to_nowhere_are_posted() {
    let mut d = Driver::ready(function::<VirtioBlk0Top>(), FEATURES);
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

    const DISK: Disk<TestServer> = Disk {
        new: TestServer::function::<VirtioBlk0Top>,
        sectors: SECTORS,
        serial: SERIAL,
    };

    const VIRTIO: Virtio<TestServer> = Virtio {
        new: TestServer::function::<VirtioBlk0Top>,
        id: VIRTIO_ID_BLOCK as u16,
        features: FEATURES,
        sizes: &[QSIZE],
        nop_queue: 0,
        nop: blk::nop,
        drain: |_| (),
    };

    virtio_pci::virtio_conformance!(VIRTIO);
    virtio_pci::virtio_blk_tests!(DISK);
}
