//! gemm0 and its compiler's programs, by what they compute. These know the
//! engine's registers and its memory's layout, and nothing of its commands,
//! which a candidate of `ohm grade` may change with the compiler.

use gemm0::regs::*;
use ohm_test::rc::RootComplex;
use ohm_test::wide;
use pci_host::{BAR0, Function, HOST, HOST_SIZE, enable_msix, iova, pattern};
use pcie_link::tlp::Request;

type Top = wide::On<gemm0::Top>;

/// Cycles from a read of the host's memory to its data.
const LATENCY: u64 = 100;
/// More than any program should take.
const MOST: u64 = 2_000_000;
const BEAT: usize = 64;
const PAGE: usize = 4096;

/// A shape, and its program.
struct Gemm {
    m: usize,
    n: usize,
    k: usize,
    program: &'static str,
}

const SHAPES: [Gemm; 2] = [
    Gemm {
        m: 16,
        n: 16,
        k: 64,
        program: include_str!("../sw/16x16x64.hex"),
    },
    Gemm {
        m: 32,
        n: 16,
        k: 128,
        program: include_str!("../sw/32x16x128.hex"),
    },
];

impl Gemm {
    /// Where B, C and the program are in the engine's memory; A is first.
    const fn layout(&self) -> [usize; 3] {
        let b = (self.m * self.k).next_multiple_of(PAGE);
        let c = b + (self.n * self.k).next_multiple_of(PAGE);
        [b, c, c + (4 * self.m * self.n).next_multiple_of(PAGE)]
    }

    /// Multiplies `a`, by rows, and `b`, by columns, on the engine: C by
    /// rows, and the cycles that took.
    fn run(&self, rc: &mut RootComplex<Top>, a: &[u8], b: &[u8]) -> (Vec<i32>, u64) {
        let [b_at, c_at, program_at] = self.layout();
        let program: Vec<u8> = (self.program.lines())
            .flat_map(|l| {
                let command = u64::from_str_radix(l, 16).expect("a command, in hex");
                command.to_le_bytes()
            })
            .collect();
        assert!(
            program_at + program.len() <= HOST_SIZE as usize,
            "a program too long"
        );
        let host = |at: usize| HOST + at as u64;
        let base = iova(HOST);
        rc.mem_write(BAR0 + BASE_LO, 0xf, base as u32);
        rc.mem_write(BAR0 + BASE_HI, 0xf, (base >> 32) as u32);
        rc.mem_write(BAR0 + PROG, 0xf, (program_at / BEAT) as u32);
        // Last, so that the engine cannot begin before it is timed.
        rc.ram_write(host(0), a);
        rc.ram_write(host(b_at), b);
        // C as nothing the engine should leave there.
        rc.ram_write(host(c_at), &vec![0xa5; 4 * self.m * self.n]);
        rc.ram_write(host(program_at), &program);
        let start = Request::mem_wr(BAR0 + CTRL, 0xf, CTRL_START_MASK);
        let cycles = wide::run(rc, LATENCY, |rc| {
            rc.queue(&start);
            let mut cycles = 0;
            while rc.busy() {
                rc.run_for(1);
                cycles += 1;
                assert!(cycles < MOST, "the program does not halt");
            }
            cycles
        });
        let mut c = vec![0; 4 * self.m * self.n];
        rc.ram_read(host(c_at), &mut c);
        assert_eq!(rc.mem_read(BAR0 + STATUS, 0xf), STATUS_DONE_MASK);
        rc.mem_write(BAR0 + STATUS, 0xf, STATUS_DONE_MASK);
        let word = |w: &[u8]| i32::from_le_bytes(w.try_into().unwrap());
        (c.chunks(4).map(word).collect(), cycles)
    }

    fn expect(&self, a: &[u8], b: &[u8]) -> Vec<i32> {
        let int = |b: u8| i32::from(b.cast_signed());
        let dot = |(a, b): (&[u8], &[u8])| a.iter().zip(b).map(|(a, b)| int(*a) * int(*b)).sum();
        (a.chunks(self.k))
            .flat_map(|a| b.chunks(self.k).map(move |b| dot((a, b))))
            .collect()
    }

    /// Runs it on matrices from `seed`, checks C and gives the cycles.
    fn check(&self, rc: &mut RootComplex<Top>, seed: u64) -> u64 {
        let a = pattern(seed, self.m * self.k);
        let b = pattern(seed ^ 0x5bd1_e995, self.n * self.k);
        let (c, cycles) = self.run(rc, &a, &b);
        assert!(c == self.expect(&a, &b), "a wrong C, of seed {seed}");
        cycles
    }
}

/// A seed of the grader's for test `n`.
fn seed(n: u64) -> u64 {
    (ohm_test::seed().wrapping_add(n)).wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

fn rc() -> RootComplex<Top> {
    ohm_test::master()
}

#[test]
fn registers() {
    let mut rc = rc();
    assert_eq!(rc.mem_read(BAR0 + VERSION, 0xf), VERSION_RESET);
    assert_eq!(rc.mem_read(BAR0 + STATUS, 0xf), 0);
}

/// The metric `cycles`: those of every shape's program.
#[test]
fn multiplies() {
    let cycles: u64 = (SHAPES.iter().zip(0..))
        .map(|(gemm, n)| gemm.check(&mut rc(), seed(n)))
        .sum();
    ohm_test::metric("cycles", cycles);
}

#[test]
fn multiplies_again_and_leaves_nothing_behind() {
    let mut rc = rc();
    for n in 10..14 {
        for gemm in &SHAPES {
            gemm.check(&mut rc, seed(n));
        }
    }
}

#[test]
fn sums_the_largest_products() {
    let mut rc = rc();
    for gemm in &SHAPES {
        let [a, b] = [gemm.m, gemm.n].map(|n| vec![0x80; n * gemm.k]);
        assert_eq!(gemm.run(&mut rc, &a, &b).0, gemm.expect(&a, &b));
        let b = vec![0x7f; b.len()];
        assert_eq!(gemm.run(&mut rc, &a, &b).0, gemm.expect(&a, &b));
    }
}

#[test]
fn interrupts_once_when_done() {
    let mut rc = rc();
    enable_msix(&mut rc);
    SHAPES[0].check(&mut rc, seed(20));
    assert_eq!(rc.take_msis().len(), 1);
}
