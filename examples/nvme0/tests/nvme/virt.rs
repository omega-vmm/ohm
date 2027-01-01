//! The Virtualization Enhancements: the PF's primary controller, and a
//! secondary controller for each VF that it gives queues and vectors to.

use super::driver::*;
use super::{le16, le32, pattern};
use nvme_spec::cns;
use nvme0::IDENTITY;
use nvme0::regs::*;
use pci_testing::{BAR0, Function, VF_BAR0};
use pci_spec as spec;

const VECTORS: u16 = IDENTITY.msix_vectors as u16;

fn host() -> Host {
    let mut host = Host::enabled();
    host.vfs(2);
    host
}

/// The secondary controller list from `cntid` on, as (SCID, PCID, SCS, VFN,
/// NVQ, NVI).
fn secondaries(host: &mut Host, cntid: u16) -> Vec<(u16, u16, u8, u16, u16, u16)> {
    let (cqe, list) = host.identify(u32::from(cntid) << 16 | cns::SECONDARY_LIST, 0);
    assert_eq!(cqe.status, SUCCESS);
    let entries = (1..=usize::from(list[0])).map(|i| &list[32 * i..32 * (i + 1)]);
    let entries: Vec<_> = entries
        .map(|e| {
            let fields = (e[4..8].iter().chain(&e[14..])).skip(1);
            assert!(fields.into_iter().all(|&b| b == 0), "reserved bytes zero");
            (
                le16(e, 0),
                le16(e, 2),
                e[4],
                le16(e, 8),
                le16(e, 10),
                le16(e, 12),
            )
        })
        .collect();
    let past = 32 * (1 + entries.len());
    assert!(list[1..32].iter().chain(&list[past..]).all(|&b| b == 0));
    entries
}

#[test]
fn the_primary_reports_its_flexible_resources() {
    let mut host = host();
    let check = |host: &mut Host, vqrfa: u32, virfa: u32| {
        let (cqe, cap) = host.identify(cns::PRIMARY_CAPS, 0);
        assert_eq!(cqe.status, SUCCESS);
        assert_eq!(
            (le16(&cap, 0), le16(&cap, 2), cap[4]),
            (0, 0, 3),
            "CNTLID, PORTID, CRT"
        );
        let nq = NQ;
        let vq = (
            le32(&cap, 32),
            le32(&cap, 36),
            le16(&cap, 40),
            le16(&cap, 42),
        );
        assert_eq!(
            vq,
            (2 * u32::from(nq), vqrfa, 0, nq),
            "VQFRT, VQRFA, VQRFAP, VQPRT"
        );
        assert_eq!((le16(&cap, 44), le16(&cap, 46)), (nq, 1), "VQFRSM, VQGRAN");
        let vi = (
            le32(&cap, 64),
            le32(&cap, 68),
            le16(&cap, 72),
            le16(&cap, 74),
        );
        let total = 2 * u32::from(VECTORS);
        assert_eq!(
            vi,
            (total, virfa, 0, VECTORS),
            "VIFRT, VIRFA, VIRFAP, VIPRT"
        );
        assert_eq!(
            (le16(&cap, 76), le16(&cap, 78)),
            (VECTORS, 1),
            "VIFRSM, VIGRAN"
        );
        let fields = [0..5, 32..48, 64..80];
        let rest = (0..4096).filter(|i| fields.iter().all(|f| !f.contains(i)));
        assert!(
            rest.into_iter().all(|i| cap[i] == 0),
            "everything else zero"
        );
    };
    check(&mut host, 0, 0);
    assert_eq!(host.virt(ASSIGN, VQ, 1, 3).result, 3, "VQs assigned");
    assert_eq!(host.virt(ASSIGN, VI, 2, 1).result, 1, "VIs assigned");
    check(&mut host, 3, 1);
}

#[test]
fn the_secondary_list_shows_each_secondarys_state() {
    let mut host = host();
    assert_eq!(
        secondaries(&mut host, 0),
        [(1, 0, 0, 1, 0, 0), (2, 0, 0, 2, 0, 0)]
    );
    host.online(2, 2, 1);
    assert_eq!(
        secondaries(&mut host, 2),
        [(2, 0, 1, 2, 2, 1)],
        "from CNTID 2"
    );
    assert_eq!(secondaries(&mut host, 3), [], "none from 3");
    assert_eq!(host.virt(OFFLINE, VQ, 2, 0).status, SUCCESS);
    assert_eq!(
        secondaries(&mut host, 1)[1],
        (2, 0, 0, 2, 0, 0),
        "offline, its resources given back"
    );
}

#[test]
fn virtualization_management_checks_its_arguments() {
    let mut host = host();
    for (act, rt, cntlid, nr, status, what) in [
        (
            ASSIGN,
            VQ,
            0,
            1,
            INVALID_CTRL_ID,
            "the primary is no secondary",
        ),
        (ASSIGN, VQ, 3, 1, INVALID_CTRL_ID, "no controller 3"),
        (ASSIGN, 2, 1, 1, INVALID_RES_ID, "resource type 2"),
        (
            ASSIGN,
            VQ,
            1,
            NQ + 1,
            INVALID_NUM_RES,
            "more VQs than a secondary takes",
        ),
        (
            ASSIGN,
            VI,
            1,
            VECTORS + 1,
            INVALID_NUM_RES,
            "more VIs than a secondary takes",
        ),
        (
            ONLINE,
            VQ,
            1,
            0,
            INVALID_SEC_STATE,
            "online with no resources",
        ),
        (OFFLINE, VQ, 0, 0, INVALID_CTRL_ID, "the primary offline"),
        (
            1,
            VQ,
            0,
            1,
            INVALID_NUM_RES,
            "flexible resources for the primary",
        ),
        (
            1,
            VQ,
            1,
            0,
            INVALID_CTRL_ID,
            "a primary allocation to a secondary",
        ),
        (
            1,
            VQ,
            0,
            0,
            SUCCESS,
            "no flexible resources for the primary",
        ),
        (2, VQ, 1, 0, INVALID_FIELD, "action 2"),
        (ASSIGN, VQ, 1, 1, SUCCESS, "one VQ"),
        (ONLINE, VQ, 1, 0, INVALID_SEC_STATE, "online with one VQ"),
        (ASSIGN, VQ, 1, 2, SUCCESS, "two VQs"),
        (ONLINE, VQ, 1, 0, INVALID_SEC_STATE, "online with no VI"),
        (ASSIGN, VI, 1, 1, SUCCESS, "one VI"),
        (ONLINE, VQ, 1, 0, SUCCESS, "online"),
        (ONLINE, VQ, 1, 0, SUCCESS, "online again"),
        (
            ASSIGN,
            VQ,
            1,
            3,
            INVALID_SEC_STATE,
            "assigning to an online secondary",
        ),
    ] {
        assert_eq!(host.virt(act, rt, cntlid, nr).status, status, "{what}");
    }
}

#[test]
fn secondaries_have_no_say_in_virtualization() {
    let mut host = host();
    host.online(1, 2, 1);
    host.select(1);
    host.enable(8);
    let mut cmd = command(VIRT_MGMT);
    cmd[10] = 2 << 16 | ASSIGN;
    assert_eq!(host.admin(cmd).status, INVALID_OPCODE);
    for cns in [cns::PRIMARY_CAPS, cns::SECONDARY_LIST] {
        assert_eq!(
            host.identify(cns, 0).0.status,
            INVALID_FIELD,
            "CNS {cns:#x}"
        );
    }
}

#[test]
fn an_offline_secondary_never_becomes_ready() {
    let mut host = host();
    let page = host.alloc(1);
    host.select(1);
    assert_eq!(host.reg(CSTS), CSTS_CFS_MASK);
    host.set_reg64(ASQ_LO, page);
    host.set_reg64(ACQ_LO, page);
    host.set_reg(CC, CC_EN_MASK);
    assert_eq!(host.reg(CSTS), CSTS_CFS_MASK, "fatal, and not ready");
}

#[test]
fn each_controller_has_its_own_queues_namespace_and_vectors() {
    let mut host = host();
    host.online(1, 2, 1);
    host.online(2, NQ, VECTORS);
    let blocks = 8;
    let data: Vec<Vec<u8>> = (0..3)
        .map(|c| pattern(0x5eed + c, blocks * BLOCK))
        .collect();
    let bufs: Vec<Buffer> = (0..3).map(|_| host.buffer(0, blocks * BLOCK)).collect();
    for (c, vector) in [(0, 1), (1, 0), (2, 3)] {
        host.select(c);
        if c != 0 {
            host.enable(8);
        }
        host.create_queues(1, 8, Some(vector));
        host.rc.take_msis();
        host.fill(&bufs[c], &data[c]);
        assert_eq!(host.rw(WRITE, 0, &bufs[c]).status, SUCCESS, "write {c}");
        let msi = (c as u32) << 8 | u32::from(vector);
        assert_eq!(host.rc.take_msis(), [msi], "controller {c}'s vector");
    }
    for c in 0..3 {
        host.select(c);
        host.fill(&bufs[c], &vec![0; blocks * BLOCK]);
        assert_eq!(host.rw(READ, 0, &bufs[c]).status, SUCCESS);
        assert_eq!(
            host.contents(&bufs[c]),
            data[c],
            "controller {c}'s namespace"
        );
    }

    host.select(1);
    let page = host.alloc(1);
    let mut cq = command(CREATE_CQ);
    cq[6] = page as u32;
    cq[10] = 7 << 16 | 2;
    cq[11] = 1;
    assert_eq!(host.admin(cq).status, INVALID_QID, "a second I/O queue");
    cq[10] = 7 << 16 | 1;
    cq[11] = 1 << 16 | 0b11;
    host.ctrl().queues[1] = None;
    let mut dq = command(DELETE_SQ);
    dq[10] = 1;
    assert_eq!(host.admin(dq).status, SUCCESS);
    dq[0] = u32::from(DELETE_CQ);
    assert_eq!(host.admin(dq).status, SUCCESS);
    assert_eq!(host.admin(cq).status, INVALID_VECTOR, "a second vector");
    let mut queues = command(GET_FEATURES);
    queues[10] = 0x07;
    assert_eq!(host.admin(queues).result, 0, "one I/O queue pair");

    host.select(2);
    let (_, id) = host.identify(1, 0);
    assert_eq!((le16(&id, 78), le16(&id, 256)), (2, 0), "CNTLID, OACS");
    let (_, list) = host.identify(2, 0);
    assert_eq!(le32(&list, 0), 3, "namespace 3 its own");
    let (_, ns) = host.identify(0, 1);
    assert!(ns.iter().all(|&b| b == 0), "namespace 1 the primary's");
    let mut read = command(READ);
    read[1] = 1;
    let read = host.with_buffer(read, &bufs[2]);
    assert_eq!(host.command(1, read).status, INVALID_NS);
}

#[test]
fn going_offline_resets_a_secondary() {
    let mut host = host();
    host.online(1, 2, 1);
    host.select(1);
    host.enable(8);
    assert_eq!(host.virt(OFFLINE, VQ, 1, 0).status, SUCCESS);
    assert_eq!(host.reg(CC), 0, "reset");
    assert_eq!(host.reg(CSTS), CSTS_CFS_MASK);
    host.online(1, 2, 1);
    assert_eq!(host.reg(CSTS), 0, "online, not yet enabled");
    host.enable(8);
}

#[test]
fn a_vfs_reset_resets_its_controller_alone() {
    let mut host = host();
    host.online(1, 2, 1);
    host.select(1);
    host.enable(8);
    let devctl = ohm_sim::config::PCIE_CAP + spec::pcie::DEVCTL;
    host.rc.cfg_write_of(1, devctl, 0xf, 1 << 15);
    assert_eq!((host.reg(CC), host.reg(CSTS)), (0, 0), "VF 1 reset");
    host.select(0);
    assert_eq!(host.reg(CSTS), CSTS_RDY_MASK, "the PF untouched");
    assert_eq!(secondaries(&mut host, 1)[0].2, 1, "still online");
}

#[test]
fn a_secondarys_msix_table_has_its_vectors() {
    let mut host = host();
    let msix = spec::find_cap(|reg| host.rc.cfg_read(reg), spec::CAP_MSIX).unwrap();
    let size = |host: &mut Host, f| spec::msix::table_size(host.rc.cfg_read_of(f, msix));
    assert_eq!(size(&mut host, 1), 1, "none assigned");
    host.online(1, 2, 3);
    assert_eq!(size(&mut host, 1), 3);
    assert_eq!(size(&mut host, 2), 1);
    assert_eq!(host.virt(OFFLINE, VQ, 1, 0).status, SUCCESS);
    assert_eq!(size(&mut host, 1), 1, "given back");
}

#[test]
fn only_the_primary_has_a_controller_memory_buffer() {
    let mut host = host();
    let cmb = 2 << CMBSZ_SZ_SHIFT | 2 << CMBSZ_SZU_SHIFT | CMBSZ_RDS_MASK | CMBSZ_WDS_MASK;
    let rc = &mut host.rc;
    assert_eq!(rc.mem_read(BAR0 + CMBLOC, 0xf), 2, "all of BAR2");
    assert_eq!(rc.mem_read(BAR0 + CMBSZ, 0xf), cmb, "2 MiB, for data");
    for f in 1..=2 {
        let bar = VF_BAR0 + u64::from(f - 1) * IDENTITY.bar0_size;
        assert_eq!(rc.mem_read(bar + CMBSZ, 0xf), 0, "VF {f}");
        assert_eq!(rc.cfg_read_of(f, spec::BAR0 + 8), 0, "VF {f} has no BAR2");
    }

    let cmb: u64 = 0x40_0000_0000;
    rc.cfg_write(spec::BAR0 + 8, 0xf, cmb as u32);
    rc.cfg_write(spec::BAR0 + 12, 0xf, (cmb >> 32) as u32);
    let end = cmb + IDENTITY.bar2_size;
    let data = pattern(7, 128);
    rc.mmio_write(end - 128, &data);
    let mut back = [0; 128];
    rc.mmio_read(end - 128, &mut back);
    assert_eq!(back[..], data);
}
