use crate::chip::{Chip, ChipIn};
use crate::eth::Link;
use crate::mem::Memory;
use crate::tlp::{self, Completion, CplStatus, DeviceRequest, Request};
use log::{debug, warn};
use omega_host::{Function, MSI_WINDOW, Wire, iova};
use pcie_spec::Bdf;
use std::collections::VecDeque;
use std::fmt;

const CPL_TIMEOUT: u64 = 1000;
const CLKREQ_LIMIT: u64 = 1 << 26;
const TYPE_CPL: u32 = 0b01010;
const RCB: u64 = 64;

pub const EP_BDF: Bdf = Bdf::new(1, 0, 0);
pub const RC_BDF: Bdf = Bdf::new(0, 0, 0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RcError {
    Timeout,
    Mismatch(Completion),
    Malformed(String),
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

#[derive(Debug)]
pub struct RootComplex<C> {
    chip: C,
    next_tag: u8,
    cycle: u64,
    stall: fn(u64) -> bool,
    pub memory: Memory,
    pub link: Link,
    msis: Vec<u32>,
}

impl<C: Chip> RootComplex<C> {
    pub fn new(chip: C) -> Self {
        let mut rc = Self {
            chip,
            next_tag: 0,
            cycle: 0,
            stall: |_| false,
            memory: Memory::default(),
            link: Link::default(),
            msis: Vec::new(),
        };
        rc.reset();
        rc
    }

    pub const fn chip(&mut self) -> &mut C {
        &mut self.chip
    }

    pub fn set_stalls(&mut self, stall: fn(u64) -> bool) {
        self.stall = stall;
    }

    pub fn reset(&mut self) {
        let input = ChipIn {
            rst_n: false,
            ..Default::default()
        };
        for _ in 0..4 {
            self.chip.cycle(&input);
            self.cycle += 1;
        }
        self.msis.clear();
        self.link.reset();
        debug!("endpoint reset");
    }

    pub fn post(&mut self, req: Request) {
        assert!(req.is_posted(), "{req} expects a completion");
        let tag = self.next_tag();
        let tx = req.encode(RC_BDF, tag);
        debug!("-> {req}  tag {tag}  {tx:08x?}");
        self.exchange(&[&tx], 0);
    }

    pub fn request(&mut self, req: Request) -> Result<Completion, RcError> {
        assert!(!req.is_posted(), "{req} gets no completion");
        let tag = self.next_tag();
        let tx = req.encode(RC_BDF, tag);
        debug!("-> {req}  tag {tag}  {tx:08x?}");
        let start = self.cycle;
        let rx = self.exchange(&[&tx], 1).and_then(|mut rx| rx.pop());
        let rx = rx.ok_or_else(|| {
            warn!("completion timeout for {req}");
            RcError::Timeout
        })?;
        let cycles = self.cycle - start;
        let cpl = Completion::decode(&rx).map_err(RcError::Malformed)?;
        if cpl.tag != tag || cpl.requester != RC_BDF {
            return Err(RcError::Mismatch(cpl));
        }
        debug!("<- {cpl}  ({cycles} cycles)");
        Ok(cpl)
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

    /// Sends `tx` and runs until `replies` completions are back, the device
    /// no longer asks for its clock and the link is quiet, serving the
    /// device's own requests meanwhile. None if the completions do not come.
    fn exchange(&mut self, tx: &[&[u32]], replies: usize) -> Option<Vec<Vec<u32>>> {
        let mut queue: VecDeque<Vec<u32>> = tx.iter().map(|t| t.to_vec()).collect();
        let mut sent = 0;
        let mut rx: Vec<Vec<u32>> = Vec::new();
        let mut partial: Vec<u32> = Vec::new();
        let mut clkreq = true; // until the first cycle says otherwise
        let start = self.cycle;
        while !queue.is_empty()
            || rx.len() < replies
            || clkreq
            || !partial.is_empty()
            || self.link.busy()
        {
            let elapsed = self.cycle - start;
            if rx.len() < replies && elapsed > CPL_TIMEOUT {
                self.chip.flush_trace();
                return None;
            }
            if elapsed > CLKREQ_LIMIT {
                warn!("device still busy after {CLKREQ_LIMIT} cycles");
                break;
            }
            let stall = (self.stall)(self.cycle);
            let sending = !queue.is_empty() && !stall;
            let tlp = queue.front().map_or(&[][..], Vec::as_slice);
            let input = ChipIn {
                rst_n: true,
                rx_valid: sending,
                rx_sop: sending && sent == 0,
                rx_eop: sending && sent == tlp.len() - 1,
                rx_data: if sending { tlp[sent] } else { 0 },
                tx_ready: !stall,
                eth: self.link.input(),
            };
            let out = self.chip.cycle(&input);
            self.cycle += 1;
            clkreq = out.clkreq;
            self.link.output(input.eth, out.eth, clkreq);
            if sending && out.rx_ready {
                sent += 1;
                if sent == tlp.len() {
                    queue.pop_front();
                    sent = 0;
                }
            }
            if out.tx_valid && !stall {
                if out.tx_sop {
                    partial.clear();
                }
                partial.push(out.tx_data);
                if out.tx_eop {
                    let tlp = std::mem::take(&mut partial);
                    if tlp[0] >> 24 & 0x1f == TYPE_CPL {
                        rx.push(tlp);
                    } else {
                        self.serve(&tlp, &mut queue);
                    }
                }
            }
        }
        self.chip.flush_trace();
        Some(rx)
    }

    fn serve(&mut self, tlp: &[u32], queue: &mut VecDeque<Vec<u32>>) {
        let req = match DeviceRequest::decode(tlp) {
            Ok(req) => req,
            Err(e) => {
                warn!("dropped: {e}");
                return;
            }
        };
        debug!("<- {req}");
        match req {
            DeviceRequest::Write { addr, data } if MSI_WINDOW.contains(&addr) => {
                match <[u8; 4]>::try_from(data.as_slice()) {
                    Ok(b) => self.msis.push(u32::from_le_bytes(b)),
                    Err(_) => warn!("MSI with {} bytes of data", data.len()),
                }
            }
            DeviceRequest::Write { addr, data } => {
                if let Err(e) = self.memory.write(addr, &data) {
                    warn!("device write: {e}");
                }
            }
            DeviceRequest::Read {
                requester,
                tag,
                addr,
                len,
            } => {
                let mut data = vec![0; len];
                if let Err(e) = self.memory.read(addr, &mut data) {
                    warn!("device read: {e}");
                    let status = CplStatus::UnsupportedRequest;
                    queue.push_back(tlp::completion(
                        RC_BDF,
                        requester,
                        tag,
                        status,
                        len,
                        addr as u8,
                        &[],
                    ));
                    return;
                }
                // One completion up to each Read Completion Boundary.
                let mut at = 0;
                while at < len {
                    let a = addr + at as u64;
                    let n = ((RCB - a % RCB) as usize).min(len - at);
                    queue.push_back(tlp::completion(
                        RC_BDF,
                        requester,
                        tag,
                        CplStatus::Success,
                        len - at,
                        a as u8,
                        &data[at..at + n],
                    ));
                    at += n;
                }
            }
        }
    }

    pub fn run(&mut self) {
        self.exchange(&[], 0);
    }

    fn read(&mut self, req: Request) -> u32 {
        match self.request(req) {
            Ok(Completion {
                status: CplStatus::Success,
                data: Some(d),
                ..
            }) => d,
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

/// The endpoint, which reaches the RAM at `HOST` that `memory` maps at
/// `IOVA`.
impl<C: Chip> Function for RootComplex<C> {
    fn cfg_read(&mut self, reg: u16) -> u32 {
        self.read(Request::CfgRd {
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
        match self.request(req) {
            Ok(cpl) if cpl.status != CplStatus::Success => {
                debug!("{req} failed: {:?}", cpl.status);
            }
            Ok(_) => {}
            Err(e) => warn!("{req}: {e}"),
        }
    }

    fn mem_read(&mut self, addr: u64, be: u8) -> u32 {
        self.read(Request::MemRd { addr, be })
    }

    fn mem_write(&mut self, addr: u64, be: u8, data: u32) {
        self.post(Request::MemWr { addr, be, data });
    }

    fn ram_read(&mut self, addr: u64, data: &mut [u8]) {
        self.memory.read(iova(addr), data).unwrap();
    }

    fn ram_write(&mut self, addr: u64, data: &[u8]) {
        self.memory.write(iova(addr), data).unwrap();
    }

    fn take_msis(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.msis)
    }
}

impl<C: Chip> Wire for RootComplex<C> {
    fn arrive(&mut self, frame: &[u8]) {
        self.link.push(frame.to_vec());
        self.run();
    }

    fn sent(&mut self) -> Vec<Vec<u8>> {
        self.link.take()
    }
}
