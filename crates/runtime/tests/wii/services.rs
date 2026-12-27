use super::*;

const INPUT: u32 = 0x7000;
const OUTPUT: u32 = 0x8000;
const VECTORS: u32 = 0xe000;
const ID: [u8; 32] = *b"PPSD00synthetic disc identifier!";
const TITLE: u64 = 0x0001_0000_5050_5344;
const METADATA_TITLE: u64 = 0x0001_0000_5050_5358;

fn disc(with_metadata: bool) -> wii::DiscInfo {
    let mut disc = wii::DiscInfo::extracted(ID, 4096, 58);
    if with_metadata {
        let partition = disc.partitions.get_mut(&0).unwrap();
        let bytes = &mut partition.metadata;
        bytes[0x180] = 3;
        bytes[0x18c..0x194].copy_from_slice(&METADATA_TITLE.to_be_bytes());
        bytes[0x19a..0x1d8].fill(0x23);
        bytes[0x1d8..0x1dc].fill(0xf0);
        bytes[0x1dc..0x1e0].copy_from_slice(&[0x01, 0x23, 0, 1]);
        bytes.extend(1..=0x24);
        disc.ticket = Some((2, (0..0x2a4).map(|n| n as u8).collect()));
    }
    disc
}

pub(super) fn boot(log: Log, with_metadata: bool) -> Machine {
    boot_disc(log, disc(with_metadata))
}

pub(super) fn boot_disc(log: impl Host + 'static, disc: wii::DiscInfo) -> Machine {
    let mut m = machine(log);
    m.initialize_wii_services(disc, &Default::default(), &Default::default())
        .unwrap();
    program(&mut m);
    m
}

pub(super) fn finish(m: &mut Machine, due: u64, slot: usize, command: u32, result: i32) {
    reply(m, due, slot, command, result);
    let cycle = relaunch(m);
    at(m, cycle);
}

pub(super) fn open(m: &mut Machine, path: &str, result: i32) {
    let mut bytes = path.as_bytes().to_vec();
    bytes.push(0);
    m.write_physical(INPUT, &bytes).unwrap();
    request(m, 0, [1, 0, 0, INPUT, 3, 0, 0, 0]);
    let ack = submit(m, 0);
    finish(m, ack + 100, 0, 1, result);
}

pub(super) fn vectors(
    m: &mut Machine,
    slot: usize,
    fd: u32,
    number: u32,
    inputs: &[&[u8]],
    outputs: &[u32],
) {
    let mut table = Vec::new();
    for (index, bytes) in inputs.iter().enumerate() {
        let address = INPUT + index as u32 * 0x100;
        m.write_physical(address, bytes).unwrap();
        table.extend(address.to_be_bytes());
        table.extend((bytes.len() as u32).to_be_bytes());
    }
    for (index, &size) in outputs.iter().enumerate() {
        let address = OUTPUT + index as u32 * 0x5000;
        m.write_physical(address, &vec![0xa5; size as usize + 1])
            .unwrap();
        table.extend(address.to_be_bytes());
        table.extend(size.to_be_bytes());
    }
    m.write_physical(VECTORS, &table).unwrap();
    request(
        m,
        slot,
        [
            7,
            0,
            fd,
            number,
            inputs.len() as u32,
            outputs.len() as u32,
            VECTORS,
            0,
        ],
    );
}

pub(super) fn control(m: &mut Machine, fd: u32, number: u32, input: &[u8], size: u32, result: i32) {
    m.write_physical(INPUT, input).unwrap();
    m.write_physical(OUTPUT, &vec![0xa5; size as usize + 1])
        .unwrap();
    request(
        m,
        0,
        [6, 0, fd, number, INPUT, input.len() as u32, OUTPUT, size],
    );
    let ack = submit(m, 0);
    finish(m, ack + 100, 0, 6, result);
}

pub(super) fn es(
    m: &mut Machine,
    number: u32,
    inputs: &[&[u8]],
    size: Option<u32>,
    result: i32,
    expected: &[u8],
) {
    let outputs: Vec<_> = size.into_iter().collect();
    vectors(m, 0, 0, number, inputs, &outputs);
    let ack = submit(m, 0);
    finish(m, ack + 100, 0, 7, result);
    if size.is_some() {
        assert_eq!(
            m.ram(OUTPUT, expected.len()).unwrap(),
            expected,
            "request {number:#x}"
        );
        assert_eq!(
            m.ram(OUTPUT + expected.len() as u32, 1).unwrap(),
            &[0xa5],
            "request {number:#x}"
        );
    }
}

#[test]
fn es_launch_validates_the_ticket_view_and_stops_without_reply() {
    let mut m = boot(Log::default(), false);
    open(&mut m, "/dev/es", 0);
    let target = 0x0001_0004_4142_4344u64;
    vectors(
        &mut m,
        1,
        0,
        0x08,
        &[&target.to_be_bytes(), &[0; 0xd7]],
        &[],
    );
    let ack = submit(&mut m, 1);
    finish(&mut m, ack + 100, 1, 7, -1017);

    vectors(
        &mut m,
        1,
        0,
        0x08,
        &[&target.to_be_bytes(), &[0; 0xd8]],
        &[],
    );
    m.cpu.pc = MAIN;
    m.cpu.gpr[5] = BLOCKS[1];
    m.cpu.gpr[6] = ENABLES | 1;
    // Acknowledgement consumes the request at its service point.
    assert_eq!(m.run(41), Stop::Launch(target));
    assert_eq!(get(&mut m, BLOCKS[1], 4), 7);
    assert_eq!(get(&mut m, IPC + 4, 4) & 4, 0);
}

#[test]
fn es_wii_menu_ticket_view_allows_a_guest_to_request_the_launcher() {
    let mut m = boot(Log::default(), false);
    open(&mut m, "/dev/es", 0);
    let target = alchemii_wii::services::WII_MENU_TITLE;
    let title = target.to_be_bytes();
    let one = 1u32.to_be_bytes();
    let mut view = [0; 0xd8];
    view[0x10..0x18].copy_from_slice(&title);
    es(&mut m, 0x12, &[&title], Some(4), 0, &one);
    es(&mut m, 0x13, &[&title, &one], Some(0xd8), 0, &view);

    vectors(&mut m, 1, 0, 0x08, &[&title, &view], &[]);
    m.cpu.pc = MAIN;
    m.cpu.gpr[5] = BLOCKS[1];
    m.cpu.gpr[6] = ENABLES | 1;
    assert_eq!(m.run(41), Stop::Launch(target));
}

#[test]
fn es_play_limits_return_a_zero_count_and_validate_vectors() {
    let mut m = boot(Log::default(), false);
    open(&mut m, "/dev/es", 0);
    let title = TITLE.to_be_bytes();
    let other = 0u64.to_be_bytes();
    for (input, outputs, result) in [
        (title.as_slice(), &[0, 4][..], 0),
        (title.as_slice(), &[16, 4][..], 0),
        (other.as_slice(), &[8, 4][..], -106),
        (title.as_slice(), &[4, 4][..], -1017),
        (title.as_slice(), &[8, 8][..], -1017),
        (&title[..7], &[8, 4][..], -1017),
        (title.as_slice(), &[4][..], -1017),
    ] {
        vectors(&mut m, 0, 0, 0x16, &[input], outputs);
        let ack = submit(&mut m, 0);
        finish(&mut m, ack + 100, 0, 7, result);
        assert_eq!(
            m.ram(OUTPUT, outputs[0] as usize + 1).unwrap(),
            vec![0xa5; outputs[0] as usize + 1]
        );
        if let Some(&size) = outputs.get(1) {
            let mut expected = vec![0xa5; size as usize + 1];
            if result == 0 {
                expected[..4].fill(0);
            }
            assert_eq!(m.ram(OUTPUT + 0x5000, expected.len()).unwrap(), expected);
        }
    }
}

#[test]
fn es_guest_requests_with_disc_metadata_and_extracted_defaults() {
    for with_metadata in [true, false] {
        let log = Log::default();
        let mut m = boot(log.clone(), with_metadata);
        open(&mut m, "/dev/es", 0);
        open(&mut m, "/dev/es", 1);
        open(&mut m, "/dev/es", 2);
        open(&mut m, "/dev/es", -1016);
        open(&mut m, "/dev/absent", -6);
        open(&mut m, "/shared2/sys/SYSCONF", 3);
        let title = if with_metadata { METADATA_TITLE } else { TITLE }.to_be_bytes();
        let other = 0x0001_0001_1234_5678u64.to_be_bytes();
        let one = 1u32.to_be_bytes();
        let zero = 0u32.to_be_bytes();
        let metadata = disc(with_metadata).partitions.remove(&0).unwrap().metadata;

        es(&mut m, 7, &[], Some(8), 0, &0x0bad_cafeu32.to_be_bytes());
        es(&mut m, 0x0e, &[], Some(4), 0, &one);
        es(&mut m, 0x0f, &[&one], Some(8), 0, &title);
        es(&mut m, 0x10, &[&title], Some(4), 0, &0u32.to_be_bytes());
        es(&mut m, 0x12, &[&other], Some(4), 0, &zero);
        let count = u32::from(with_metadata).to_be_bytes();
        es(&mut m, 0x12, &[&title], Some(4), 0, &count);
        let mut ticket = vec![0, 0, 0, 2];
        ticket.extend((0x1d0..0x2a4).map(|index| index as u8));
        let (result, ticket) = if with_metadata {
            (0, ticket.as_slice())
        } else {
            (-106, &[][..])
        };
        es(&mut m, 0x13, &[&title, &one], Some(0xd8), result, ticket);
        es(&mut m, 0x1b, &[], Some(0xd8), result, ticket);
        es(&mut m, 0x1b, &[&[]], Some(0xd8), result, ticket);
        es(&mut m, 0x1b, &[&[0; 0xd8]], Some(0xd8), result, ticket);

        let mut view = vec![0; 0x5c];
        view[4..12].copy_from_slice(&0x1_0000_003au64.to_be_bytes());
        view[12..20].copy_from_slice(&title);
        if with_metadata {
            view[0] = 3;
            view[0x1a..0x58].fill(0x23);
            view[0x58..0x5c].copy_from_slice(&[1, 0x23, 0, 1]);
            view.extend(1..=0x10);
        }
        let size = (view.len() as u32).to_be_bytes();
        es(&mut m, 0x14, &[&title], Some(4), 0, &size);
        es(
            &mut m,
            0x15,
            &[&title, &size],
            Some(view.len() as u32 + 1),
            0,
            &view,
        );
        es(
            &mut m,
            0x1d,
            &[&other],
            Some(0x1e),
            0,
            b"/title/00010001/12345678/data\0",
        );
        es(&mut m, 0x20, &[], Some(8), 0, &title);
        es(&mut m, 0x21, &[&title], None, 0, &[]);
        es(&mut m, 0x21, &[&other], None, -1017, &[]);
        es(&mut m, 0x2e, &[], Some(4), 0, &4u32.to_be_bytes());
        es(&mut m, 0x34, &[&title], Some(4), -106, &[]);
        let size = (metadata.len() as u32).to_be_bytes();
        es(
            &mut m,
            0x35,
            &[&title, &size],
            Some(metadata.len() as u32),
            -106,
            &[],
        );
        es(&mut m, 0x39, &[], Some(4), 0, &size);
        es(
            &mut m,
            0x3a,
            &[&size],
            Some(metadata.len() as u32),
            0,
            &metadata,
        );
        es(&mut m, 0x14, &[&other], Some(4), -106, &[]);
        es(&mut m, 0x07, &[], Some(3), -1017, &[]);
        es(&mut m, 0x07, &[&one], Some(4), -1017, &[]);
        es(&mut m, 0xffff, &[], Some(4), -1017, &[]);
        control(&mut m, 0, 0x07, &[], 4, -4);
        assert!(
            log.0
                .borrow()
                .iter()
                .any(|line| line.ends_with("unsupported result=-1017"))
        );

        request(&mut m, 0, [2, 0, 1, 0, 0, 0, 0, 0]);
        let ack = submit(&mut m, 0);
        finish(&mut m, ack + 100, 0, 2, 0);
        open(&mut m, "/dev/es", 1);
    }
}

pub(super) fn di_command(number: u32, arg1: u32, arg2: u32) -> [u8; 32] {
    let mut bytes = [0; 32];
    bytes[..4].copy_from_slice(&[number as u8 ^ 0x80, 0xda, 0x91, 0x5b]);
    bytes[4..8].copy_from_slice(&arg1.to_be_bytes());
    bytes[8..12].copy_from_slice(&arg2.to_be_bytes());
    bytes
}

pub(super) fn di(m: &mut Machine, number: u32, arg1: u32, arg2: u32, size: u32, result: i32) {
    m.write_physical(INPUT, &di_command(number, arg1, arg2))
        .unwrap();
    m.write_physical(OUTPUT, &vec![0xa5; size as usize + 1])
        .unwrap();
    request(m, 0, [6, 0, 0, number, INPUT, 32, OUTPUT, size]);
    let ack = submit(m, 0);
    let delay = match (number, result) {
        (0xab, _) => 10_000,
        (0x71 | 0x8d, 2) => 10_013,
        (0x12 | 0x70 | 0x71 | 0x8a | 0x8b | 0x8d | 0xd2 | 0xdd | 0xe3, _) => 1000,
        _ => 100,
    };
    finish(m, ack + delay, 0, 6, result);
    assert_eq!(m.ram(OUTPUT + size, 1).unwrap(), &[0xa5]);
}

pub(super) fn partition(m: &mut Machine, offset: u32, result: i32) {
    vectors(
        m,
        0,
        0,
        0x8b,
        &[&di_command(0x8b, offset / 4, 0), &[], &[]],
        &[0x49e4, 0x20],
    );
    let ack = submit(m, 0);
    finish(m, ack + 1000, 0, 7, result);
}

#[test]
fn di_partition_reset_status_bounds_and_errors() {
    let mut m = boot(Log::default(), true);
    open(&mut m, "/dev/di", 0);
    partition(&mut m, 0, 0x80);
    di(&mut m, 0x70, 0, 0, 31, 0x20);
    di(&mut m, 0x12, 0, 0, 32, 1);
    assert_eq!(get(&mut m, OUTPUT + 4, 4), 0x2002_0402);
    di(&mut m, 0x79, 0, 0, 0, 4);
    di(&mut m, 0x7a, 0, 0, 4, 1);
    assert_eq!(get(&mut m, OUTPUT, 4), 0);
    di(&mut m, 0x8a, 1, 0, 0, 1);
    di(&mut m, 0x88, 0, 0, 4, 1);
    assert_eq!(get(&mut m, OUTPUT, 4), 0);
    di(&mut m, 0x71, 32, 0, 32, 0x20);
    partition(&mut m, 0, 0x80);
    di(&mut m, 0x70, 0, 0, 32, 1);
    assert_eq!(m.ram(OUTPUT, 32).unwrap(), ID);
    di(&mut m, 0x88, 0, 0, 4, 1);
    assert_eq!(get(&mut m, OUTPUT, 4), 2);
    partition(&mut m, 0x8000, 0x20);
    partition(&mut m, 0, 1);
    let metadata = disc(true).partitions.remove(&0).unwrap().metadata;
    assert_eq!(m.ram(OUTPUT, metadata.len()).unwrap(), metadata);
    assert_eq!(get(&mut m, OUTPUT + 0x5000, 4), 0);
    di(&mut m, 0x71, 32, 1024, 32, 2);
    di(&mut m, 0xe0, 0, 0, 4, 1);
    assert_eq!(get(&mut m, OUTPUT, 4), 0x0005_2100);
    di(&mut m, 0x83, 0, 0, 4, 1);
    assert_eq!(get(&mut m, OUTPUT, 4), 0);
    di(&mut m, 0x8d, 31, 0, 32, 0x80);
    di(&mut m, 0x8d, 32, 0x50000 / 4, 32, 0x20);
    di(&mut m, 0xa4, 0, 0, 0, 2);
    di(&mut m, 0xe0, 0, 0, 4, 1);
    assert_eq!(get(&mut m, OUTPUT, 4), 0x0005_2000);
    di(&mut m, 0xff, 0, 0, 4, 0x80);
    assert_eq!(get(&mut m, OUTPUT, 4), 0xa5a5_a5a5);
    di(&mut m, 0x8c, 0, 0, 0, 1);
    di(&mut m, 0x71, 32, 0, 32, 0x20);
    partition(&mut m, 0, 1);
    di(&mut m, 0x7e, 0, 0, 0, 1);
    di(&mut m, 0x71, 32, 0, 32, 0x20);
}

pub(super) fn read_request(
    m: &mut Machine,
    slot: usize,
    number: u32,
    offset: u64,
    output: u32,
) -> u64 {
    m.write_physical(INPUT, &di_command(number, 32, (offset / 4) as u32))
        .unwrap();
    m.write_physical(output, &[0xa5; 33]).unwrap();
    request(m, slot, [6, 0, 0, number, INPUT, 32, output, 32]);
    submit(m, slot)
}

#[test]
fn di_raw_capacity_and_padding_by_layer() {
    for (size, dual) in [(0x1_1824_0000, false), (0x1_1824_0001, true)] {
        let mut source = disc(false);
        source.raw_size = size;
        let mut m = boot_disc(Log::default(), source);
        open(&mut m, "/dev/di", 0);

        for (offset, accessible) in [
            (0x4ffe0, true),
            (0x1_1828_0000, dual),
            (0x1_fb50_0000, false),
        ] {
            let ack = read_request(&mut m, 1, 0x8d, offset, OUTPUT);
            if accessible {
                let (id, read) = m.wii_reads().next().unwrap();
                assert_eq!((read.source, read.offset), (wii::DiscSource::Raw, offset));
                m.complete_wii_read(id, Some(vec![0xab; 2])).unwrap();
                finish(&mut m, ack + 10_013, 1, 6, 1);
                assert_eq!(get(&mut m, OUTPUT, 4), 0xabab_0000);
                assert_eq!(m.ram(OUTPUT + 4, 28).unwrap(), &[0; 28]);
            } else {
                assert_eq!(m.wii_reads().count(), 0);
                finish(&mut m, ack + 10_013, 1, 6, 2);
                assert_eq!(m.ram(OUTPUT, 32).unwrap(), &[0xa5; 32]);
                di(&mut m, 0xe0, 0, 0, 4, 1);
                assert_eq!(get(&mut m, OUTPUT, 4), 0x0005_2100);
                di(&mut m, 0x83, 0, 0, 4, 1);
                assert_eq!(get(&mut m, OUTPUT, 4), 0);
            }
        }
    }
}

fn async_scenario(fallback: bool, restore: bool) -> Vec<String> {
    // Far enough from the first read for the full seek time (spec 02a section 11.4).
    const FAR: u64 = 0x2000_0040;
    let log = Log::default();
    let start = || {
        let mut disc = disc(true);
        disc.partitions.get_mut(&0).unwrap().size = FAR + 0x100;
        boot_disc(log.clone(), disc)
    };
    let mut m = start();
    m.force_fallback(fallback);
    open(&mut m, "/dev/di", 0);
    open(&mut m, "/dev/stm/eventhook", 1);
    open(&mut m, "/dev/fs", 2);
    control(&mut m, 2, 9, &fs_attributes("/tmp/file"), 0, 0);
    open(&mut m, "/tmp/file", 3);
    m.wii_storage_changes(false);
    m.write_physical(INPUT, b"unsaved").unwrap();
    file_call(&mut m, 4, 3, INPUT, 7, 7);
    assert!(m.wii_storage_changes(false).is_empty());
    request(&mut m, 3, [6, 0, 1, 0x1000, 0, 0, OUTPUT + 0x100, 4]);
    submit(&mut m, 3);
    let first = read_request(&mut m, 1, 0x71, 0, OUTPUT);
    read_request(&mut m, 2, 0x71, FAR, OUTPUT + 32);
    let (id, read) = m.wii_reads().next().unwrap();
    assert_eq!(read.offset, 0);
    m.complete_wii_read(id, Some(vec![1; 32])).unwrap();

    if restore {
        let snapshot = m.save_state().unwrap();
        drop(m);
        m = start();
        // What it wrote at its own start stays its own to report.
        m.wii_storage_changes(false);
        m.restore_state(&snapshot).unwrap();
    }
    assert_eq!(m.wii_reads().count(), 0);
    at(&mut m, first + 10_012);
    assert_eq!(m.ram(OUTPUT, 64).unwrap(), &[0xa5; 64]);
    reply(&mut m, first + 10_013, 1, 6, 1);
    assert_eq!(m.ram(OUTPUT, 32).unwrap(), &[1; 32]);
    let (id, read) = m.wii_reads().next().unwrap();
    assert_eq!(
        (read.source, read.offset),
        (wii::DiscSource::Partition(0), FAR)
    );
    m.complete_wii_read(id, Some(vec![2; 32])).unwrap();

    // An event can complete independently of the queued read. Its reply still
    // waits for the guest to relaunch after the first reply.
    m.press_wii_button(wii::Button::Reset);
    assert_eq!(get(&mut m, BLOCKS[3], 4), 6);
    let cycle = relaunch(&mut m);
    finish(&mut m, cycle, 3, 6, 0);
    assert_eq!(get(&mut m, OUTPUT + 0x100, 4), 0x0002_0000);
    finish(&mut m, first + 2 * 10_013, 2, 6, 1);
    assert_eq!(m.ram(OUTPUT + 32, 32).unwrap(), &[2; 32]);
    assert_eq!(m.ram(OUTPUT + 64, 1).unwrap(), &[0xa5]);
    di(&mut m, 0x83, 0, 0, 4, 1);
    assert_eq!(get(&mut m, OUTPUT, 4), 32);

    assert!(m.wii_storage_changes(false).is_empty());
    file_call(&mut m, 5, 3, (-7i32) as u32, 1, 0);
    file_call(&mut m, 3, 3, OUTPUT, 7, 7);
    assert_eq!(m.ram(OUTPUT, 7).unwrap(), b"unsaved");
    file_call(&mut m, 2, 3, 0, 0, 0);
    use alchemii_wii::storage::Change;
    assert!(matches!(m.wii_storage_changes(false).as_slice(),
        [Change::File { path, contents, .. }] if path == "/tmp/file" && contents == b"unsaved"));

    // A contiguous read avoids the seek, but still respects the transport minimum.
    let ack = read_request(&mut m, 1, 0x71, FAR + 32, OUTPUT);
    let (id, _) = m.wii_reads().next().unwrap();
    m.complete_wii_read(id, Some(vec![0; 31])).unwrap();
    finish(&mut m, ack + 100, 1, 6, 2);
    assert_eq!(m.ram(OUTPUT, 32).unwrap(), &[0xa5; 32]);
    di(&mut m, 0x83, 0, 0, 4, 1);
    assert_eq!(get(&mut m, OUTPUT, 4), 0);

    let ack = read_request(&mut m, 1, 0x8d, 0x4ffe0, OUTPUT);
    let (id, read) = m.wii_reads().next().unwrap();
    assert_eq!((read.source, read.offset), (wii::DiscSource::Raw, 0x4ffe0));
    m.complete_wii_read(id, None).unwrap();
    finish(&mut m, ack + 10_013, 1, 6, 1);
    assert_eq!(m.ram(OUTPUT, 32).unwrap(), &[0; 32]);
    assert_eq!(m.translated == 0, fallback);
    assert_eq!(m.fallback == 0, !fallback);
    log.0.take()
}

#[test]
fn di_async_reply_order_and_pending_event_survive_restore() {
    let normal = async_scenario(false, false);
    assert_eq!(async_scenario(true, false), normal);
    assert_eq!(async_scenario(false, true), normal);
    assert_eq!(async_scenario(true, true), normal);
}

#[test]
fn di_masking_waits_for_a_read_across_descriptors_and_replies_survive_masking() {
    let mut m = boot(Log::default(), true);
    open(&mut m, "/dev/di", 0);
    open(&mut m, "/dev/di", 1);

    let ack = read_request(&mut m, 1, 0x71, 0, OUTPUT);
    m.write_physical(INPUT + 0x100, &di_command(0x86, 0, 0))
        .unwrap();
    request(&mut m, 2, [6, 0, 1, 0x86, INPUT + 0x100, 32, 0, 0]);
    submit(&mut m, 2);

    at(&mut m, ack + 20_000);
    assert_eq!(get(&mut m, BLOCKS[1], 4), 6);
    assert_eq!(get(&mut m, BLOCKS[2], 4), 6);
    set(&mut m, IPC + 0x34, 4, 0);
    let (id, _) = m.wii_reads().next().unwrap();
    m.complete_wii_read(id, Some(vec![3; 32])).unwrap();
    let read_done = m.time;
    at(&mut m, read_done + 1);
    assert_eq!(get(&mut m, IPC + 8, 4), BLOCKS[1]);
    assert_eq!(get(&mut m, PI, 4) & LINE, 0);
    assert_eq!(m.ram(OUTPUT, 32).unwrap(), &[3; 32]);

    // The masking request has already aged past its IPC floor while queued.
    // Both replies can complete together, but neither may overwrite the other.
    assert_eq!(get(&mut m, BLOCKS[2], 4), 6);
    set(&mut m, IPC + 0x34, 4, FLAG);
    assert_eq!(get(&mut m, PI, 4) & LINE, LINE);
    at(&mut m, read_done + 6);
    assert_eq!(get(&mut m, ACK_STATUS, 4), ENABLES | 4);
    assert_eq!(get(&mut m, BLOCKS[1] + 4, 4), 1);

    let cycle = relaunch(&mut m);
    finish(&mut m, cycle, 2, 6, 1);
    assert_eq!(get(&mut m, IPC + 4, 4), ENABLES);
}

#[test]
fn stm_release_buttons_and_stop_arguments() {
    let mut m = boot(Log::default(), false);
    open(&mut m, "/dev/stm/eventhook", 0);
    open(&mut m, "/dev/stm/immediate", 1);
    control(&mut m, 1, 0x3001, &[], 4, 0);
    assert_eq!(get(&mut m, OUTPUT, 4), 0);
    control(&mut m, 1, 0x5001, &[], 0x22, 0);
    assert_eq!(
        m.ram(OUTPUT, 0x22).unwrap(),
        [&[0; 32][..], &[0xa5; 2]].concat()
    );
    control(&mut m, 1, 0x6001, &[], 0, 0);
    control(&mut m, 1, 0x6002, &[], 0, 0);
    control(&mut m, 1, 0x7001, &[], 4, 0);
    control(&mut m, 0, 0x1000, &[], 3, -4);

    request(&mut m, 1, [6, 0, 0, 0x1000, 0, 0, OUTPUT, 4]);
    submit(&mut m, 1);
    control(&mut m, 0, 0x1000, &[], 4, -6);
    request(&mut m, 2, [6, 0, 1, 0x3002, 0, 0, 0, 0]);
    let ack = submit(&mut m, 2);
    reply(&mut m, ack + 100, 1, 6, 0);
    assert_eq!(get(&mut m, OUTPUT, 4), 0);
    let cycle = relaunch(&mut m);
    finish(&mut m, cycle, 2, 6, 0);

    request(&mut m, 3, [6, 0, 0, 0x1000, 0, 0, OUTPUT, 4]);
    let ack = submit(&mut m, 3);
    m.press_wii_button(wii::Button::Power);
    finish(&mut m, ack + 100, 3, 6, 0);
    assert_eq!(get(&mut m, OUTPUT, 4), 0x0000_0800);
    drop(m);

    for (number, action) in [
        (0x2001, wii::StmAction::HotReset),
        (0x2002, wii::StmAction::HotResetForPowerDown),
        (0x2003, wii::StmAction::Shutdown),
        (0x2004, wii::StmAction::Idle),
        (0x2005, wii::StmAction::Wake),
    ] {
        let mut m = boot(Log::default(), false);
        open(&mut m, "/dev/stm/immediate", 0);
        m.write_physical(INPUT, &0x1234_5678u32.to_be_bytes())
            .unwrap();
        request(&mut m, 0, [6, 0, 0, number, INPUT, 4, 0, 0]);
        let ack = submit(&mut m, 0);
        assert_eq!(m.run(ack + 100 - m.time), Stop::Stm(action, 0x1234_5678));
    }
}

#[test]
fn kd_all_requests_and_clock_validation() {
    let mut m = boot(Log::default(), false);
    open(&mut m, "/dev/net/kd/request", 0);
    open(&mut m, "/dev/net/kd/time", 1);
    for number in (1..=3)
        .chain([5])
        .chain(9..=0xd)
        .chain(0x1e..=0x22)
        .chain([0x28])
    {
        control(&mut m, 0, number, &[], 0x25, 0);
        assert_eq!(
            m.ram(OUTPUT, 0x25).unwrap(),
            [&[0; 32][..], &[0xa5; 5]].concat()
        );
    }
    control(&mut m, 0, 1, &[], 3, 0);
    assert_eq!(m.ram(OUTPUT, 3).unwrap(), &[0xa5; 3]);
    for (numbers, size) in [(4..=4, 12), (6..=8, 8)] {
        for number in numbers {
            control(&mut m, 0, number, &[], size + 1, 0);
            assert_eq!(
                m.ram(OUTPUT, size as usize).unwrap(),
                vec![0; size as usize]
            );
            assert_eq!(m.ram(OUTPUT + size, 1).unwrap(), &[0xa5]);
        }
    }
    for number in 0xe..=0x10 {
        control(&mut m, 0, number, &[], 8, 0);
        assert_eq!(get(&mut m, OUTPUT, 4) as i32, -33);
        assert_eq!(get(&mut m, OUTPUT + 4, 4), 0xa5a5_a5a5);
    }
    control(&mut m, 1, 0x14, &[], 12, 0);
    assert_eq!(get(&mut m, OUTPUT, 4) as i32, -30);
    assert_eq!(m.ram(OUTPUT + 4, 8).unwrap(), &[0; 8]);
    control(&mut m, 1, 0x15, &[0; 12], 4, 0);
    assert_eq!(get(&mut m, OUTPUT, 4) as i32, -3);
    let mut time = 0x30df_3b00u64.to_be_bytes().to_vec();
    time.extend([0; 4]);
    control(&mut m, 1, 0x15, &time, 4, 0);
    assert_eq!(get(&mut m, OUTPUT, 4), 0);
    let sec_later = m.time + 1_000_000;
    at(&mut m, sec_later);
    control(&mut m, 1, 0x14, &[], 12, 0);
    assert_eq!(get(&mut m, OUTPUT, 4), 0);
    assert_eq!(get(&mut m, OUTPUT + 8, 4), 0x30df_3b01);
    control(&mut m, 1, 0x16, &[], 0, -9);
    control(&mut m, 1, 0x17, &[], 4, 0);
    assert_eq!(get(&mut m, OUTPUT, 4), 0);
    control(&mut m, 1, 0x18, &[], 8, 0);
    assert_eq!(m.ram(OUTPUT, 8).unwrap(), &[0; 8]);
    control(&mut m, 1, 0x14, &[], 11, -4);
    request(&mut m, 0, [6, 0, 1, 0x14, 0, 0, OUTPUT + 1, 12]);
    let ack = submit(&mut m, 0);
    finish(&mut m, ack + 100, 0, 6, -4);
}

#[test]
fn wii_storage_boot_manifest_has_default_settings_and_title_paths() {
    #[derive(Default)]
    struct StorageBoot(Rc<RefCell<Option<wii::BootFiles>>>);
    impl Host for StorageBoot {
        fn initialize_wii_storage(&mut self, files: &wii::BootFiles) -> Result<(), String> {
            *self.0.borrow_mut() = Some(files.clone());
            Ok(())
        }
    }
    let host = StorageBoot::default();
    let observed = host.0.clone();
    let mut m = Machine::new(Config::new(Profile::Wii), NullBus);
    m.attach_gamecube(HardwareConfig::default(), vec![], Some(4096), host);
    m.initialize_wii_services(disc(true), &Default::default(), &Default::default())
        .unwrap();
    let files = observed.take().unwrap();
    assert_eq!(files.empty_at_boot, "/tmp");
    assert!(
        files
            .directories
            .contains(&"/title/00010000/50505358/data".into())
    );
    assert!(
        files
            .directories
            .contains(&"/title/00010000/50505358/content".into())
    );
    assert_eq!(files.files[0].0, "/shared2/sys/SYSCONF");
    assert_eq!(&files.files[0].1[..4], b"SCv0");
    assert_eq!(&files.files[0].1[0x3ffc..], b"SCed");
    assert_eq!(
        files.files[1].0,
        "/title/00000001/00000002/data/setting.txt"
    );
    assert_eq!(files.files[1].1.len(), 256);
    assert_eq!(files.files[1].1[0], b'A' ^ 0xfa);
}

#[test]
fn wii_global_descriptor_limit_and_lowest_free_handle() {
    let mut m = boot(Log::default(), false);
    for fd in 0..32 {
        open(&mut m, "/dev/net/kd/request", fd);
    }
    open(&mut m, "/dev/di", -5);
    open(&mut m, "/dev/absent", -6);
    request(&mut m, 0, [2, 0, 11, 0, 0, 0, 0, 0]);
    let ack = submit(&mut m, 0);
    finish(&mut m, ack + 100, 0, 2, 0);
    open(&mut m, "/dev/di", 11);
}

#[test]
fn late_close_cannot_remove_reused_descriptor() {
    let mut m = boot(Log::default(), false);
    open(&mut m, "/dev/net/kd/request", 0);
    m.write_physical(INPUT, b"/dev/stm/immediate\0").unwrap();
    request(&mut m, 1, [2, 0, 0, 0, 0, 0, 0, 0]);
    let close = submit(&mut m, 1);
    request(&mut m, 2, [1, 0, 0, INPUT, 3, 0, 0, 0]);
    let open = submit(&mut m, 2);
    request(&mut m, 3, [2, 0, 0, 0, 0, 0, 0, 0]);
    let late_close = submit(&mut m, 3);
    finish(&mut m, close + 100, 1, 2, 0);
    finish(&mut m, open + 100, 2, 1, 0);
    finish(&mut m, late_close + 100, 3, 2, -4);
    control(&mut m, 0, 0x7001, &[], 4, 0);
    assert_eq!(get(&mut m, OUTPUT, 4), 0);
}

pub(super) fn fs_path(path: &str) -> [u8; 0x40] {
    let mut data = [0; 0x40];
    data[..path.len()].copy_from_slice(path.as_bytes());
    data
}

pub(super) fn fs_attributes(path: &str) -> [u8; 0x4a] {
    let mut data = [0; 0x4a];
    data[..6].copy_from_slice(&[0, 0, 0, 7, 0, 8]);
    data[6..0x46].copy_from_slice(&fs_path(path));
    data[0x46..].copy_from_slice(&[3, 1, 0, 2]);
    data
}

fn file_call(m: &mut Machine, command: u32, fd: u32, first: u32, second: u32, result: i32) {
    request(m, 0, [command, 0, fd, first, second, 0, 0, 0]);
    let ack = submit(m, 0);
    finish(m, ack + 100, 0, command, result);
}

#[test]
fn fs_requests_and_stored_descriptors() {
    let mut m = boot(Log::default(), false);
    open(&mut m, "/dev/fs", 0);
    control(&mut m, 0, 1, &[], 0, -102);
    control(&mut m, 0, 2, &[], 28, 0);
    assert_eq!(get(&mut m, OUTPUT, 4), 16384);
    assert_eq!(get(&mut m, OUTPUT + 16, 4), 256);
    control(&mut m, 0, 3, &fs_attributes("/d"), 0, 0);
    control(&mut m, 0, 9, &fs_attributes("/d/Z"), 0, 0);
    control(&mut m, 0, 9, &fs_attributes("/d/z"), 0, 0);
    control(&mut m, 0, 9, &fs_attributes("/d/z"), 0, -105);
    control(&mut m, 0, 9, &fs_attributes("/missing/z"), 0, -106);
    let mut changed = fs_attributes("/d/z");
    changed[3] = 9;
    control(&mut m, 0, 5, &changed, 0, 0);
    control(&mut m, 0, 6, &fs_path("/d/z"), 0x4b, 0);
    assert_eq!(m.ram(OUTPUT, changed.len()).unwrap(), changed);
    assert_eq!(m.ram(OUTPUT + 0x4a, 1).unwrap(), &[0xa5]);

    for (number, inputs, outputs, first, second) in [
        (4, vec![fs_path("/d").to_vec()], vec![4], 2, None),
        (
            4,
            vec![fs_path("/d").to_vec(), 2u32.to_be_bytes().to_vec()],
            vec![26, 4],
            0x5a00_7a00,
            Some(2),
        ),
        (0x0c, vec![fs_path("/d").to_vec()], vec![4, 4], 0, Some(3)),
    ] {
        let inputs: Vec<_> = inputs.iter().map(Vec::as_slice).collect();
        vectors(&mut m, 0, 0, number, &inputs, &outputs);
        let ack = submit(&mut m, 0);
        finish(&mut m, ack + 100, 0, 7, 0);
        assert_eq!(get(&mut m, OUTPUT, 4), first);
        if let Some(second) = second {
            assert_eq!(get(&mut m, OUTPUT + 0x5000, 4), second);
        }
    }
    open(&mut m, "/d", -102);
    open(&mut m, "/d/Z", 1);
    m.write_physical(INPUT, b"data").unwrap();
    file_call(&mut m, 4, 1, INPUT, 4, 4);
    control(&mut m, 1, 0x0b, &[], 8, 0);
    assert_eq!(get(&mut m, OUTPUT, 4), 4);
    assert_eq!(get(&mut m, OUTPUT + 4, 4), 4);
    file_call(&mut m, 5, 1, 5, 0, -101);
    file_call(&mut m, 5, 1, (-2i32) as u32, 2, 2);
    file_call(&mut m, 3, 1, OUTPUT, 8, 2);
    assert_eq!(m.ram(OUTPUT, 2).unwrap(), b"ta");
    let pair = [fs_path("/d/Z"), fs_path("/d/z")].concat();
    control(&mut m, 0, 8, &pair, 0, -118);
    control(&mut m, 0, 7, &fs_path("/d"), 0, -111);
    file_call(&mut m, 2, 1, 0, 0, 0);
    control(&mut m, 0, 8, &pair, 0, 0);
    for fd in 1..16 {
        open(&mut m, "/d/z", fd);
    }
    open(&mut m, "/dev/fs", -109);
    for fd in 1..16 {
        file_call(&mut m, 2, fd, 0, 0, 0);
    }
    control(&mut m, 0, 7, &fs_path("/d"), 0, 0);
    open(&mut m, "/d/z", -106);
    control(&mut m, 0, 0x0d, &[], 0, 0);
    control(&mut m, 0, 2, &[], 28, -119);
}

#[test]
fn es_reads_installed_content_and_metadata_from_storage() {
    let mut m = boot(Log::default(), false);
    open(&mut m, "/dev/es", 0);
    open(&mut m, "/dev/fs", 1);
    for (name, contents) in [
        ("title.tmd", b"stored".as_slice()),
        ("00000001.app", b"app"),
    ] {
        let path = format!("/title/00010000/50505344/content/{name}");
        control(&mut m, 1, 9, &fs_attributes(&path), 0, 0);
        open(&mut m, &path, 2);
        m.write_physical(INPUT, contents).unwrap();
        file_call(
            &mut m,
            4,
            2,
            INPUT,
            contents.len() as u32,
            contents.len() as i32,
        );
        file_call(&mut m, 2, 2, 0, 0, 0);
    }
    let title = TITLE.to_be_bytes();
    es(&mut m, 0x10, &[&title], Some(4), 0, &1u32.to_be_bytes());
    es(&mut m, 0x34, &[&title], Some(4), 0, &6u32.to_be_bytes());
    es(
        &mut m,
        0x35,
        &[&title, &6u32.to_be_bytes()],
        Some(6),
        0,
        b"stored",
    );
}

#[test]
fn channel_drive_has_no_inserted_disc() {
    let mut m = boot_disc(Log::default(), wii::DiscInfo::channel(METADATA_TITLE));
    open(&mut m, "/dev/di", 0);
    di(&mut m, 0x7a, 0, 0, 4, 1);
    assert_eq!(get(&mut m, OUTPUT, 4), 1);
    di(&mut m, 0x88, 0, 0, 4, 1);
    assert_eq!(get(&mut m, OUTPUT, 4), 1);
    di(&mut m, 0x70, 0, 0, 32, 2);
    assert_eq!(m.ram(OUTPUT, 32).unwrap(), &[0xa5; 32]);
    di(&mut m, 0xe0, 0, 0, 4, 1);
    assert_eq!(get(&mut m, OUTPUT, 4), 0x0302_3a00);
    di(&mut m, 0x71, 32, 0, 32, 0x20);
    partition(&mut m, 0, 0x80);

    let ack = read_request(&mut m, 1, 0x8d, 0, OUTPUT);
    assert_eq!(m.wii_reads().count(), 0);
    finish(&mut m, ack + 100, 1, 6, 2);
    assert_eq!(m.ram(OUTPUT, 32).unwrap(), &[0xa5; 32]);
    open(&mut m, "/dev/net/ip/top", -6);
    open(&mut m, "/dev/net/ssl", -6);
    open(&mut m, "/dev/net/kd/request", 1);
    open(&mut m, "/dev/net/kd/time", 2);
}

#[test]
fn channel_network_configuration_gives_status_and_hardware_address() {
    let mut m = boot_disc(Log::default(), wii::DiscInfo::channel(METADATA_TITLE));
    open(&mut m, "/dev/net/ncd/manage", 0);
    vectors(&mut m, 0, 0, 8, &[], &[0x20, 6]);
    let ack = submit(&mut m, 0);
    finish(&mut m, ack + 100, 0, 7, 0);
    assert_eq!(m.ram(OUTPUT, 0x21).unwrap()[..0x20], [0; 0x20]);
    assert_eq!(m.ram(OUTPUT + 0x20, 1).unwrap(), &[0xa5]);
    assert_eq!(
        m.ram(OUTPUT + 0x5000, 7).unwrap(),
        &[2, 0, 0x50, 0x52, 0x50, 0x53, 0xa5]
    );
    vectors(&mut m, 0, 0, 9, &[], &[0x20, 6]);
    let ack = submit(&mut m, 0);
    finish(&mut m, ack + 100, 0, 7, -4);

    let mut disc = boot(Log::default(), false);
    open(&mut disc, "/dev/net/ncd/manage", -6);
}
