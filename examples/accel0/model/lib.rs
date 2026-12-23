//! `accel0` as a model: each function's scratch register and adder, and the
//! cycles of its clock until now.

use crate::regs::{CYCLES, MAGIC, MAGIC_RESET, OP_A, OP_B, SCRATCH, SUM, VERSION, VERSION_RESET};
use ohm_sim::Links;
use ohm_sim::axi::Op;
use ohm_sim::bridge::{Access, Bus};
use ohm_sim::model::{Model, Time};

/// Its clock's period.
const CLOCK: Time = Time::ns(4);

/// A function's registers.
#[derive(Clone, Copy, Debug, Default)]
struct Function {
    scratch: u32,
    op_a: u32,
    op_b: u32,
}

#[derive(Debug, Default)]
pub struct Accel0 {
    functions: [Function; 8],
    /// When its reset ended.
    start: Time,
}

impl Model for Accel0 {
    const LINKS: Links = crate::LINKS;

    fn new(_plusargs: &[&str]) -> Self {
        Self::default()
    }

    /// Answers each access to BAR0 at once.
    fn run(&mut self, now: Time, links: &mut [Bus]) -> Option<Time> {
        let bus = &mut links[0];
        if bus.in_reset() {
            *self = Self {
                start: now,
                ..Self::default()
            };
            return None;
        }
        for (f, function) in self.functions.iter_mut().enumerate() {
            if bus.fn_active() >> f & 1 == 0 {
                *function = Function::default();
            }
        }
        let cycles = (now - self.start).as_ps() / CLOCK.as_ps();
        while let Some(access) = bus.access() {
            let function = &mut self.functions[usize::from(access.func)];
            bus.respond(Ok(vec![function.access(&access, cycles as u32)]));
        }
        None
    }
}

impl Function {
    /// Makes `access`, and returns what a read of it has.
    fn access(&mut self, access: &Access, cycles: u32) -> u32 {
        if let Op::Write { data, strb } = &access.op {
            let register = match access.offset {
                SCRATCH => &mut self.scratch,
                OP_A => &mut self.op_a,
                OP_B => &mut self.op_b,
                _ => return 0,
            };
            for lane in (0..4).filter(|lane| strb[0] >> lane & 1 != 0) {
                let mask = 0xff << (8 * lane);
                *register = *register & !mask | data[0] & mask;
            }
            return 0;
        }
        match access.offset {
            MAGIC => MAGIC_RESET,
            VERSION => VERSION_RESET,
            SCRATCH => self.scratch,
            CYCLES => cycles,
            OP_A => self.op_a,
            OP_B => self.op_b,
            SUM => self.op_a.wrapping_add(self.op_b),
            _ => 0,
        }
    }
}
