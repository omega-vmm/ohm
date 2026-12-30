//! Many chains under way at once, each way, framed at random: buffers of any
//! length and alignment, empty ones and ones that cross pages among them,
//! some that DMA does not reach, and receive chains too short, with the link stalled and memory far off at
//! random.

use ohm_test::function;
use ohm_test::rc::RootComplex;
use pci_testing::{BAR0, NOWHERE, pattern};
use pcie_link::tlp::Request;
use virtio_testing::Buf;
use virtio_testing::driver::net::{HDR_LEN, Net, RXQ, TXQ};
use virtio_net0::Top;

type Chip = RootComplex<Top>;

struct Rng(u64);

impl Rng {
    const fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % n
    }

    /// Of a frame: the shortest, the longest, and those between.
    const fn len(&mut self) -> usize {
        match self.below(4) {
            0 => 14 + self.below(3),
            1 => 1514 - self.below(3),
            2 => 14 + self.below(120),
            _ => 14 + self.below(1501),
        }
    }

    /// `len` in up to six parts, any of which may be empty.
    fn parts(&mut self, len: usize) -> Vec<usize> {
        let mut cuts: Vec<_> = (0..self.below(6)).map(|_| self.below(len + 1)).collect();
        cuts.extend([0, len]);
        cuts.sort_unstable();
        cuts.windows(2).map(|w| w[1] - w[0]).collect()
    }
}

/// What a receive buffer has before anything is written to it.
const FILL: u8 = 0xe7;

fn doorbell(net: &mut Net<Chip>, q: u16) -> Request {
    let at = BAR0 + net.d.notify_offset(q);
    let lane = at & 3;
    Request::mem_wr(at & !3, 0x3 << lane, u32::from(q) << (8 * lane))
}

/// Buffers that hold `data`, a chain's.
fn readable(net: &mut Net<Chip>, rng: &mut Rng, data: &[u8]) -> Vec<Buf> {
    let mut rest = data;
    let parts = rng.parts(data.len());
    let place = |net: &mut Net<Chip>, n: usize| {
        let (now, later) = rest.split_at(n);
        rest = later;
        net.d.data(now, rng.below(64) as u64)
    };
    let mut place = place;
    parts.into_iter().map(|n| place(net, n)).collect()
}

fn writable(net: &mut Net<Chip>, rng: &mut Rng, len: usize) -> Vec<Buf> {
    let parts = rng.parts(len);
    (parts.into_iter())
        .map(|n| {
            let buf = net.d.data(&vec![FILL; n], rng.below(64) as u64);
            Buf { write: true, ..buf }
        })
        .collect()
}

/// A receive chain's bytes.
fn bytes(net: &mut Net<Chip>, bufs: &[Buf]) -> Vec<u8> {
    (bufs.iter())
        .flat_map(|b| net.d.mem(b.addr, b.len as usize))
        .collect()
}

fn run(seed: u64) {
    const CHAINS: usize = 12;
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ (seed + 1) << 17);
    let mut net = Net::<Chip>::new(function());
    let bells = [RXQ, TXQ].map(|q| doorbell(&mut net, q));
    let mut got_any = 0;
    for round in 0..8 {
        net.d.dev.set_latency([0, 1, 40, 400][rng.below(4)]);
        net.d.dev.set_stalls(match rng.below(3) {
            0 => |_| false,
            1 => |cycle| cycle % 3 != 0,
            _ => |cycle| cycle / 50 % 2 == 0,
        });
        let sends: Vec<_> = (0..CHAINS as u64)
            .map(|i| pattern(round << 16 | i << 8 | seed, rng.len()))
            .collect();
        let (mut heads, mut good) = (Vec::new(), Vec::new());
        for f in &sends {
            let mut bufs = readable(&mut net, &mut rng, &[&[0; HDR_LEN][..], f].concat());
            // Of the frame, and not of its header, which is not read.
            let last = bufs.iter().rposition(|b| b.len != 0).unwrap();
            if rng.below(6) == 0 {
                bufs[last].addr = NOWHERE;
            } else {
                good.push(f.clone());
            }
            heads.push(net.d.add(TXQ, &bufs));
        }
        let posted: Vec<_> = (0..CHAINS)
            .map(|_| {
                let short = rng.below(5) == 0;
                let len = if short {
                    rng.below(200)
                } else {
                    HDR_LEN + 1514 + rng.below(90)
                };
                let bufs = writable(&mut net, &mut rng, len);
                (net.d.add(RXQ, &bufs), len, bufs)
            })
            .collect();
        let arrivals: Vec<_> = (0..CHAINS as u64)
            .map(|i| pattern(1 << 40 | round << 16 | i << 8 | seed, rng.len()))
            .collect();

        let first = rng.below(2);
        net.d.dev.queue(&bells[first]);
        net.d.dev.run_for(rng.below(60) as u64);
        net.d.dev.queue(&bells[1 - first]);
        for f in &arrivals {
            net.d.dev.eth().push(f.clone());
            net.d.dev.run_for(rng.below(500) as u64);
        }
        net.d.dev.run();

        assert_eq!(net.d.dev.eth().take(), good, "round {round}: sent");
        let used: Vec<_> = heads.iter().map(|&h| (u32::from(h), 0)).collect();
        assert_eq!(net.d.drain(TXQ), used, "round {round}: used in order");

        // Each arrival took the next chain, or found no room; one too short
        // for its frame comes back empty.
        let mut arrivals = arrivals.iter();
        let used = net.d.drain(RXQ);
        for ((head, room, bufs), &(id, len)) in posted.iter().zip(&used) {
            assert_eq!(id, u32::from(*head), "round {round}: used in order");
            let b = bytes(&mut net, bufs);
            let len = len as usize;
            assert!(b[len..].iter().all(|&b| b == FILL), "past the {len} used");
            if len == 0 {
                assert!(arrivals.any(|f| f.len() + HDR_LEN > *room), "too short");
                continue;
            }
            assert_eq!(b[..HDR_LEN], [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0]);
            assert!(arrivals.any(|f| *f == b[HDR_LEN..len]), "a frame, in order");
            got_any += 1;
        }
        // Those without a frame take the next round's.
        net.d.dev.set_latency(0);
        for (i, (head, room, _)) in posted.iter().enumerate().skip(used.len()) {
            let f = pattern(i as u64, 14 + i);
            net.arrive(&f);
            let (id, len) = net.d.take_used(RXQ).expect("a chain waits");
            assert_eq!(id, u32::from(*head));
            let fits = *room >= HDR_LEN + f.len();
            assert_eq!(len as usize, if fits { HDR_LEN + f.len() } else { 0 });
        }
    }
    assert!(got_any > 20, "{got_any} received");
}

#[test]
fn chains_of_any_framing_many_at_once() {
    std::thread::scope(|s| {
        for t in 0..4 {
            s.spawn(move || (t..64).step_by(4).for_each(run));
        }
    });
}
