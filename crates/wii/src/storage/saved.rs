//! What a save state keeps of the storage area, and how it goes back into the one of a running
//! machine (spec 06e section 6).

use super::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

/// Emptied at every start, so it goes with the state.
const TEMPORARY: &str = "/tmp";

/// The storage area as a state has it: the running title's own data, a stamp for each other file
/// that is no title content, and the open files. Everything else is read from the area again.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Saved {
    /// The running title's data directory.
    own: String,
    next_handle: u64,
    open: Vec<Open>,
    stamps: BTreeMap<String, u128>,
    /// Files already newer than the guest's memory when the state was taken.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    newer: BTreeSet<String>,
    entries: Vec<Kept>,
    /// The contents of `entries`, one after another.
    #[serde(skip)]
    pub bytes: Vec<u8>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Open {
    handle: Handle,
    path: String,
    read: bool,
    write: bool,
    position: u32,
    length: usize,
    es_content: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct Kept {
    path: String,
    attributes: Attributes,
    file: Option<KeptFile>,
}

#[derive(Debug, Serialize, Deserialize)]
struct KeptFile {
    /// Bytes in [`Saved::bytes`].
    stored: usize,
    /// The length of a sparse file.
    length: Option<usize>,
    /// Written and not closed: closing it stores it.
    dirty: bool,
}

fn below(path: &str, directory: &str) -> bool {
    path.strip_prefix(directory)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// An installed title's programs and data, which only change with the title.
fn title_content(path: &str) -> bool {
    path.starts_with("/title/") && path.split('/').nth(4) == Some("content")
}

/// Equal for equal contents, however much of the zeros at the end is stored.
fn stamp(file: &FileData) -> u128 {
    let used = file.contents.iter().rposition(|byte| *byte != 0);
    let mut hash = Sha256::new();
    hash.update((file.len() as u64).to_be_bytes());
    hash.update(&file.contents[..used.map_or(0, |last| last + 1)]);
    let hash = hash.finalize();
    u128::from_be_bytes(hash[..16].try_into().expect("sixteen bytes"))
}

impl Storage {
    /// What a state keeps, for a title whose data directory is `own`.
    pub fn save(&self, own: &str) -> Saved {
        let mut saved = Saved {
            own: own.to_owned(),
            next_handle: self.next_handle,
            newer: self.newer.clone(),
            ..Saved::default()
        };
        for (&handle, open) in &self.handles {
            let EntryKind::File(file) = &self.entry(open.entry).kind else {
                continue;
            };
            let path = self.path_of(open.entry);
            saved.stamps.insert(path.clone(), stamp(file));
            saved.open.push(Open {
                handle,
                path,
                read: open.read,
                write: open.write,
                position: open.position,
                length: file.len(),
                es_content: open.es_content,
            });
        }
        let mut pending = vec![(0, String::new())];
        while let Some((id, path)) = pending.pop() {
            let entry = self.entry(id);
            let kept = path == own || below(&path, own) || below(&path, TEMPORARY);
            match &entry.kind {
                EntryKind::Directory(children) => {
                    if kept {
                        saved.entries.push(Kept {
                            path: path.clone(),
                            attributes: entry.attributes,
                            file: None,
                        });
                    }
                    pending.extend(
                        children
                            .iter()
                            .rev()
                            .map(|&child| (child, format!("{path}/{}", self.entry(child).name))),
                    );
                }
                EntryKind::File(file) => {
                    if kept {
                        saved.bytes.extend_from_slice(&file.contents);
                        saved.entries.push(Kept {
                            path: path.clone(),
                            attributes: entry.attributes,
                            file: Some(KeptFile {
                                stored: file.contents.len(),
                                length: file.length,
                                dirty: file.dirty,
                            }),
                        });
                    }
                    if !title_content(&path) && !below(&path, TEMPORARY) {
                        saved.stamps.entry(path).or_insert_with(|| stamp(file));
                    }
                }
            }
        }
        saved
    }

    fn file(&self, path: &str) -> Option<&FileData> {
        let id = self.lookup(&parse_path(path).ok()?)?;
        match &self.entry(id).kind {
            EntryKind::File(file) => Some(file),
            EntryKind::Directory(_) => None,
        }
    }

    /// Whether [`Self::restore`] of `saved` can carry on from this area. Changes nothing.
    pub fn accepts(&self, saved: &Saved, own_too: bool) -> Result<(), String> {
        let returns =
            |path: &str| below(path, TEMPORARY) || own_too && below(path, saved.own.as_str());
        let mut stored = 0_usize;
        let mut clusters = 0;
        for kept in &saved.entries {
            parse_path(&kept.path).map_err(|error| error.to_string())?;
            if !(kept.path == saved.own || returns(&kept.path) || below(&kept.path, &saved.own)) {
                return Err("the state has a file that is not the game's own".into());
            }
            if let Some(file) = &kept.file {
                let length = file.length.unwrap_or(file.stored);
                if length < file.stored || length as u64 > MAX_FILE_SIZE {
                    return Err("the state has a damaged file".into());
                }
                stored = stored
                    .checked_add(file.stored)
                    .ok_or("the state has a damaged file")?;
                if returns(&kept.path) {
                    clusters += clusters_for_len(length);
                }
            }
        }
        if stored != saved.bytes.len() {
            return Err("the state's files are cut short".into());
        }
        let gone: u64 = [Some(TEMPORARY), own_too.then_some(saved.own.as_str())]
            .into_iter()
            .flatten()
            .filter_map(|path| self.usage(path).ok())
            .map(|(clusters, _)| u64::from(clusters))
            .sum();
        if u64::from(self.used_clusters) - gone + clusters > u64::from(USABLE_CLUSTERS)
            || self.used_inodes as usize + saved.entries.len() > TOTAL_INODES as usize
        {
            return Err("there is no room for the state's files".into());
        }
        for open in &saved.open {
            if open.position as usize > open.length {
                return Err("the state has a damaged file".into());
            }
            if returns(&open.path) {
                if !saved
                    .entries
                    .iter()
                    .any(|kept| kept.path == open.path && kept.file.is_some())
                {
                    return Err("the state has a damaged file".into());
                }
                continue;
            }
            let Some(now) = self.file(&open.path) else {
                return Err(format!("{} is gone, which it was using", open.path));
            };
            // At the start or the end the game has a place in the new contents too.
            if open.position != 0
                && open.position as usize != open.length
                && saved.stamps.get(&open.path) != Some(&stamp(now))
            {
                return Err(format!("{} changed while it was reading it", open.path));
            }
        }
        Ok(())
    }

    /// Puts `saved` back into this area, which [`Self::accepts`] it: the open files, what was in
    /// `/tmp`, and with `own_too` the title's own data. All other files stay as they are now, and
    /// what the guest wrote but did not store yet is recorded first. Files that differ from what
    /// the guest knew get a [`Change::Keep`] before their next change.
    pub fn restore(&mut self, saved: Saved, own_too: bool) -> Result<(), StorageError> {
        self.flush();
        self.handles.clear();
        for id in 0..self.entries.len() {
            let Some(entry) = &self.entries[id] else {
                continue;
            };
            let EntryKind::File(file) = &entry.kind else {
                continue;
            };
            let path = self.path_of(id);
            if title_content(&path) || below(&path, TEMPORARY) {
                continue;
            }
            let newer = match saved.stamps.get(&path) {
                Some(then) => *then != stamp(file),
                None => own_too && below(&path, &saved.own),
            };
            if newer {
                self.newer.insert(path);
            }
        }
        self.newer.extend(saved.newer);

        let mut replaced: Vec<String> = self
            .read_directory(TEMPORARY)
            .unwrap_or_default()
            .into_iter()
            .map(|name| format!("{TEMPORARY}/{name}"))
            .collect();
        if own_too {
            replaced.push(saved.own.clone());
        }
        for path in replaced {
            if let Some(id) = self.lookup(&parse_path(&path)?) {
                self.delete_entry(id, &path, false)?;
            }
        }
        let mut bytes = saved.bytes.as_slice();
        for kept in saved.entries {
            let contents = match &kept.file {
                Some(file) => {
                    let (contents, rest) = bytes
                        .split_at_checked(file.stored)
                        .ok_or(StorageError::Invalid)?;
                    bytes = rest;
                    contents
                }
                None => &[],
            };
            if !own_too && !below(&kept.path, TEMPORARY) {
                continue;
            }
            let dirty = kept.file.as_ref().is_some_and(|file| file.dirty);
            let Kept {
                path, attributes, ..
            } = kept;
            let name = path.clone();
            self.import(match kept.file {
                None => Change::Directory { path, attributes },
                Some(KeptFile { length: None, .. }) => Change::File {
                    path,
                    attributes,
                    contents: contents.to_vec(),
                },
                Some(KeptFile {
                    length: Some(length),
                    ..
                }) => Change::SparseFile {
                    path,
                    attributes,
                    prefix: contents.to_vec(),
                    length,
                },
            })?;
            if dirty
                && let Some(id) = self.lookup(&parse_path(&name)?)
                && let EntryKind::File(file) = &mut self.entry_mut(id).kind
            {
                file.dirty = true;
            }
        }

        for open in saved.open {
            let entry = self
                .lookup(&parse_path(&open.path)?)
                .filter(|&id| self.is_file(id))
                .ok_or(StorageError::NotFound)?;
            let EntryKind::File(file) = &self.entry(entry).kind else {
                unreachable!("filtered on files");
            };
            let position = if open.position as usize == open.length {
                file.len() as u32
            } else {
                open.position.min(file.len() as u32)
            };
            self.handles.insert(
                open.handle,
                OpenFile {
                    entry,
                    read: open.read,
                    write: open.write,
                    position,
                    es_content: open.es_content,
                },
            );
        }
        self.next_handle = saved.next_handle;
        Ok(())
    }

    /// Records a change for the host, after a [`Change::Keep`] for each file it takes away that
    /// is newer than what the guest knew.
    pub(super) fn record(&mut self, change: Change) {
        if !self.newer.is_empty()
            && let Change::File { path, .. }
            | Change::SparseFile { path, .. }
            | Change::Removed { path } = &change
        {
            let lost: Vec<String> = self
                .newer
                .iter()
                .filter(|name| *name == path || below(name, path))
                .cloned()
                .collect();
            for path in lost {
                self.newer.remove(&path);
                self.changes.push(Change::Keep { path });
            }
        }
        self.changes.push(change);
    }
}
