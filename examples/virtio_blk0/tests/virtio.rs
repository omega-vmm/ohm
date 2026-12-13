use pcie_bridge::backend::BAR0_REGION;
use pcie_bridge::testing::{HOST, NOWHERE, PAGE, TestServer, pattern};
use std::os::unix::fs::FileExt;
use virtio_bindings::virtio_blk::*;
use virtio_bindings::virtio_config::*;
use virtio_bindings::virtio_ring::*;
use virtio_blk0::VirtioBlk0Top;
use virtio_blk0::regs::*;
use virtio_pci::conformance::Virtio;
use virtio_pci::*;

const SECTOR: usize = 512;
const SECTORS: u64 = 2048;
const QSIZE: u16 = 128;

const FEATURES: u64 = 1 << VIRTIO_F_VERSION_1 | 1 << VIRTIO_BLK_F_FLUSH | 1 << VIRTIO_BLK_F_SEG_MAX;

const QUEUE_MSIX_VECTOR: u64 = COMMON_QUEUE_SIZE + COMMON_QUEUE_SIZE_MSIX_VECTOR_SHIFT as u64 / 8;

type Blk = Driver<VirtioBlk0Top>;

const VIRTIO: Virtio<VirtioBlk0Top> = Virtio {
    features: FEATURES,
    queues: 1,
    qsize: QSIZE,
    nop_queue: 0,
    nop: |d| {
        let hdr = d.header(VIRTIO_BLK_T_FLUSH, 0);
        (vec![hdr, d.status_buf()], 1)
    },
};

virtio_pci::virtio_conformance!(VIRTIO);

fn ready() -> Blk {
    Blk::ready(FEATURES)
}

trait BlkExt {
    fn header(&mut self, ty: u32, sector: u64) -> Buf;
    fn status_buf(&mut self) -> Buf;
    fn status_of(&mut self, bufs: &[Buf]) -> (u32, u32);
    fn request(&mut self, ty: u32, sector: u64, data: &[Buf]) -> (u32, u32);
    fn write(&mut self, sector: u64, data: &[u8]) -> u32;
    fn read(&mut self, sector: u64, len: usize) -> (u32, Vec<u8>);
}

impl BlkExt for Blk {
    fn header(&mut self, ty: u32, sector: u64) -> Buf {
        let mut h = Vec::with_capacity(16);
        h.extend(ty.to_le_bytes());
        h.extend(0_u32.to_le_bytes());
        h.extend(sector.to_le_bytes());
        self.data(&h, 0)
    }

    fn status_buf(&mut self) -> Buf {
        let addr = self.alloc(1, 1);
        self.set_mem(addr, &[0xff]);
        Buf {
            addr,
            len: 1,
            write: true,
        }
    }

    /// The status byte, last in the chain, and the used length.
    fn status_of(&mut self, bufs: &[Buf]) -> (u32, u32) {
        let len = self.run(0, bufs);
        let last = bufs.last().unwrap();
        (
            u32::from(self.mem(last.addr + u64::from(last.len) - 1, 1)[0]),
            len,
        )
    }

    fn request(&mut self, ty: u32, sector: u64, data: &[Buf]) -> (u32, u32) {
        let mut bufs = vec![self.header(ty, sector)];
        bufs.extend(data);
        bufs.push(self.status_buf());
        self.status_of(&bufs)
    }

    fn write(&mut self, sector: u64, data: &[u8]) -> u32 {
        let buf = self.data(data, 0);
        let (status, len) = self.request(VIRTIO_BLK_T_OUT, sector, &[buf]);
        assert_eq!(len, 1, "only the status written");
        status
    }

    fn read(&mut self, sector: u64, len: usize) -> (u32, Vec<u8>) {
        let buf = self.buffer(len, true);
        let (status, _) = self.request(VIRTIO_BLK_T_IN, sector, &[buf]);
        (status, self.mem(buf.addr, len))
    }
}

#[test]
fn device_configuration() {
    let mut d = ready();
    assert_eq!(d.device_cfg(0, 8), SECTORS, "capacity");
    assert_eq!(d.device_cfg(0xc, 4), u64::from(QSIZE) - 2, "seg_max");
}

#[test]
fn writes_read_back() {
    let mut d = ready();
    let data = pattern(1, 8 * SECTOR);
    assert_eq!(d.write(10, &data), VIRTIO_BLK_S_OK);
    let (status, back) = d.read(10, data.len());
    assert_eq!(status, VIRTIO_BLK_S_OK);
    assert_eq!(back, data);

    let last = pattern(2, SECTOR);
    assert_eq!(d.write(SECTORS - 1, &last), VIRTIO_BLK_S_OK);
    assert_eq!(d.read(SECTORS - 1, SECTOR).1, last);
    assert!(d.read(10, SECTOR).1 == data[..SECTOR], "the rest untouched");
}

#[test]
fn data_may_span_descriptors_and_pages() {
    let mut d = ready();
    let data = pattern(3, 6 * SECTOR);
    d.alloc(PAGE - 0x104, 1);
    let pieces = [SECTOR, 4 * SECTOR, SECTOR];
    let mut at = 0;
    let out: Vec<Buf> = pieces
        .iter()
        .map(|&n| {
            at += n;
            d.data(&data[at - n..at], 0)
        })
        .collect();
    assert_eq!(d.request(VIRTIO_BLK_T_OUT, 100, &out), (VIRTIO_BLK_S_OK, 1));

    let into: Vec<Buf> = pieces.iter().rev().map(|&n| d.buffer(n, true)).collect();
    let (status, len) = d.request(VIRTIO_BLK_T_IN, 100, &into);
    assert_eq!((status, len), (VIRTIO_BLK_S_OK, data.len() as u32 + 1));
    let back: Vec<u8> = into
        .iter()
        .flat_map(|b| d.mem(b.addr, b.len as usize))
        .collect();
    assert_eq!(back, data);
}

#[test]
fn buffers_may_lie_at_any_byte() {
    let mut d = ready();
    let data = pattern(4, 3 * SECTOR);
    let hdr = d.header(VIRTIO_BLK_T_OUT, 20);
    let mut joined = d.mem(hdr.addr, 16);
    joined.extend(&data[..SECTOR + 3]);
    let first = d.data(&joined, 1);
    let rest = d.data(&data[SECTOR + 3..], 3);
    let status = d.status_buf();
    assert_eq!(d.status_of(&[first, rest, status]), (VIRTIO_BLK_S_OK, 1));

    let into = d.alloc(data.len() as u64 + 8, 4) + 2;
    let pieces = [
        Buf {
            addr: into,
            len: 7,
            write: true,
        },
        Buf {
            addr: into + 7,
            len: data.len() as u32 - 7 + 1,
            write: true,
        },
    ];
    let hdr = d.header(VIRTIO_BLK_T_IN, 20);
    let (status, len) = d.status_of(&[hdr, pieces[0], pieces[1]]);
    assert_eq!((status, len), (VIRTIO_BLK_S_OK, data.len() as u32 + 1));
    assert_eq!(d.mem(into, data.len()), data);
}

#[test]
fn the_status_byte_alone_is_written() {
    let mut d = ready();
    let hdr = d.header(VIRTIO_BLK_T_FLUSH, 0);
    let around = d.alloc(8, 4);
    d.set_mem(around, &[0xaa; 8]);
    for at in 0..4 {
        let status = Buf {
            addr: around + 2 + at,
            len: 1,
            write: true,
        };
        assert_eq!(d.status_of(&[hdr, status]), (VIRTIO_BLK_S_OK, 1));
        let mut want = [0xaa; 8];
        for i in 0..=at as usize {
            want[2 + i] = VIRTIO_BLK_S_OK as u8;
        }
        assert_eq!(d.mem(around, 8), want);
    }
}

#[test]
fn get_id_returns_the_serial() {
    let mut d = ready();
    let mut serial = [0; 20];
    serial[..4].copy_from_slice(b"0001");
    for len in [20, 3] {
        let id = d.buffer(len, true);
        d.set_mem(id.addr, &vec![0xff; len]);
        assert_eq!(
            d.request(VIRTIO_BLK_T_GET_ID, 0, &[id]),
            (VIRTIO_BLK_S_OK, len as u32 + 1)
        );
        assert_eq!(d.mem(id.addr, len), serial[..len]);
    }
}

#[test]
fn flush_succeeds_and_other_types_are_unsupported() {
    let mut d = ready();
    assert_eq!(d.request(VIRTIO_BLK_T_FLUSH, 0, &[]), (VIRTIO_BLK_S_OK, 1));
    let data = d.buffer(SECTOR, false);
    assert_eq!(
        d.request(VIRTIO_BLK_T_DISCARD, 0, &[data]),
        (VIRTIO_BLK_S_UNSUPP, 1)
    );
}

#[test]
fn requests_past_the_disk_fail_untouched() {
    let mut d = ready();
    let last = pattern(5, SECTOR);
    assert_eq!(d.write(SECTORS - 1, &last), VIRTIO_BLK_S_OK);
    assert_eq!(d.read(SECTORS, SECTOR).0, VIRTIO_BLK_S_IOERR);
    assert_eq!(
        d.write(SECTORS - 1, &pattern(6, 2 * SECTOR)),
        VIRTIO_BLK_S_IOERR
    );
    assert_eq!(d.write(u64::MAX, &pattern(6, SECTOR)), VIRTIO_BLK_S_IOERR);
    assert!(d.read(SECTORS - 1, SECTOR).1 == last, "untouched");
}

#[test]
fn partial_sectors_fail() {
    let mut d = ready();
    let short = d.buffer(SECTOR - 4, false);
    assert_eq!(
        d.request(VIRTIO_BLK_T_OUT, 0, &[short]).0,
        VIRTIO_BLK_S_IOERR
    );
    let short = Buf {
        write: true,
        ..short
    };
    assert_eq!(
        d.request(VIRTIO_BLK_T_IN, 0, &[short]).0,
        VIRTIO_BLK_S_IOERR
    );

    let hdr = d.header(VIRTIO_BLK_T_FLUSH, 0);
    let half = Buf { len: 8, ..hdr };
    let status = d.status_buf();
    assert_eq!(
        d.status_of(&[half, status]),
        (VIRTIO_BLK_S_IOERR, 1),
        "header cut short"
    );
}

#[test]
fn unreadable_data_fails_the_request() {
    let mut d = ready();
    let nowhere = Buf {
        addr: NOWHERE,
        len: SECTOR as u32,
        write: false,
    };
    assert_eq!(
        d.request(VIRTIO_BLK_T_OUT, 0, &[nowhere]).0,
        VIRTIO_BLK_S_IOERR
    );
    let nowhere = Buf {
        write: true,
        ..nowhere
    };
    let (status, _) = d.request(VIRTIO_BLK_T_IN, 0, &[nowhere]);
    assert_eq!(status, VIRTIO_BLK_S_OK, "writes to nowhere are posted");
}

#[test]
fn the_disk_survives_a_reset() {
    let mut d = ready();
    let data = pattern(9, SECTOR);
    assert_eq!(d.write(1, &data), VIRTIO_BLK_S_OK);
    d.restart();
    assert_eq!(d.read(1, SECTOR).1, data);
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
