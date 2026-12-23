//! `gemm0` as a model, loosely timed: what each command computes, and an
//! estimate of the cycles it takes. A run of commands that needs nothing of
//! the host is done at once, and the time it took is counted.
//!
//! The engine does one command at a time, and one transfer, so a program
//! takes the sum of its commands' cycles and its transfers'.

use crate::regs::{
    BASE_HI, BASE_LO, CTRL, CTRL_START_MASK, PROG, STATUS, STATUS_BUSY_MASK, STATUS_DONE_MASK,
    STATUS_ERROR_MASK, VERSION, VERSION_RESET,
};
use ohm_sim::Links;
use ohm_sim::axi::{Burst, Op, Response};
use ohm_sim::bridge::{Access, Bus};
use ohm_sim::model::{CYCLE, Events, Model, Time};
use std::collections::VecDeque;

/// The products it makes a cycle.
const LANES: u64 = 8;
/// To decode a command, or to take a beat that came.
const STEP: u64 = 1;
/// To read both beats of a MAC from the scratchpad, which has one port.
const READS: u64 = 2;

/// The DWs of a beat, the products of a MAC, and the scratchpad's beats.
const DWS: usize = 16;
const PRODUCTS: u64 = 64;
const PAD: usize = 256;

type Beat = [u32; DWS];

#[derive(Debug)]
pub struct Gemm0 {
    base: [u32; 2],
    prog: u32,
    status: u32,
    pad: Vec<Beat>,
    sums: Beat,
    /// The commands of the beat fetched last still to do, and the next beat.
    commands: VecDeque<u64>,
    pc: u32,
    err: bool,
    /// What the transfer under way is for.
    transfer: Option<Transfer>,
    events: Events<Event>,
}

#[derive(Clone, Copy, Debug)]
enum Transfer {
    Fetch,
    Load(usize),
    Store,
}

#[derive(Debug)]
enum Event {
    Burst(Burst),
    Finish,
}

const fn cycles(n: u64) -> Time {
    Time::ps(n * CYCLE.as_ps())
}

impl Model for Gemm0 {
    const LINKS: Links = crate::LINKS;

    fn new(_plusargs: &[&str]) -> Self {
        Self {
            base: [0; 2],
            prog: 0,
            status: 0,
            pad: vec![[0; DWS]; PAD],
            sums: [0; DWS],
            commands: VecDeque::new(),
            pc: 0,
            err: false,
            transfer: None,
            events: Events::default(),
        }
    }

    fn run(&mut self, now: Time, links: &mut [Bus]) -> Option<Time> {
        let bus = &mut links[0];
        if bus.in_reset() {
            *self = Self::new(&[]);
            return None;
        }
        while let Some(access) = bus.access() {
            let read = self.access(now, &access);
            bus.respond(Ok(vec![read]));
        }
        while let Some(response) = bus.completion() {
            self.transferred(response);
            self.go(now + cycles(STEP));
        }
        while let Some(event) = self.events.take(now) {
            match event {
                Event::Burst(burst) => bus.burst(burst),
                Event::Finish => {
                    self.status = self.status & !STATUS_BUSY_MASK
                        | if self.err {
                            STATUS_ERROR_MASK
                        } else {
                            STATUS_DONE_MASK
                        };
                    bus.interrupt(0, 0);
                }
            }
        }
        self.events.next()
    }
}

impl Gemm0 {
    /// Makes `access` of the registers; returns what a read of them has.
    fn access(&mut self, now: Time, access: &Access) -> u32 {
        let op = &access.op;
        match access.offset {
            VERSION => return VERSION_RESET,
            BASE_LO => self.base[0] = op.on(self.base[0]),
            BASE_HI => self.base[1] = op.on(self.base[1]),
            PROG => self.prog = op.on(self.prog),
            CTRL if op.on(0) & CTRL_START_MASK != 0 && self.status & STATUS_BUSY_MASK == 0 => {
                self.status |= STATUS_BUSY_MASK;
                (self.err, self.pc) = (false, self.prog);
                self.sums = [0; DWS];
                self.commands.clear();
                self.go(now + cycles(STEP));
            }
            STATUS => {
                let status = self.status;
                self.status &= !(op.on(0) & (STATUS_DONE_MASK | STATUS_ERROR_MASK));
                return status;
            }
            _ => return 0,
        }
        match access.offset {
            BASE_LO => self.base[0],
            BASE_HI => self.base[1],
            PROG => self.prog,
            _ => 0,
        }
    }

    /// Takes the beat of the transfer that `response` ends; zeros, of one
    /// that failed.
    fn transferred(&mut self, response: Response) {
        self.err |= response.result.is_err();
        let mut beat = [0; DWS];
        for (to, from) in beat.iter_mut().zip(response.result.unwrap_or_default()) {
            *to = from;
        }
        match self.transfer.take() {
            Some(Transfer::Fetch) => {
                let command = |c: &[u32]| u64::from(c[1]) << 32 | u64::from(c[0]);
                self.commands = beat.chunks(2).map(command).collect();
            }
            Some(Transfer::Load(at)) => self.pad[at] = beat,
            Some(Transfer::Store) => self.sums = [0; DWS],
            None => {}
        }
    }

    /// Goes on from `time`, up to a transfer or the program's end.
    fn go(&mut self, mut time: Time) {
        while let Some(command) = self.commands.pop_front() {
            let field = |at: u32| (command >> at & 0xff) as usize;
            let host = (command >> 16) as u32;
            time = time + cycles(STEP);
            match command & 0xf {
                1 => return self.start(time, host, Transfer::Load(field(8))),
                2 => {
                    let dot = dot(&self.pad[field(8)], &self.pad[field(16)]);
                    let sum = &mut self.sums[field(4) & 0xf];
                    *sum = sum.wrapping_add_signed(dot);
                    time = time + cycles(READS + PRODUCTS / LANES);
                }
                3 => return self.start(time, host, Transfer::Store),
                op => {
                    self.err |= op != 0;
                    return self.events.at(time, Event::Finish);
                }
            }
        }
        let pc = self.pc;
        self.pc = pc.wrapping_add(1);
        self.start(time, pc, Transfer::Fetch);
    }

    /// Makes `transfer`, of the host's beat `beat`, at `time`.
    fn start(&mut self, time: Time, beat: u32, transfer: Transfer) {
        self.transfer = Some(transfer);
        let op = if matches!(transfer, Transfer::Store) {
            Op::write(self.sums.to_vec())
        } else {
            Op::Read(DWS)
        };
        let base = u64::from(self.base[1]) << 32 | u64::from(self.base[0]);
        let burst = Burst {
            id: 0,
            user: 0,
            addr: base.wrapping_add(u64::from(beat) * 64),
            op,
        };
        self.events.at(time, Event::Burst(burst));
    }
}

/// The products of `a` and `b`, bytes by bytes, signed, and summed.
fn dot(a: &Beat, b: &Beat) -> i32 {
    let bytes = |beat: &Beat| beat.map(|dw| dw.to_le_bytes().map(|b| i32::from(b.cast_signed())));
    let pairs = bytes(a).into_iter().flatten().zip(bytes(b).into_iter().flatten());
    pairs.map(|(a, b)| a * b).sum()
}
