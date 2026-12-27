//! The Wii Menu's requests, and what of the player's it may not take away (spec 03h section 7,
//! acceptance tests 3 and 4).

use super::services::*;
use super::*;
use alchemii_wii::storage::{Attributes, Change};
use std::cell::Cell;

const MENU: u64 = wii::WII_MENU_TITLE;
const HIDDEN: [u64; 2] = [0x0001_0008_4456_4458, 0x0001_0001_4841_5858];

/// Titles with a save each: one for every way to change it.
const TITLES: [u64; 5] = [
    0x0001_0000_4142_4344,
    0x0001_0001_4142_4345,
    0x0001_0001_4142_4346,
    0x0001_0001_4142_4347,
    0x0001_0001_4142_4348,
];

type Copies = Rc<RefCell<Vec<(u64, Vec<Change>)>>>;

#[derive(Clone, Default)]
struct Owner {
    files: Vec<Change>,
    copies: Copies,
    full: Rc<Cell<bool>>,
}

impl Host for Owner {
    fn wii_storage(&mut self) -> Vec<Change> {
        self.files.clone()
    }

    fn keep_save(&mut self, title: u64, save: Vec<Change>) -> Result<(), String> {
        if self.full.get() {
            return Err("the disk is full".into());
        }
        self.copies.borrow_mut().push((title, save));
        Ok(())
    }
}

fn directory(title: u64) -> String {
    format!("/title/{:08x}/{:08x}", title >> 32, title as u32)
}

fn ticket(title: u64) -> String {
    format!("/ticket/{:08x}/{:08x}.tik", title >> 32, title as u32)
}

fn file(path: String, contents: Vec<u8>) -> Change {
    Change::File {
        path,
        attributes: Attributes::default(),
        contents,
    }
}

/// Title metadata with the contents 0 and 1.
fn metadata(title: u64) -> Vec<u8> {
    let mut bytes = vec![0; 0x1e4 + 2 * 0x24];
    bytes[..4].copy_from_slice(&0x1_0001u32.to_be_bytes());
    bytes[0x18c..0x194].copy_from_slice(&title.to_be_bytes());
    bytes[0x1de..0x1e0].copy_from_slice(&2u16.to_be_bytes());
    for index in 0..2 {
        let record = 0x1e4 + index * 0x24;
        bytes[record + 3] = index as u8;
        bytes[record + 5] = index as u8;
        bytes[record + 7] = 1;
    }
    bytes
}

fn owner() -> Owner {
    let mut files = Vec::new();
    for title in TITLES.into_iter().chain(HIDDEN).chain([MENU]) {
        let root = directory(title);
        files.push(file(format!("{root}/content/title.tmd"), metadata(title)));
        files.push(file(format!("{root}/content/00000000.app"), vec![7; 8]));
        files.push(file(
            format!("{root}/data/save"),
            title.to_be_bytes().to_vec(),
        ));
        let mut bytes = vec![0; 0x2a4];
        bytes[0x1dc..0x1e4].copy_from_slice(&title.to_be_bytes());
        files.push(file(ticket(title), bytes));
    }
    files.push(file("/shared2/menu/FaceLib/RFL_DB.dat".into(), vec![1; 9]));
    files.push(file("/shared1/content.map".into(), vec![0x33; 0x1c]));
    Owner {
        files,
        ..Owner::default()
    }
}

/// The menu running with the title requests at descriptor 0 and the file system at 1.
fn menu(owner: &Owner) -> Machine {
    let mut m = boot_disc(owner.clone(), wii::DiscInfo::channel(MENU));
    open(&mut m, "/dev/es", 0);
    open(&mut m, "/dev/fs", 1);
    control(&mut m, 1, 9, &fs_attributes("/tmp/new"), 0, 0);
    m.wii_storage_changes(true);
    m
}

/// Each way the menu has to change a save, on a title of its own.
fn change_saves(m: &mut Machine, result: Option<i32>) {
    let answer = |usual| result.unwrap_or(usual);
    let save = |index: usize| format!("{}/data/save", directory(TITLES[index]));
    control(m, 1, 7, &fs_path(&save(0)), 0, answer(0));
    let pair = [fs_path("/tmp/new"), fs_path(&save(1))].concat();
    control(m, 1, 8, &pair, 0, answer(0));
    open(m, &save(2), answer(2));
    es(m, 0x17, &[&TITLES[3].to_be_bytes()], None, answer(0), &[]);
    es(m, 0x22, &[&TITLES[4].to_be_bytes()], None, answer(0), &[]);
}

fn has(m: &mut Machine, path: &str) -> bool {
    m.write_physical(0x7000, &fs_path(path)).unwrap();
    request(m, 0, [6, 0, 1, 6, 0x7000, 0x40, 0x8000, 0x4b]);
    let ack = submit(m, 0);
    at(m, ack + 104);
    let result = get(m, BLOCKS[0] + 4, 4) as i32;
    let cycle = relaunch(m);
    at(m, cycle);
    assert!(matches!(result, 0 | -106), "{path}: {result}");
    result == 0
}

#[test]
fn the_menu_changes_no_save_without_a_copy() {
    let owner = owner();
    let mut m = menu(&owner);
    change_saves(&mut m, None);
    let copies = owner.copies.borrow().clone();
    assert_eq!(copies.iter().map(|copy| copy.0).collect::<Vec<_>>(), TITLES);
    for (title, copy) in copies {
        let old = file(
            format!("{}/data/save", directory(title)),
            title.to_be_bytes().to_vec(),
        );
        assert!(copy.contains(&old), "{title:016x}");
        assert!(copy.iter().all(|record| {
            record == &old
                || matches!(record, Change::Directory { path, .. } if path.ends_with("/data"))
        }));
    }
    let root = directory(TITLES[4]);
    assert!(!has(&mut m, &format!("{root}/content/00000000.app")));
    assert!(has(&mut m, &format!("{root}/content/title.tmd")));
    assert!(has(&mut m, &format!("{root}/data/save")));
    assert!(!has(&mut m, &directory(TITLES[3])));

    // One copy per title and run, also when a state is loaded.
    let state = m.save_state().unwrap();
    let mut m = menu(&owner);
    m.restore_state(&state).unwrap();
    let path = format!("{root}/data/save");
    control(&mut m, 1, 7, &fs_path(&path), 0, 0);
    assert!(!has(&mut m, &path));
    assert_eq!(owner.copies.borrow().len(), TITLES.len());
}

#[test]
fn a_save_that_cannot_be_copied_stays() {
    let owner = owner();
    owner.full.set(true);
    let mut m = menu(&owner);
    change_saves(&mut m, Some(-102));
    assert_eq!(m.wii_storage_changes(true), []);
    for title in TITLES {
        assert!(has(&mut m, &format!("{}/data/save", directory(title))));
    }
}

#[test]
fn titles_the_menu_would_delete_are_hidden_and_stay() {
    let owner = owner();
    let mut m = menu(&owner);
    let mut titles = TITLES.to_vec();
    titles.push(MENU);
    titles.sort_unstable();
    let count = (titles.len() as u32).to_be_bytes();
    let list: Vec<u8> = titles
        .iter()
        .flat_map(|title| title.to_be_bytes())
        .collect();
    for number in [0x0c, 0x0e] {
        es(&mut m, number, &[], Some(4), 0, &count);
        let size = Some(list.len() as u32);
        es(&mut m, number + 1, &[&count], size, 0, &list);
    }
    m.wii_storage_changes(true);
    for title in HIDDEN.into_iter().chain([MENU]) {
        let bytes = title.to_be_bytes();
        es(&mut m, 0x17, &[&bytes], None, -1017, &[]);
        es(&mut m, 0x22, &[&bytes], None, -1017, &[]);
        es(&mut m, 0x3e, &[&bytes, &[0; 4]], None, -1017, &[]);
        let mut view = [0; 0xd8];
        view[0x10..0x18].copy_from_slice(&bytes);
        es(&mut m, 0x18, &[&view], None, -1017, &[]);
        for path in [directory(title), ticket(title)] {
            control(&mut m, 1, 7, &fs_path(&path), 0, -1017);
        }
    }
    assert_eq!(m.wii_storage_changes(true), []);
}

#[test]
fn formatting_stops_the_menu_with_every_file_there() {
    let owner = owner();
    for path in ["/shared2/menu", "/meta", "/title/00010000", "/sys"] {
        let mut m = menu(&owner);
        m.write_physical(0x7000, &fs_path(path)).unwrap();
        request(&mut m, 0, [6, 0, 1, 7, 0x7000, 0x40, 0, 0]);
        m.cpu.pc = MAIN;
        m.cpu.gpr[5] = BLOCKS[0];
        m.cpu.gpr[6] = ENABLES | 1;
        assert_eq!(m.run(41), Stop::FormatRefused(path.into()));
        assert_eq!(m.wii_storage_changes(true), []);
    }
    // A game's own request has nothing to do with it.
    let mut m = boot_disc(owner, wii::DiscInfo::channel(TITLES[0]));
    open(&mut m, "/dev/fs", 0);
    control(&mut m, 0, 7, &fs_path("/shared2/menu"), 0, 0);
}

#[test]
fn title_requests_of_the_menu() {
    let owner = owner();
    let mut m = menu(&owner);
    let title = TITLES[0].to_be_bytes();
    let absent = 0x0001_0001_5a5a_5a5au64.to_be_bytes();
    let one = 1u32.to_be_bytes();
    let none = [0; 4];
    let stored = metadata(TITLES[0]);
    let size = (stored.len() as u32).to_be_bytes();
    // Only content 0 is stored.
    es(&mut m, 0x10, &[&title], Some(4), 0, &one);
    es(&mut m, 0x11, &[&title, &one], Some(4), 0, &none);
    es(&mut m, 0x32, &[&stored], Some(4), 0, &one);
    es(&mut m, 0x33, &[&stored, &one], Some(4), 0, &none);
    es(&mut m, 0x12, &[&title], Some(4), 0, &one);
    es(&mut m, 0x12, &[&absent], Some(4), 0, &none);
    es(&mut m, 0x34, &[&title], Some(4), 0, &size);
    es(
        &mut m,
        0x35,
        &[&title, &size],
        Some(stored.len() as u32),
        0,
        &stored,
    );
    for number in [0x10, 0x14, 0x34] {
        es(&mut m, number, &[&absent], Some(4), -106, &[0xa5; 4]);
    }
    es(&mut m, 0x36, &[], Some(4), 0, &one);
    es(&mut m, 0x37, &[&one], Some(20), 0, &[0x33; 20]);
    // Every title has an owner, one that is not there too.
    es(&mut m, 0x21, &[&absent], None, 0, &[]);
    es(&mut m, 0x17, &[&absent], None, -106, &[]);
    es(&mut m, 0x2f, &[], None, 0, &[]);
    es(&mut m, 0x45, &[], None, -1017, &[]);
    for number in (0x01..=0x06)
        .chain([0x1e, 0x1f])
        .chain(0x26..=0x2d)
        .chain([0x30, 0x31])
    {
        es(&mut m, number, &[&title], None, -1017, &[]);
    }
    assert!(owner.copies.borrow().is_empty());
}

/// Spec 03h sections 3.2, 4.2 and 4.4.
#[test]
fn system_software_counts_as_installed_for_the_menu() {
    let owner = owner();
    let mut m = menu(&owner);
    let one = 1u32.to_be_bytes();
    let none = [0; 4];
    let view_size = 0x5cu32.to_be_bytes();
    for low in [3u64, 58, 0xff] {
        let title = (1 << 32 | low).to_be_bytes();
        let mut ticket = [0; 0xd8];
        ticket[0x10..0x18].copy_from_slice(&title);
        let mut view = [0; 0x5c];
        view[0xc..0x14].copy_from_slice(&title);
        view[0x59] = 1;
        es(&mut m, 0x12, &[&title], Some(4), 0, &one);
        es(&mut m, 0x13, &[&title, &one], Some(0xd8), 0, &ticket);
        es(&mut m, 0x10, &[&title], Some(4), 0, &one);
        es(&mut m, 0x11, &[&title, &one], Some(4), 0, &none);
        es(&mut m, 0x14, &[&title], Some(4), 0, &view_size);
        es(&mut m, 0x15, &[&title, &view_size], Some(0x5c), 0, &view);
    }
    // GameCube support has a ticket and nothing else, the titles beside it nothing at all.
    for (low, tickets) in [(1u64, &none), (0x100, &one), (0x101, &none)] {
        let title = (1 << 32 | low).to_be_bytes();
        es(&mut m, 0x12, &[&title], Some(4), 0, tickets);
        for number in [0x10, 0x14] {
            es(&mut m, number, &[&title], Some(4), -106, &[0xa5; 4]);
        }
    }
}

#[test]
fn only_the_menu_sees_a_disc_without_its_update() {
    let mut raw = vec![0; 0x10000];
    let mut put = |at: usize, value: u32| raw[at..at + 4].copy_from_slice(&value.to_be_bytes());
    put(0, 2);
    put(4, 0x40020 / 4);
    put(0x20, 0x50000 / 4);
    put(0x24, 1);
    put(0x28, 0x80000 / 4);
    let changed = wii::disc_for_menu(&raw, b"RABE");
    for (title, count, first) in [(MENU, 1, 0x80000 / 4), (TITLES[0], 2, 0x50000 / 4)] {
        let mut disc = wii::DiscInfo::channel(title);
        disc.raw_size = 0x1_1824_0000;
        disc.identifier = *b"RABE00synthetic disc identifier!";
        if title == MENU {
            disc.changed = changed.clone();
        } else {
            disc.installed_title = None;
        }
        let mut m = boot_disc(owner(), disc);
        open(&mut m, "/dev/di", 0);
        di(&mut m, 0x8a, 1, 0, 0, 1);
        for (offset, expected) in [(0x40000, count), (0x40020, first)] {
            let ack = read_request(&mut m, 1, 0x8d, offset, 0x8000);
            let (id, _) = m.wii_reads().next().unwrap();
            let start = offset as usize - 0x40000;
            m.complete_wii_read(id, Some(raw[start..start + 32].to_vec()))
                .unwrap();
            at(&mut m, ack + 20_000);
            assert_eq!(get(&mut m, 0x8000, 4), expected, "{title:016x} {offset:#x}");
            let cycle = relaunch(&mut m);
            at(&mut m, cycle);
        }
    }
}

#[test]
fn the_card_slot_is_empty_and_its_kept_request_ends_with_the_descriptor() {
    let owner = owner();
    let mut m = menu(&owner);
    open(&mut m, "/dev/sdio/slot0", 2);
    open(&mut m, "/dev/sdio/slot1", -6);
    control(&mut m, 2, 0x0b, &[], 4, 0);
    assert_eq!(get(&mut m, 0x8000, 4), 2);
    let mut command = [0; 0x24];
    command[3] = 7;
    control(&mut m, 2, 7, &command, 0x10, -4);
    command[3] = 0x40;
    m.write_physical(0x7000, &command).unwrap();
    request(&mut m, 1, [6, 0, 2, 7, 0x7000, 0x24, 0x8000, 0x10]);
    let ack = submit(&mut m, 1);
    at(&mut m, ack + 50_000);
    assert_eq!(get(&mut m, BLOCKS[1], 4), 6);

    let state = m.save_state().unwrap();
    let mut m = menu(&owner);
    m.restore_state(&state).unwrap();
    request(&mut m, 0, [2, 0, 2, 0, 0, 0, 0, 0]);
    let ack = submit(&mut m, 0);
    finish(&mut m, ack + 100, 1, 6, -4);
    let cycle = m.time;
    finish(&mut m, cycle, 0, 2, 0);

    // The slot is the console's: every title has it. Nothing else is open here, so it gets the
    // first descriptor.
    let mut m = boot_disc(owner, wii::DiscInfo::channel(TITLES[0]));
    open(&mut m, "/dev/sdio/slot0", 0);
}

#[test]
fn the_network_settings_are_empty_and_stay_so() {
    let mut m = menu(&owner());
    open(&mut m, "/dev/net/ncd/manage", 2);
    for (number, outputs) in [(3, &[0x40, 0x20][..]), (5, &[0x40, 0x20]), (1, &[0x20])] {
        vectors(&mut m, 0, 2, number, &[], outputs);
        let ack = submit(&mut m, 0);
        finish(&mut m, ack + 100, 0, 7, 0);
        for (index, &size) in outputs.iter().enumerate() {
            let address = 0x8000 + index as u32 * 0x5000;
            assert!(
                m.ram(address, size as usize)
                    .unwrap()
                    .iter()
                    .all(|&byte| byte == 0)
            );
        }
    }
    vectors(&mut m, 0, 2, 4, &[&[1; 0x40]], &[0x20]);
    let ack = submit(&mut m, 0);
    finish(&mut m, ack + 100, 0, 7, 0);
    // The state of the connection that ends the menu's wait.
    vectors(&mut m, 0, 2, 7, &[], &[0x20]);
    let ack = submit(&mut m, 0);
    finish(&mut m, ack + 100, 0, 7, 0);
    assert_eq!(get(&mut m, 0x8000, 4), 0);
    assert_eq!(get(&mut m, 0x8004, 4), 3);
}

#[test]
fn the_drive_is_open_when_no_disc_is_chosen() {
    let mut m = boot_disc(owner(), wii::DiscInfo::channel(MENU));
    open(&mut m, "/dev/di", 0);
    di(&mut m, 0x7a, 0, 0, 4, 1);
    assert_eq!(get(&mut m, 0x8000, 4), 1);
    di(&mut m, 0x70, 0, 0, 32, 2);
    di(&mut m, 0xe0, 0, 0, 4, 1);
    assert_eq!(get(&mut m, 0x8000, 4), 0x0102_3a00);
    partition(&mut m, 0, 2);
    let ack = read_request(&mut m, 1, 0x8d, 0x40000, 0x8000);
    assert_eq!(m.wii_reads().count(), 0);
    finish(&mut m, ack + 100, 1, 6, 2);
}

const GAME_PARTITION: u32 = 0x80000;
/// Where the outputs of the requests that load a game go, with room for the largest.
const LOADED: u32 = 0x10_0000;

/// A disc in the menu's drive, as `boot_disc` takes it.
fn inserted() -> wii::DiscInfo {
    let mut disc = wii::DiscInfo::channel(MENU);
    disc.raw_size = 0x1_1824_0000;
    disc.identifier = *b"RABE00synthetic disc identifier!";
    disc.game_partition = u64::from(GAME_PARTITION);
    disc.partitions.insert(
        disc.game_partition,
        wii::Partition {
            size: 0x10_0000,
            data_offset: 0x2_0000,
            metadata: metadata(TITLES[0]),
        },
    );
    disc.ticket = Some((0, vec![0x71; 0x2a4]));
    disc
}

/// A request that loads a game: `count` inputs, of which the first is the command.
fn load(m: &mut Machine, number: u32, offset: u32, count: u32, sizes: &[u32], result: i32) {
    const COMMAND: u32 = 0x7000;
    const TABLE: u32 = 0xe000;
    m.write_physical(COMMAND, &di_command(number, offset / 4, 0))
        .unwrap();
    let mut table = Vec::new();
    for index in 0..count {
        let length = if index == 0 { 32 } else { 0 };
        table.extend([COMMAND, length]);
    }
    for (index, &size) in sizes.iter().enumerate() {
        let address = LOADED + index as u32 * 0x2_0000;
        m.write_physical(address, &vec![0xa5; size as usize + 1])
            .unwrap();
        table.extend([address, size]);
    }
    let table: Vec<u8> = table.into_iter().flat_map(u32::to_be_bytes).collect();
    m.write_physical(TABLE, &table).unwrap();
    request(m, 0, [7, 0, 0, number, count, sizes.len() as u32, TABLE, 0]);
    let ack = submit(m, 0);
    finish(m, ack + 1000, 0, 7, result);
    for (index, &size) in sizes.iter().enumerate() {
        let end = LOADED + index as u32 * 0x2_0000 + size;
        assert_eq!(get(m, end, 1), 0xa5, "{number:#x} output {index}");
    }
}

/// Acceptance test 3: 0x92 and 0x90 describe the partition, and 0x94 opens it as 0x8B does.
#[test]
fn the_menu_loads_a_game_from_the_disc_in_the_drive() {
    let output = |index: u32| LOADED + index * 0x2_0000;
    let title = metadata(TITLES[0]);
    let length = title.len() as u32;
    let parameters = [0x2a4, 4, length, 4, 0, 4, 0x18000];
    let mut m = boot_disc(owner(), inserted());
    open(&mut m, "/dev/di", 0);
    di(&mut m, 0x70, 0, 0, 32, 2);
    di(&mut m, 0xe0, 0, 0, 4, 1);
    assert_eq!(get(&mut m, 0x8000, 4), 0x0206_2800);
    di(&mut m, 0x8a, 1, 0, 0, 1);
    di(&mut m, 0x70, 0, 0, 32, 1);

    load(&mut m, 0x92, GAME_PARTITION, 1, &[4, 4], 1);
    assert_eq!(get(&mut m, output(0), 4), length);
    assert_eq!(get(&mut m, output(1), 4), 0);

    load(&mut m, 0x90, GAME_PARTITION, 3, &parameters, 1);
    assert_eq!(m.ram(output(0), 0x2a4).unwrap(), &[0x71; 0x2a4]);
    assert_eq!(get(&mut m, output(1), 4), length);
    assert_eq!(m.ram(output(2), title.len()).unwrap(), title);
    assert_eq!(get(&mut m, output(3), 4), 0);
    assert_eq!(get(&mut m, output(5), 4), 0x2_0000 / 4);
    assert_eq!(m.ram(output(6), 0x18000).unwrap(), &[0; 0x18000]);

    // No partition begins there, or the outputs are too short.
    load(&mut m, 0x90, 0x50000, 3, &parameters, 0x20);
    load(&mut m, 0x92, GAME_PARTITION, 1, &[4, 3], 0x20);
    let short = [0x2a4, 4, length - 1, 4, 0, 4, 0x18000];
    load(&mut m, 0x90, GAME_PARTITION, 3, &short, 0x20);

    // None of them opened anything.
    di(&mut m, 0x71, 32, 0, 32, 0x20);
    let mut reads = Vec::new();
    for number in [0x8b, 0x94] {
        if number == 0x8b {
            partition(&mut m, GAME_PARTITION, 1);
        } else {
            load(&mut m, number, GAME_PARTITION, 4, &[0x20], 1);
            assert_eq!(get(&mut m, output(0), 4), 0);
        }
        let ack = read_request(&mut m, 1, 0x71, 0x2440, 0x8000);
        let (id, read) = m.wii_reads().next().unwrap();
        reads.push((format!("{:?}", read.source), read.offset, read.size));
        m.complete_wii_read(id, Some(vec![0x5a; 32])).unwrap();
        at(&mut m, ack + 20_000_000);
        assert_eq!(m.ram(0x8000, 32).unwrap(), &[0x5a; 32]);
        let cycle = relaunch(&mut m);
        at(&mut m, cycle);
        di(&mut m, 0x8c, 0, 0, 0, 1);
    }
    assert_eq!(reads[0], reads[1]);
}

#[test]
fn starting_the_disc_stops_the_menu_with_its_game_code() {
    let ios = |number: u64| 0x1_0000_0000 | number;
    for (target, read, stop) in [
        (ios(53), b"RSBE", Stop::LaunchDisc(*b"RSBE")),
        (ios(0x100), &[0; 4], Stop::LaunchDisc(*b"RABE")),
        (TITLES[1], b"RSBE", Stop::Launch(TITLES[1])),
    ] {
        let mut m = boot_disc(owner(), inserted());
        open(&mut m, "/dev/es", 0);
        m.write_physical(0x3180, read).unwrap();
        let view = [0; 0xd8];
        vectors(&mut m, 1, 0, 0x08, &[&target.to_be_bytes(), &view], &[]);
        m.cpu.pc = MAIN;
        m.cpu.gpr[5] = BLOCKS[1];
        m.cpu.gpr[6] = ENABLES | 1;
        assert_eq!(m.run(41), stop);
    }
}

#[test]
fn the_chosen_disc_goes_in_after_the_menu_started() {
    let mut disc = inserted();
    // The requests of this test take less than this.
    disc.inserted_ms = 1;
    let mut m = boot_disc(owner(), disc);
    open(&mut m, "/dev/di", 0);
    di(&mut m, 0x7a, 0, 0, 4, 1);
    assert_eq!(get(&mut m, 0x8000, 4), 1);
    di(&mut m, 0x70, 0, 0, 32, 2);
    at(&mut m, 800_000);
    di(&mut m, 0x7a, 0, 0, 4, 1);
    assert_eq!(get(&mut m, 0x8000, 4), 0);
}
