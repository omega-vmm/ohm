//! A chip's server, and a client of it, for tests: `TestServer`, which is
//! also a `Function`, and the tests every chip's server passes.

use crate::backend::{self, BAR0_REGION, Backend, CONFIG_REGION, CONFIG_SIZE, MSIX_IRQ};
use omega_host::{BAR0, Function, HOST, HOST_SIZE, IOVA};
use pcie_sim::chip::Chip;
use pcie_spec::{CAP_MSIX, CMD_BUS_MASTER, CMD_MEM, COMMAND, find_cap, msix};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::JoinHandle;
use vfio_bindings::bindings::vfio::{VFIO_IRQ_SET_ACTION_TRIGGER, VFIO_IRQ_SET_DATA_EVENTFD};
use vfio_user::Client;

/// A chip's server on a thread of its own, and a client of it.
pub struct TestServer {
    pub client: Client,
    sock: PathBuf,
    thread: Option<JoinHandle<()>>,
    vectors: u32,
    /// An eventfd for each vector.
    msix: Vec<File>,
    /// What `function` maps at `IOVA`.
    ram: Option<File>,
}

impl std::fmt::Debug for TestServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestServer")
            .field("sock", &self.sock)
            .finish_non_exhaustive()
    }
}

impl TestServer {
    pub fn new<C: Chip>() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let sock = std::env::temp_dir().join(format!(
            "vfio-user-chip-{}-{}.sock",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        drop(std::fs::remove_file(&sock));
        let server = backend::listen(&sock, &C::IDENTITY).unwrap();
        let thread = std::thread::spawn(move || {
            let mut backend = Backend::new(C::new(None));
            server.run(&mut backend).unwrap();
        });
        let client = Client::new(&sock).unwrap();
        Self {
            client,
            sock,
            thread: Some(thread),
            vectors: C::IDENTITY.msix_vectors,
            msix: Vec::new(),
            ram: None,
        }
    }

    /// Chip `C` out of reset over vfio-user, as `Function` has it.
    pub fn function<C: Chip>() -> Self {
        let mut s = Self::new::<C>();
        s.ram = Some(s.map_memory(IOVA, HOST_SIZE));
        s.set_msix_eventfds();
        s
    }

    pub fn read32(&mut self, region: u32, offset: u64) -> u32 {
        let mut b = [0_u8; 4];
        self.client.region_read(region, offset, &mut b).unwrap();
        u32::from_le_bytes(b)
    }

    pub fn write32(&mut self, region: u32, offset: u64, v: u32) {
        self.client
            .region_write(region, offset, &v.to_le_bytes())
            .unwrap();
    }

    pub fn enable(&mut self) {
        self.write32(CONFIG_REGION, pcie_spec::BAR0.into(), BAR0 as u32);
        self.write32(CONFIG_REGION, COMMAND.into(), CMD_MEM | CMD_BUS_MASTER);
    }

    pub fn map_memory(&mut self, addr: u64, size: u64) -> File {
        let path = self.sock.with_extension(format!("{addr:x}.mem"));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        file.set_len(size).unwrap();
        self.client
            .dma_map(0, addr, size, file.as_raw_fd())
            .unwrap();
        file
    }

    /// Gives the server an eventfd for each vector, as a hypervisor does.
    fn set_msix_eventfds(&mut self) {
        self.msix = (0..self.vectors).map(|_| eventfd()).collect();
        let fds: Vec<RawFd> = self.msix.iter().map(AsRawFd::as_raw_fd).collect();
        let flags = VFIO_IRQ_SET_DATA_EVENTFD | VFIO_IRQ_SET_ACTION_TRIGGER;
        self.client
            .set_irqs(MSIX_IRQ, flags, 0, self.vectors, &fds)
            .unwrap();
    }

    pub fn enable_msix(&mut self) {
        self.set_msix_eventfds();
        let cap = find_cap(|reg| self.read32(CONFIG_REGION, reg.into()), CAP_MSIX).unwrap();
        self.client
            .region_write(
                CONFIG_REGION,
                u64::from(cap) + 3,
                &[(msix::ENABLE >> 24) as u8],
            )
            .unwrap();
    }

    /// Writes the bytes of `data` that `be` enables to `region` at `dw`, in
    /// one access if they are contiguous.
    fn write_enabled(&mut self, region: u32, dw: u64, be: u8, data: u32) {
        let bytes = data.to_le_bytes();
        let (first, n) = (be.trailing_zeros(), be.count_ones());
        if be >> first == (1 << n) - 1 {
            let span = &bytes[first as usize..(first + n) as usize];
            self.client
                .region_write(region, dw + u64::from(first), span)
                .unwrap();
            return;
        }
        for i in (0..4).filter(|i| be & 1 << i != 0) {
            self.client
                .region_write(region, dw + i, &bytes[i as usize..=i as usize])
                .unwrap();
        }
    }

    /// Stops the server; returns the message count on each vector.
    pub fn finish(mut self) -> Vec<u64> {
        let mut eventfds = std::mem::take(&mut self.msix);
        drop(self);
        eventfds.iter_mut().map(take_count).collect()
    }
}

/// BAR0 at `BAR0`, RAM at `HOST` reached at `IOVA`, as `function` sets
/// it up. Each access returns once the server has answered it, by which
/// time the chip has done what it started.
impl Function for TestServer {
    fn cfg_read(&mut self, reg: u16) -> u32 {
        self.read32(CONFIG_REGION, reg.into())
    }

    fn cfg_write(&mut self, reg: u16, be: u8, data: u32) {
        self.write_enabled(CONFIG_REGION, reg.into(), be, data);
    }

    /// Reads the bytes `be` enables, the first through the last, as one
    /// access; the rest of the DW is zero.
    fn mem_read(&mut self, addr: u64, be: u8) -> u32 {
        let (first, last) = (be.trailing_zeros(), be.ilog2());
        let mut b = [0; 4];
        let span = &mut b[first as usize..=last as usize];
        let at = addr - BAR0 + u64::from(first);
        self.client.region_read(BAR0_REGION, at, span).unwrap();
        u32::from_le_bytes(b)
    }

    fn mem_write(&mut self, addr: u64, be: u8, data: u32) {
        self.write_enabled(BAR0_REGION, addr - BAR0, be, data);
    }

    fn ram_read(&mut self, addr: u64, data: &mut [u8]) {
        let ram = self.ram.as_ref().expect("RAM, as `function` maps it");
        ram.read_exact_at(data, addr - HOST).unwrap();
    }

    fn ram_write(&mut self, addr: u64, data: &[u8]) {
        let ram = self.ram.as_ref().expect("RAM, as `function` maps it");
        ram.write_all_at(data, addr - HOST).unwrap();
    }

    /// By vector: each eventfd counts its own messages, not their order.
    fn take_msis(&mut self) -> Vec<u32> {
        let mut msis = Vec::new();
        for (v, eventfd) in (0..).zip(&mut self.msix) {
            let n = take_count(eventfd);
            msis.extend(std::iter::repeat_n(v, n as usize));
        }
        msis
    }
}

fn eventfd() -> File {
    // SAFETY: creates a descriptor, which nothing else owns.
    let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
    assert!(fd >= 0, "eventfd: {}", std::io::Error::last_os_error());
    // SAFETY: `fd` is open and this is its only owner.
    File::from(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// How many times the eventfd was signalled since the last call.
fn take_count(eventfd: &mut File) -> u64 {
    let mut count = [0; 8];
    match eventfd.read(&mut count) {
        Ok(_) => u64::from_ne_bytes(count),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => 0,
        Err(e) => panic!("eventfd: {e}"),
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let shutdown = self.client.shutdown();
        let joined = self.thread.take().map(JoinHandle::join);
        drop(std::fs::remove_file(&self.sock));
        if !std::thread::panicking() {
            shutdown.unwrap();
            assert!(joined.unwrap().is_ok(), "server thread panicked");
        }
    }
}

/// A client sees the chip's regions, sizes, identity and BAR0 as the root
/// complex does, in accesses of any width.
pub fn regions<C: Chip>() {
    let id = &C::IDENTITY;
    let mut s = TestServer::new::<C>();
    assert_eq!(s.client.region(CONFIG_REGION).unwrap().size, CONFIG_SIZE);
    assert_eq!(s.client.region(BAR0_REGION).unwrap().size, id.bar0_size);
    s.client.reset().unwrap();

    let ids = u32::from(id.device_id) << 16 | u32::from(id.vendor_id);
    assert_eq!(s.read32(CONFIG_REGION, 0x00), ids);
    let mut word = [0_u8; 2];
    s.client
        .region_read(CONFIG_REGION, 0x02, &mut word)
        .unwrap();
    assert_eq!(u16::from_le_bytes(word), id.device_id, "16-bit config read");

    let bar0 = u64::from(pcie_spec::BAR0);
    s.write32(CONFIG_REGION, bar0, 0xffff_ffff);
    assert_eq!(s.read32(CONFIG_REGION, bar0), !(id.bar0_size as u32 - 1));

    assert_eq!(s.read32(BAR0_REGION, 0), 0xffff_ffff);
    let command = u64::from(COMMAND);
    s.client
        .region_write(CONFIG_REGION, command, &[CMD_MEM as u8])
        .unwrap();

    let lo = s.read32(BAR0_REGION, 0);
    let hi = s.read32(BAR0_REGION, 4);
    let mut q = [0_u8; 8];
    s.client.region_read(BAR0_REGION, 0, &mut q).unwrap();
    assert_eq!(u64::from_le_bytes(q), u64::from(hi) << 32 | u64::from(lo));
}

/// The tests every chip's server passes.
#[macro_export]
macro_rules! vfio_user_conformance {
    ($chip:ty) => {
        mod vfio_user_conformance {
            #[allow(unused_imports)]
            use super::*;

            #[test]
            fn regions() {
                $crate::testing::regions::<$chip>();
            }
        }
    };
}
