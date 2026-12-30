use crate::mem::Memory;
use log::{debug, warn};
use ohm_sim::config;
use ohm_sim::endpoint::{Endpoint, Simulated};
use ohm_sim::eth;
use ohm_sim::model::{CYCLE, Time};
use pci_spec::ats::Translation;
use pci_spec::{self as spec, Bdf};
use pci_testing::{BAR0, Function, MSI_WINDOW, Wire, iova};
use pcie_link::ROOT;
use pcie_link::tlp::{self, Completion, CplStatus, DecodeError, Request};
use std::cell::{RefCell, RefMut};
use std::collections::VecDeque;
use std::fmt;
use std::rc::Rc;

/// Cycles a request waits for its completion: longer than the device's own
/// reads, 32 of 512 bytes, take the 64-bit link ahead of it.
const CPL_TIMEOUT: u64 = 5000;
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
    /// Whether each cycle stalls, if any may.
    stall: Option<fn(u64) -> bool>,
    link: usize,
    upstream: Vec<Upstream>,
    /// Cycles from a request of the device's to its completion.
    latency: u64,
    /// The completions to come, each with its cycle and link.
    completions: VecDeque<(u64, usize, Vec<u32>)>,
}

/// What a link's requests reach.
#[derive(Debug, Default)]
pub struct Upstream {
    pub memory: Memory,
    msis: Vec<u32>,
    pub ta: TranslationAgent,
    /// The header of each request the device sent.
    pub requests: Vec<[u32; 4]>,
}

/// The root complex's Translation Agent: the translations it gives to
/// each requester, and what the device does with them. Translated
/// addresses are addresses in `memory`.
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

impl<C: Simulated> RootComplex<C> {
    pub fn new(chip: C) -> Self {
        Self {
            ep: Endpoint::new(chip),
            next_tag: 0,
            cycle: 4,
            stall: None,
            link: 0,
            upstream: C::LINKS.iter().map(|_| Upstream::default()).collect(),
            latency: 0,
            completions: VecDeque::new(),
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

    /// The time, in cycles.
    pub const fn cycle(&self) -> u64 {
        self.cycle
    }

    /// The time, a cycle of the links' user clock taking `CYCLE`.
    pub const fn time(&self) -> Time {
        Time::ps(self.cycle * CYCLE.as_ps())
    }

    pub const fn eth(&mut self) -> &mut eth::Link {
        &mut self.ep.eth
    }

    pub fn set_stalls(&mut self, stall: fn(u64) -> bool) {
        self.stall = Some(stall);
    }

    /// Completes each request of the device's `cycles` after it comes, as a
    /// host's memory does; at once, unless set.
    pub const fn set_latency(&mut self, cycles: u64) {
        self.latency = cycles;
    }

    pub fn reset(&mut self) {
        self.ep.reset();
        self.cycle += 4;
        self.upstream.iter_mut().for_each(|u| u.msis.clear());
        self.completions.clear();
        debug!("endpoint reset");
    }

    /// Resets the selected link.
    pub fn reset_link(&mut self) {
        self.ep.reset_link(self.link);
        self.cycle += 4;
        self.lose_link();
        debug!("link {} reset", self.link);
    }

    /// Holds the selected link in reset until `release_link`, while the
    /// others run.
    pub fn hold_link(&mut self) {
        self.ep.hold_link(self.link);
        self.lose_link();
        debug!("link {} held in reset", self.link);
    }

    pub fn release_link(&mut self) {
        self.ep.release_link(self.link);
        debug!("link {} out of reset", self.link);
    }

    /// Loses what is on its way to the selected link.
    fn lose_link(&mut self) {
        self.upstream().msis.clear();
        let link = self.link;
        self.completions.retain(|&(_, l, _)| l != link);
    }

    /// Puts the posted `req` on the selected link, for the cycles run next.
    pub fn queue(&mut self, req: &Request) {
        assert!(req.is_posted(), "{req} expects a completion");
        let tag = self.next_tag();
        self.ep.send(self.link, req.encode(ROOT, tag));
    }

    /// Whether the device needs its clock, for what it does or what is on a
    /// link.
    pub fn busy(&self) -> bool {
        self.ep.busy() || !self.completions.is_empty()
    }

    /// Runs `cycles` cycles, whether or not the device needs its clock.
    pub fn run_for(&mut self, cycles: u64) {
        let end = self.cycle + cycles;
        while self.cycle < end {
            for (link, tlp) in self.step() {
                warn!("link {link}: unexpected completion {tlp:08x?}");
            }
            self.skip(end);
        }
        self.ep.flush_trace();
    }

    /// Runs until the device no longer needs its clock, and gives the cycles
    /// that took; None if it still does after `most`.
    pub fn finish(&mut self, most: u64) -> Option<u64> {
        let start = self.cycle;
        while self.busy() {
            if self.cycle - start >= most {
                return None;
            }
            for (link, tlp) in self.step() {
                warn!("link {link}: unexpected completion {tlp:08x?}");
            }
            if self.busy() {
                self.skip(start + most);
            }
        }
        self.ep.flush_trace();
        Some(self.cycle - start)
    }

    /// Skips to the next cycle in which something happens, or to `end`.
    fn skip(&mut self, end: u64) {
        let next = self.completions.front().map_or(end, |c| c.0.min(end));
        let cycles = next.saturating_sub(self.cycle).min(self.ep.wait());
        if cycles > 0 && self.stall.is_none() {
            self.ep.skip(cycles);
            self.cycle += cycles;
        }
    }

    /// A cycle, in which the device's requests are served; returns the
    /// completions it sent, each with its link.
    fn step(&mut self) -> Vec<(usize, Vec<u32>)> {
        while let Some((_, link, cpl)) = self.completions.pop_front_if(|c| c.0 <= self.cycle) {
            self.ep.send(link, cpl);
        }
        let stall = self.stall.is_some_and(|stall| stall(self.cycle));
        let out = self.ep.cycle(stall);
        self.cycle += 1;
        let mut sent = Vec::new();
        for (link, tlp) in out {
            if tlp::is_completion(&tlp) {
                sent.push((link, tlp));
                continue;
            }
            let upstream = &mut self.upstream[link];
            upstream.requests.push(tlp::header(&tlp));
            for cpl in pcie_link::serve(upstream, &tlp) {
                if self.latency == 0 {
                    self.ep.send(link, cpl);
                } else {
                    self.completions
                        .push_back((self.cycle + self.latency, link, cpl));
                }
            }
        }
        sent
    }

    pub fn post(&mut self, req: &Request) {
        assert!(req.is_posted(), "{req} expects a completion");
        let tag = self.next_tag();
        let tx = req.encode(ROOT, tag);
        debug!("-> {req}  tag {tag}  {tx:08x?}");
        self.exchange(&[&tx], 0, true);
    }

    /// The completion of `req`; of a read completed in several, one with
    /// all their data and the first's Byte Count and Lower Address, failed
    /// if one did.
    pub fn request(&mut self, req: &Request) -> Result<Completion, RcError> {
        self.complete(req, true)
    }

    /// `request`, back as soon as its completion is, whatever the device is
    /// still doing.
    pub fn request_amid(&mut self, req: &Request) -> Result<Completion, RcError> {
        self.complete(req, false)
    }

    fn complete(&mut self, req: &Request, settle: bool) -> Result<Completion, RcError> {
        assert!(!req.is_posted(), "{req} gets no completion");
        let tag = self.next_tag();
        let tx = req.encode(ROOT, tag);
        debug!("-> {req}  tag {tag}  {tx:08x?}");
        let start = self.cycle;
        let rx = self.exchange(&[&tx], 1, settle).filter(|rx| !rx.is_empty());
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
        self.exchange(&tlps, replies, true)
    }

    /// Sends `tx` and runs, at least a cycle, until `replies` completions
    /// are back and, to `settle`, the device no longer needs its clock,
    /// serving the device's own requests meanwhile. None if the completions
    /// do not come.
    fn exchange(&mut self, tx: &[&[u32]], replies: usize, settle: bool) -> Option<Vec<Vec<u32>>> {
        for tlp in tx {
            self.ep.send(self.link, tlp.to_vec());
        }
        let mut rx: Vec<Vec<u32>> = Vec::new();
        let start = self.cycle;
        while self.cycle == start || rx.len() < replies || (settle && self.busy()) {
            if self.cycle != start {
                let most = if rx.len() < replies {
                    CPL_TIMEOUT
                } else {
                    CLKREQ_LIMIT
                };
                self.skip(start + most + 1);
            }
            let elapsed = self.cycle - start;
            if rx.len() < replies && elapsed > CPL_TIMEOUT {
                self.ep.flush_trace();
                return None;
            }
            if elapsed > CLKREQ_LIMIT {
                warn!("device still busy after {CLKREQ_LIMIT} cycles");
                break;
            }
            for (link, tlp) in self.step() {
                if link == self.link {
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
        self.exchange(&[], 0, true);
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

impl pcie_link::Upstream for Upstream {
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
        self.ta.requests.push((requester, addr, write));
        (!self.ta.unsupported).then(|| self.ta.translate(requester, addr))
    }

    fn read_translated(&mut self, requester: Bdf, addr: u64, data: &mut [u8]) -> bool {
        self.ta.accesses.push((requester, addr, data.len(), false));
        self.read(requester, addr, data)
    }

    fn write_translated(&mut self, requester: Bdf, addr: u64, data: &[u8]) {
        self.ta.accesses.push((requester, addr, data.len(), true));
        self.write(requester, addr, data);
    }

    fn invalidated(&mut self, requester: Bdf, itags: u32) {
        self.ta.completions.push((requester, itags));
    }
}

/// The selected link's function, which reaches the RAM at `HOST` that
/// `memory` maps at `IOVA`.
impl<C: Simulated> Function for RootComplex<C> {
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

impl<C: Simulated> Wire for RootComplex<C> {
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

impl<C: Simulated> Port<C> {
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

    /// Where on the link `addr` of the port is: in its function's BAR0, or
    /// itself. A VF's takes configuration reads to find.
    pub fn bar(&self, addr: u64) -> u64 {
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

impl<C: Simulated> Function for Port<C> {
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

impl<C: Simulated> Wire for Port<C> {
    fn arrive(&mut self, frame: &[u8]) {
        self.rc().arrive(frame);
    }

    fn sent(&mut self) -> Vec<Vec<u8>> {
        self.rc().sent()
    }
}
