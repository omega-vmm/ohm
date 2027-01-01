//! `TransactionBridge` against `AxiBridge`: the same TLPs in the same
//! cycles.

use ohm_sim::Links;
use ohm_sim::axi::{Burst, Op};
use ohm_sim::bridge::{AxiBridge, Bus, Device};
use ohm_sim::chip::{EthIn, MAX_LINKS};
use ohm_sim::config::ATS_ARI_CAP;
use ohm_sim::endpoint::{Simulated, Step};
use ohm_sim::hard_ip::HardIp;
use ohm_sim::model::{Events, Model, Modeled, Time};
use ohm_sim::transaction::TransactionBridge;
use ohm_test::rc::{EP_BDF, RootComplex};
use ohm_test::wide::{self, Bridged, Link, Wide};
use ohm_test::{App, Dma};
use pci_spec as spec;
use pci_spec::ats::Translation;
use pci_testing::{BAR0, Function, HOST, IOVA};
use pcie_link::tlp::Request;
use std::path::Path;

/// `C`, and each TLP it sends with its cycle.
#[derive(Debug)]
struct Spy<C> {
    chip: C,
    cycle: u64,
    steps: u64,
    sent: Vec<(u64, usize, Vec<u32>)>,
}

impl<C: Simulated> Simulated for Spy<C> {
    const LINKS: Links = C::LINKS;
    const ETH: bool = C::ETH;

    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self {
        Self {
            chip: C::new(trace, plusargs),
            cycle: 0,
            steps: 0,
            sent: Vec::new(),
        }
    }

    fn reset(&mut self) {
        self.chip.reset();
    }

    fn step(
        &mut self,
        hard_ips: &mut [HardIp],
        held: [bool; MAX_LINKS],
        stall: bool,
        eth: EthIn,
    ) -> Step {
        let step = self.chip.step(hard_ips, held, stall, eth);
        for (link, tlp) in &step.sent {
            self.sent.push((self.cycle, *link, tlp.clone()));
        }
        self.cycle += 1;
        self.steps += 1;
        step
    }

    fn skip(&mut self, hard_ips: &mut [HardIp], cycles: u64) {
        self.chip.skip(hard_ips, cycles);
        self.cycle += cycles;
    }

    fn flush_trace(&mut self) {
        self.chip.flush_trace();
    }
}

/// What a run comes to: the TLPs, each with its cycle, and the last cycle;
/// and the steps it took.
type Run = (Vec<(u64, usize, Vec<u32>)>, u64, u64);

fn run<C: Simulated>(rc: &mut RootComplex<Spy<C>>) -> Run {
    let end = rc.cycle();
    let spy = rc.chip();
    (std::mem::take(&mut spy.sent), end, spy.steps)
}

fn assert_same(clocked: &Run, transaction: &Run) {
    for (i, (c, t)) in clocked.0.iter().zip(&transaction.0).enumerate() {
        assert_eq!(c, t, "TLP {i}");
    }
    assert_eq!(clocked.0.len(), transaction.0.len(), "TLPs");
    assert_eq!(clocked.1, transaction.1, "cycles");
}

type Stall = fn(u64) -> bool;

/// Bursts, accesses, interrupts and configuration, all at once.
fn mixed<C: Bridged<Device = App>>(stall: Option<Stall>) -> Run {
    let mut rc = ohm_test::master::<Spy<C>>();
    pci_testing::enable_msix(&mut rc);
    if let Some(stall) = stall {
        rc.set_stalls(stall);
    }
    for round in 0..150_u64 {
        rc.set_latency(round % 5 * 30);
        let r = |k: u64| (round * 2_654_435_761 + k * 40_503) >> 7;
        let device = rc.chip().chip.device();
        device.latency = (r(20) % 4) as u32 * 5;
        device.ids = 1 + (r(21) % 3) as u16;
        for k in 0..r(22) % 24 {
            let addr = IOVA + 0x1000 * (r(k) % 8) + 4 * (r(k + 9) % 512);
            let len = 1 + (r(k + 5) % 512) as usize;
            device.dma.push_back(if r(k) & 1 == 0 {
                Dma::Read { addr, len }
            } else {
                let data = (0..len as u32).collect();
                let be = if len == 1 { [0xf, 0] } else { [0xc, 0x3] };
                Dma::Write { addr, data, be }
            });
        }
        if r(23) & 1 == 0 {
            device.msix.push_back((r(24) % 4) as u8);
        }
        for k in 0..r(25) % 12 {
            let write = Request::mem_wr(BAR0 + 4 * (r(k) % 16), 0xf, k as u32);
            rc.queue(&write);
        }
        rc.mem_read(BAR0 + 4 * (r(1) % 16), 0xf);
        rc.cfg_write(0x3c, 0xf, round as u32);
        rc.cfg_read(0x3c);
        // Capabilities of the device's own.
        rc.cfg_read(0xe4);
        rc.run_for(r(26) % 40);
        rc.run();
    }
    run(&mut rc)
}

#[test]
fn a_device_sends_the_same_tlps_in_the_same_cycles() {
    let stalls: [Option<Stall>; 3] = [None, Some(|c| c % 3 == 0), Some(|c| c * 7 % 11 < 5)];
    for stall in stalls {
        let clocked = mixed::<AxiBridge<App>>(stall);
        assert!(clocked.0.len() > 1000);
        assert_same(&clocked, &mixed::<TransactionBridge<App>>(stall));
    }
}

/// Copies 4 KiB, a microsecond after it reads them, for each write to BAR0;
/// and answers it after 100 ns.
#[derive(Debug, Default)]
struct Copier(Events<Event>);

#[derive(Debug)]
enum Event {
    Answer,
    Write(Vec<u32>),
}

const fn burst(addr: u64, op: Op) -> Burst {
    Burst {
        id: 0,
        user: 0,
        addr,
        op,
    }
}

impl Model for Copier {
    const LINKS: Links = App::LINKS;

    fn new(_plusargs: &[&str]) -> Self {
        Self::default()
    }

    fn run(&mut self, now: Time, links: &mut [Bus]) -> Option<Time> {
        let bus = &mut links[0];
        while let Some(access) = bus.access() {
            self.0.at(now + Time::ns(100), Event::Answer);
            if access.op.is_write() {
                bus.burst(burst(IOVA, Op::Read(1024)));
            }
        }
        while let Some(response) = bus.completion() {
            if response.write {
                bus.interrupt(0, 0);
            } else {
                let data = response.result.unwrap();
                self.0.at(now + Time::us(1), Event::Write(data));
            }
        }
        while let Some(event) = self.0.take(now) {
            match event {
                Event::Answer => bus.respond(Ok(vec![7])),
                Event::Write(data) => bus.burst(burst(IOVA + 0x1000, Op::write(data))),
            }
        }
        self.0.next()
    }
}

fn copies<C: Simulated>() -> Run {
    let mut rc = ohm_test::master::<Spy<C>>();
    pci_testing::enable_msix(&mut rc);
    rc.set_latency(125);
    for n in 0..20_u8 {
        rc.ram_write(HOST, &[n; 4096]);
        let start = rc.time();
        rc.mem_write(BAR0, 0xf, 1);
        // The microsecond, 4 KiB each way at 2 GB/s, and the host's 500 ns.
        let took = rc.time() - start;
        assert!(took > Time::ns(5500) && took < Time::ns(7000), "{took:?}");
        let mut copied = [0; 4096];
        rc.ram_read(HOST + 0x1000, &mut copied);
        assert_eq!(copied, [n; 4096]);
        assert_eq!(rc.mem_read(BAR0, 0xf), 7);
    }
    run(&mut rc)
}

#[test]
fn a_model_takes_the_same_time_and_few_steps() {
    let clocked = copies::<AxiBridge<Modeled<Copier>>>();
    let transaction = copies::<TransactionBridge<Modeled<Copier>>>();
    assert_same(&clocked, &transaction);
    assert!(
        transaction.2 * 5 < clocked.2,
        "{} steps of {}",
        transaction.2,
        clocked.2
    );
}

/// Makes 40 bursts at once for each write to BAR0, and is not busy with
/// them: more than the bridge keeps in flight, some across a page, which
/// fail.
#[derive(Debug, Default)]
struct Flood {
    seed: u64,
    done: usize,
}

impl Model for Flood {
    const LINKS: Links = App::LINKS;

    fn new(_plusargs: &[&str]) -> Self {
        Self::default()
    }

    fn run(&mut self, _now: Time, links: &mut [Bus]) -> Option<Time> {
        let bus = &mut links[0];
        while let Some(access) = bus.access() {
            bus.respond(Ok(vec![self.done as u32]));
            for _ in 0..40 * u32::from(access.op.is_write()) {
                self.seed = self.seed.wrapping_mul(6_364_136_223_846_793_005) + 1;
                let r = self.seed >> 33;
                let dws = 1 + (r % 700) as usize;
                let op = if r & 1 == 0 {
                    Op::Read(dws)
                } else {
                    Op::write(vec![r as u32; dws])
                };
                let addr = IOVA + 0x1000 * (r >> 10 & 7) + 4 * (r >> 13 & 0x1ff);
                bus.burst(burst(addr, op));
            }
        }
        while bus.completion().is_some() {
            self.done += 1;
        }
        None
    }
}

fn floods<C: Simulated>(ats: bool) -> Run {
    let mut rc = ohm_test::master::<Spy<C>>();
    if ats {
        rc.cfg_write(ATS_ARI_CAP + spec::ats::CAP, 0xf, spec::ats::ENABLE);
        for page in 0..8 {
            let addr = IOVA + 0x1000 * page;
            let translation = Translation {
                addr,
                size: 0x1000,
                read: true,
                write: true,
                untranslated_only: false,
            };
            rc.upstream().ta.map(EP_BDF, addr, translation);
        }
    }
    for round in 0..40 {
        rc.set_latency(round % 4 * 70);
        rc.mem_write(BAR0, 0xf, 1);
        assert_eq!(rc.mem_read(BAR0, 0xf), 40 * (round as u32 + 1));
    }
    assert_eq!(!rc.upstream().ta.requests.is_empty(), ats);
    run(&mut rc)
}

#[test]
fn more_bursts_than_go_at_once_take_the_same_time() {
    for ats in [false, true] {
        let clocked = floods::<AxiBridge<Modeled<Flood>>>(ats);
        assert_same(&clocked, &floods::<TransactionBridge<Modeled<Flood>>>(ats));
    }
}

/// Bursts and copies with the host of `wide`, which has times of its own.
fn wide_host<C, M>(link: Link, period: u64) -> (Vec<u64>, u64)
where
    C: Bridged<Device = Wide<Modeled<M>>>,
    M: Model,
{
    let mut rc = ohm_test::master::<C>();
    let took = (0..20)
        .map(|_| {
            rc.queue(&Request::mem_wr(BAR0, 0xf, 1));
            wide::run(&mut rc, link, period, |rc| rc.finish(1 << 24).unwrap())
        })
        .collect();
    (took, rc.cycle())
}

#[test]
fn a_wide_host_takes_the_same_time() {
    let slow = Link {
        rate: Link::GEN4_X16.rate / 8,
        jitter: Some(5),
        ..Link::GEN4_X16
    };
    for link in [Link::GEN4_X16, slow, Link::ideal(0), Link::ideal(5000)] {
        for period in [1000, 2394] {
            assert_eq!(
                wide_host::<AxiBridge<_>, Flood>(link, period),
                wide_host::<TransactionBridge<_>, Flood>(link, period),
                "{link:?}, {period} ps"
            );
            assert_eq!(
                wide_host::<AxiBridge<_>, Copier>(link, period),
                wide_host::<TransactionBridge<_>, Copier>(link, period),
                "{link:?}, {period} ps"
            );
        }
    }
}
