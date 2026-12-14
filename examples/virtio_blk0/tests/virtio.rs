use pcie_bridge::backend::BAR0_REGION;
use pcie_bridge::testing::TestServer;
use std::os::unix::fs::FileExt;
use virtio_bindings::virtio_blk::*;
use virtio_bindings::virtio_config::*;
use virtio_bindings::virtio_ids::VIRTIO_ID_BLOCK;
use virtio_bindings::virtio_ring::*;
use virtio_blk0::VirtioBlk0Top;
use virtio_blk0::regs::*;
use virtio_pci::blk::{Blk, FEATURES, SECTOR};
use virtio_pci::transport::Virtio;
use virtio_pci::*;

const QUEUE_MSIX_VECTOR: u64 = COMMON_QUEUE_SIZE + COMMON_QUEUE_SIZE_MSIX_VECTOR_SHIFT as u64 / 8;

const VIRTIO: Virtio<pcie_bridge::rc::RootComplex<VirtioBlk0Top>> = Virtio {
    new: chip,
    id: VIRTIO_ID_BLOCK as u16,
    features: FEATURES,
    sizes: &[blk::QSIZE],
    nop_queue: 0,
    nop: blk::nop,
    drain: |_| (),
};

virtio_pci::virtio_conformance!(VIRTIO);
virtio_pci::virtio_blk_tests!(chip::<VirtioBlk0Top>);

#[test]
fn writes_to_nowhere_are_posted() {
    let mut d = Driver::ready(chip::<VirtioBlk0Top>(), FEATURES);
    let nowhere = Buf {
        addr: NOWHERE,
        len: SECTOR as u32,
        write: true,
    };
    let (status, _) = d.request(VIRTIO_BLK_T_IN, 0, &[nowhere]);
    assert_eq!(status, VIRTIO_BLK_S_OK);
}

#[test]
fn over_vfio_user() {
    let mut s = TestServer::new::<VirtioBlk0Top>();
    s.enable();
    let mem = s.map_memory(HOST, 4 * PAGE);
    s.enable_msix();

    let set8 = |s: &mut TestServer, offset: u64, v: u32| {
        s.client
            .region_write(BAR0_REGION, offset, &[v as u8])
            .unwrap();
    };
    let set16 = |s: &mut TestServer, offset: u64, v: u16| {
        let b = v.to_le_bytes();
        s.client.region_write(BAR0_REGION, offset, &b).unwrap();
    };
    set8(
        &mut s,
        COMMON_DEVICE_STATUS,
        VIRTIO_CONFIG_S_ACKNOWLEDGE | VIRTIO_CONFIG_S_DRIVER,
    );
    s.write32(BAR0_REGION, COMMON_DRIVER_FEATURE_SELECT, 1);
    s.write32(
        BAR0_REGION,
        COMMON_DRIVER_FEATURE,
        1 << (VIRTIO_F_VERSION_1 - 32),
    );
    set8(
        &mut s,
        COMMON_DEVICE_STATUS,
        VIRTIO_CONFIG_S_ACKNOWLEDGE | VIRTIO_CONFIG_S_DRIVER | VIRTIO_CONFIG_S_FEATURES_OK,
    );
    set16(&mut s, COMMON_QUEUE_SIZE, 4);
    set16(&mut s, QUEUE_MSIX_VECTOR, 1);
    s.write32(BAR0_REGION, COMMON_QUEUE_DESC_LO, HOST as u32);
    s.write32(BAR0_REGION, COMMON_QUEUE_DRIVER_LO, (HOST + PAGE) as u32);
    s.write32(
        BAR0_REGION,
        COMMON_QUEUE_DEVICE_LO,
        (HOST + 2 * PAGE) as u32,
    );
    set16(&mut s, COMMON_QUEUE_ENABLE, 1);
    let ok = VIRTIO_CONFIG_S_ACKNOWLEDGE
        | VIRTIO_CONFIG_S_DRIVER
        | VIRTIO_CONFIG_S_FEATURES_OK
        | VIRTIO_CONFIG_S_DRIVER_OK;
    set8(&mut s, COMMON_DEVICE_STATUS, ok);
    let mut status = [0];
    s.client
        .region_read(BAR0_REGION, COMMON_DEVICE_STATUS, &mut status)
        .unwrap();
    assert_eq!(u32::from(status[0]), ok);

    let data = HOST + 3 * PAGE;
    let desc = |addr: u64, len: u32, flags: u32, next: u16| {
        let mut d = addr.to_le_bytes().to_vec();
        d.extend(len.to_le_bytes());
        d.extend((flags as u16).to_le_bytes());
        d.extend(next.to_le_bytes());
        d
    };
    let mut table = desc(data, 16, VRING_DESC_F_NEXT, 1);
    table.extend(desc(
        data + 16,
        20,
        VRING_DESC_F_NEXT | VRING_DESC_F_WRITE,
        2,
    ));
    table.extend(desc(data + 36, 1, VRING_DESC_F_WRITE, 0));
    mem.write_all_at(&table, 0).unwrap();
    mem.write_all_at(&VIRTIO_BLK_T_GET_ID.to_le_bytes(), 3 * PAGE)
        .unwrap();
    mem.write_all_at(&[0, 0, 1, 0, 0, 0], PAGE).unwrap();
    set16(&mut s, NOTIFY, 0);

    let mut used = [0; 12];
    mem.read_exact_at(&mut used, 2 * PAGE).unwrap();
    assert_eq!(
        used,
        [0, 0, 1, 0, 0, 0, 0, 0, 21, 0, 0, 0],
        "id 0, 21 bytes"
    );
    let mut id = [0; 21];
    mem.read_exact_at(&mut id, 3 * PAGE + 16).unwrap();
    assert_eq!(&id[..5], b"0001\0");
    assert_eq!(u32::from(id[20]), VIRTIO_BLK_S_OK);

    assert_eq!(s.finish(), [0, 1], "the queue's vector, once");
}
