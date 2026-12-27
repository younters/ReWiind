//! Single-save mutation, with a retained copy and a guard against undoing later game writes.

use super::{
    CARD_LIMIT, Id, LIMIT, SINGLE, StorageArea, archive_parts, bounded_read, card_id, card_path,
    change_path, history, invalid_backup, is_console_file, nand_id, optional, stage_records,
    transaction, verified_body, write_archive,
};
use alchemii_card::{Slot, directory, edit_save, flash_identifier, format};
use alchemii_wii::storage::{Change, Storage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize)]
struct Single {
    id: Id,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    saves: Vec<Change>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    directory_record: Option<Vec<u8>>,
    /// What made this copy, when it was not the player.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

struct Snapshot {
    info: Single,
    data: Vec<u8>,
}

impl Snapshot {
    fn empty(id: Id) -> Self {
        Self {
            info: Single {
                id,
                saves: Vec::new(),
                directory_record: None,
                reason: None,
            },
            data: Vec::new(),
        }
    }

    fn read(path: &Path, id: Id, allow_empty: bool) -> io::Result<Self> {
        let bytes = bounded_read(path, LIMIT)?;
        let body = verified_body(&bytes)?
            .strip_prefix(SINGLE)
            .ok_or_else(invalid_backup)?;
        let (json, data) = archive_parts(body)?;
        let info: Single = serde_json::from_slice(json)?;
        if id != info.id {
            return Err(io::Error::other(
                "This backup belongs to different save data.",
            ));
        }
        let valid = match id {
            Id::GameCube { code, file_name } => {
                info.saves.is_empty()
                    && match &info.directory_record {
                        Some(header) => {
                            header.len() == 64
                                && header[..6] == code
                                && header[8..40] == file_name
                                && !data.is_empty()
                        }
                        None => data.is_empty(),
                    }
            }
            _ => info.directory_record.is_none() && data.is_empty(),
        };
        let snapshot = Self {
            info,
            data: data.to_vec(),
        };
        if !valid || (!allow_empty && snapshot.is_empty()) {
            return Err(invalid_backup());
        }
        Ok(snapshot)
    }

    fn is_empty(&self) -> bool {
        self.info.saves.is_empty() && self.info.directory_record.is_none()
    }

    fn digest(&mut self) -> io::Result<[u8; 32]> {
        self.info
            .saves
            .sort_by(|a, b| change_path(a).cmp(change_path(b)));
        let mut digest = Sha256::new();
        digest.update(serde_json::to_vec(&self.info)?);
        digest.update(&self.data);
        Ok(digest.finalize().into())
    }
}

pub struct Undo {
    id: Id,
    copy: PathBuf,
    expected: [u8; 32],
}

pub fn restore_one(root: &Path, id: Id, file: &Path) -> Result<Undo, String> {
    let incoming = Snapshot::read(file, id, false).map_err(|error| error.to_string())?;
    change(root, incoming, None, false)
}

pub fn delete_one(root: &Path, id: Id) -> Result<Undo, String> {
    change(root, Snapshot::empty(id), None, true)
}

pub fn undo_one(root: &Path, undo: &Undo) -> Result<(), String> {
    let incoming = Snapshot::read(&undo.copy, undo.id, true).map_err(|error| error.to_string())?;
    change(root, incoming, Some(undo.expected), false).map(|_| ())
}

/// Keeps a copy of a save the Wii Menu is about to change, as the game's own process has it
/// (spec 03h section 4.1). That process holds the storage area.
pub(in crate::desktop) fn keep_for_menu(
    root: Option<&Path>,
    title: u64,
    saves: Vec<Change>,
) -> Result<(), String> {
    let root = root.ok_or("there is no storage area")?;
    keep(root, Id::Wii(title), saves, "changed by the Wii Menu").map_err(|error| error.to_string())
}

/// Keeps a copy of a save, and why.
pub(super) fn keep(root: &Path, id: Id, saves: Vec<Change>, reason: &str) -> io::Result<()> {
    let mut copy = Snapshot::empty(id);
    copy.info.saves = saves;
    copy.info.reason = Some(reason.into());
    let path = history::next(root, Some(id))?;
    write_archive(&path, SINGLE, &copy.info, &[])?;
    history::sync(&path)?;
    history::trim(root, Some(id));
    Ok(())
}

fn change(
    root: &Path,
    mut incoming: Snapshot,
    expected: Option<[u8; 32]>,
    deleting: bool,
) -> Result<Undo, String> {
    let _lock = StorageArea::lock_session(root)?;
    // It says why the copy was made, not what the save is.
    incoming.info.reason = None;
    let apply = || -> io::Result<Undo> {
        let id = incoming.info.id;
        let copy = history::next(root, Some(id))?;
        let digest = match id {
            Id::GameCube { code, file_name } => {
                let card = optional(bounded_read(&card_path(root)?, CARD_LIMIT))?;
                let mut before = match &card {
                    Some(card) => snapshot_card(card, id)?,
                    None => Snapshot::empty(id),
                };
                verify_current(&mut before, expected, deleting)?;
                let card = card
                    .or_else(|| format(&flash_identifier(Slot::A, 16), 16))
                    .ok_or_else(|| io::Error::other("Could not create a memory card."))?;
                let replacement = incoming
                    .info
                    .directory_record
                    .as_deref()
                    .map(|header| {
                        <&[u8; 64]>::try_from(header)
                            .map(|header| (header, incoming.data.as_slice()))
                    })
                    .transpose()
                    .map_err(io::Error::other)?;
                let card =
                    edit_save(&card, code, file_name, replacement).map_err(io::Error::other)?;
                let digest = snapshot_card(&card, id)?.digest()?;
                let changes = transaction::Changes {
                    card: Some(Some(&card)),
                    ..Default::default()
                };
                publish(root, changes, &copy, before)?;
                digest
            }
            _ => {
                let (area, records) = StorageArea::load(root).map_err(io::Error::other)?;
                let mut before = Snapshot::empty(id);
                let mut check = Storage::new();
                for record in records {
                    if nand_id(change_path(&record)) == Some(id) {
                        before.info.saves.push(record);
                    } else if is_console_file(&record) {
                        check.import(record).map_err(io::Error::other)?;
                    }
                }
                verify_current(&mut before, expected, deleting)?;
                let digest = incoming.digest()?;
                let write = stage_records(&area, &mut check, incoming.info.saves, Some(id))?;
                let remove = before
                    .info
                    .saves
                    .iter()
                    .map(change_path)
                    .filter(|path| !write.contains_key(*path))
                    .map(str::to_owned)
                    .collect();
                publish(
                    root,
                    transaction::Changes {
                        write,
                        remove,
                        card: None,
                    },
                    &copy,
                    before,
                )?;
                digest
            }
        };
        history::trim(root, Some(id));
        Ok(Undo {
            id,
            copy,
            expected: digest,
        })
    };
    apply().map_err(|error| error.to_string())
}

fn snapshot_card(card: &[u8], id: Id) -> io::Result<Snapshot> {
    let entries = directory(card)
        .ok_or_else(|| io::Error::other("The memory card directory could not be read."))?;
    let mut snapshot = Snapshot::empty(id);
    if let Some(entry) = entries.iter().find(|entry| card_id(entry) == id) {
        snapshot.info.directory_record = Some(entry.header().to_vec());
        snapshot.data = entry.read(0, entry.size()).ok_or_else(invalid_backup)?;
    }
    Ok(snapshot)
}

fn verify_current(
    snapshot: &mut Snapshot,
    expected: Option<[u8; 32]>,
    deleting: bool,
) -> io::Result<()> {
    if let Some(expected) = expected
        && snapshot.digest()? != expected
    {
        return Err(io::Error::other("The save has changed since that action."));
    }
    if deleting && snapshot.is_empty() {
        return Err(io::Error::other("That save is no longer present."));
    }
    Ok(())
}

fn publish(
    root: &Path,
    changes: transaction::Changes<'_>,
    copy: &Path,
    before: Snapshot,
) -> io::Result<()> {
    transaction::commit(
        root,
        changes,
        || {
            write_archive(copy, SINGLE, &before.info, &before.data)?;
            history::sync(copy)
        },
        |publish| {
            if matches!(publish, transaction::Publish::RollBack) {
                let _ = std::fs::remove_file(copy);
            }
            Ok(())
        },
    )
}
