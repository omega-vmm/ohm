//! The Address Translation Cache (`PCIe` Base 6.0, chapter 10) of every
//! function whose ATS Enable is set, as `pcie_atc` keeps it.
//!
//! A request takes a translation from the cache, a page at a time; a miss
//! fetches one with a Translation Request first. A request goes untranslated
//! if its function's ATS is off or its Bus Master Enable clear, or the
//! translation it gets is unusable: none, Untranslated Access Only, or
//! without its permission. A UR turns the function's cache off until ATS
//! Enable is cleared.
//!
//! An Invalidate Request drops the overlapping translations at once, and
//! any outstanding Translation Request of its function, whose result then
//! goes unused. Each function gathers the `ITags` it has to complete into one
//! Invalidate Completion, sent once no request that took a translation is in
//! flight; meanwhile new requests wait, so none uses a translation that was
//! dropped.

use crate::config::MAX_FNS;
use pcie_link::tlp::CplStatus;

#[derive(Clone, Copy, Debug)]
struct Entry {
    func: u8,
    /// Page numbers, addresses' bits 63:12, and a mask of their low bits.
    page: u64,
    mask: u64,
    xlat: u64,
    read: bool,
    write: bool,
    untranslated: bool,
}

/// The Translation Request of a miss.
#[derive(Clone, Copy, Debug)]
struct Fetch {
    func: u8,
    page: u64,
    sent: bool,
    /// An Invalidate Request overtook it.
    stale: bool,
}

/// A request for the ATC to send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtcRequest {
    /// For one page, and for writing too.
    Translation {
        func: u8,
        page: u64,
    },
    Completion {
        func: u8,
        ta: u16,
        itags: u32,
    },
}

/// The mask of a range's size: with S, the ones up to the lowest clear bit
/// of its page number.
const fn size_mask(page: u64, s: bool) -> u64 {
    if s { page ^ page.wrapping_add(1) } else { 0 }
}

const fn bit(bits: u8, f: u8) -> bool {
    bits >> f & 1 != 0
}

#[derive(Debug)]
pub struct Atc {
    entries: Vec<Option<Entry>>,
    victim: usize,
    ur: u8,
    itags: [u32; MAX_FNS],
    ta: u16,
    fetch: Option<Fetch>,
    untranslated_once: bool,
}

impl Atc {
    pub fn new(entries: usize) -> Self {
        Self {
            entries: vec![None; entries],
            victim: 0,
            ur: 0,
            itags: [0; MAX_FNS],
            ta: 0,
            fetch: None,
            untranslated_once: false,
        }
    }

    fn invalidating(&self) -> bool {
        self.itags.iter().any(|&t| t != 0)
    }

    pub fn busy(&self) -> bool {
        self.fetch.is_some() || self.invalidating()
    }

    /// The address a request of `func` to `addr` goes to, and whether it is
    /// translated; `None` while it waits.
    pub fn translate(
        &mut self,
        func: u8,
        write: bool,
        addr: u64,
        ats_enable: u8,
        bus_master: u8,
    ) -> Option<(u64, bool)> {
        if self.invalidating() || self.fetch.is_some() {
            return None;
        }
        let on = bit(ats_enable, func) && !bit(self.ur, func) && !self.untranslated_once;
        let page = addr >> 12;
        let hit = self
            .entries
            .iter()
            .flatten()
            .rfind(|e| e.func == func && (page ^ e.page) & !e.mask == 0);
        if on && hit.is_none() && bit(bus_master, func) {
            self.fetch = Some(Fetch {
                func,
                page,
                sent: false,
                stale: false,
            });
            return None;
        }
        self.untranslated_once = false;
        let usable = hit.filter(|e| on && !e.untranslated && if write { e.write } else { e.read });
        Some(usable.map_or((addr, false), |e| {
            ((e.xlat | page & e.mask) << 12 | addr & 0xfff, true)
        }))
    }

    /// What to send: the lowest function's Invalidate Completion once no
    /// request that took a translation is `in_flight`, or a miss's
    /// Translation Request.
    pub fn request(&self, in_flight: bool, bus_master: u8) -> Option<AtcRequest> {
        if self.invalidating() {
            if in_flight {
                return None;
            }
            let func = self.itags.iter().position(|&t| t != 0)? as u8;
            let (ta, itags) = (self.ta, self.itags[usize::from(func)]);
            return Some(AtcRequest::Completion { func, ta, itags });
        }
        let f = self.fetch.filter(|f| !f.sent && bit(bus_master, f.func))?;
        Some(AtcRequest::Translation {
            func: f.func,
            page: f.page,
        })
    }

    /// `request` was sent.
    pub fn sent(&mut self, request: AtcRequest) {
        match request {
            AtcRequest::Completion { func, .. } => self.itags[usize::from(func)] = 0,
            AtcRequest::Translation { .. } => {
                if let Some(f) = &mut self.fetch {
                    f.sent = true;
                }
            }
        }
    }

    /// Each cycle: drops what functions whose ATS is off cached, and a
    /// Translation Request whose function stops mastering before it goes.
    pub fn update(&mut self, ats_enable: u8, bus_master: u8) {
        for e in &mut self.entries {
            if e.is_some_and(|e| !bit(ats_enable, e.func)) {
                *e = None;
            }
        }
        self.ur &= ats_enable;
        if self
            .fetch
            .is_some_and(|f| !f.sent && !bit(bus_master, f.func))
        {
            self.untranslated_once = true;
            self.fetch = None;
        }
    }

    /// An Invalidate Request to `func` from the TA `ta`: its `ITag`, and the
    /// range as its payload carries it.
    pub fn invalidate(&mut self, func: u8, ta: u16, itag: u8, range: u64) {
        let page = range >> 12;
        let mask = size_mask(page, range >> 11 & 1 != 0);
        for e in &mut self.entries {
            if e.is_some_and(|e| e.func == func && (e.page ^ page) & !(e.mask | mask) == 0) {
                *e = None;
            }
        }
        self.itags[usize::from(func) % MAX_FNS] |= 1 << (itag & 31);
        self.ta = ta;
        if let Some(f) = self.fetch.as_mut().filter(|f| f.func == func) {
            f.stale = true;
        }
    }

    /// The Translation Completion of the outstanding Translation Request:
    /// its status and its entry, as its two DWs on the link.
    pub fn complete(&mut self, status: CplStatus, entry: u64, ats_enable: u8) {
        let Some(f) = self.fetch.take() else { return };
        if status == CplStatus::Success && !f.stale && bit(ats_enable, f.func) && entry & 3 != 0 {
            let mask = size_mask(entry >> 12, entry >> 11 & 1 != 0);
            self.entries[self.victim] = Some(Entry {
                func: f.func,
                page: f.page & !mask,
                mask,
                xlat: entry >> 12 & !mask,
                read: entry & 1 != 0,
                write: entry & 2 != 0,
                untranslated: entry & 4 != 0,
            });
            self.victim = (self.victim + 1) % self.entries.len();
        } else {
            self.untranslated_once = true;
        }
        if !matches!(status, CplStatus::Success | CplStatus::CompleterAbort) {
            self.ur |= 1 << f.func;
        }
    }
}
