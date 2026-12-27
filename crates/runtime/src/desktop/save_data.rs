//! The home menu's save data, using the desktop's flat NAND records and default card.

#[cfg(any(feature = "window-shell", test))]
mod history;
#[cfg(any(feature = "window-shell", test))]
mod individual;
pub(super) mod metadata;
mod transaction;

use super::storage::{self, StorageArea};
#[cfg(any(feature = "window-shell", test))]
pub use history::{RecoveryCopy, earlier_copies};
#[cfg(any(feature = "window-shell", test))]
pub(super) use individual::keep_for_menu;
#[cfg(any(feature = "window-shell", test))]
pub use individual::{Undo, delete_one, restore_one, undo_one};
use alchemii_wii::storage::Change;
#[cfg(any(feature = "window-shell", test))]
use alchemii_wii::storage::Storage;
use serde::{Deserialize, Serialize};
#[cfg(any(feature = "window-shell", test))]
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
pub(super) use transaction::recover;

const MIIS: &str = "/shared2/menu/FaceLib/RFL_DB.dat";
#[cfg(any(feature = "window-shell", test))]
const LEGACY: &[u8] = b"Alchemii desktop backup v1\n";
#[cfg(any(feature = "window-shell", test))]
const WHOLE: &[u8] = b"Alchemii desktop backup v2\n";
const SINGLE: &[u8] = b"Alchemii save data v1\n";
#[cfg(any(feature = "window-shell", test))]
const RECOVERY: &[u8] = b"Alchemii desktop recovery v1\n";
const LIMIT: usize = 512 * 1024 * 1024;
const CARD_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum Id {
    Wii(u64),
    Miis,
    GameCube { code: [u8; 6], file_name: [u8; 32] },
}

pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct Entry {
    pub id: Id,
    pub size: u64,
    pub changed: Option<u64>,
    pub name: Option<String>,
    pub picture: Option<Picture>,
}

#[derive(Default)]
pub struct List {
    pub entries: Vec<Entry>,
    pub free_blocks: Option<u16>,
    pub card_notice: Option<String>,
}

#[cfg(not(any(feature = "window-shell", test)))]
pub(super) fn keep_for_menu(_: Option<&Path>, _: u64, _: Vec<Change>) -> Result<(), String> {
    Err("this build keeps no copies".into())
}

/// Stores the files of installed titles, all of them or none (spec 03h section 1).
#[cfg(all(feature = "window-shell", feature = "nod-formats"))]
pub(super) fn install_system(
    root: &Path,
    write: BTreeMap<String, Vec<Vec<u8>>>,
    remove: Vec<String>,
) -> io::Result<()> {
    replace_system(root, write, remove, Replaced::default())
}

/// What an import puts something else in the place of.
#[cfg(all(feature = "window-shell", feature = "nod-formats"))]
#[derive(Default)]
pub(super) struct Replaced {
    pub saves: BTreeMap<Id, Vec<Change>>,
    /// Files that belong to no save.
    pub files: Vec<String>,
}

/// The same for an import that may also replace saves. Copies of those stay.
#[cfg(all(feature = "window-shell", feature = "nod-formats"))]
pub(super) fn replace_system(
    root: &Path,
    write: BTreeMap<String, Vec<Vec<u8>>>,
    remove: Vec<String>,
    replaced: Replaced,
) -> io::Result<()> {
    if !write.keys().chain(&remove).all(|path| system(path)) {
        return Err(io::Error::other("Not a title's file."));
    }
    let changes = transaction::Changes {
        write,
        remove,
        card: None,
    };
    let keep = || {
        for (id, saves) in replaced.saves {
            individual::keep(root, id, saves, "replaced from a console backup")?;
        }
        for path in &replaced.files {
            storage::copy_aside(root, &storage::encode(path))?;
        }
        Ok(())
    };
    transaction::commit(root, changes, keep, |_| Ok(()))
}

/// Whether `path` belongs to the installed titles or the console, and not to a save.
fn system(path: &str) -> bool {
    nand_id(path).is_some()
        || path.starts_with("/title/") && path.contains("/content/")
        || ["/ticket/", "/meta/", "/shared1/", "/shared2/menu/"]
            .iter()
            .any(|start| path.starts_with(start))
        || matches!(path, "/sys/uid.sys" | "/shared2/sys/SYSCONF")
}

pub(super) fn nand_id(path: &str) -> Option<Id> {
    if path == MIIS {
        return Some(Id::Miis);
    }
    let mut pieces = path.strip_prefix("/title/")?.split('/');
    let high = pieces.next()?;
    let low = pieces.next()?;
    let title_word = |value: &str| value.len() == 8 && value.bytes().all(|b| b.is_ascii_hexdigit());
    if !title_word(high) || !title_word(low) || pieces.next() != Some("data") {
        return None;
    }
    Some(Id::Wii(
        (u64::from(u32::from_str_radix(high, 16).ok()?) << 32)
            | u64::from(u32::from_str_radix(low, 16).ok()?),
    ))
}

/// Whether the console has this file. The storage area also holds what Alchemii remembers beside
/// them, under names that are no paths, such as where a game has its key for extensions.
pub(super) fn is_console_file(change: &Change) -> bool {
    change_path(change).starts_with('/')
}

pub(super) fn change_path(change: &Change) -> &str {
    match change {
        Change::File { path, .. }
        | Change::SparseFile { path, .. }
        | Change::Directory { path, .. }
        | Change::Removed { path }
        | Change::Keep { path } => path,
    }
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn bounded_read(file: &Path, limit: usize) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let metadata = fs::metadata(file)?;
    if !metadata.is_file() || metadata.len() > limit as u64 {
        return Err(io::Error::other(
            "File is too large or is not a regular file.",
        ));
    }
    let mut bytes = Vec::new();
    fs::File::open(file)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::Error::other("File is too large."));
    }
    Ok(bytes)
}

fn card_path(root: &Path) -> io::Result<PathBuf> {
    super::default_card_path(Some(root)).map_err(io::Error::other)
}

fn check_pending(root: &Path) -> io::Result<()> {
    if transaction::pending(root).try_exists()? {
        return Err(io::Error::other(
            "Save data is waiting for an interrupted change to finish.",
        ));
    }
    Ok(())
}

pub fn list(root: &Path) -> io::Result<List> {
    let lock = optional(fs::File::open(root.join(storage::LOCK_FILE)))?;
    if let Some(file) = &lock {
        match file.try_lock_shared() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(io::Error::new(io::ErrorKind::WouldBlock, storage::IN_USE));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
    check_pending(root)?;
    let mut listed = BTreeMap::<Id, Entry>::new();
    if let Some(entries) = optional(fs::read_dir(root))? {
        for file in entries {
            let file = file?;
            let Some(path) = file.file_name().to_str().and_then(storage::decode) else {
                continue;
            };
            let Some(id) = nand_id(&path) else { continue };
            if !file.file_type()?.is_file() {
                continue;
            }
            let metadata = file.metadata()?;
            let Some(size) = record_size(&file.path(), metadata.len()) else {
                continue;
            };
            let entry = listed.entry(id).or_insert(Entry {
                id,
                size: 0,
                changed: None,
                name: None,
                picture: None,
            });
            if path.ends_with("/data/banner.bin")
                && let Some((name, picture)) = metadata::wii_banner(&file.path())
            {
                entry.name = name;
                entry.picture = picture;
            }
            entry.size = entry.size.saturating_add(size);
            entry.changed = entry.changed.max(
                metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map(|time| time.as_secs()),
            );
        }
    }
    let mut result = List {
        entries: listed.into_values().collect(),
        ..List::default()
    };
    let card_path = card_path(root)?;
    match optional(bounded_read(&card_path, CARD_LIMIT)) {
        Ok(Some(card)) => {
            result.free_blocks = alchemii_card::free_blocks(&card);
            if let Some(entries) = alchemii_card::directory(&card) {
                let changed = fs::metadata(card_path)
                    .and_then(|metadata| metadata.modified())
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map(|time| time.as_secs());
                result
                    .entries
                    .extend(entries.into_iter().map(|entry| Entry {
                        id: card_id(&entry),
                        size: entry.size() as u64,
                        changed,
                        name: metadata::gc_name(&entry),
                        picture: metadata::gc_picture(&entry),
                    }));
            } else {
                result.card_notice = Some("The memory card directory could not be read.".into());
            }
        }
        Ok(None) => {}
        Err(_) => result.card_notice = Some("The memory card could not be read.".into()),
    }
    Ok(result)
}

// Directory records do not represent a save on their own. Sparse files contribute logical size.
fn record_size(path: &Path, len: u64) -> Option<u64> {
    use std::io::Read;
    let mut file = fs::File::open(path).ok()?;
    let mut header = [0; 19];
    file.read_exact(&mut header).ok()?;
    match header[8] {
        1 => len.checked_sub(19),
        2 => {
            let mut size = [0; 8];
            file.read_exact(&mut size).ok()?;
            let size = u64::from_be_bytes(size);
            (len.checked_sub(27)? <= size && size <= u64::from(u32::MAX)).then_some(size)
        }
        _ => None,
    }
}

fn backup_destination(root: &Path, file: &Path) -> io::Result<()> {
    let file_name = file
        .file_name()
        .ok_or_else(|| io::Error::other("Choose a backup file."))?;
    let parent = file
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent.canonicalize()?;
    let root = root.canonicalize()?;
    let card = card_path(&root)?;
    if parent.starts_with(root) || parent.join(file_name) == card {
        return Err(io::Error::other(
            "Choose a backup file outside the storage folder.",
        ));
    }
    Ok(())
}

#[cfg(any(feature = "window-shell", test))]
#[derive(Deserialize, Serialize)]
struct Whole {
    config: Value,
    settings: Value,
    saves: Vec<Change>,
}

fn write_archive(file: &Path, header: &[u8], data: &impl Serialize, card: &[u8]) -> io::Result<()> {
    let mut bytes = header.to_vec();
    serde_json::to_writer(&mut bytes, data)?;
    if bytes.len().saturating_add(card.len()).saturating_add(33) > LIMIT {
        return Err(io::Error::other("Backup exceeds 512 MiB."));
    }
    bytes.push(b'\n');
    bytes.extend(card);
    bytes.extend(Sha256::digest(&bytes));
    super::write_host_file(file, &bytes)
}

#[cfg(any(feature = "window-shell", test))]
fn verified_body(bytes: &[u8]) -> io::Result<&[u8]> {
    let (body, digest) = bytes.split_at(bytes.len().saturating_sub(32));
    if Sha256::digest(body).as_slice() != digest {
        return Err(invalid_backup());
    }
    Ok(body)
}

#[cfg(any(feature = "window-shell", test))]
fn invalid_backup() -> io::Error {
    io::Error::other("Invalid or incomplete Alchemii backup.")
}

#[cfg(any(feature = "window-shell", test))]
fn archive_parts(body: &[u8]) -> io::Result<(&[u8], &[u8])> {
    let split = body
        .iter()
        .position(|&byte| byte == b'\n')
        .ok_or_else(invalid_backup)?;
    Ok((&body[..split], &body[split + 1..]))
}

fn card_id(entry: &alchemii_card::DirectoryEntry<'_>) -> Id {
    Id::GameCube {
        code: entry.code(),
        file_name: entry.file_name(),
    }
}

fn export_card_save(root: &Path, id: Id, file: &Path) -> io::Result<()> {
    let card = bounded_read(&card_path(root)?, CARD_LIMIT)?;
    let entries = alchemii_card::directory(&card)
        .ok_or_else(|| io::Error::other("The memory card directory could not be read."))?;
    let entry = entries
        .iter()
        .find(|entry| card_id(entry) == id)
        .ok_or_else(|| io::Error::other("That save is no longer present."))?;
    let data = entry
        .read(0, entry.size())
        .ok_or_else(|| io::Error::other("Invalid save blocks."))?;
    #[derive(Serialize)]
    struct Single<'a> {
        id: Id,
        directory_record: &'a [u8],
    }
    write_archive(
        file,
        SINGLE,
        &Single {
            id,
            directory_record: entry.header(),
        },
        &data,
    )
}

pub fn export_one(root: &Path, id: Id, file: &Path) -> Result<(), String> {
    let _lock = StorageArea::lock(root)?;
    let write = || -> io::Result<()> {
        check_pending(root)?;
        backup_destination(root, file)?;
        if matches!(id, Id::GameCube { .. }) {
            return export_card_save(root, id, file);
        }
        let (_, records) = StorageArea::load(root).map_err(io::Error::other)?;
        let saves: Vec<_> = records
            .into_iter()
            .filter(|record| nand_id(change_path(record)) == Some(id))
            .collect();
        if saves.is_empty() {
            return Err(io::Error::other("That save is no longer present."));
        }
        #[derive(Serialize)]
        struct Single {
            id: Id,
            saves: Vec<Change>,
        }
        write_archive(file, SINGLE, &Single { id, saves }, &[])
    };
    write().map_err(|error| error.to_string())
}

#[cfg(feature = "window-shell")]
pub fn export(root: &Path, config: Value, file: &Path) -> Result<(), String> {
    let settings = super::preferences::read(&super::paths::settings()?)?;
    export_all(root, config, settings, file)
}

#[cfg(any(feature = "window-shell", test))]
fn export_all(root: &Path, config: Value, settings: Value, file: &Path) -> Result<(), String> {
    let _lock = StorageArea::lock(root)?;
    let write = || -> io::Result<()> {
        check_pending(root)?;
        backup_destination(root, file)?;
        let (_, records) = StorageArea::load(root).map_err(io::Error::other)?;
        let saves = records
            .into_iter()
            .filter(|record| nand_id(change_path(record)).is_some())
            .collect();
        let card = optional(bounded_read(&card_path(root)?, CARD_LIMIT))?.unwrap_or_default();
        if !card.is_empty() && alchemii_card::free_blocks(&card).is_none() {
            return Err(io::Error::other("The memory card could not be read."));
        }
        write_archive(
            file,
            WHOLE,
            &Whole {
                config,
                settings,
                saves,
            },
            &card,
        )
    };
    write().map_err(|error| error.to_string())
}

#[cfg(feature = "window-shell")]
pub fn import(
    root: &Path,
    file: &Path,
    current_config: Value,
    mut save_config: impl FnMut(Value) -> Result<(), String>,
) -> Result<(), String> {
    let current_settings = super::preferences::read(&super::paths::settings()?)?;
    restore_all(
        root,
        file,
        (current_config, current_settings),
        |config, settings| {
            save_config(config)?;
            super::preferences::edit(&super::paths::settings()?, |current| *current = settings)
        },
    )
}

#[cfg(any(feature = "window-shell", test))]
fn restore_all(
    root: &Path,
    file: &Path,
    (current_config, current_settings): (Value, Value),
    mut save_settings: impl FnMut(Value, Value) -> Result<(), String>,
) -> Result<(), String> {
    let _lock = StorageArea::lock_session(root)?;
    let mut prepare = || -> io::Result<()> {
        let bytes = bounded_read(file, LIMIT)?;
        let body = verified_body(&bytes)?;
        let exact = body.starts_with(RECOVERY) || file == root.join(history::LEGACY).as_path();
        let archive = body
            .strip_prefix(RECOVERY)
            .or_else(|| body.strip_prefix(WHOLE))
            .or_else(|| body.strip_prefix(LEGACY))
            .ok_or_else(invalid_backup)?;
        let (json, card) = archive_parts(archive)?;
        let Whole {
            config,
            settings,
            saves,
        } = serde_json::from_slice(json)?;
        if !config.is_object() || !settings.is_object() {
            return Err(invalid_backup());
        }
        if !card.is_empty() && alchemii_card::free_blocks(card).is_none() {
            return Err(io::Error::other(
                "The backup contains a damaged memory card.",
            ));
        }
        let (area, existing) = StorageArea::load(root).map_err(io::Error::other)?;
        let mut check = Storage::new();
        for record in &existing {
            if is_console_file(record) && (!exact || nand_id(change_path(record)).is_none()) {
                check.import(record.clone()).map_err(io::Error::other)?;
            }
        }
        let write = stage_records(&area, &mut check, saves, None)?;
        let remove = if exact {
            existing
                .iter()
                .map(change_path)
                .filter(|path| nand_id(path).is_some() && !write.contains_key(*path))
                .map(str::to_owned)
                .collect()
        } else {
            Vec::new()
        };
        let changes = transaction::Changes {
            write,
            remove,
            card: if card.is_empty() {
                exact.then_some(None)
            } else {
                Some(Some(card))
            },
        };
        let copy = history::next(root, None)?;
        transaction::commit(
            root,
            changes,
            || {
                let before = Whole {
                    config: current_config.clone(),
                    settings: current_settings.clone(),
                    saves: existing
                        .into_iter()
                        .filter(|record| nand_id(change_path(record)).is_some())
                        .collect(),
                };
                let current_card =
                    optional(bounded_read(&card_path(root)?, CARD_LIMIT))?.unwrap_or_default();
                write_archive(&copy, RECOVERY, &before, &current_card)?;
                history::sync(&copy)
            },
            |publish| {
                use transaction::Publish::{Apply, RollBack};
                let (config, settings) = match publish {
                    Apply => (config.clone(), settings.clone()),
                    RollBack => (current_config.clone(), current_settings.clone()),
                };
                save_settings(config, settings).map_err(io::Error::other)?;
                if matches!(publish, RollBack) {
                    let _ = fs::remove_file(&copy);
                }
                Ok(())
            },
        )?;
        history::trim(root, None);
        Ok(())
    };
    prepare().map_err(|error| error.to_string())
}

#[cfg(any(feature = "window-shell", test))]
fn stage_records(
    area: &StorageArea,
    check: &mut Storage,
    saves: Vec<Change>,
    target: Option<Id>,
) -> io::Result<BTreeMap<String, Vec<Vec<u8>>>> {
    let mut next = area.next_order();
    let mut write = BTreeMap::new();
    for record in saves {
        let path = change_path(&record).to_owned();
        let id = nand_id(&path).ok_or_else(invalid_backup)?;
        if target.is_some_and(|target| target != id)
            || write.contains_key(&path)
            || matches!(record, Change::Removed { .. })
            || (id == Id::Miis && matches!(record, Change::Directory { .. }))
        {
            return Err(invalid_backup());
        }
        check.import(record.clone()).map_err(io::Error::other)?;
        let order = if let Some(order) = area.record_order(&path) {
            order
        } else {
            let order = next;
            next = next.checked_add(1).ok_or_else(invalid_backup)?;
            order
        };
        let parts = match record {
            Change::Directory { attributes, .. } => {
                storage::record_parts(order, attributes, None, None)
            }
            Change::File {
                attributes,
                contents,
                ..
            } => storage::record_parts(order, attributes, Some(contents), None),
            Change::SparseFile {
                attributes,
                prefix,
                length,
                ..
            } => storage::record_parts(order, attributes, Some(prefix), Some(length)),
            Change::Removed { .. } | Change::Keep { .. } => return Err(invalid_backup()),
        };
        write.insert(path, parts);
    }
    Ok(write)
}

#[cfg(test)]
mod tests;
