use super::Ep;
use ohm_sim::config::{ATS_ARI_CAP, PCIE_CAP, SRIOV_CAP};
use ohm_test::Dma;
use ohm_test::rc::{EP_BDF, RootComplex};
use pci_host::{HOST, enable_vfs};
use pci_spec::{self as spec, Bdf};
use pcie_link::ats::Translation;
use pcie_link::tlp::Request;

/// Untranslated addresses, where the host has no memory: a request that
/// reaches the host untranslated fails.
const LOW: u64 = 0x7000_0000;
const HIGH: u64 = 0x12_3456_7000;

/// VF `n`, from 1, of the first of 2 PFs.
const fn vf(n: u8) -> Bdf {
    Bdf::new(EP_BDF.bus, 0, 1 + n)
}

const fn rw(addr: u64, size: u64) -> Translation {
    Translation {
        addr,
        size,
        read: true,
        write: true,
        untranslated_only: false,
    }
}

/// A bus master with two VFs, and ATS enabled in the PF.
fn ats() -> RootComplex<Ep> {
    let mut rc = super::endpoint::master();
    assert_eq!(enable_vfs(&mut rc, 2), SRIOV_CAP);
    enable(&mut rc, 0, true);
    rc
}

fn enable(rc: &mut RootComplex<Ep>, func: u8, on: bool) {
    let ctl = if on { spec::ats::ENABLE } else { 0 };
    rc.cfg_write_of(func, ATS_ARI_CAP + spec::ats::CAP, 0xf, ctl);
}

fn write(rc: &mut RootComplex<Ep>, addr: u64, data: &[u32]) {
    rc.chip().device.dma.push_back(Dma::Write {
        addr,
        data: data.to_vec(),
        be: [0xf; 2],
    });
    rc.run();
}

fn read(rc: &mut RootComplex<Ep>, addr: u64, len: usize) -> Option<Vec<u32>> {
    rc.chip().device.dma.push_back(Dma::Read { addr, len });
    rc.run();
    rc.chip().device.reads.pop().expect("the read ends")
}

fn host(rc: &mut RootComplex<Ep>, addr: u64) -> u32 {
    let mut b = [0; 4];
    rc.upstream().memory.read(addr, &mut b).unwrap();
    u32::from_le_bytes(b)
}

fn invalidate(rc: &mut RootComplex<Ep>, device: Bdf, itag: u8, addr: u64, size: u64) {
    rc.post(&Request::Invalidate {
        device,
        itag,
        addr,
        size,
    });
}

/// A read of `len` bytes at `addr`, or more of its page: a read on a bus
/// wider than it takes whole beats.
fn assert_covers(access: (Bdf, u64, usize, bool), addr: u64, len: usize) {
    let (bdf, at, n, write) = access;
    let in_page = (at & 0xfff) as usize + n <= 0x1000;
    assert!(
        bdf == EP_BDF && !write && at == addr && n >= len && in_page,
        "{access:x?}"
    );
}

#[test]
fn requests_use_the_translation_they_cached() {
    let mut rc = ats();
    rc.upstream()
        .ta
        .map(EP_BDF, HIGH, rw(HOST + 0x2000, 0x1000));
    write(&mut rc, HIGH + 0x10, &[0x1111, 0x2222]);
    assert_eq!(host(&mut rc, HOST + 0x2014), 0x2222);
    assert_eq!(read(&mut rc, HIGH + 0x10, 2), Some(vec![0x1111, 0x2222]));
    assert_eq!(
        rc.upstream().ta.requests,
        [(EP_BDF, HIGH, true)],
        "one miss"
    );
    assert_eq!(rc.upstream().ta.accesses.len(), 2);
    assert_eq!(
        rc.upstream().ta.accesses[0],
        (EP_BDF, HOST + 0x2010, 8, true)
    );
    assert_covers(rc.upstream().ta.accesses[1], HOST + 0x2010, 8);
}

#[test]
fn without_ats_enable_requests_go_untranslated() {
    let mut rc = ats();
    enable(&mut rc, 0, false);
    rc.upstream()
        .ta
        .map(EP_BDF, HOST, rw(HOST + 0x2000, 0x1000));
    write(&mut rc, HOST + 0x10, &[7]);
    assert_eq!(host(&mut rc, HOST + 0x10), 7);
    assert!(rc.upstream().ta.requests.is_empty() && rc.upstream().ta.accesses.is_empty());
}

#[test]
fn a_large_translation_covers_each_of_its_pages() {
    let mut rc = ats();
    rc.upstream()
        .ta
        .map(EP_BDF, LOW, rw(HOST + 0x20_0000, 0x20_0000));
    write(&mut rc, LOW + 0x1000, &[1]);
    write(&mut rc, LOW + 0x1f_f000, &[2]);
    assert_eq!(host(&mut rc, HOST + 0x20_1000), 1);
    assert_eq!(host(&mut rc, HOST + 0x3f_f000), 2);
    assert_eq!(rc.upstream().ta.requests, [(EP_BDF, LOW + 0x1000, true)]);
}

#[test]
fn requests_a_translation_does_not_allow_go_untranslated() {
    let mut rc = ats();
    let read_only = Translation {
        write: false,
        ..rw(HOST + 0x2000, 0x1000)
    };
    rc.upstream().ta.map(EP_BDF, LOW, read_only);
    write(&mut rc, LOW, &[3]);
    assert_eq!(host(&mut rc, HOST + 0x2000), 0, "not written");
    assert_eq!(read(&mut rc, LOW, 1), Some(vec![0]), "but readable");
    assert_eq!(rc.upstream().ta.requests.len(), 1);

    let untranslated_only = Translation {
        untranslated_only: true,
        ..rw(HOST + 0x2000, 0x1000)
    };
    rc.upstream()
        .ta
        .map(EP_BDF, HOST + 0x3000, untranslated_only);
    write(&mut rc, HOST + 0x3000, &[4]);
    write(&mut rc, HOST + 0x3004, &[5]);
    assert_eq!(host(&mut rc, HOST + 0x3004), 5);
    assert_eq!(
        rc.upstream().ta.requests.len(),
        2,
        "the translation is cached"
    );

    assert_eq!(read(&mut rc, HIGH, 1), None, "no translation");
    assert_eq!(read(&mut rc, HIGH, 1), None);
    assert_eq!(rc.upstream().ta.requests.len(), 4, "none is cached");
    assert_eq!(rc.upstream().ta.accesses.len(), 1);
    assert_covers(rc.upstream().ta.accesses[0], HOST + 0x2000, 4);
}

#[test]
fn an_unsupported_translation_turns_the_cache_off_until_ats_is_enabled_again() {
    let mut rc = ats();
    rc.upstream().ta.unsupported = true;
    write(&mut rc, HOST, &[1]);
    write(&mut rc, HOST + 0x4000, &[2]);
    assert_eq!(rc.upstream().ta.requests.len(), 1);
    assert_eq!(host(&mut rc, HOST + 0x4000), 2, "untranslated");
    rc.upstream().ta.unsupported = false;
    write(&mut rc, HOST, &[3]);
    assert_eq!(rc.upstream().ta.requests.len(), 1, "still off");
    enable(&mut rc, 0, false);
    enable(&mut rc, 0, true);
    write(&mut rc, HOST, &[4]);
    assert_eq!(rc.upstream().ta.requests.len(), 2);
}

#[test]
fn an_invalidation_drops_the_translations_it_overlaps() {
    let mut rc = ats();
    rc.upstream().ta.map(EP_BDF, LOW, rw(HOST + 0x2000, 0x1000));
    rc.upstream()
        .ta
        .map(EP_BDF, LOW + 0x1000, rw(HOST + 0x3000, 0x1000));
    write(&mut rc, LOW, &[1]);
    write(&mut rc, LOW + 0x1000, &[2]);
    assert_eq!(rc.upstream().ta.requests.len(), 2);

    rc.upstream().ta.unmap(EP_BDF, LOW);
    rc.upstream().ta.map(EP_BDF, LOW, rw(HOST + 0x5000, 0x1000));
    invalidate(&mut rc, EP_BDF, 3, LOW, 0x1000);
    assert_eq!(rc.upstream().ta.completions, [(EP_BDF, 1 << 3)]);
    write(&mut rc, LOW, &[3]);
    write(&mut rc, LOW + 0x1000, &[4]);
    assert_eq!(
        rc.upstream().ta.requests.len(),
        3,
        "only the first page again"
    );
    assert_eq!(host(&mut rc, HOST + 0x5000), 3);
    assert_eq!(host(&mut rc, HOST + 0x3000), 4);

    invalidate(&mut rc, EP_BDF, 31, LOW + 0x20_0000, 0x20_0000);
    write(&mut rc, LOW, &[5]);
    assert_eq!(rc.upstream().ta.requests.len(), 3, "elsewhere");
    invalidate(&mut rc, EP_BDF, 0, 0, 1 << 40);
    write(&mut rc, LOW + 0x1000, &[6]);
    assert_eq!(rc.upstream().ta.requests.len(), 4, "everywhere");
    let completions = [(EP_BDF, 1 << 3), (EP_BDF, 1 << 31), (EP_BDF, 1)];
    assert_eq!(rc.upstream().ta.completions, completions);
}

#[test]
fn invalidations_complete_whether_or_not_ats_or_bus_mastering_is_on() {
    let mut rc = ats();
    enable(&mut rc, 0, false);
    rc.cfg_write_of(0, spec::COMMAND, 0xf, spec::CMD_MEM);
    invalidate(&mut rc, EP_BDF, 9, LOW, 0x1000);
    assert_eq!(rc.upstream().ta.completions, [(EP_BDF, 1 << 9)]);
}

#[test]
fn each_function_caches_its_own_translations() {
    let mut rc = ats();
    rc.cfg_write_of(vf(2).devfn, spec::COMMAND, 0xf, spec::CMD_BUS_MASTER);
    enable(&mut rc, vf(2).devfn, true);
    rc.chip().device.func = vf(2).devfn;
    rc.upstream().ta.map(vf(2), LOW, rw(HOST + 0x6000, 0x1000));
    write(&mut rc, LOW, &[1]);
    assert_eq!(host(&mut rc, HOST + 0x6000), 1);
    assert_eq!(rc.upstream().ta.requests, [(vf(2), LOW, true)]);

    invalidate(&mut rc, EP_BDF, 1, LOW, 0x1000);
    invalidate(&mut rc, vf(1), 2, LOW, 0x1000);
    write(&mut rc, LOW, &[2]);
    assert_eq!(rc.upstream().ta.requests.len(), 1, "another function's");
    invalidate(&mut rc, vf(2), 3, LOW, 0x1000);
    write(&mut rc, LOW, &[3]);
    assert_eq!(rc.upstream().ta.requests.len(), 2);
    let completions = [(EP_BDF, 1 << 1), (vf(1), 1 << 2), (vf(2), 1 << 3)];
    assert_eq!(rc.upstream().ta.completions, completions);

    rc.cfg_write_of(vf(2).devfn, spec::pcie::DEVCTL + PCIE_CAP, 0xf, 1 << 15);
    rc.cfg_write_of(vf(2).devfn, spec::COMMAND, 0xf, spec::CMD_BUS_MASTER);
    write(&mut rc, LOW, &[4]);
    assert_eq!(rc.upstream().ta.requests.len(), 2, "FLR turns ATS off");
}

#[test]
fn a_translation_an_invalidation_overtakes_goes_unused() {
    let mut rc = ats();
    rc.upstream().ta.map(EP_BDF, LOW, rw(HOST + 0x2000, 0x1000));
    rc.chip().device.dma.push_back(Dma::Write {
        addr: LOW,
        data: vec![1],
        be: [0xf; 2],
    });
    // The Translation Request goes, and its completion is still to come.
    rc.set_latency(100);
    rc.run_for(50);
    assert_eq!(rc.upstream().ta.requests.len(), 1);
    invalidate(&mut rc, EP_BDF, 4, LOW, 0x1000);
    assert_eq!(rc.upstream().ta.requests.len(), 1);
    assert_eq!(rc.upstream().ta.completions, [(EP_BDF, 1 << 4)]);
    assert_eq!(host(&mut rc, HOST + 0x2000), 0, "sent untranslated");
    write(&mut rc, LOW, &[2]);
    assert_eq!(rc.upstream().ta.requests.len(), 2, "not cached");
    assert_eq!(host(&mut rc, HOST + 0x2000), 2);
}
