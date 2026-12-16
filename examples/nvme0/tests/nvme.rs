#[path = "nvme/driver.rs"]
mod driver;
#[path = "nvme/virt.rs"]
mod virt;

use chip_server::testing::{PcieLink, TestServer};
use driver::*;
use nvme_spec::cns;
use nvme0::regs::*;
use nvme0::{IDENTITY, Top};
use pci_host::{BAR0, Function, HOST, PAGE, enable_master, enable_msix, iova, pattern};

const NS_BLOCKS: u64 = 2048;

fn text(b: &[u8]) -> &str {
    std::str::from_utf8(b).unwrap().trim_end()
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(b[at..at + 2].try_into().unwrap())
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

#[test]
fn identify_controller() {
    let mut host = Host::enabled();
    let (cqe, id) = host.identify(cns::CONTROLLER, 0);
    assert_eq!(cqe.status, SUCCESS);
    assert_eq!(le16(&id, 0), IDENTITY.vendor_id, "VID");
    assert_eq!(le16(&id, 2), IDENTITY.subsys_vendor_id, "SSVID");
    assert_eq!(text(&id[4..24]), "0001", "SN");
    assert_eq!(text(&id[24..64]), "omega nvme0", "MN");
    assert_eq!(text(&id[64..72]), "1.0", "FR");
    assert_eq!((id[76], id[77]), (2, 5), "CMIC: controllers; MDTS");
    assert_eq!(le16(&id, 78), 0, "CNTLID");
    assert_eq!(le32(&id, 80), 0x0001_0200, "VER");
    assert_eq!(le16(&id, 256), 0x80, "OACS: Virtualization Management");
    assert_eq!(id[259], 3, "AERL");
    assert_eq!((id[512], id[513]), (0x66, 0x44), "SQES, CQES");
    assert_eq!(le32(&id, 516), 3, "NN: a namespace for each controller");
    let fields = [
        0..2,
        2..4,
        4..72,
        76..78,
        80..84,
        256..260,
        512..514,
        516..520,
    ];
    let rest = (0..4096).filter(|i| fields.iter().all(|f| !f.contains(i)));
    assert!(rest.into_iter().all(|i| id[i] == 0), "everything else zero");
}

#[test]
fn identify_namespaces() {
    let mut host = Host::enabled();
    let (cqe, ns) = host.identify(cns::NAMESPACE, 1);
    assert_eq!(cqe.status, SUCCESS);
    for (at, what) in [(0, "NSZE"), (8, "NCAP"), (16, "NUSE")] {
        assert_eq!(le64(&ns, at), NS_BLOCKS, "{what}");
    }
    assert_eq!((ns[25], ns[26]), (0, 0), "NLBAF, FLBAS: one format");
    assert_eq!(
        le32(&ns, 128),
        9 << 16,
        "LBAF0: 512-byte blocks, no metadata"
    );

    let (_, list) = host.identify(cns::ACTIVE_NAMESPACES, 0);
    assert_eq!(le32(&list, 0), 1);
    assert!(list[4..].iter().all(|&b| b == 0));
    let (_, list) = host.identify(cns::ACTIVE_NAMESPACES, 1);
    assert!(list.iter().all(|&b| b == 0), "none above namespace 1");
    let (_, ns) = host.identify(cns::NAMESPACE, 2);
    assert!(ns.iter().all(|&b| b == 0), "namespace 2 is inactive");
    assert_eq!(host.identify(3, 1).0.status, INVALID_FIELD);
}

#[test]
fn features() {
    let mut host = Host::enabled();
    let queues = u32::from(NQ - 2) << 16 | u32::from(NQ - 2);
    for opcode in [SET_FEATURES, GET_FEATURES] {
        let mut cmd = command(opcode);
        cmd[10] = 0x07;
        cmd[11] = 0x00ff_00ff;
        let cqe = host.admin(cmd);
        assert_eq!(
            (cqe.status, cqe.result),
            (SUCCESS, queues),
            "opcode {opcode}"
        );
    }
    let mut cmd = command(SET_FEATURES);
    cmd[10] = 0x0b;
    assert_eq!(host.admin(cmd).status, SUCCESS, "async event configuration");
    cmd[0] = u32::from(GET_FEATURES);
    assert_eq!(host.admin(cmd).status, INVALID_FIELD);
    cmd[10] = 0x02;
    assert_eq!(host.admin(cmd).status, INVALID_FIELD, "power management");
}

#[test]
fn mandatory_log_pages_are_empty() {
    let mut host = Host::enabled();
    let log = |host: &mut Host, lid: u32, dws: u32| {
        let buf = host.buffer(0xf00, 4 * dws as usize);
        host.fill(&buf, &vec![0xa5; buf.len]);
        let mut cmd = command(GET_LOG_PAGE);
        cmd[10] = (dws - 1) << 16 | lid;
        let cmd = host.with_buffer(cmd, &buf);
        (host.admin(cmd).status, host.contents(&buf))
    };
    for (lid, dws) in [(1, 16), (2, 128), (3, 128), (2, 1024)] {
        let (status, data) = log(&mut host, lid, dws);
        assert_eq!(status, SUCCESS, "log {lid}");
        assert!(data.iter().all(|&b| b == 0), "log {lid} is zero");
    }
    assert_eq!(log(&mut host, 2, 1025).0, INVALID_FIELD, "more than a page");
    assert_eq!(log(&mut host, 4, 1).0, INVALID_LOG_PAGE);
}

#[test]
fn queue_commands_check_their_arguments() {
    let mut host = Host::enabled();
    let page = host.alloc(1);
    let create = |opcode: u8, qid: u32, size: u32, dw11: u32| {
        let mut cmd = command(opcode);
        cmd[6] = page as u32;
        cmd[10] = size << 16 | qid;
        cmd[11] = dw11;
        cmd
    };
    let mqes = CAP_LO_RESET & CAP_LO_MQES_MASK;
    for (cmd, status, what) in [
        (create(CREATE_CQ, 0, 3, 1), INVALID_QID, "CQ 0"),
        (create(CREATE_CQ, 4, 3, 1), INVALID_QID, "CQ 4"),
        (create(CREATE_CQ, 1, 0, 1), INVALID_QSIZE, "one entry"),
        (
            create(CREATE_CQ, 1, mqes + 1, 1),
            INVALID_QSIZE,
            "past MQES",
        ),
        (create(CREATE_CQ, 1, 3, 0), INVALID_FIELD, "not contiguous"),
        (
            create(CREATE_CQ, 1, 3, 4 << 16 | 3),
            INVALID_VECTOR,
            "vector 4",
        ),
        (
            create(CREATE_SQ, 1, 3, 1 << 16 | 1),
            INVALID_CQ,
            "no CQ 1 yet",
        ),
        (create(CREATE_CQ, 1, mqes, 3 << 16 | 3), SUCCESS, "CQ 1"),
        (create(CREATE_CQ, 1, 3, 1), INVALID_QID, "CQ 1 again"),
        (create(CREATE_SQ, 1, 3, 1), INVALID_CQ, "CQ 0"),
        (
            create(CREATE_SQ, 1, 3, 1 << 16),
            INVALID_FIELD,
            "not contiguous",
        ),
        (create(CREATE_SQ, 1, 3, 1 << 16 | 1), SUCCESS, "SQ 1"),
        (
            create(CREATE_SQ, 2, 3, 1 << 16 | 1),
            SUCCESS,
            "SQ 2 on CQ 1",
        ),
        (create(DELETE_CQ, 1, 0, 0), QUEUE_DELETION, "CQ 1 in use"),
        (create(DELETE_SQ, 0, 0, 0), INVALID_QID, "SQ 0"),
        (create(DELETE_SQ, 1, 0, 0), SUCCESS, "SQ 1"),
        (create(DELETE_SQ, 1, 0, 0), INVALID_QID, "SQ 1 again"),
        (create(DELETE_SQ, 2, 0, 0), SUCCESS, "SQ 2"),
        (create(DELETE_CQ, 1, 0, 0), SUCCESS, "CQ 1"),
        (create(DELETE_CQ, 1, 0, 0), INVALID_QID, "CQ 1 again"),
        (command(0x7f), INVALID_OPCODE, "opcode 0x7f"),
    ] {
        assert_eq!(host.admin(cmd).status, status, "{what}");
    }
    host.create_queues(1, 4, Some(0));
}

#[test]
fn writes_read_back_for_every_prp_shape() {
    let mut host = Host::enabled();
    host.create_queues(1, 16, Some(1));
    // (first block, blocks, offset into the first page)
    let shapes = [
        (0, 1, 0),             // PRP1
        (1, 8, 0),             // a page
        (9, 8, 0x200),         // PRP1 and PRP2
        (17, 3, 0xffc),        // DWs on the end of a page
        (20, 256, 0),          // the largest, with a PRP list
        (276, 255, 0x1f4),     // a list, from an offset
        (NS_BLOCKS - 1, 1, 0), // the last block
    ];
    let mut written = Vec::new();
    for (i, &(slba, blocks, offset)) in shapes.iter().enumerate() {
        let data = pattern(i as u64, blocks * BLOCK);
        let buf = host.buffer(offset, data.len());
        host.fill(&buf, &data);
        assert_eq!(host.rw(WRITE, slba, &buf).status, SUCCESS, "write {i}");
        written.push(data);
    }
    for (i, &(slba, blocks, offset)) in shapes.iter().enumerate().rev() {
        let buf = host.buffer(offset ^ 0x100, blocks * BLOCK);
        assert_eq!(host.rw(READ, slba, &buf).status, SUCCESS, "read {i}");
        assert!(host.contents(&buf) == written[i], "data of {i}");
    }
}

#[test]
fn prp_lists_chain_across_pages() {
    let mut host = Host::enabled();
    host.create_queues(1, 4, None);
    let data = pattern(7, 256 * BLOCK);
    let buf = host.buffer(0, data.len());
    host.fill(&buf, &data);
    let list = host.alloc(1) + PAGE - 16;
    let mut cmd = command(WRITE);
    cmd[1] = 1;
    cmd[12] = 255;
    let (prp1, prp2) = host.prps(&buf, list);
    assert_eq!(prp2, list);
    cmd[6] = prp1 as u32;
    cmd[8] = prp2 as u32;
    assert_eq!(host.command(1, cmd).status, SUCCESS);

    let back = host.buffer(0, data.len());
    assert_eq!(host.rw(READ, 0, &back).status, SUCCESS);
    assert_eq!(host.contents(&back), data);
}

#[test]
fn io_commands_check_their_arguments() {
    let mut host = Host::enabled();
    host.create_queues(1, 16, None);
    let buf = host.buffer(0, 2 * BLOCK);
    let rw = |slba: u64, blocks: u32, nsid: u32| {
        let mut cmd = command(READ);
        cmd[1] = nsid;
        cmd[6] = buf.pages[0] as u32;
        cmd[10] = slba as u32;
        cmd[11] = (slba >> 32) as u32;
        cmd[12] = blocks - 1;
        cmd
    };
    let mut flush = command(FLUSH);
    for (cmd, status, what) in [
        (rw(NS_BLOCKS - 2, 2, 1), SUCCESS, "the last two blocks"),
        (rw(NS_BLOCKS - 1, 2, 1), LBA_RANGE, "past the end"),
        (rw(1 << 40, 1, 1), LBA_RANGE, "far past the end"),
        (rw(0, 1, 2), INVALID_NS, "namespace 2"),
        (rw(0, 257, 1), INVALID_FIELD, "more than MDTS"),
        (flush, INVALID_NS, "flush namespace 0"),
        (command(0x7f), INVALID_OPCODE, "opcode 0x7f"),
    ] {
        assert_eq!(host.command(1, cmd).status, status, "{what}");
    }
    for nsid in [1, 0xffff_ffff] {
        flush[1] = nsid;
        assert_eq!(host.command(1, flush).status, SUCCESS, "flush {nsid:#x}");
    }
}

#[test]
fn unreadable_data_fails_the_command() {
    let mut host = Host::enabled();
    host.create_queues(1, 4, None);
    let mut cmd = command(WRITE);
    cmd[1] = 1;
    cmd[6] = 0x8000_0000;
    assert_eq!(host.command(1, cmd).status, DATA_TRANSFER);
    let page = host.alloc(1);
    let mut cmd = command(IDENTIFY);
    cmd[10] = 1;
    cmd[6] = page as u32 + 0x800;
    cmd[8] = 0x8000_0000;
    assert_eq!(
        host.admin(cmd).status,
        SUCCESS,
        "writes to nowhere are posted"
    );
}

#[test]
fn completions_raise_their_queues_vector() {
    let mut host = Host::enabled();
    host.admin(command(GET_FEATURES));
    assert_eq!(host.rc.take_msis(), [0], "admin");
    host.create_queues(1, 4, Some(2));
    host.create_queues(2, 4, None);
    host.rc.take_msis();
    host.command(1, command(FLUSH));
    assert_eq!(host.rc.take_msis(), [2]);
    host.command(2, command(FLUSH));
    assert_eq!(host.rc.take_msis(), [0_u32; 0], "interrupts disabled");
}

#[test]
fn completion_queue_phase_flips_on_each_pass() {
    let mut host = Host::enabled();
    host.create_queues(1, 3, None);
    for i in 0..10 {
        let mut flush = command(FLUSH);
        flush[1] = 1;
        let cqe = host.command(1, flush);
        assert_eq!(cqe.status, SUCCESS, "command {i}");
        assert_eq!(cqe.sq_head, (i + 1) % 3);
    }
}

#[test]
fn a_full_completion_queue_waits_for_its_head_doorbell() {
    let mut host = Host::enabled();
    host.create_queues(1, 3, None);
    let mut flush = command(FLUSH);
    flush[1] = 1;
    let cids: Vec<u16> = (0..2).map(|_| host.queue_command(1, flush)).collect();
    host.ring(1);
    let first = host.take_completion(1).unwrap();
    let second = host.take_completion(1).unwrap();
    assert_eq!([first.cid, second.cid], cids[..]);
    let third = host.submit(1, flush);
    assert_eq!(host.take_completion(1), None, "no room");
    host.ring_head(1);
    assert_eq!(host.take_completion(1).unwrap().cid, third);
}

#[test]
fn async_event_requests_are_held() {
    let mut host = Host::enabled();
    host.submit(0, command(ASYNC_EVENT));
    assert_eq!(host.completion(0), None);
    let cqe = host.admin(command(GET_FEATURES));
    assert_eq!(cqe.sq_head, 2, "both taken");
}

#[test]
fn disabling_clears_the_queues() {
    let mut host = Host::enabled();
    host.create_queues(1, 4, None);
    let data = pattern(3, BLOCK);
    let buf = host.buffer(0, BLOCK);
    host.fill(&buf, &data);
    host.rw(WRITE, 5, &buf);
    host.disable();
    host.enable(4);
    assert_eq!(
        host.admin(command(GET_FEATURES)).sq_head,
        1,
        "a fresh admin queue"
    );
    let q = host.queue(4);
    host.ctrl().queues[1] = Some(q);
    host.submit(1, command(FLUSH));
    assert_eq!(host.completion(1), None, "queue 1 is gone");

    host.create_queues(2, 4, None);
    let back = host.buffer(0, BLOCK);
    let mut read = command(READ);
    read[1] = 1;
    read[10] = 5;
    let read = host.with_buffer(read, &back);
    assert_eq!(host.command(2, read).status, SUCCESS);
    assert!(host.contents(&back) == data, "the namespace keeps its data");
}

#[test]
fn an_unreadable_submission_queue_is_fatal_until_reset() {
    let mut host = Host::new();
    host.set_reg(AQA, 0x0003_0003);
    host.set_reg64(ASQ_LO, 0x8000_0000);
    let cq = host.alloc(1);
    host.set_reg64(ACQ_LO, cq);
    host.set_reg(CC, CC_EN_MASK);
    host.set_reg(DB_SQTDBL, 1);
    assert_eq!(host.reg(CSTS), CSTS_RDY_MASK | CSTS_CFS_MASK);
    host.disable();
    host.enable(4);
    assert_eq!(host.admin(command(GET_FEATURES)).status, INVALID_FIELD);
}

#[test]
fn shutdown_reports_complete() {
    let mut host = Host::enabled();
    let cc = host.reg(CC);
    host.set_reg(CC, cc | 1 << CC_SHN_SHIFT);
    assert_eq!(host.reg(CSTS), CSTS_RDY_MASK | 2 << CSTS_SHST_SHIFT);
}

#[test]
fn over_vfio_user() {
    let mut s = TestServer::function::<Top>();
    enable_master(&mut s);
    enable_msix(&mut s);
    s.mem_write(BAR0 + AQA, 0xf, 0x0003_0003);
    s.mem_write(BAR0 + ASQ_LO, 0xf, iova(HOST) as u32);
    s.mem_write(BAR0 + ASQ_HI, 0xf, (iova(HOST) >> 32) as u32);
    s.mem_write(BAR0 + ACQ_LO, 0xf, iova(HOST + PAGE) as u32);
    s.mem_write(BAR0 + ACQ_HI, 0xf, (iova(HOST + PAGE) >> 32) as u32);
    s.mem_write(BAR0 + CC, 0xf, CC_EN_MASK);
    assert_eq!(s.mem_read(BAR0 + CSTS, 0xf), CSTS_RDY_MASK);
    let mut identify = command(IDENTIFY);
    identify[0] |= 0x42 << 16;
    identify[6] = iova(HOST + 2 * PAGE) as u32;
    identify[7] = (iova(HOST + 2 * PAGE) >> 32) as u32;
    identify[10] = 1;
    let sqe: Vec<u8> = identify.iter().flat_map(|d| d.to_le_bytes()).collect();
    s.ram_write(HOST, &sqe);
    s.mem_write(BAR0 + DB_SQTDBL, 0xf, 1);

    let mut cqe = [0; 16];
    s.ram_read(HOST + PAGE, &mut cqe);
    assert_eq!(le32(&cqe, 12), 1 << 16 | 0x42, "success, phase 1, CID");
    let mut vid = [0; 2];
    s.ram_read(HOST + 2 * PAGE, &mut vid);
    assert_eq!(u16::from_le_bytes(vid), IDENTITY.vendor_id);
    assert_eq!(s.take_msis(), [0], "vector 0, once");
}

#[test]
fn over_pcie_link() {
    let mut t = PcieLink::unix::<Top>();
    enable_master(&mut t);
    enable_msix(&mut t);
    let reg = |t: &mut PcieLink, r| t.mem_read(BAR0 + r, 0xf);
    t.mem_write(BAR0 + AQA, 0xf, 0x0003_0003);
    t.mem_write(BAR0 + ASQ_LO, 0xf, iova(HOST) as u32);
    t.mem_write(BAR0 + ASQ_HI, 0xf, (iova(HOST) >> 32) as u32);
    t.mem_write(BAR0 + ACQ_LO, 0xf, iova(HOST + PAGE) as u32);
    t.mem_write(BAR0 + ACQ_HI, 0xf, (iova(HOST + PAGE) >> 32) as u32);
    t.mem_write(BAR0 + CC, 0xf, CC_EN_MASK);
    t.poll(|t| reg(t, CSTS) == CSTS_RDY_MASK);
    let mut identify = command(IDENTIFY);
    identify[0] |= 0x42 << 16;
    identify[6] = iova(HOST + 2 * PAGE) as u32;
    identify[7] = (iova(HOST + 2 * PAGE) >> 32) as u32;
    identify[10] = 1;
    let sqe: Vec<u8> = identify.iter().flat_map(|d| d.to_le_bytes()).collect();
    t.ram_write(HOST, &sqe);
    t.mem_write(BAR0 + DB_SQTDBL, 0xf, 1);

    let mut msis = Vec::new();
    t.poll(|t| {
        msis.extend(t.take_msis());
        !msis.is_empty()
    });
    assert_eq!(msis, [0], "vector 0, once");
    let mut cqe = [0; 16];
    t.ram_read(HOST + PAGE, &mut cqe);
    assert_eq!(le32(&cqe, 12), 1 << 16 | 0x42, "success, phase 1, CID");
    let mut vid = [0; 2];
    t.ram_read(HOST + 2 * PAGE, &mut vid);
    assert_eq!(u16::from_le_bytes(vid), IDENTITY.vendor_id);
}
