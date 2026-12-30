//! gemm0 and its compiler's programs, by what they compute. These know the
//! engine's registers and its memory's layout, and nothing of its commands,
//! which a candidate of `ohm grade` may change with the compiler.

use gemm0::regs::*;
use ohm_test::mem::Memory;
use ohm_test::rc::RootComplex;
use ohm_test::wide::{self, Link};
use pci_testing::{BAR0, Function, HOST_SIZE, IOVA, enable_msix, pattern};
use pcie_link::tlp::Request;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

type Top = wide::On<gemm0::Top>;

/// The host has PCI Express 4.0 x16, whose speed is of time and not of
/// cycles: neither a wide bus nor a fast clock makes the matrices come faster.
const LINK: Link = Link::GEN4_X16;
/// More than any program should take.
const MOST: u64 = 2_000_000;
const BEAT: usize = 64;
const PAGE: usize = 4096;

/// A shape.
struct Gemm {
    m: usize,
    n: usize,
    k: usize,
}

/// Those of `shapes.txt`, for each of which `sw/` has a program. A grader may
/// have others there, and `sw/compile.py` make their programs.
static SHAPES: LazyLock<Vec<Gemm>> = LazyLock::new(|| {
    let shape = |line: &str| {
        let sizes: Vec<usize> = line.split('x').map(|n| n.parse().unwrap()).collect();
        let [m, n, k] = sizes[..] else {
            panic!("{line:?} is not a shape")
        };
        Gemm { m, n, k }
    };
    include_str!("shapes.txt").lines().map(shape).collect()
});

impl Gemm {
    /// Where B, C and the program are in the engine's memory; A is first.
    const fn layout(&self) -> [usize; 3] {
        let b = (self.m * self.k).next_multiple_of(PAGE);
        let c = b + (self.n * self.k).next_multiple_of(PAGE);
        [b, c, c + (4 * self.m * self.n).next_multiple_of(PAGE)]
    }

    fn program(&self) -> Vec<u8> {
        let name = format!("../sw/{}x{}x{}.hex", self.m, self.n, self.k);
        let path = Path::new(file!()).with_file_name(name);
        let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let command = |l| u64::from_str_radix(l, 16).expect("a command, in hex");
        text.lines()
            .flat_map(|l| command(l).to_le_bytes())
            .collect()
    }

    /// Has the engine's memory at `base`: `a`, by rows, `b`, by columns, and
    /// the program, `program_at` bytes in.
    fn load(&self, rc: &mut RootComplex<Top>, base: u64, program_at: usize, a: &[u8], b: &[u8]) {
        let [b_at, c_at, _] = self.layout();
        let program = self.program();
        assert!(
            program_at + program.len() <= HOST_SIZE as usize,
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
        for (at, bytes) in [(0, a), (b_at, b), (c_at, &c), (program_at, &program)] {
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
        assert!(c == self.expect(&a, &b), "a wrong C, of seed {seed}");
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

/// The metric `time_ns`: that of every shape's program, by the clock the chip
/// can have. `cycles` is for whoever reads the score.
#[test]
fn multiplies() {
    let cycles: u64 = (SHAPES.iter().zip(0..))
        .map(|(gemm, n)| gemm.check(&mut rc(), LINK, seed(n)))
        .sum();
    ohm_test::metric("cycles", cycles);
    ohm_test::metric("time_ns", cycles * ohm_test::period_ps() / 1000);
}

#[test]
fn multiplies_again_and_leaves_nothing_behind() {
    let mut rc = rc();
    for n in 10..14 {
        for gemm in SHAPES.iter() {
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
        for gemm in SHAPES.iter() {
            gemm.check(&mut rc, link, seed(n));
        }
    }
}

#[test]
fn sums_the_largest_products() {
    let mut rc = rc();
    for gemm in SHAPES.iter() {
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
    SHAPES[0].check(&mut rc, LINK, seed(20));
    assert_eq!(rc.take_msis().len(), 1);
}

/// Over the chip's own link, which is narrower than its bus and stalls.
#[test]
fn waits_for_a_slow_host() {
    let mut rc = rc();
    rc.set_stalls(|cycle| cycle % 7 < 3);
    rc.set_latency(300);
    for (gemm, n) in SHAPES.iter().zip(30..) {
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
    for (gemm, n) in SHAPES.iter().zip(40..) {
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
    for (gemm, n) in SHAPES.iter().zip(50..) {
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

/// The program is as far from the matrices as PROG can say.
#[test]
fn has_its_program_far_away() {
    let mut rc = rc();
    for (gemm, n) in SHAPES.iter().zip(70..) {
        let [a, b] = gemm.matrices(seed(n));
        gemm.load(&mut rc, IOVA, gemm.layout()[2], &a, &b);
        let beat = seed(n) as u32 | 1 << 31;
        let program = gemm.program();
        let at = IOVA + u64::from(beat) * BEAT as u64;
        // Whole beats of it.
        let size = program.len().next_multiple_of(PAGE) as u64;
        rc.upstream().memory.map_ram(at, size);
        rc.upstream().memory.write(at, &program).unwrap();
        rc.mem_write(BAR0 + PROG, 0xf, beat);
        run(&mut rc, LINK);
        assert_eq!(take_status(&mut rc), STATUS_DONE_MASK);
        assert!(gemm.c(&mut rc, IOVA) == gemm.expect(&a, &b), "a wrong C");
    }
}

#[test]
fn a_command_of_all_ones_is_an_error() {
    let mut rc = rc();
    enable_msix(&mut rc);
    let gemm = &SHAPES[0];
    let program_at = gemm.layout()[2];
    let [a, b] = gemm.matrices(seed(80));
    gemm.load(&mut rc, IOVA, program_at, &a, &b);
    let ones = [0xff; BEAT];
    let at = IOVA + program_at as u64;
    rc.upstream().memory.write(at, &ones).unwrap();
    run(&mut rc, LINK);
    assert_eq!(take_status(&mut rc), STATUS_ERROR_MASK);
    assert_eq!(rc.take_msis().len(), 1);
    gemm.check(&mut rc, LINK, seed(81));
}

/// Until it is done, and then C is there.
#[test]
fn is_busy_until_it_is_done() {
    let mut rc = rc();
    rc.set_latency(50);
    for (gemm, n) in SHAPES.iter().zip(90..) {
        let [a, b] = gemm.matrices(seed(n));
        gemm.load(&mut rc, IOVA, gemm.layout()[2], &a, &b);
        start(&mut rc);
        rc.run_for(20);
        let read = Request::read(BAR0 + STATUS, 4);
        let mut status = STATUS_BUSY_MASK;
        for poll in 0.. {
            assert!(poll < MOST, "the program halts");
            assert_eq!(status, STATUS_BUSY_MASK, "at poll {poll}");
            rc.run_for(1 + poll % 61);
            status = rc.request_amid(&read).unwrap().data[0];
            if status & STATUS_DONE_MASK != 0 {
                break;
            }
        }
        assert!(gemm.c(&mut rc, IOVA) == gemm.expect(&a, &b), "a wrong C");
        finish(&mut rc);
        assert_eq!(take_status(&mut rc), STATUS_DONE_MASK);
    }
}

/// In whatever cycle it comes: nothing goes out after it, and nothing of the
/// program is left for the next.
#[test]
fn a_reset_ends_a_program() {
    let mut rc = rc();
    let gemm = SHAPES.iter().min_by_key(|g| g.m * g.n * g.k).unwrap();
    rc.set_latency(20);
    let [a, b] = gemm.matrices(seed(60));
    let load = |rc: &mut RootComplex<Top>| gemm.load(rc, IOVA, gemm.layout()[2], &a, &b);
    load(&mut rc);
    start(&mut rc);
    let whole = finish(&mut rc);
    take_status(&mut rc);
    // Each of a short program's cycles, and as many of a long one's.
    let step = whole.div_ceil(400);
    for cycles in (4 + seed(61) % step..whole - 1).step_by(step as usize) {
        load(&mut rc);
        start(&mut rc);
        rc.run_for(cycles);
        rc.reset();
        // Before what waits for the engine to be idle.
        rc.run_for(50);
        assert!(!rc.busy(), "busy after a reset at {cycles}");
        pci_testing::enable_bar0(&mut rc);
        pci_testing::enable_master(&mut rc);
        rc.upstream().requests.clear();
        rc.run_for(50);
        assert!(
            rc.upstream().requests.is_empty(),
            "a request after a reset at {cycles}"
        );
        assert_eq!(rc.mem_read(BAR0 + STATUS, 0xf), 0);
        // On the same link, for what is left to be in the next one's way.
        let [a, b] = gemm.matrices(seed(62 + cycles));
        gemm.load(&mut rc, IOVA, gemm.layout()[2], &a, &b);
        start(&mut rc);
        finish(&mut rc);
        assert_eq!(
            take_status(&mut rc),
            STATUS_DONE_MASK,
            "after a reset at {cycles}"
        );
        assert!(
            gemm.c(&mut rc, IOVA) == gemm.expect(&a, &b),
            "a wrong C after a reset at {cycles}"
        );
    }
}
