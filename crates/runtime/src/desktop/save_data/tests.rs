use super::*;
use alchemii_card::{Slot, flash_identifier, format as format_card};
use alchemii_wii::storage::Attributes;
use serde_json::json;

const A: Id = Id::Wii(0x0001000041424344);
const A_FILE: &str = "/title/00010000/41424344/data/a";
const B_FILE: &str = "/title/00010000/5758595a/data/b";

pub(super) struct Scratch(PathBuf);

impl Scratch {
    pub(super) fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static INDEX: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "alchemii-save-data-{}-{}",
            std::process::id(),
            INDEX.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    pub(super) fn root(&self) -> PathBuf {
        let root = self.0.join("storage");
        fs::create_dir_all(&root).unwrap();
        root
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn record(path: &str, value: u8) -> Change {
    Change::File {
        path: path.into(),
        attributes: Attributes::default(),
        contents: vec![value; 6],
    }
}

fn put(root: &Path, path: &str, value: u8, order: u64) {
    let parts = storage::record_parts(order, Attributes::default(), Some(vec![value; 6]), None);
    super::super::write_host_file(&root.join(storage::encode(path)), &parts.concat()).unwrap();
}

fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut result = BTreeMap::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            result.extend(files(&path));
        } else {
            let bytes = fs::read(&path).unwrap();
            result.insert(path, bytes);
        }
    }
    result
}

#[test]
fn save_data_listing_and_backup_leave_storage_byte_identical() {
    let temp = Scratch::new();
    let root = temp.root();
    let single = temp.0.join("single.alchemii-save");
    let whole = temp.0.join("whole.alchemii-backup");
    let card = format_card(&flash_identifier(Slot::A, 4), 4).unwrap();
    fs::write(card_path(&root).unwrap(), &card).unwrap();
    put(&root, A_FILE, 1, 0);
    put(&root, B_FILE, 9, 1);
    put(&root, MIIS, 3, 2);
    drop(StorageArea::lock_session(&root).unwrap());
    let before = files(&root);
    let listing = list(&root).unwrap();
    assert_eq!(listing.entries.len(), 3);
    assert_eq!(listing.free_blocks, Some(59));
    export_one(&root, A, &single).unwrap();
    export_all(&root, json!({}), json!({}), &whole).unwrap();
    assert_eq!(files(&root), before);

    let bytes = fs::read(single).unwrap();
    let body = bytes.strip_prefix(SINGLE).unwrap();
    let split = body.iter().position(|&byte| byte == b'\n').unwrap();
    let entry: Value = serde_json::from_slice(&body[..split]).unwrap();
    assert_eq!(entry["id"], serde_json::to_value(A).unwrap());
    assert_eq!(entry["saves"], json!([record(A_FILE, 1)]));

    let lock = StorageArea::lock_session(&root).unwrap();
    assert_eq!(
        export_one(&root, A, &whole).unwrap_err(),
        "Close the game first."
    );
    assert_eq!(
        list(&root).err().unwrap().to_string(),
        "Close the game first."
    );
    drop(lock);
}

#[test]
fn save_data_whole_library_round_trip_to_empty_storage() {
    let temp = Scratch::new();
    let root = temp.root();
    let output = temp.0.join("empty");
    let file = temp.0.join("whole.alchemii-backup");
    let card = format_card(&flash_identifier(Slot::A, 4), 4).unwrap();
    fs::write(card_path(&root).unwrap(), &card).unwrap();
    put(&root, A_FILE, 1, 0);
    put(&root, MIIS, 3, 1);
    let config = json!({"clock_24h": false, "settings": {"volume": 0.5}});
    let settings = json!({"theme": "dark"});
    export_all(&root, config.clone(), settings.clone(), &file).unwrap();

    restore_all(&output, &file, (json!({}), json!({})), |cfg, prefs| {
        assert_eq!(cfg, config);
        assert_eq!(prefs, settings);
        Ok(())
    })
    .unwrap();
    assert_eq!(
        StorageArea::load(&output).unwrap().1,
        [record(A_FILE, 1), record(MIIS, 3)]
    );
    assert_eq!(fs::read(card_path(&output).unwrap()).unwrap(), card);
}

#[test]
fn save_data_legacy_merges_and_a_damaged_archive_does_not_write() {
    let temp = Scratch::new();
    let root = temp.root();
    let legacy = temp.0.join("old.alchemii-backup");
    let card = format_card(&flash_identifier(Slot::A, 4), 4).unwrap();
    let config = json!({"clock_24h": false, "settings": {}});
    let settings = json!({});
    write_archive(
        &legacy,
        LEGACY,
        &Whole {
            config: config.clone(),
            settings: settings.clone(),
            saves: vec![record(A_FILE, 5)],
        },
        &card,
    )
    .unwrap();

    put(&root, B_FILE, 4, 0);
    put(&root, MIIS, 3, 1);
    restore_all(&root, &legacy, (json!({}), json!({})), |cfg, prefs| {
        assert_eq!(cfg, config);
        assert_eq!(prefs, settings);
        Ok(())
    })
    .unwrap();
    assert_eq!(
        StorageArea::load(&root).unwrap().1,
        [record(B_FILE, 4), record(MIIS, 3), record(A_FILE, 5)]
    );
    let automatic = earlier_copies(&root).unwrap().remove(0).path;
    let scratch_restore = temp.0.join("automatic-copy");
    restore_all(
        &scratch_restore,
        &automatic,
        (json!({}), json!({})),
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(
        StorageArea::load(&scratch_restore).unwrap().1,
        [record(B_FILE, 4), record(MIIS, 3)]
    );

    let mut bytes = fs::read(&legacy).unwrap();
    bytes[4] ^= 0xff;
    fs::write(&legacy, bytes).unwrap();
    let before = files(&root);
    assert!(
        restore_all(&root, &legacy, (json!({}), json!({})), |_, _| panic!(
            "damaged backup applied"
        ))
        .is_err()
    );
    assert_eq!(files(&root), before);
}

#[test]
fn save_data_restore_stops_when_the_recovery_copy_cannot_be_written() {
    let temp = Scratch::new();
    let root = temp.root();
    let file = temp.0.join("whole.alchemii-backup");
    put(&root, A_FILE, 1, 0);
    export_all(&root, json!({}), json!({}), &file).unwrap();
    put(&root, A_FILE, 2, 0);
    fs::write(root.join(".save-data-history"), b"blocked").unwrap();

    assert!(
        restore_all(&root, &file, (json!({}), json!({})), |_, _| {
            panic!("settings applied without a recovery copy")
        })
        .is_err()
    );
    assert_eq!(StorageArea::load(&root).unwrap().1, [record(A_FILE, 2)]);
    assert!(!transaction::pending(&root).exists());
    assert!(!root.join(".save-data-staging").exists());
}

#[test]
fn save_data_list_skips_damaged_records_without_writes() {
    let temp = Scratch::new();
    let root = temp.root();
    let damaged = root.join(storage::encode(A_FILE));
    let card = card_path(&root).unwrap();
    fs::write(&damaged, b"broken").unwrap();
    fs::write(&card, b"broken card").unwrap();
    put(&root, B_FILE, 2, 1);
    let before = files(&root);
    let result = list(&root).unwrap();
    assert_eq!(result.entries.len(), 1);
    assert!(result.free_blocks.is_none());
    assert!(result.card_notice.is_some());
    assert_eq!(files(&root), before);
    assert!(!root.join(storage::LOCK_FILE).exists());
}

#[test]
fn save_data_wii_banner_uses_guest_offsets_and_still_lists_a_short_banner() {
    let temp = Scratch::new();
    let root = temp.root();
    let path = "/title/00010000/41424344/data/banner.bin";
    let mut payload = vec![0; 0x60a0 + 48 * 48 * 2];
    payload[..4].copy_from_slice(b"WIBN");
    for (index, char) in "Orbit Garden".encode_utf16().enumerate() {
        let offset = 0x20 + index * 2;
        payload[offset..offset + 2].copy_from_slice(&char.to_be_bytes());
    }
    payload[0x60a0..].as_chunks_mut::<2>().0.fill([0xfc, 0x00]);
    let name = root.join(storage::encode(path));
    let parts = storage::record_parts(0, Attributes::default(), Some(payload), None);
    fs::write(&name, parts.concat()).unwrap();
    let result = list(&root).unwrap();
    assert_eq!(result.entries[0].name.as_deref(), Some("Orbit Garden"));
    let picture = result.entries[0].picture.as_ref().unwrap();
    assert_eq!((picture.width, picture.height), (48, 48));
    assert_eq!(&picture.rgba[..4], &[255, 0, 0, 255]);

    put(&root, path, 0, 0);
    let result = list(&root).unwrap();
    assert_eq!(result.entries[0].id, A);
    assert!(result.entries[0].picture.is_none());
}

#[test]
fn save_data_individual_restore_delete_undo_and_identity() {
    let temp = Scratch::new();
    let root = temp.root();
    let file = temp.0.join("single.alchemii-save");
    put(&root, A_FILE, 1, 0);
    put(&root, B_FILE, 9, 1);
    export_one(&root, A, &file).unwrap();
    assert!(restore_one(&root, Id::Wii(0x000100005758595a), &file).is_err());
    put(&root, A_FILE, 2, 0);
    let removed = delete_one(&root, A).unwrap();
    assert_eq!(StorageArea::load(&root).unwrap().1, [record(B_FILE, 9)]);
    undo_one(&root, &removed).unwrap();
    let restored = restore_one(&root, A, &file).unwrap();
    assert!(
        StorageArea::load(&root)
            .unwrap()
            .1
            .contains(&record(A_FILE, 1))
    );
    undo_one(&root, &restored).unwrap();
    assert!(
        StorageArea::load(&root)
            .unwrap()
            .1
            .contains(&record(A_FILE, 2))
    );
    let removed = delete_one(&root, A).unwrap();
    put(&root, A_FILE, 3, 0);
    assert!(undo_one(&root, &removed).is_err());
    for _ in 0..6 {
        restore_one(&root, A, &file).unwrap();
    }
    let history = history::next(&root, Some(A)).unwrap();
    assert_eq!(fs::read_dir(history.parent().unwrap()).unwrap().count(), 5);
}

#[test]
fn a_copy_made_for_the_wii_menu_restores_the_save() {
    let temp = Scratch::new();
    let root = temp.root();
    put(&root, A_FILE, 2, 0);
    let Id::Wii(title) = A else { unreachable!() };
    let copy = history::next(&root, Some(A)).unwrap();
    // The game's process holds the area while it makes the copy.
    let lock = StorageArea::lock_session(&root).unwrap();
    keep_for_menu(Some(&root), title, vec![record(A_FILE, 1)]).unwrap();
    drop(lock);
    assert_eq!(StorageArea::load(&root).unwrap().1, [record(A_FILE, 2)]);
    let undo = restore_one(&root, A, &copy).unwrap();
    assert_eq!(StorageArea::load(&root).unwrap().1, [record(A_FILE, 1)]);
    undo_one(&root, &undo).unwrap();
    assert_eq!(StorageArea::load(&root).unwrap().1, [record(A_FILE, 2)]);
    for _ in 0..6 {
        keep_for_menu(Some(&root), title, vec![record(A_FILE, 1)]).unwrap();
    }
    assert_eq!(fs::read_dir(copy.parent().unwrap()).unwrap().count(), 5);
    assert!(keep_for_menu(None, title, Vec::new()).is_err());
}

#[test]
fn save_data_whole_history_keeps_three_copies_and_undo_removes_added_saves() {
    let temp = Scratch::new();
    let root = temp.root();
    let incoming = temp.0.join("library.alchemii-backup");
    write_archive(
        &incoming,
        WHOLE,
        &Whole {
            config: json!({}),
            settings: json!({}),
            saves: vec![record(A_FILE, 9)],
        },
        &[],
    )
    .unwrap();
    for n in 0..4 {
        put(&root, B_FILE, n, 1);
        restore_all(&root, &incoming, (json!({}), json!({})), |_, _| Ok(())).unwrap();
    }
    let copies = earlier_copies(&root).unwrap();
    assert_eq!(copies.len(), 3);
    let oldest = &copies[2].path;
    put(&root, MIIS, 8, 3);
    restore_all(&root, oldest, (json!({}), json!({})), |_, _| Ok(())).unwrap();
    assert_eq!(
        StorageArea::load(&root).unwrap().1,
        [record(B_FILE, 1), record(A_FILE, 9)]
    );

    let empty = temp.0.join("empty");
    restore_all(&empty, &incoming, (json!({}), json!({})), |_, _| Ok(())).unwrap();
    let copy = earlier_copies(&empty).unwrap().remove(0);
    restore_all(&empty, &copy.path, (json!({}), json!({})), |_, _| Ok(())).unwrap();
    assert!(StorageArea::load(&empty).unwrap().1.is_empty());
}

#[test]
fn save_data_failed_publication_rolls_settings_back() {
    let temp = Scratch::new();
    let root = temp.root();
    let file = temp.0.join("whole.alchemii-backup");
    put(&root, A_FILE, 1, 0);
    export_all(&root, json!({"new": true}), json!({"new": true}), &file).unwrap();
    put(&root, A_FILE, 2, 0);
    let previous = (json!({"old": true}), json!({"old": true}));
    let mut applied = Vec::new();
    let committed = transaction::pending(&root);
    let result = restore_all(&root, &file, previous.clone(), |cfg, prefs| {
        applied.push((cfg, prefs));
        if applied.len() == 1 {
            fs::create_dir(&committed).unwrap();
            fs::write(committed.join("block"), b"prevent publication").unwrap();
        } else {
            fs::remove_dir_all(&committed).unwrap();
        }
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(
        applied,
        [(json!({"new": true}), json!({"new": true})), previous]
    );
    assert_eq!(StorageArea::load(&root).unwrap().1, [record(A_FILE, 2)]);
}

#[test]
fn save_data_single_card_restore_and_undo_preserve_other_entries() {
    let scratch = Scratch::new();
    let root = scratch.root();
    let file = scratch.0.join("card-save.alchemii-save");
    let name = [0; 32];
    let id = Id::GameCube {
        code: *b"XYZ001",
        file_name: name,
    };
    let card = format_card(&flash_identifier(Slot::A, 4), 4).unwrap();
    let mut header = [0; 64];
    header[..6].copy_from_slice(b"XYZ001");
    header[0x39] = 1;
    let card =
        alchemii_card::edit_save(&card, *b"XYZ001", name, Some((&header, &[1; 8192]))).unwrap();
    fs::write(card_path(&root).unwrap(), &card).unwrap();
    export_one(&root, id, &file).unwrap();
    let card =
        alchemii_card::edit_save(&card, *b"XYZ001", name, Some((&header, &[2; 8192]))).unwrap();
    header[..6].copy_from_slice(b"XYZ002");
    let card =
        alchemii_card::edit_save(&card, *b"XYZ002", name, Some((&header, &[3; 8192]))).unwrap();
    fs::write(card_path(&root).unwrap(), &card).unwrap();

    let undo = restore_one(&root, id, &file).unwrap();
    let after = fs::read(card_path(&root).unwrap()).unwrap();
    let entries = alchemii_card::directory(&after).unwrap();
    assert_eq!(entries[0].read(0, 1).unwrap(), [1]);
    assert_eq!(entries[1].read(0, 1).unwrap(), [3]);
    undo_one(&root, &undo).unwrap();
    let after = fs::read(card_path(&root).unwrap()).unwrap();
    let entries = alchemii_card::directory(&after).unwrap();
    assert_eq!(entries[0].read(0, 1).unwrap(), [2]);
    assert_eq!(entries[1].read(0, 1).unwrap(), [3]);
}

#[test]
fn save_data_delete_requires_a_writable_history() {
    let scratch = Scratch::new();
    let root = scratch.root();
    put(&root, A_FILE, 1, 0);
    fs::write(root.join(".save-data-history"), b"blocked").unwrap();
    assert!(delete_one(&root, A).is_err());
    assert_eq!(StorageArea::load(&root).unwrap().1, [record(A_FILE, 1)]);
}

/// Every Wii game leaves a file in the storage area that is none of the console's.
#[test]
fn saves_are_restored_beside_what_alchemii_remembers() {
    let temp = Scratch::new();
    let root = temp.root();
    put(&root, "extension-key-offset-0001000052414243", 1, 0);
    put(&root, A_FILE, 2, 1);
    let single = temp.0.join("a.alchemii-save");
    export_one(&root, A, &single).unwrap();
    let undo = delete_one(&root, A).unwrap();
    undo_one(&root, &undo).unwrap();
    restore_one(&root, A, &single).unwrap();
    let whole = temp.0.join("library.alchemii-backup");
    export_all(&root, json!({}), json!({}), &whole).unwrap();
    restore_all(&root, &whole, (json!({}), json!({})), |_, _| Ok(())).unwrap();
    assert_eq!(StorageArea::load(&root).unwrap().1.len(), 2);
}
