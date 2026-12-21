//! A chip's server on a thread of its own, for tests: `PcieLink`, also a
//! `Function`, and the tests every chip's server passes.

use ohm_sim::chip::Chip;
use ohm_sim::rc::EP_BDF;
use pci_host::{BAR0, Function, HOST, HOST_SIZE, IOVA, MSI_WINDOW, enable_bar0};
use pci_spec::{BAR0 as BAR0_REG, Bdf, CMD_MEM, COMMAND};
use pcie_link::tlp::{CplStatus, Request};
use pcie_link::{Addr, DownstreamPort, Host};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

fn temp_socket(kind: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let sock =
        std::env::temp_dir().join(format!("ohm-server-{kind}-{}-{n}.sock", std::process::id()));
    drop(std::fs::remove_file(&sock));
    sock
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
    let id = &C::LINKS[0][0];
    for mut t in [PcieLink::unix::<C>(), PcieLink::tcp::<C>()] {
        assert_eq!(t.cfg_read(0), id.id());
        t.cfg_write(BAR0_REG, 0xf, 0xffff_ffff);
        assert_eq!(t.cfg_read(BAR0_REG), !(id.bar0_size as u32 - 1));
        assert_eq!(t.mem_read(BAR0, 0xf), !0, "memory disabled");
        enable_bar0(&mut t);
        assert_eq!(t.cfg_read(BAR0_REG), BAR0 as u32);
        assert_eq!(t.cfg_read(COMMAND) & CMD_MEM, CMD_MEM);
        t.reset();
        assert_eq!(t.cfg_read(BAR0_REG), 0, "reset");
        assert_eq!(t.cfg_read(0), id.id());
    }
}

/// Each of the chip's links presents its function, and resets alone.
pub fn pcie_links<C: Chip>() {
    let mut links = PcieLink::unix_links::<C>();
    for (t, pfs) in links.iter_mut().zip(C::LINKS) {
        assert_eq!(t.cfg_read(0), pfs[0].id());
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
