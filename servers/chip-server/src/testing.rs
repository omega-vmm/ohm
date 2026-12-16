//! A chip's server, and a client of it, for tests: `TestServer` over
//! vfio-user and `PcieLink` on a PCI Express link, both also `Function`s,
//! and the tests every chip's server passes.

use crate::backend::{
    self, BAR0_REGION, BAR2_REGION, Backend, CONFIG_REGION, CONFIG_SIZE, MSIX_IRQ,
};
use pci_host::{BAR0, Function, HOST, HOST_SIZE, IOVA, MSI_WINDOW, enable_bar0};
use pci_spec::{BAR0 as BAR0_REG, Bdf, CAP_MSIX, CMD_BUS_MASTER, CMD_MEM, COMMAND, find_cap, msix};
use pcie_link::tlp::{CplStatus, Request};
use pcie_link::{Addr, DownstreamPort, Host};
use pcie_sim::chip::Chip;
use pcie_sim::rc::EP_BDF;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use vfio_bindings::bindings::vfio::{VFIO_IRQ_SET_ACTION_TRIGGER, VFIO_IRQ_SET_DATA_EVENTFD};
use vfio_user::Client;

fn temp_socket(kind: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let sock = std::env::temp_dir().join(format!(
        "chip-server-{kind}-{}-{n}.sock",
        std::process::id()
    ));
    drop(std::fs::remove_file(&sock));
    sock
}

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
        let sock = temp_socket("vfio-user");
        let server = backend::listen(&sock, &C::IDENTITY).unwrap();
        let thread = std::thread::spawn(move || {
            let mut backend = Backend::new(C::new(None, &[]));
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
        self.write32(CONFIG_REGION, pci_spec::BAR0.into(), BAR0 as u32);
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
    assert_eq!(s.client.region(BAR2_REGION).unwrap().size, id.bar2_size);
    s.client.reset().unwrap();

    let ids = u32::from(id.device_id) << 16 | u32::from(id.vendor_id);
    assert_eq!(s.read32(CONFIG_REGION, 0x00), ids);
    let mut word = [0_u8; 2];
    s.client
        .region_read(CONFIG_REGION, 0x02, &mut word)
        .unwrap();
    assert_eq!(u16::from_le_bytes(word), id.device_id, "16-bit config read");

    let bar0 = u64::from(pci_spec::BAR0);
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

    if id.bar2_size != 0 {
        let end = id.bar2_size - 8;
        s.client
            .region_write(BAR2_REGION, end, b"BAR2 end")
            .unwrap();
        s.client.region_read(BAR2_REGION, end, &mut q).unwrap();
        assert_eq!(&q, b"BAR2 end");
    }
}

/// A link of chip `C`, served on a thread of its own, and the port above
/// it.
///
/// RAM is at `HOST`, which the chip reaches at `IOVA`, beside the MSI
/// window. A posted write returns before the chip has acted on it, so a
/// test polls for what the write starts.
#[derive(Debug)]
pub struct PcieLink {
    port: Option<DownstreamPort>,
    host: Arc<Ram>,
    /// Held so the last link to close joins the server.
    _server: Arc<Served>,
    sock: Option<PathBuf>,
}

/// The server's thread, joined once the last of its links has closed.
#[derive(Debug)]
struct Served(Option<JoinHandle<()>>);

impl Drop for Served {
    fn drop(&mut self) {
        let joined = self.0.take().map(JoinHandle::join);
        if !std::thread::panicking() {
            assert!(joined.unwrap().is_ok(), "server thread panicked");
        }
    }
}

#[derive(Debug)]
struct Ram {
    bytes: Mutex<Vec<u8>>,
    msis: Mutex<Vec<u32>>,
}

impl Ram {
    fn range(addr: u64, len: usize) -> Option<std::ops::Range<usize>> {
        let at = addr.checked_sub(IOVA)?;
        let end = at.checked_add(len as u64).filter(|&e| e <= HOST_SIZE)?;
        Some(at as usize..end as usize)
    }
}

struct Upstream(Arc<Ram>);

impl Host for Upstream {
    fn read(&mut self, _: Bdf, addr: u64, data: &mut [u8]) -> bool {
        let Some(r) = Ram::range(addr, data.len()) else {
            return false;
        };
        data.copy_from_slice(&self.0.bytes.lock().unwrap()[r]);
        true
    }

    fn write(&mut self, _: Bdf, addr: u64, data: &[u8]) {
        if let Some(r) = Ram::range(addr, data.len()) {
            self.0.bytes.lock().unwrap()[r].copy_from_slice(data);
        }
    }

    fn is_msi(&self, addr: u64) -> bool {
        MSI_WINDOW.contains(&addr)
    }

    fn msi(&mut self, _: u64, data: u32) {
        self.0.msis.lock().unwrap().push(data);
    }
}

impl PcieLink {
    /// Link 0, on a Unix socket; the chip's other links are closed.
    pub fn unix<C: Chip>() -> Self {
        Self::unix_links::<C>().swap_remove(0)
    }

    /// Link 0, on an ephemeral loopback port; the chip's other links are
    /// closed.
    pub fn tcp<C: Chip>() -> Self {
        let addrs = vec![Addr::Tcp("127.0.0.1:0".into()); C::LINKS.len()];
        Self::on::<C>(&addrs).swap_remove(0)
    }

    /// Each of the chip's links, on a Unix socket.
    pub fn unix_links<C: Chip>() -> Vec<Self> {
        let socks: Vec<_> = C::LINKS.iter().map(|_| temp_socket("pcie-link")).collect();
        let addrs: Vec<_> = socks.iter().cloned().map(Addr::Unix).collect();
        let mut links = Self::on::<C>(&addrs);
        for (link, sock) in links.iter_mut().zip(socks) {
            link.sock = Some(sock);
        }
        links
    }

    fn on<C: Chip>(addrs: &[Addr]) -> Vec<Self> {
        let listeners: Vec<_> = addrs.iter().map(|a| a.listen().unwrap()).collect();
        let addrs: Vec<_> = listeners.iter().map(|l| l.addr().unwrap()).collect();
        let thread = std::thread::spawn(move || {
            crate::link::serve(listeners, C::new(None, &[]), None).unwrap();
        });
        let server = Arc::new(Served(Some(thread)));
        addrs
            .iter()
            .map(|addr| {
                let host = Arc::new(Ram {
                    bytes: Mutex::new(vec![0; HOST_SIZE as usize]),
                    msis: Mutex::default(),
                });
                let upstream = Upstream(Arc::clone(&host));
                let port = DownstreamPort::connect(addr, Duration::ZERO, upstream).unwrap();
                Self {
                    port: Some(port),
                    host,
                    _server: Arc::clone(&server),
                    sock: None,
                }
            })
            .collect()
    }

    const fn port(&self) -> &DownstreamPort {
        self.port.as_ref().unwrap()
    }

    pub fn reset(&mut self) {
        self.port().reset().unwrap();
    }

    /// All ones unless the request completes successfully.
    fn read(&self, req: &Request) -> u32 {
        let cpl = self.port().request(req).unwrap();
        match (cpl.status, cpl.data.as_slice()) {
            (CplStatus::Success, &[d]) => d,
            _ => !0,
        }
    }

    /// Waits up to 10 s for `done`.
    pub fn poll<F: FnMut(&mut Self) -> bool>(&mut self, mut done: F) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(self) {
            assert!(Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Function for PcieLink {
    fn cfg_read(&mut self, reg: u16) -> u32 {
        self.read(&Request::CfgRd {
            bdf: EP_BDF,
            reg,
            be: 0xf,
        })
    }

    fn cfg_write(&mut self, reg: u16, be: u8, data: u32) {
        let req = Request::CfgWr {
            bdf: EP_BDF,
            reg,
            be,
            data,
        };
        let cpl = self.port().request(&req).unwrap();
        assert_eq!(cpl.status, CplStatus::Success, "{req}");
    }

    fn mem_read(&mut self, addr: u64, be: u8) -> u32 {
        self.read(&Request::mem_rd(addr, be))
    }

    fn mem_write(&mut self, addr: u64, be: u8, data: u32) {
        self.port().post(&Request::mem_wr(addr, be, data)).unwrap();
    }

    fn ram_read(&mut self, addr: u64, data: &mut [u8]) {
        let at = (addr - HOST) as usize;
        data.copy_from_slice(&self.host.bytes.lock().unwrap()[at..at + data.len()]);
    }

    fn ram_write(&mut self, addr: u64, data: &[u8]) {
        let at = (addr - HOST) as usize;
        self.host.bytes.lock().unwrap()[at..at + data.len()].copy_from_slice(data);
    }

    fn take_msis(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.host.msis.lock().unwrap())
    }
}

impl Drop for PcieLink {
    fn drop(&mut self) {
        drop(self.port.take());
        if let Some(sock) = &self.sock {
            drop(std::fs::remove_file(sock));
        }
    }
}

/// Across a PCI Express link, on a Unix socket and on TCP, the chip
/// completes configuration requests as the bus it is on, decodes BAR0 once
/// memory is enabled, and comes out of reset as it went in.
pub fn pcie_link<C: Chip>() {
    let id = &C::IDENTITY;
    for mut t in [PcieLink::unix::<C>(), PcieLink::tcp::<C>()] {
        let ids = u32::from(id.device_id) << 16 | u32::from(id.vendor_id);
        assert_eq!(t.cfg_read(0), ids);
        t.cfg_write(BAR0_REG, 0xf, 0xffff_ffff);
        assert_eq!(t.cfg_read(BAR0_REG), !(id.bar0_size as u32 - 1));
        assert_eq!(t.mem_read(BAR0, 0xf), !0, "memory disabled");
        enable_bar0(&mut t);
        assert_eq!(t.cfg_read(BAR0_REG), BAR0 as u32);
        assert_eq!(t.cfg_read(COMMAND) & CMD_MEM, CMD_MEM);
        t.reset();
        assert_eq!(t.cfg_read(BAR0_REG), 0, "reset");
        assert_eq!(t.cfg_read(0), ids);
    }
}

/// Each of the chip's links presents its function, and resets alone.
pub fn pcie_links<C: Chip>() {
    let mut links = PcieLink::unix_links::<C>();
    for (t, id) in links.iter_mut().zip(C::LINKS) {
        let ids = u32::from(id.device_id) << 16 | u32::from(id.vendor_id);
        assert_eq!(t.cfg_read(0), ids);
        enable_bar0(t);
    }
    for reset in 0..links.len() {
        links[reset].reset();
        for (link, t) in links.iter_mut().enumerate() {
            let bar0 = if link == reset { 0 } else { BAR0 as u32 };
            assert_eq!(
                t.cfg_read(BAR0_REG),
                bar0,
                "link {link} after link {reset}'s reset"
            );
        }
        enable_bar0(&mut links[reset]);
    }
}

/// The tests every chip's server passes.
#[macro_export]
macro_rules! conformance {
    ($chip:ty) => {
        mod server_conformance {
            #[allow(unused_imports)]
            use super::*;

            #[test]
            fn vfio_user_regions() {
                $crate::testing::regions::<$chip>();
            }

            #[test]
            fn pcie_link() {
                $crate::testing::pcie_link::<$chip>();
            }

            #[test]
            fn pcie_links() {
                $crate::testing::pcie_links::<$chip>();
            }
        }
    };
}
