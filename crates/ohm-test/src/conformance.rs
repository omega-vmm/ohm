use crate::link::PcieLink;
use crate::rc::{EP_BDF, RootComplex};
use ohm_sim::Identity;
use ohm_sim::config::{ACS_CAP, ARI_CAP, ATS_ARI_CAP, ATS_CAP, MSIX_PBA_OFFSET, SRIOV_CAP};
use ohm_sim::endpoint::Simulated;
use pci_spec::{self as spec, BAR0 as BAR0_REG, Bdf, CMD_MEM};
use pci_testing::{BAR0, Function, enable_bar0};
use pcie_link::ROOT;
use pcie_link::tlp::{Completion, CplStatus, Request};

fn rc<C: Simulated>() -> RootComplex<C> {
    RootComplex::new(C::new(None, &[]))
}

pub fn enumeration<C: Simulated>() {
    let rc = &mut rc::<C>();
    let id = &C::LINKS[0][0];
    assert_eq!(rc.cfg_read(spec::ID), id.id(), "vendor/device id");
    assert_eq!(
        rc.cfg_read(spec::CLASS),
        id.class(),
        "class code / revision"
    );
    assert_eq!(
        rc.cfg_read(spec::SUBSYSTEM),
        id.subsystem(),
        "subsystem vendor/id"
    );
    assert_eq!(
        rc.cfg_read(spec::HEADER) & spec::HEADER_TYPE,
        0,
        "header type 0"
    );
    assert_ne!(
        rc.cfg_read(spec::COMMAND) & spec::STATUS_CAP_LIST,
        0,
        "capabilities list"
    );

    let ptr = rc.cfg_read(spec::CAP_PTR) & 0xfc;
    assert_eq!(ptr, u32::from(id.pcie_cap));
    let cap = rc.cfg_read(ptr as u16);
    assert_eq!(
        cap & 0xff,
        u32::from(spec::CAP_PCIE),
        "PCI Express capability id"
    );
    assert_eq!(cap >> 16 & 0xf, 2, "capability version");
    assert_eq!(cap >> 20 & 0xf, 0, "PCI Express Endpoint");
    let caps = u32::from(id.caps_at());
    let chip_caps = if id.caps.is_empty() { 0 } else { caps };
    let next = cap >> 8 & 0xff;
    if id.msix_vectors == 0 {
        assert_eq!(next, chip_caps, "next capability");
    } else {
        let msix = id.msix_cap();
        assert_eq!(next, u32::from(msix));
        let cap = rc.cfg_read(msix);
        assert_eq!(cap & 0xff, u32::from(spec::CAP_MSIX), "MSI-X capability id");
        assert_eq!(cap >> 8 & 0xff, chip_caps, "next capability");
        assert_eq!(
            spec::msix::table_size(cap),
            id.msix_vectors,
            "MSI-X table size"
        );
        let table = id.msix_offset as u32;
        assert_eq!(
            rc.cfg_read(msix + spec::msix::TABLE),
            table,
            "MSI-X table in BAR0"
        );
        let pba = table + MSIX_PBA_OFFSET as u32;
        assert_eq!(rc.cfg_read(msix + spec::msix::PBA), pba, "PBA in BAR0");
    }

    for (reg, &want) in (id.caps_at()..).step_by(4).zip(id.caps) {
        assert_eq!(rc.cfg_read(reg), want, "chip capability at {reg:#x}");
    }
    let end = caps + 4 * id.caps.len() as u32;
    let mut ptr = chip_caps;
    for _ in 0..=id.caps.len() {
        if ptr == 0 {
            break;
        }
        assert!((caps..end).contains(&ptr), "capability at {ptr:#x}");
        ptr = rc.cfg_read(ptr as u16) >> 8 & 0xfc;
    }
    assert_eq!(ptr, 0, "the capability list ends");
    extended_capabilities(rc, C::LINKS[0]);
}

fn extended_capabilities<C: Simulated>(rc: &mut RootComplex<C>, pfs: &[Identity]) {
    let id = &pfs[0];
    let multi = pfs.len() > 1;
    let ext: Vec<_> = spec::ext_caps(|reg| rc.cfg_read(reg)).collect();
    let mut want = Vec::new();
    let ari = multi || id.total_vfs != 0;
    if ari {
        want.push((spec::EXT_CAP_ARI, ARI_CAP));
    }
    if id.total_vfs != 0 {
        want.push((spec::EXT_CAP_SRIOV, SRIOV_CAP));
    }
    let ats = if ari { ATS_ARI_CAP } else { ATS_CAP };
    if id.ats {
        want.push((spec::EXT_CAP_ATS, ats));
    }
    if multi {
        want.push((spec::EXT_CAP_ACS, ACS_CAP));
    }
    assert_eq!(ext, want, "extended capabilities");
    if id.total_vfs != 0 {
        let vfs = rc.cfg_read(SRIOV_CAP + spec::sriov::VFS);
        assert_eq!(vfs >> 16, id.total_vfs, "TotalVFs");
        let vf_device = rc.cfg_read(SRIOV_CAP + spec::sriov::VF_DEVICE) >> 16;
        assert_eq!(vf_device, u32::from(id.vf_device_id), "VF Device ID");
    }
    if id.ats {
        let cap = rc.cfg_read(ats + spec::ats::CAP);
        assert_eq!(
            cap,
            spec::ats::PAGE_ALIGNED_REQUEST,
            "ATS off, no flow control"
        );
    }
}

/// The PFs are functions 0 and on, each with its own identity, which a host
/// finds by the Multi-Function Device bit, or by ARI's Next Function Number.
pub fn each_pf_presents_itself<C: Simulated>() {
    let rc = &mut rc::<C>();
    let pfs = C::LINKS[0];
    let multi = pfs.len() > 1;
    for (f, id) in (0..).zip(pfs) {
        assert_eq!(rc.cfg_read_of(f, spec::ID), id.id(), "PF {f}'s ID");
        assert_eq!(rc.cfg_read_of(f, spec::CLASS), id.class(), "PF {f}'s class");
        let header = rc.cfg_read_of(f, spec::HEADER);
        assert_eq!(header & spec::MULTI_FUNCTION != 0, multi, "PF {f}'s header");
        if multi {
            let next = rc.cfg_read_of(f, ARI_CAP + 4) >> 8 & 0xff;
            let want = (u32::from(f) + 1) % pfs.len() as u32;
            assert_eq!(next, want, "PF {f}'s Next Function Number");
            let acs = rc.cfg_read_of(f, ACS_CAP + spec::acs::CAP);
            assert_eq!(acs, 0, "PF {f} has no peer-to-peer to control");
        }
    }
}

pub fn bar_sizing<C: Simulated>() {
    let rc = &mut rc::<C>();
    let id = &C::LINKS[0][0];
    assert_eq!(
        rc.cfg_read(spec::BAR0),
        0,
        "32-bit non-prefetchable memory BAR"
    );
    rc.cfg_write(spec::BAR0, 0xf, 0xffff_ffff);
    assert_eq!(
        rc.cfg_read(spec::BAR0),
        !(id.bar0_size as u32 - 1),
        "BAR0 size"
    );
    for bar in (spec::BAR0 + 4..=spec::BAR5).step_by(4) {
        rc.cfg_write(bar, 0xf, 0xffff_ffff);
        let n = (bar - spec::BAR0) / 4;
        let want = id.bar64_at(bar).map_or(0, |(_, size, shift)| {
            let flags = if shift == 0 { 0xc } else { 0 };
            (!(size - 1) >> shift) as u32 | flags
        });
        assert_eq!(rc.cfg_read(bar), want, "BAR{n}");
    }
    rc.cfg_write(spec::BAR0, 0xf, BAR0 as u32 | 0x123);
    assert_eq!(rc.cfg_read(spec::BAR0), BAR0 as u32);
}

pub fn completer_id_is_captured_from_config_write<C: Simulated>() {
    let rc = &mut rc::<C>();
    let read_id = Request::CfgRd {
        bdf: EP_BDF,
        reg: spec::ID,
        be: 0xf,
    };
    let cpl = rc.request(&read_id).unwrap();
    assert_eq!(cpl.completer, ROOT, "not captured yet: zero");
    rc.cfg_write(spec::COMMAND, 0x1, 0);
    let cpl = rc.request(&read_id).unwrap();
    assert_eq!(cpl.completer, EP_BDF);
}

pub fn other_functions_are_unsupported<C: Simulated>() {
    let rc = &mut rc::<C>();
    let bdf = Bdf::new(1, 0, C::LINKS[0].len() as u8);
    let cpl = rc
        .request(&Request::CfgRd {
            bdf,
            reg: spec::ID,
            be: 0xf,
        })
        .unwrap();
    assert_eq!(cpl.status, CplStatus::UnsupportedRequest);
    assert!(cpl.data.is_empty());
}

pub fn nonzero_last_be_is_unsupported<C: Simulated>() {
    let rc = &mut rc::<C>();
    let read_id = Request::CfgRd {
        bdf: EP_BDF,
        reg: spec::ID,
        be: 0xf,
    };
    let mut tlp = read_id.encode(ROOT, 0);
    tlp[1] |= 0xf << 4; // Last DW BE
    let rx = rc.send_tlp(&tlp).expect("a completion");
    let cpl = Completion::decode(&rx).unwrap();
    assert_eq!(cpl.status, CplStatus::UnsupportedRequest);
}

pub fn unexpected_completions_are_dropped<C: Simulated>() {
    let rc = &mut rc::<C>();
    let cpld = Completion {
        completer: ROOT,
        status: CplStatus::Success,
        byte_count: 4,
        requester: EP_BDF,
        tag: 0,
        lower_addr: 0,
        data: vec![0],
        ..Completion::default()
    };
    assert_eq!(rc.send_tlp(&cpld.encode()), None, "no reply");
    let ids = rc.request(&Request::CfgRd {
        bdf: EP_BDF,
        reg: spec::ID,
        be: 0xf,
    });
    assert_eq!(ids.unwrap().status, CplStatus::Success);
}

pub fn mmio_requires_memory_space_enable<C: Simulated>() {
    let rc = &mut rc::<C>();
    let read = Request::mem_rd(BAR0, 0xf);
    rc.cfg_write(spec::BAR0, 0xf, BAR0 as u32);
    let cpl = rc.request(&read).unwrap();
    assert_eq!(cpl.status, CplStatus::UnsupportedRequest);
    enable_bar0(rc);
    let cpl = rc.request(&read).unwrap();
    assert_eq!(cpl.status, CplStatus::Success);
}

pub fn mmio_outside_bar_is_unsupported<C: Simulated>() {
    let rc = &mut rc::<C>();
    let id = &C::LINKS[0][0];
    // The 64-bit BARs out of the way, as at 0 a large one would be hit.
    for (n, _) in id.bars64() {
        rc.cfg_write(spec::BAR0 + 4 * u16::from(n) + 4, 0xf, u32::from(n) << 12);
    }
    enable_bar0(rc);
    for (addr, what) in [
        (BAR0 + id.bar0_size, "past BAR0"),
        (BAR0 | 1 << 32, "64-bit"),
    ] {
        let cpl = rc.request(&Request::mem_rd(addr, 0xf)).unwrap();
        assert_eq!(cpl.status, CplStatus::UnsupportedRequest, "{what}");
    }
}

pub fn partial_read_completion_fields<C: Simulated>() {
    let rc = &mut rc::<C>();
    enable_bar0(rc);
    let cpl = rc.request(&Request::mem_rd(BAR0, 0b1100)).unwrap();
    assert_eq!(cpl.status, CplStatus::Success);
    assert_eq!(cpl.byte_count, 2);
    assert_eq!(cpl.lower_addr, 0x02);
}

/// Across a PCI Express link, on a Unix socket and on TCP, the chip
/// completes configuration requests as the bus it is on, decodes BAR0 once
/// memory is enabled, and comes out of reset as it went in.
pub fn pcie_link<C: Simulated>() {
    let id = &C::LINKS[0][0];
    for mut t in [PcieLink::unix::<C>(), PcieLink::tcp::<C>()] {
        assert_eq!(t.cfg_read(0), id.id());
        t.cfg_write(BAR0_REG, 0xf, 0xffff_ffff);
        assert_eq!(t.cfg_read(BAR0_REG), !(id.bar0_size as u32 - 1));
        assert_eq!(t.mem_read(BAR0, 0xf), !0, "memory disabled");
        enable_bar0(&mut t);
        assert_eq!(t.cfg_read(BAR0_REG), BAR0 as u32);
        assert_eq!(t.cfg_read(spec::COMMAND) & CMD_MEM, CMD_MEM);
        t.reset();
        assert_eq!(t.cfg_read(BAR0_REG), 0, "reset");
        assert_eq!(t.cfg_read(0), id.id());
    }
}

/// Each of the chip's links presents its function, and resets alone.
pub fn pcie_links<C: Simulated>() {
    let mut links = PcieLink::unix_links::<C>();
    for (t, pfs) in links.iter_mut().zip(C::LINKS) {
        assert_eq!(t.cfg_read(0), pfs[0].id());
        enable_bar0(t);
    }
    for reset in 0..links.len() {
        links[reset].reset();
        for (link, t) in links.iter_mut().enumerate() {
            let bar0 = if link == reset { 0 } else { BAR0 as u32 };
            assert_eq!(
                t.cfg_read(BAR0_REG),
                bar0,
                "link {link} after link {reset}'s reset"
            );
        }
        enable_bar0(&mut links[reset]);
    }
}

/// The tests every chip passes, as a module `conformance`: on a root
/// complex, and over PCI Express links to its server.
#[macro_export]
macro_rules! conformance {
    ($chip:ty) => {
        mod conformance {
            #[allow(unused_imports)]
            use super::*;

            $crate::conformance!(@tests $chip;
                enumeration,
                each_pf_presents_itself,
                bar_sizing,
                completer_id_is_captured_from_config_write,
                other_functions_are_unsupported,
                nonzero_last_be_is_unsupported,
                unexpected_completions_are_dropped,
                mmio_requires_memory_space_enable,
                mmio_outside_bar_is_unsupported,
                partial_read_completion_fields,
                pcie_link,
                pcie_links,
            );
        }
    };
    (@tests $chip:ty; $($test:ident,)*) => {
        $(
            #[test]
            fn $test() {
                $crate::conformance::$test::<$chip>();
            }
        )*
    };
}
