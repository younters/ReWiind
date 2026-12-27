//! Automatic copies are published one at a time and trimmed after a successful change.

use super::{Id, optional};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

const LIBRARY: &str = "whole";
pub(super) const LEGACY: &str = "before-restore.alchemii-backup";

pub struct RecoveryCopy {
    pub path: PathBuf,
    pub changed: Option<u64>,
}

fn folder(root: &Path, id: Option<Id>) -> io::Result<PathBuf> {
    let name = match id {
        Some(id) => Sha256::digest(serde_json::to_vec(&id)?)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
        None => LIBRARY.to_owned(),
    };
    Ok(root.join(".save-data-history").join(name))
}

fn copies(root: &Path, id: Option<Id>) -> io::Result<Vec<(u64, RecoveryCopy)>> {
    let mut found = Vec::new();
    if let Some(entries) = optional(fs::read_dir(folder(root, id)?))? {
        for item in entries {
            let item = item?;
            let path = item.path();
            let extension = if id.is_some() {
                "alchemii-save"
            } else {
                "alchemii-backup"
            };
            if path.extension().is_none_or(|ext| ext != extension) {
                continue;
            }
            let Some(number) = path
                .file_stem()
                .and_then(|name| name.to_str())
                .and_then(|name| name.parse().ok())
            else {
                continue;
            };
            if item.file_type()?.is_file() {
                found.push((number, describe(path, &item.metadata()?)));
            }
        }
    }
    let legacy = root.join(LEGACY);
    if id.is_none()
        && let Some(metadata) = optional(fs::symlink_metadata(&legacy))?
    {
        if !metadata.is_file() {
            return Err(io::Error::other(
                "The previous recovery copy is not a regular file.",
            ));
        }
        found.push((0, describe(legacy, &metadata)));
    }
    found.sort_by_key(|(number, _)| *number);
    Ok(found)
}

fn describe(path: PathBuf, meta: &fs::Metadata) -> RecoveryCopy {
    let changed = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|time| time.as_secs());
    RecoveryCopy { path, changed }
}

pub(super) fn next(root: &Path, id: Option<Id>) -> io::Result<PathBuf> {
    let dir = folder(root, id)?;
    let number = copies(root, id)?
        .last()
        .map_or(0, |(number, _)| *number)
        .checked_add(1)
        .ok_or_else(|| io::Error::other("Backup history is full."))?;
    let suffix = if id.is_some() {
        "alchemii-save"
    } else {
        "alchemii-backup"
    };
    Ok(dir.join(format!("{number:020}.{suffix}")))
}

pub(super) fn trim(root: &Path, id: Option<Id>) {
    let keep = if id.is_some() { 5 } else { 3 };
    if let Ok(copies) = copies(root, id) {
        let excess = copies.len().saturating_sub(keep);
        for (_, copy) in copies.into_iter().take(excess) {
            let _ = fs::remove_file(copy.path);
        }
    }
}

pub fn earlier_copies(root: &Path) -> io::Result<Vec<RecoveryCopy>> {
    Ok(copies(root, None)?
        .into_iter()
        .rev()
        .take(3)
        .map(|(_, copy)| copy)
        .collect())
}

pub(super) fn sync(copy: &Path) -> io::Result<()> {
    let folder = copy
        .parent()
        .ok_or_else(|| io::Error::other("Missing recovery folder."))?;
    let history = folder
        .parent()
        .ok_or_else(|| io::Error::other("Missing recovery history."))?;
    super::transaction::sync_dir(folder)?;
    super::transaction::sync_dir(history)
}
