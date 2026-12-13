use crate::{CAPS, MSIX_CAP, MSIX_PBA_OFFSET, PCIE_CAP};
use pcie_bridge::backend::{self, BAR0_REGION, CONFIG_REGION};
use pcie_bridge::chip::Chip;
use pcie_bridge::rc::{EP_BDF, RC_BDF, RootComplex};
use pcie_bridge::testing::{BAR0, TestServer, enable_bar0};
use pcie_bridge::tlp::{Completion, CplStatus, Request};
use pcie_spec::{self as spec, Bdf};

fn rc<C: Chip>() -> RootComplex<C> {
    RootComplex::new(C::new(None))
}

pub fn enumeration<C: Chip>() {
    let rc = &mut rc::<C>();
    let id = &C::IDENTITY;
    let ids = u32::from(id.device_id) << 16 | u32::from(id.vendor_id);
    assert_eq!(rc.cfg_read(spec::ID), ids, "vendor/device id");
    let class = id.class_code << 8 | u32::from(id.revision);
    assert_eq!(rc.cfg_read(spec::CLASS), class, "class code / revision");
    let subsys = u32::from(id.subsys_id) << 16 | u32::from(id.subsys_vendor_id);
    assert_eq!(rc.cfg_read(spec::SUBSYSTEM), subsys, "subsystem vendor/id");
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
    assert_eq!(ptr, u32::from(PCIE_CAP));
    let cap = rc.cfg_read(ptr as u16);
    assert_eq!(
        cap & 0xff,
        u32::from(spec::CAP_PCIE),
        "PCI Express capability id"
    );
    assert_eq!(cap >> 16 & 0xf, 2, "capability version");
    assert_eq!(cap >> 20 & 0xf, 0, "PCI Express Endpoint");
    let caps = u32::from(CAPS);
    let chip_caps = if id.caps.is_empty() { 0 } else { caps };
    let next = cap >> 8 & 0xff;
    if id.msix_vectors == 0 {
        assert_eq!(next, chip_caps, "next capability");
    } else {
        assert_eq!(next, u32::from(MSIX_CAP));
        let cap = rc.cfg_read(MSIX_CAP);
        assert_eq!(cap & 0xff, u32::from(spec::CAP_MSIX), "MSI-X capability id");
        assert_eq!(cap >> 8 & 0xff, chip_caps, "next capability");
        assert_eq!(cap >> 16 & 0x7ff, id.msix_vectors - 1, "MSI-X table size");
        let table = id.msix_offset as u32;
        assert_eq!(
            rc.cfg_read(MSIX_CAP + spec::msix::TABLE),
            table,
            "MSI-X table in BAR0"
        );
        let pba = table + MSIX_PBA_OFFSET as u32;
        assert_eq!(rc.cfg_read(MSIX_CAP + spec::msix::PBA), pba, "PBA in BAR0");
    }

    for (reg, &want) in (CAPS..).step_by(4).zip(id.caps) {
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

    assert_eq!(rc.cfg_read(spec::EXT_CAPS), 0);
}

pub fn bar_sizing<C: Chip>() {
    let rc = &mut rc::<C>();
    let id = &C::IDENTITY;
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
        assert_eq!(rc.cfg_read(bar), 0, "BAR{n} unimplemented");
    }
    rc.cfg_write(spec::BAR0, 0xf, BAR0 as u32 | 0x123);
    assert_eq!(rc.cfg_read(spec::BAR0), BAR0 as u32);
}

pub fn completer_id_is_captured_from_config_write<C: Chip>() {
    let rc = &mut rc::<C>();
    let read_id = Request::CfgRd {
        bdf: EP_BDF,
        reg: spec::ID,
        be: 0xf,
    };
    let cpl = rc.request(read_id).unwrap();
    assert_eq!(cpl.completer, RC_BDF, "not captured yet: zero");
    rc.cfg_write(spec::COMMAND, 0x1, 0);
    let cpl = rc.request(read_id).unwrap();
    assert_eq!(cpl.completer, EP_BDF);
}

pub fn other_functions_are_unsupported<C: Chip>() {
    let rc = &mut rc::<C>();
    let bdf = Bdf::new(1, 0, 1);
    let cpl = rc
        .request(Request::CfgRd {
            bdf,
            reg: spec::ID,
            be: 0xf,
        })
        .unwrap();
    assert_eq!(cpl.status, CplStatus::UnsupportedRequest);
    assert!(cpl.data.is_none());
}

pub fn nonzero_last_be_is_unsupported<C: Chip>() {
    let rc = &mut rc::<C>();
    let read_id = Request::CfgRd {
        bdf: EP_BDF,
        reg: spec::ID,
        be: 0xf,
    };
    let mut tlp = read_id.encode(RC_BDF, 0);
    tlp[1] |= 0xf << 4; // Last DW BE
    let rx = rc.send_tlp(&tlp).expect("a completion");
    let cpl = Completion::decode(&rx).unwrap();
    assert_eq!(cpl.status, CplStatus::UnsupportedRequest);
}

pub fn unexpected_completions_are_dropped<C: Chip>() {
    let rc = &mut rc::<C>();
    let cpld = [
        0b010 << 29 | 0b01010 << 24 | 1, // Fmt 3DW with data, Type Cpl, Length 1
        u32::from(RC_BDF.id()) << 16 | 4, // Completer ID, Byte Count 4
        u32::from(EP_BDF.id()) << 16,    // Requester ID, Tag 0
        0,
    ];
    assert_eq!(rc.send_tlp(&cpld), None, "no reply");
    let ids = rc.request(Request::CfgRd {
        bdf: EP_BDF,
        reg: spec::ID,
        be: 0xf,
    });
    assert_eq!(ids.unwrap().status, CplStatus::Success);
}

pub fn mmio_requires_memory_space_enable<C: Chip>() {
    let rc = &mut rc::<C>();
    let read = Request::MemRd {
        addr: BAR0,
        be: 0xf,
    };
    rc.cfg_write(spec::BAR0, 0xf, BAR0 as u32);
    let cpl = rc.request(read).unwrap();
    assert_eq!(cpl.status, CplStatus::UnsupportedRequest);
    enable_bar0(rc);
    let cpl = rc.request(read).unwrap();
    assert_eq!(cpl.status, CplStatus::Success);
}

pub fn mmio_outside_bar_is_unsupported<C: Chip>() {
    let rc = &mut rc::<C>();
    let id = &C::IDENTITY;
    enable_bar0(rc);
    for (addr, what) in [
        (BAR0 + id.bar0_size, "past BAR0"),
        (BAR0 | 1 << 32, "64-bit"),
    ] {
        let cpl = rc.request(Request::MemRd { addr, be: 0xf }).unwrap();
        assert_eq!(cpl.status, CplStatus::UnsupportedRequest, "{what}");
    }
}

pub fn partial_read_completion_fields<C: Chip>() {
    let rc = &mut rc::<C>();
    enable_bar0(rc);
    let cpl = rc
        .request(Request::MemRd {
            addr: BAR0,
            be: 0b1100,
        })
        .unwrap();
    assert_eq!(cpl.status, CplStatus::Success);
    assert_eq!(cpl.byte_count, 2);
    assert_eq!(cpl.lower_addr, 0x02);
}

pub fn vfio_user<C: Chip>() {
    let id = &C::IDENTITY;
    let mut s = TestServer::new::<C>();
    assert_eq!(
        s.client.region(CONFIG_REGION).unwrap().size,
        backend::CONFIG_SIZE
    );
    assert_eq!(s.client.region(BAR0_REGION).unwrap().size, id.bar0_size);
    s.client.reset().unwrap();

    let ids = u32::from(id.device_id) << 16 | u32::from(id.vendor_id);
    assert_eq!(s.read32(CONFIG_REGION, 0x00), ids);
    let mut word = [0_u8; 2];
    s.client
        .region_read(CONFIG_REGION, 0x02, &mut word)
        .unwrap();
    assert_eq!(u16::from_le_bytes(word), id.device_id, "16-bit config read");

    let bar0 = u64::from(spec::BAR0);
    s.write32(CONFIG_REGION, bar0, 0xffff_ffff);
    assert_eq!(s.read32(CONFIG_REGION, bar0), !(id.bar0_size as u32 - 1));

    assert_eq!(s.read32(BAR0_REGION, 0), 0xffff_ffff);
    let command = u64::from(spec::COMMAND);
    s.client
        .region_write(CONFIG_REGION, command, &[spec::CMD_MEM as u8])
        .unwrap();

    let lo = s.read32(BAR0_REGION, 0);
    let hi = s.read32(BAR0_REGION, 4);
    let mut q = [0_u8; 8];
    s.client.region_read(BAR0_REGION, 0, &mut q).unwrap();
    assert_eq!(u64::from_le_bytes(q), u64::from(hi) << 32 | u64::from(lo));
}

#[macro_export]
macro_rules! endpoint_conformance {
    ($chip:ty) => {
        mod endpoint_conformance {
            #[allow(unused_imports)]
            use super::*;

            $crate::endpoint_conformance!(@tests $chip;
                enumeration,
                bar_sizing,
                completer_id_is_captured_from_config_write,
                other_functions_are_unsupported,
                nonzero_last_be_is_unsupported,
                unexpected_completions_are_dropped,
                mmio_requires_memory_space_enable,
                mmio_outside_bar_is_unsupported,
                partial_read_completion_fields,
                vfio_user,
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
