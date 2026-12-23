//! gemm0 and its compiler's programs, by what they compute. These know the
//! engine's registers and its memory's layout, and nothing of its commands,
//! which a candidate of `ohm grade` may change with the compiler.

#![expect(
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "counts and shapes, all far below 2^52"
)]

use gemm0::regs::*;
use ohm_test::mem::Memory;
use ohm_test::rc::RootComplex;
use ohm_test::wide::{self, Link};
use pci_host::{BAR0, Function, HOST_SIZE, IOVA, enable_msix, pattern};
use pcie_link::tlp::Request;

type Top = wide::On<gemm0::Top>;

/// The host has PCI Express 4.0 x16, whose speed is of time and not of
/// cycles: neither a wide bus nor a fast clock makes the matrices come faster.
const LINK: Link = Link::GEN4_X16;
/// More than any program should take.
const MOST: u64 = 20_000_000;
const BEAT: usize = 64;
const PAGE: usize = 4096;

/// The shapes there are to compile for: M to `MOST_M`; N, by 16; K, by 64;
/// and B and a row of A of `PAD` bytes at most.
const MOST_M: usize = 128;
const MOST_N: usize = 128;
const MOST_K: usize = 512;
const PAD: usize = 16384;
/// The least and the most of each, which a draw may miss.
const ENDS: [[usize; 3]; 4] = [[1, 16, 64], [128, 128, 64], [128, 16, 512], [16, 16, 64]];

/// A shape, and its program.
struct Gemm {
    m: usize,
    n: usize,
    k: usize,
    program: Vec<u8>,
}

/// Those of `ENDS`, and `n` more that `seed` draws. A candidate is not told
/// which, so that an engine for some alone does not pass.
fn shapes(seed: u64, n: usize) -> Vec<Gemm> {
    let ends = ENDS.map(|[m, n, k]| Gemm::new(m, n, k));
    ends.into_iter().chain(draw(seed, n, MOST_M)).collect()
}

/// A few small ones, for a test of what goes wrong and not of the shape.
fn few(seed: u64) -> Vec<Gemm> {
    draw(seed, 4, 12).collect()
}

/// `n` shapes, as many of a small M as of a large. They go from where `seed`
/// has them begin by steps that leave no part of the range out, so that a
/// score is much the same by any seed.
fn draw(seed: u64, n: usize, most_m: usize) -> impl Iterator<Item = Gemm> {
    // The powers of 1 / 1.2207, by which three numbers fill a cube evenly, in
    // parts of 2^64.
    const STEPS: [u64; 3] = [
        0xd1b5_4a32_d192_ed03,
        0xabc9_8388_fb8f_ac03,
        0x8cb9_2ba7_2f3d_8dd7,
    ];
    // One of `most`.
    let of = |x: u64, most: usize| 1 + (((x >> 32) as usize * most) >> 32);
    (1..)
        .map(move |i| {
            [0, 1, 2].map(|d| mix(seed ^ d).wrapping_add(STEPS[d as usize].wrapping_mul(i)))
        })
        .map(move |[m, n, k]| {
            let m = (most_m as f64 + 1.0).powf((m >> 32) as f64 / 2_f64.powi(32));
            [m as usize, 16 * of(n, MOST_N / 16), 64 * of(k, MOST_K / 64)]
        })
        .filter(|[_, n, k]| (n + 1) * k <= PAD)
        .take(n)
        .map(|[m, n, k]| Gemm::new(m, n, k))
}

impl Gemm {
    /// Has the chip's compiler make the program, which is a candidate's own.
    fn new(m: usize, n: usize, k: usize) -> Self {
        let [m_arg, n_arg, k_arg] = [m, n, k].map(|x| x.to_string());
        let compiler = ["python3", "sw/compile.py", &m_arg, &n_arg, &k_arg];
        let program = ohm_test::sandboxed(env!("OHM_CHIP").as_ref(), &compiler);
        let program = program.unwrap_or_else(|e| panic!("no program for {m}x{n}x{k}: {e}"));
        let command = |l| u64::from_str_radix(l, 16).expect("a command, in hex");
        let program = (program.lines())
            .flat_map(|l| command(l).to_le_bytes())
            .collect();
        Self { m, n, k, program }
    }

    /// What the chip of the baseline takes, one transfer or command at a time:
    /// a fit to its runs, within 0.1% of each.
    fn baseline_ns(&self) -> f64 {
        let beats = self.k / BEAT;
        let loads = (self.m + self.n) * beats;
        let macs = self.m * self.n * beats;
        let stores = self.m * self.n / 16;
        let fetches = (loads + macs + stores + 1).div_ceil(8);
        [
            (fetches, 535.57),
            (loads, 506.55),
            (macs, 22.823),
            (stores, 10.95),
        ]
        .map(|(count, ns)| count as f64 * ns)
        .iter()
        .sum()
    }

    /// Where B, C and the program are in the engine's memory; A is first.
    const fn layout(&self) -> [usize; 3] {
        let b = (self.m * self.k).next_multiple_of(PAGE);
        let c = b + (self.n * self.k).next_multiple_of(PAGE);
        [b, c, c + (4 * self.m * self.n).next_multiple_of(PAGE)]
    }

    /// Has the engine's memory at `base`: `a`, by rows, `b`, by columns, and
    /// the program, `program_at` bytes in.
    fn load(&self, rc: &mut RootComplex<Top>, base: u64, program_at: usize, a: &[u8], b: &[u8]) {
        let [b_at, c_at, _] = self.layout();
        assert!(
            program_at + self.program.len() <= HOST_SIZE as usize,
            "a program too long"
        );
        rc.mem_write(BAR0 + BASE_LO, 0xf, base as u32);
        rc.mem_write(BAR0 + BASE_HI, 0xf, (base >> 32) as u32);
        rc.mem_write(BAR0 + PROG, 0xf, (program_at / BEAT) as u32);
        // Last, so that the engine cannot begin before it is timed.
        let memory = &mut rc.upstream().memory;
        memory.map_ram(base, HOST_SIZE);
        // C as nothing the engine should leave there.
        let c = vec![0xa5; 4 * self.m * self.n];
        for (at, bytes) in [(0, a), (b_at, b), (c_at, &c), (program_at, &self.program)] {
            memory.write(base + at as u64, bytes).unwrap();
        }
    }

    /// C, by rows, of the memory at `base`.
    fn c(&self, rc: &mut RootComplex<Top>, base: u64) -> Vec<i32> {
        let mut c = vec![0; 4 * self.m * self.n];
        let at = base + self.layout()[1] as u64;
        rc.upstream().memory.read(at, &mut c).unwrap();
        let word = |w: &[u8]| i32::from_le_bytes(w.try_into().unwrap());
        c.chunks(4).map(word).collect()
    }

    /// Multiplies `a` and `b` on the engine: C, and the cycles that took.
    fn run(&self, rc: &mut RootComplex<Top>, link: Link, a: &[u8], b: &[u8]) -> (Vec<i32>, u64) {
        self.load(rc, IOVA, self.layout()[2], a, b);
        let cycles = run(rc, link);
        assert_eq!(take_status(rc), STATUS_DONE_MASK);
        (self.c(rc, IOVA), cycles)
    }

    fn expect(&self, a: &[u8], b: &[u8]) -> Vec<i32> {
        let int = |b: u8| i32::from(b.cast_signed());
        let dot = |(a, b): (&[u8], &[u8])| a.iter().zip(b).map(|(a, b)| int(*a) * int(*b)).sum();
        (a.chunks(self.k))
            .flat_map(|a| b.chunks(self.k).map(move |b| dot((a, b))))
            .collect()
    }

    /// A and B, from `seed`.
    fn matrices(&self, seed: u64) -> [Vec<u8>; 2] {
        [
            pattern(seed, self.m * self.k),
            pattern(seed ^ 0x5bd1_e995, self.n * self.k),
        ]
    }

    /// Runs it on matrices from `seed`, checks C and gives the cycles.
    fn check(&self, rc: &mut RootComplex<Top>, link: Link, seed: u64) -> u64 {
        let [a, b] = self.matrices(seed);
        let (c, cycles) = self.run(rc, link, &a, &b);
        let Self { m, n, k, .. } = self;
        assert!(
            c == self.expect(&a, &b),
            "a wrong C, of {m}x{n}x{k}, seed {seed}"
        );
        cycles
    }
}

/// Runs the program, and gives the cycles until the engine is idle.
fn run(rc: &mut RootComplex<Top>, link: Link) -> u64 {
    wide::run(rc, link, ohm_test::period_ps(), |rc| {
        start(rc);
        finish(rc)
    })
}

fn start(rc: &mut RootComplex<Top>) {
    rc.queue(&Request::mem_wr(BAR0 + CTRL, 0xf, CTRL_START_MASK));
}

fn finish(rc: &mut RootComplex<Top>) -> u64 {
    rc.finish(MOST).expect("the program halts")
}

/// STATUS, which it then clears.
fn take_status(rc: &mut RootComplex<Top>) -> u32 {
    let status = rc.mem_read(BAR0 + STATUS, 0xf);
    rc.mem_write(BAR0 + STATUS, 0xf, status);
    assert_eq!(rc.mem_read(BAR0 + STATUS, 0xf), 0);
    status
}

/// A seed of the grader's for test `n`.
fn seed(n: u64) -> u64 {
    mix(ohm_test::seed().wrapping_add(n << 32))
}

/// `SplitMix64`'s.
const fn mix(n: u64) -> u64 {
    let n = n.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let n = (n ^ n >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let n = (n ^ n >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
    n ^ n >> 31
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

/// The metric `relative_time`: that of each shape's program, by the clock the
/// chip can have, over what the chip of the baseline takes; and of those the
/// geometric mean, so that a gain in one shape counts as much as in another,
/// large or small. `time_ns`, of all, is for whoever reads the score.
#[test]
fn multiplies() {
    let shapes = shapes(seed(0), 28);
    let (mut time, mut logs) = (0.0, 0.0);
    for (gemm, n) in shapes.iter().zip(1..) {
        let cycles = gemm.check(&mut rc(), LINK, seed(n));
        let ns = (cycles * ohm_test::period_ps()) as f64 / 1000.0;
        time += ns;
        logs += (ns / gemm.baseline_ns()).ln();
    }
    let mean = (logs / shapes.len() as f64).exp();
    ohm_test::metric("time_ns", format!("{time:.0}"));
    ohm_test::metric("relative_time", format!("{mean:.6}"));
}

#[test]
fn multiplies_again_and_leaves_nothing_behind() {
    let mut rc = rc();
    let shapes = few(seed(10));
    for n in 10..14 {
        for gemm in &shapes {
            gemm.check(&mut rc, LINK, seed(n));
        }
    }
}

/// Reads come back in another order than they were made, but for those of one
/// ID, and writes wait for a link an eighth as fast.
#[test]
fn multiplies_whatever_the_host_does() {
    let mut rc = rc();
    for n in 30..33 {
        let link = Link {
            rate: LINK.rate / 8,
            jitter: Some(seed(n)),
            ..LINK
        };
        for gemm in few(seed(n)) {
            gemm.check(&mut rc, link, seed(n));
        }
    }
}

#[test]
fn sums_the_largest_products() {
    let mut rc = rc();
    for k in [64, MOST_K] {
        let gemm = Gemm::new(2, 16, k);
        let [a, b] = [gemm.m, gemm.n].map(|n| vec![0x80; n * gemm.k]);
        assert_eq!(gemm.run(&mut rc, LINK, &a, &b).0, gemm.expect(&a, &b));
        let b = vec![0x7f; b.len()];
        assert_eq!(gemm.run(&mut rc, LINK, &a, &b).0, gemm.expect(&a, &b));
    }
}

#[test]
fn interrupts_once_when_done() {
    let mut rc = rc();
    enable_msix(&mut rc);
    Gemm::new(16, 16, 64).check(&mut rc, LINK, seed(20));
    assert_eq!(rc.take_msis().len(), 1);
}

/// Over the chip's own link, which is narrower than its bus and stalls.
#[test]
fn waits_for_a_slow_host() {
    let mut rc = rc();
    rc.set_stalls(|cycle| cycle % 7 < 3);
    rc.set_latency(300);
    for (gemm, n) in few(seed(30)).iter().zip(30..) {
        let [a, b] = gemm.matrices(seed(n));
        gemm.load(&mut rc, IOVA, gemm.layout()[2], &a, &b);
        start(&mut rc);
        rc.run_for(100);
        assert_eq!(rc.mem_read(BAR0 + STATUS, 0xf), STATUS_BUSY_MASK);
        finish(&mut rc);
        assert_eq!(take_status(&mut rc), STATUS_DONE_MASK);
        assert!(gemm.c(&mut rc, IOVA) == gemm.expect(&a, &b), "a wrong C");
    }
}

/// Each memory crosses a multiple of 4 GiB, before its matrices end.
#[test]
fn has_its_memory_and_program_anywhere() {
    let mut rc = rc();
    for (gemm, n) in few(seed(40)).iter().zip(40..) {
        let [a, b] = gemm.matrices(seed(n));
        let base = (((seed(n) >> 40) + 2) << 32) - PAGE as u64;
        let program_at = gemm.layout()[2] + PAGE * (1 + n as usize) + 5 * BEAT;
        gemm.load(&mut rc, base, program_at, &a, &b);
        run(&mut rc, LINK);
        assert_eq!(take_status(&mut rc), STATUS_DONE_MASK);
        assert!(gemm.c(&mut rc, base) == gemm.expect(&a, &b), "a wrong C");
    }
}

/// A beat the host does not have, in each matrix and the program.
#[test]
fn a_transfer_that_fails_is_an_error() {
    let mut rc = rc();
    enable_msix(&mut rc);
    for (gemm, n) in few(seed(50)).iter().zip(50..) {
        let [b_at, c_at, program_at] = gemm.layout();
        let [a, b] = gemm.matrices(seed(n));
        let any = |bytes: usize| seed(n) as usize % (bytes / BEAT) * BEAT;
        let holes = [
            any(a.len()),
            b_at + any(b.len()),
            c_at + any(4 * gemm.m * gemm.n),
            program_at,
        ];
        for hole in holes {
            gemm.load(&mut rc, IOVA, program_at, &a, &b);
            unmap(&mut rc, IOVA, hole);
            rc.take_msis();
            run(&mut rc, LINK);
            assert_eq!(take_status(&mut rc), STATUS_ERROR_MASK, "at {hole:#x}");
            assert_eq!(rc.take_msis().len(), 1);
            gemm.check(&mut rc, LINK, seed(n));
        }
    }
}

/// Takes the beat at `hole` out of the memory at `base`.
fn unmap(rc: &mut RootComplex<Top>, base: u64, hole: usize) {
    let memory = &mut rc.upstream().memory;
    let mut before = vec![0; hole];
    let mut after = vec![0; HOST_SIZE as usize - hole - BEAT];
    let end = base + (hole + BEAT) as u64;
    memory.read(base, &mut before).unwrap();
    memory.read(end, &mut after).unwrap();
    *memory = Memory::default();
    for (at, bytes) in [(base, before), (end, after)] {
        memory.map_ram(at, bytes.len() as u64);
        memory.write(at, &bytes).unwrap();
    }
}

#[test]
fn a_reset_ends_a_program() {
    let mut rc = rc();
    let gemm = Gemm::new(16, 16, 64);
    let [a, b] = gemm.matrices(seed(60));
    // The program, A and B, and C each take a round trip at least.
    rc.set_latency(300);
    for cycles in [100, 400, 700] {
        gemm.load(&mut rc, IOVA, gemm.layout()[2], &a, &b);
        start(&mut rc);
        rc.run_for(cycles);
        assert!(rc.busy());
        rc.reset();
        rc.run_for(10);
        assert!(!rc.busy());
        pci_host::enable_bar0(&mut rc);
        pci_host::enable_master(&mut rc);
        assert_eq!(rc.mem_read(BAR0 + STATUS, 0xf), 0);
        gemm.check(&mut rc, LINK, seed(61));
    }
}
