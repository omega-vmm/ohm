use crate::chip::Chip;
use crate::config;
use crate::endpoint::Endpoint;
use crate::eth;
use crate::mem::Memory;
use log::{debug, warn};
use pci_host::{BAR0, Function, MSI_WINDOW, Wire, iova};
use pci_spec::{self as spec, Bdf};
use pcie_link::ats::Translation;
use pcie_link::tlp::{self, Completion, CplStatus, DecodeError, Request};
use pcie_link::{Host, ROOT};
use std::cell::{RefCell, RefMut};
use std::fmt;
use std::rc::Rc;

/// Cycles a request waits for its completion, unless `set_completion_timeout`
/// says otherwise.
const CPL_TIMEOUT: u64 = 1000;
const CLKREQ_LIMIT: u64 = 1 << 26;

pub const EP_BDF: Bdf = Bdf::new(1, 0, 0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RcError {
    Timeout,
    Mismatch(Completion),
    Malformed(DecodeError),
}

impl fmt::Display for RcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => write!(f, "completion timeout"),
            Self::Mismatch(cpl) => write!(f, "unexpected completion: {cpl}"),
            Self::Malformed(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for RcError {}

/// The root complex above each of a chip's links. Requests go on the
/// selected link, link 0 unless `select` picks another.
#[derive(Debug)]
pub struct RootComplex<C> {
    ep: Endpoint<C>,
    next_tag: u8,
    cycle: u64,
    stall: fn(u64) -> bool,
    completion_timeout: u64,
    link: usize,
    upstream: Vec<Upstream>,
}

/// What a link's requests reach.
#[derive(Debug, Default)]
pub struct Upstream {
    pub memory: Memory,
    msis: Vec<u32>,
    pub ta: TranslationAgent,
    /// The header of each request the device sent, once `record` is on.
    pub requests: Vec<[u32; 4]>,
    /// Keep what the device asks of the host, in `requests` and `ta`, for a
    /// test to look at.
    pub record: bool,
}

/// The root complex's Translation Agent: the translations it gives to
/// each requester, and, once its `Upstream` records, what the device does
/// with them. Translated addresses are addresses in `memory`.
#[derive(Debug, Default)]
pub struct TranslationAgent {
    /// Each translation, of the range at an untranslated address that its
    /// size aligns.
    pub translations: Vec<(Bdf, u64, Translation)>,
    /// Translation Requests get Unsupported Request.
    pub unsupported: bool,
    /// The pages Translation Requests asked for, and whether for writing.
    pub requests: Vec<(Bdf, u64, bool)>,
    /// The accesses at translated addresses: their length, and whether a
    /// write.
    pub accesses: Vec<(Bdf, u64, usize, bool)>,
    /// The `ITag`s each Invalidate Completion completed.
    pub completions: Vec<(Bdf, u32)>,
}

impl TranslationAgent {
    pub fn map(&mut self, requester: Bdf, addr: u64, translation: Translation) {
        self.translations.push((requester, addr, translation));
    }

    pub fn unmap(&mut self, requester: Bdf, addr: u64) {
        self.translations
            .retain(|&(r, a, _)| (r, a) != (requester, addr));
    }

    fn translate(&self, requester: Bdf, addr: u64) -> Translation {
        let found = self
            .translations
            .iter()
            .find(|&&(r, a, t)| r == requester && (a..a + t.size).contains(&addr));
        found.map_or(Translation::NONE, |&(_, _, t)| t)
    }
}

impl<C: Chip> RootComplex<C> {
    pub fn new(chip: C) -> Self {
        Self {
            ep: Endpoint::new(chip),
            next_tag: 0,
            cycle: 4,
            stall: |_| false,
            completion_timeout: CPL_TIMEOUT,
            link: 0,
            upstream: C::LINKS.iter().map(|_| Upstream::default()).collect(),
        }
    }

    pub const fn select(&mut self, link: usize) {
        self.link = link;
    }

    /// The selected link's.
    pub fn upstream(&mut self) -> &mut Upstream {
        &mut self.upstream[self.link]
    }

    pub const fn chip(&mut self) -> &mut C {
        self.ep.chip()
    }

    pub const fn eth(&mut self) -> &mut eth::Link {
        &mut self.ep.eth
    }

    pub fn set_stalls(&mut self, stall: fn(u64) -> bool) {
        self.stall = stall;
    }

    /// Cycles a request waits for its completion before it fails.
    pub const fn set_completion_timeout(&mut self, cycles: u64) {
        self.completion_timeout = cycles;
    }

    /// Keeps what the device asks of each link's host; see `Upstream::record`.
    pub fn record(&mut self) {
        self.upstream.iter_mut().for_each(|u| u.record = true);
    }

    pub fn reset(&mut self) {
        self.ep.reset();
        self.cycle += 4;
        self.upstream.iter_mut().for_each(|u| u.msis.clear());
        debug!("endpoint reset");
    }

    /// Resets the selected link.
    pub fn reset_link(&mut self) {
        self.ep.reset_link(self.link);
        self.cycle += 4;
        self.upstream().msis.clear();
        debug!("link {} reset", self.link);
    }

    pub fn post(&mut self, req: &Request) {
        assert!(req.is_posted(), "{req} expects a completion");
        let tag = self.next_tag();
        let tx = req.encode(ROOT, tag);
        debug!("-> {req}  tag {tag}  {tx:08x?}");
        self.exchange(&[&tx], 0);
    }

    /// The completion of `req`; of a read completed in several, one with
    /// all their data and the first's Byte Count and Lower Address, failed
    /// if one did.
    pub fn request(&mut self, req: &Request) -> Result<Completion, RcError> {
        assert!(!req.is_posted(), "{req} gets no completion");
        let tag = self.next_tag();
        let tx = req.encode(ROOT, tag);
        debug!("-> {req}  tag {tag}  {tx:08x?}");
        let start = self.cycle;
        let rx = self.exchange(&[&tx], 1).filter(|rx| !rx.is_empty());
        let rx = rx.ok_or_else(|| {
            warn!("completion timeout for {req}");
            RcError::Timeout
        })?;
        let cycles = self.cycle - start;
        let mut whole: Option<Completion> = None;
        for tlp in rx {
            let cpl = Completion::decode(&tlp).map_err(RcError::Malformed)?;
            if cpl.tag != tag || cpl.requester != ROOT {
                return Err(RcError::Mismatch(cpl));
            }
            debug!("<- {cpl}  ({cycles} cycles)");
            match &mut whole {
                None => whole = Some(cpl),
                Some(w) => {
                    if cpl.status != CplStatus::Success {
                        w.status = cpl.status;
                    }
                    w.data.extend(cpl.data);
                }
            }
        }
        Ok(whole.unwrap())
    }

    const fn next_tag(&mut self) -> u8 {
        let tag = self.next_tag;
        self.next_tag = tag.wrapping_add(1);
        tag
    }

    pub fn send_tlp(&mut self, tlp: &[u32]) -> Option<Vec<u32>> {
        self.send_tlps(&[tlp], 1)?.pop()
    }

    pub fn send_tlps<T: AsRef<[u32]>>(
        &mut self,
        tlps: &[T],
        replies: usize,
    ) -> Option<Vec<Vec<u32>>> {
        let tlps: Vec<&[u32]> = tlps.iter().map(AsRef::as_ref).collect();
        for tlp in &tlps {
            debug!("-> {tlp:08x?}");
        }
        self.exchange(&tlps, replies)
    }

    /// Sends `tx` and runs, at least a cycle, until `replies` completions
    /// are back and the device no longer needs its clock, serving the
    /// device's own requests meanwhile. None if the completions do not come.
    fn exchange(&mut self, tx: &[&[u32]], replies: usize) -> Option<Vec<Vec<u32>>> {
        for tlp in tx {
            self.ep.send(self.link, tlp.to_vec());
        }
        let mut rx: Vec<Vec<u32>> = Vec::new();
        let start = self.cycle;
        while self.cycle == start || rx.len() < replies || self.ep.busy() {
            let elapsed = self.cycle - start;
            if rx.len() < replies && elapsed > self.completion_timeout {
                self.ep.flush_trace();
                return None;
            }
            if elapsed > CLKREQ_LIMIT {
                warn!("device still busy after {CLKREQ_LIMIT} cycles");
                break;
            }
            let stall = (self.stall)(self.cycle);
            let out = self.ep.cycle(stall);
            self.cycle += 1;
            for (link, tlp) in out.into_iter().enumerate() {
                let Some(tlp) = tlp else { continue };
                if !tlp::is_completion(&tlp) {
                    let upstream = &mut self.upstream[link];
                    if upstream.record {
                        upstream.requests.push(tlp::header(&tlp));
                    }
                    for cpl in pcie_link::serve(upstream, &tlp) {
                        self.ep.send(link, cpl);
                    }
                } else if link == self.link {
                    rx.push(tlp);
                } else {
                    warn!("link {link}: unexpected completion {tlp:08x?}");
                }
            }
        }
        self.ep.flush_trace();
        Some(rx)
    }

    pub fn run(&mut self) {
        self.exchange(&[], 0);
    }

    /// Reads `data` from memory at `addr`, a request for each 4 KiB page;
    /// all ones where one fails.
    pub fn mmio_read(&mut self, addr: u64, data: &mut [u8]) {
        for (at, bytes) in tlp::pages(addr, data.len()) {
            let n = bytes.len();
            let cpl = self.request(&Request::read(at, n));
            let cpl = cpl.ok().filter(|c| c.status == CplStatus::Success);
            match cpl.and_then(|c| c.bytes(at, n)) {
                Some(read) => data[bytes].copy_from_slice(&read),
                None => data[bytes].fill(0xff),
            }
        }
    }

    /// Writes `data` to memory at `addr`, a request for each 4 KiB page.
    pub fn mmio_write(&mut self, addr: u64, data: &[u8]) {
        for (at, bytes) in tlp::pages(addr, data.len()) {
            self.post(&Request::write(at, &data[bytes]));
        }
    }

    /// All ones if the read fails.
    pub fn cfg_read_of(&mut self, f: u8, reg: u16) -> u32 {
        let bdf = Bdf { devfn: f, ..EP_BDF };
        self.read(&Request::CfgRd { bdf, reg, be: 0xf })
    }

    pub fn cfg_write_of(&mut self, f: u8, reg: u16, be: u8, data: u32) {
        let bdf = Bdf { devfn: f, ..EP_BDF };
        let req = Request::CfgWr { bdf, reg, be, data };
        match self.request(&req) {
            Ok(cpl) if cpl.status != CplStatus::Success => {
                debug!("{req} failed: {:?}", cpl.status);
            }
            Ok(_) => {}
            Err(e) => warn!("{req}: {e}"),
        }
    }

    fn read(&mut self, req: &Request) -> u32 {
        match self.request(req) {
            Ok(Completion {
                status: CplStatus::Success,
                data,
                ..
            }) if data.len() == 1 => data[0],
            Ok(cpl) => {
                debug!("{req} failed: {:?}", cpl.status);
                !0
            }
            Err(e) => {
                warn!("{req}: {e}");
                !0
            }
        }
    }
}

impl Host for Upstream {
    fn read(&mut self, _: Bdf, addr: u64, data: &mut [u8]) -> bool {
        let read = self.memory.read(addr, data);
        if let Err(e) = &read {
            warn!("device read: {e}");
        }
        read.is_ok()
    }

    fn write(&mut self, _: Bdf, addr: u64, data: &[u8]) {
        if let Err(e) = self.memory.write(addr, data) {
            warn!("device write: {e}");
        }
    }

    fn is_msi(&self, addr: u64) -> bool {
        MSI_WINDOW.contains(&addr)
    }

    fn msi(&mut self, _: u64, data: u32) {
        self.msis.push(data);
    }

    fn translate(&mut self, requester: Bdf, addr: u64, write: bool) -> Option<Translation> {
        if self.record {
            self.ta.requests.push((requester, addr, write));
        }
        (!self.ta.unsupported).then(|| self.ta.translate(requester, addr))
    }

    fn read_translated(&mut self, requester: Bdf, addr: u64, data: &mut [u8]) -> bool {
        if self.record {
            self.ta.accesses.push((requester, addr, data.len(), false));
        }
        self.read(requester, addr, data)
    }

    fn write_translated(&mut self, requester: Bdf, addr: u64, data: &[u8]) {
        if self.record {
            self.ta.accesses.push((requester, addr, data.len(), true));
        }
        self.write(requester, addr, data);
    }

    fn invalidated(&mut self, requester: Bdf, itags: u32) {
        if self.record {
            self.ta.completions.push((requester, itags));
        }
    }
}

/// The selected link's function, which reaches the RAM at `HOST` that
/// `memory` maps at `IOVA`.
impl<C: Chip> Function for RootComplex<C> {
    fn cfg_read(&mut self, reg: u16) -> u32 {
        self.cfg_read_of(0, reg)
    }

    fn cfg_write(&mut self, reg: u16, be: u8, data: u32) {
        self.cfg_write_of(0, reg, be, data);
    }

    fn mem_read(&mut self, addr: u64, be: u8) -> u32 {
        self.read(&Request::mem_rd(addr, be))
    }

    fn mem_write(&mut self, addr: u64, be: u8, data: u32) {
        self.post(&Request::mem_wr(addr, be, data));
    }

    fn ram_read(&mut self, addr: u64, data: &mut [u8]) {
        self.upstream().memory.read(iova(addr), data).unwrap();
    }

    fn ram_write(&mut self, addr: u64, data: &[u8]) {
        self.upstream().memory.write(iova(addr), data).unwrap();
    }

    fn take_msis(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.upstream().msis)
    }
}

impl<C: Chip> Wire for RootComplex<C> {
    fn arrive(&mut self, frame: &[u8]) {
        self.ep.eth.push(frame.to_vec());
        self.run();
    }

    fn sent(&mut self) -> Vec<Vec<u8>> {
        self.ep.eth.take()
    }
}

/// A function of a chip whose root complex is shared, as the function's
/// driver has it.
///
/// The port has the function's BAR0 at `BAR0`: PF n's is n times its size
/// past that on the link, and a VF's in its PF's VF BAR0.
///
/// A VF's Vendor and Device IDs read 0xffff and its BARs 0, its PF's
/// SR-IOV capability giving them (PCI Express Base 6.0, 9.3.4.1): as
/// vfio-pci does, the port reads them from there.
#[derive(Debug)]
pub struct Port<C> {
    rc: Rc<RefCell<RootComplex<C>>>,
    link: usize,
    function: u8,
    /// BAR0 of a function but the first, as its driver wrote it.
    bar0: u32,
}

impl<C: Chip> Port<C> {
    /// The first PF on each of the chip's links.
    pub fn all(rc: RootComplex<C>) -> Vec<Self> {
        let rc = Rc::new(RefCell::new(rc));
        (0..C::LINKS.len())
            .map(|link| Self {
                rc: Rc::clone(&rc),
                link,
                function: 0,
                bar0: 0,
            })
            .collect()
    }

    /// Function `n` of the port's link, with VFs from `VF_BAR0` once
    /// enabled.
    #[must_use]
    pub fn function(&self, n: u8) -> Self {
        Self {
            rc: Rc::clone(&self.rc),
            link: self.link,
            function: n,
            bar0: 0,
        }
    }

    /// The register `reg` of PF `pf`'s SR-IOV capability.
    fn sriov(&self, pf: u8, reg: u16) -> u32 {
        let mut rc = self.rc();
        let cap = spec::find_ext_cap(|r| rc.cfg_read_of(pf, r), spec::EXT_CAP_SRIOV);
        rc.cfg_read_of(pf, cap.expect("an SR-IOV capability") + reg)
    }

    /// The PF the port's function is, or is a VF of, and then which.
    fn locate(&self) -> (u8, Option<usize>) {
        let at = config::locate(C::LINKS[self.link], self.function.into());
        let (pf, vf) = at.expect("a function of the link");
        (pf as u8, vf)
    }

    /// BAR0's size, in each of the link's functions.
    fn bar0_size(&self) -> u64 {
        C::LINKS[self.link][0].bar0_size
    }

    /// The root complex, with the port's link selected.
    pub fn rc(&self) -> RefMut<'_, RootComplex<C>> {
        let mut rc = self.rc.borrow_mut();
        rc.select(self.link);
        rc
    }

    fn bar(&self, addr: u64) -> u64 {
        let size = self.bar0_size();
        let Some(off) = addr.checked_sub(BAR0).filter(|&off| off < size) else {
            return addr;
        };
        off + match self.locate() {
            (pf, None) => BAR0 + u64::from(pf) * size,
            (pf, Some(vf)) => u64::from(self.sriov(pf, spec::sriov::VF_BAR0)) + vf as u64 * size,
        }
    }
}

impl<C: Chip> Function for Port<C> {
    fn cfg_read(&mut self, reg: u16) -> u32 {
        let (pf, vf) = self.locate();
        match reg {
            spec::ID if vf.is_some() => {
                let vendor = self.rc().cfg_read_of(pf, spec::ID) & 0xffff;
                self.sriov(pf, spec::sriov::VF_DEVICE) & 0xffff_0000 | vendor
            }
            spec::BAR0 if self.function != 0 => self.bar0 & !(self.bar0_size() as u32 - 1),
            _ => self.rc().cfg_read_of(self.function, reg),
        }
    }

    fn cfg_write(&mut self, reg: u16, be: u8, data: u32) {
        let f = self.function;
        if f != 0 && reg == spec::BAR0 {
            let mask = tlp::byte_mask(be);
            self.bar0 = self.bar0 & !mask | data & mask;
            if let (pf, None) = self.locate() {
                let bar0 = BAR0 as u32 + u32::from(pf) * self.bar0_size() as u32;
                self.rc().cfg_write_of(f, reg, 0xf, bar0);
            }
        } else {
            self.rc().cfg_write_of(f, reg, be, data);
        }
    }

    fn mem_read(&mut self, addr: u64, be: u8) -> u32 {
        let addr = self.bar(addr);
        self.rc().mem_read(addr, be)
    }

    fn mem_write(&mut self, addr: u64, be: u8, data: u32) {
        let addr = self.bar(addr);
        self.rc().mem_write(addr, be, data);
    }

    fn ram_read(&mut self, addr: u64, data: &mut [u8]) {
        self.rc().ram_read(addr, data);
    }

    fn ram_write(&mut self, addr: u64, data: &[u8]) {
        self.rc().ram_write(addr, data);
    }

    fn take_msis(&mut self) -> Vec<u32> {
        self.rc().take_msis()
    }
}

impl<C: Chip> Wire for Port<C> {
    fn arrive(&mut self, frame: &[u8]) {
        self.rc().arrive(frame);
    }

    fn sent(&mut self) -> Vec<Vec<u8>> {
        self.rc().sent()
    }
}
