use serde::{Deserialize, Serialize};
use std::fmt;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

mod saved;
pub use saved::Saved;

const CLUSTER_SIZE: u32 = 16_384;
const TOTAL_CLUSTERS: u32 = 32_768;
const RESERVED_CLUSTERS: u32 = 256;
const USABLE_CLUSTERS: u32 = TOTAL_CLUSTERS - RESERVED_CLUSTERS;
const TOTAL_INODES: u32 = 6_143;
const MAX_OPEN_FILES: usize = 16;
const MAX_DEPTH: usize = 8;
const MAX_PATH_LENGTH: usize = 63;
const MAX_COMPONENT_LENGTH: usize = 12;
const MAX_FILE_SIZE: u64 = USABLE_CLUSTERS as u64 * CLUSTER_SIZE as u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageError {
    Invalid,
    Denied,
    Exists,
    NotFound,
    NoInodes,
    NoClusters,
    TooManyOpen,
    TooDeep,
    InUse,
    Busy,
}

impl StorageError {
    pub fn code(self) -> i32 {
        match self {
            Self::Invalid => -101,
            Self::Denied => -102,
            Self::Exists => -105,
            Self::NotFound => -106,
            Self::NoInodes => -107,
            Self::NoClusters => -108,
            Self::TooManyOpen => -109,
            Self::TooDeep => -110,
            Self::InUse => -111,
            Self::Busy => -118,
        }
    }
}

impl fmt::Display for StorageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Invalid => "invalid storage argument",
            Self::Denied => "storage access denied",
            Self::Exists => "storage entry already exists",
            Self::NotFound => "storage entry not found",
            Self::NoInodes => "no free storage inodes",
            Self::NoClusters => "no free storage clusters",
            Self::TooManyOpen => "too many open storage files",
            Self::TooDeep => "storage directory is too deep",
            Self::InUse => "storage entry is in use",
            Self::Busy => "storage entry is busy",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for StorageError {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attributes {
    pub owner: u32,
    pub group: u16,
    pub owner_access: u8,
    pub group_access: u8,
    pub other_access: u8,
    pub flags: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    pub cluster_size: u32,
    pub free_clusters: u32,
    pub used_clusters: u32,
    pub bad_clusters: u32,
    pub reserved_clusters: u32,
    pub free_inodes: u32,
    pub used_inodes: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Start,
    Current,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Handle(u32);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    Directory {
        path: String,
        attributes: Attributes,
    },
    File {
        path: String,
        attributes: Attributes,
        contents: Vec<u8>,
    },
    SparseFile {
        path: String,
        attributes: Attributes,
        prefix: Vec<u8>,
        length: usize,
    },
    Removed {
        path: String,
    },
    /// The next change takes a file away that is newer than a loaded state: the host puts a copy
    /// aside first (spec 06e section 6).
    Keep {
        path: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct FileData {
    contents: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    length: Option<usize>,
    dirty: bool,
    // A boot preference changes guest reads without dirtying the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    read_override: Option<(usize, u8)>,
}

impl FileData {
    fn len(&self) -> usize {
        self.length.unwrap_or(self.contents.len())
    }

    fn change(&self, path: String, attributes: Attributes) -> Change {
        if let Some(length) = self.length {
            Change::SparseFile {
                path,
                attributes,
                prefix: self.contents.clone(),
                length,
            }
        } else {
            Change::File {
                path,
                attributes,
                contents: self.contents.clone(),
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum EntryKind {
    Directory(Vec<usize>),
    File(FileData),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    name: String,
    parent: Option<usize>,
    attributes: Attributes,
    kind: EntryKind,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct OpenFile {
    entry: usize,
    read: bool,
    write: bool,
    position: u32,
    #[serde(default)]
    es_content: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Storage {
    entries: Vec<Option<Entry>>,
    handles: BTreeMap<Handle, OpenFile>,
    next_handle: u64,
    changes: Vec<Change>,
    used_clusters: u32,
    used_inodes: u32,
    /// Files newer than the state the guest's memory came from.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    newer: BTreeSet<String>,
}

impl Default for Storage {
    fn default() -> Self {
        Self::new()
    }
}

impl Storage {
    pub fn new() -> Self {
        let root = Entry {
            name: String::new(),
            parent: None,
            attributes: Attributes::default(),
            kind: EntryKind::Directory(Vec::new()),
        };
        Self {
            entries: vec![Some(root)],
            handles: BTreeMap::new(),
            next_handle: 0,
            changes: Vec::new(),
            used_clusters: 0,
            used_inodes: 1,
            newer: BTreeSet::new(),
        }
    }

    pub fn create_directory(
        &mut self,
        path: &str,
        attributes: Attributes,
    ) -> Result<(), StorageError> {
        self.create_entry(path, attributes, false)
    }

    pub fn create_file(&mut self, path: &str, attributes: Attributes) -> Result<(), StorageError> {
        self.create_entry(path, attributes, true)
    }

    pub fn delete(&mut self, path: &str) -> Result<(), StorageError> {
        let components = parse_path(path)?;
        if components.is_empty() {
            return Err(StorageError::Invalid);
        }
        let entry = self.lookup(&components).ok_or(StorageError::NotFound)?;
        self.delete_entry(entry, path, true)
    }

    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), StorageError> {
        let from_components = parse_path(from)?;
        let to_components = parse_path(to)?;
        if from_components.is_empty() || to_components.is_empty() {
            return Err(StorageError::Invalid);
        }

        let source = self
            .lookup(&from_components)
            .ok_or(StorageError::NotFound)?;
        let destination_parent = self
            .lookup(&to_components[..to_components.len() - 1])
            .ok_or(StorageError::NotFound)?;
        if !self.is_directory(destination_parent) {
            return Err(StorageError::NotFound);
        }
        if from == to {
            return Ok(());
        }
        if self.is_directory(source) && self.is_within(destination_parent, source) {
            return Err(StorageError::Invalid);
        }

        let replaced = self.child(destination_parent, to_components[to_components.len() - 1]);
        if self
            .handles
            .values()
            .any(|open| self.is_within(open.entry, source) || Some(open.entry) == replaced)
        {
            return Err(StorageError::Busy);
        }

        if let Some(replaced) = replaced
            && (!self.is_file(source) || !self.is_file(replaced))
        {
            return Err(StorageError::Exists);
        }

        self.check_rename_geometry(source, &to_components, to)?;

        let next_sibling = replaced.and_then(|id| {
            let children = self.children(destination_parent)?;
            let position = children.iter().position(|&child| child == id)?;
            children[position + 1..]
                .iter()
                .copied()
                .find(|&child| child != source)
        });
        if let Some(replaced) = replaced {
            self.remove_subtree(replaced);
        }
        let old_parent = self.entry(source).parent;
        if let Some(old_parent) = old_parent
            && let Some(children) = self.children_mut(old_parent)
        {
            children.retain(|child| *child != source);
        }

        let name = to_components[to_components.len() - 1].to_owned();
        {
            let source_entry = self.entry_mut(source);
            source_entry.name = name;
            source_entry.parent = Some(destination_parent);
        }
        if let Some(children) = self.children_mut(destination_parent) {
            let position = next_sibling
                .and_then(|next| children.iter().position(|&child| child == next))
                .unwrap_or(children.len());
            children.insert(position, source);
        }

        self.record(Change::Removed {
            path: from.to_owned(),
        });
        self.record_subtree(source, to.to_owned());
        Ok(())
    }

    pub fn read_directory(&self, path: &str) -> Result<Vec<String>, StorageError> {
        let components = parse_path(path)?;
        let entry = self.lookup(&components).ok_or(StorageError::NotFound)?;
        let Some(children) = self.children(entry) else {
            return Err(StorageError::Invalid);
        };
        Ok(children
            .iter()
            .map(|child| self.entry(*child).name.clone())
            .collect())
    }

    pub fn attributes(&self, path: &str) -> Result<Attributes, StorageError> {
        let components = parse_path(path)?;
        let entry = self.lookup(&components).ok_or(StorageError::NotFound)?;
        Ok(self.entry(entry).attributes)
    }

    pub fn set_attributes(
        &mut self,
        path: &str,
        attributes: Attributes,
    ) -> Result<(), StorageError> {
        let components = parse_path(path)?;
        let entry = self.lookup(&components).ok_or(StorageError::NotFound)?;
        let change = {
            let entry = self.entry_mut(entry);
            entry.attributes = attributes;
            match &mut entry.kind {
                EntryKind::Directory(_) => Change::Directory {
                    path: path.to_owned(),
                    attributes,
                },
                EntryKind::File(file) => {
                    if file.dirty {
                        return Ok(());
                    }
                    file.change(path.to_owned(), attributes)
                }
            }
        };
        self.record(change);
        Ok(())
    }

    pub fn usage(&self, path: &str) -> Result<(u32, u32), StorageError> {
        let components = parse_path(path)?;
        let entry = self.lookup(&components).ok_or(StorageError::NotFound)?;
        let mut clusters = 0_u64;
        let mut inodes = 0_u64;
        let mut pending = vec![entry];
        while let Some(current) = pending.pop() {
            inodes += 1;
            match &self.entry(current).kind {
                EntryKind::Directory(children) => pending.extend(children.iter().copied()),
                EntryKind::File(file) => clusters += clusters_for_len(file.len()),
            }
        }
        Ok((clusters as u32, inodes as u32))
    }

    pub fn stats(&self) -> Stats {
        Stats {
            cluster_size: CLUSTER_SIZE,
            free_clusters: USABLE_CLUSTERS - self.used_clusters,
            used_clusters: self.used_clusters,
            bad_clusters: 0,
            reserved_clusters: RESERVED_CLUSTERS,
            free_inodes: TOTAL_INODES - self.used_inodes,
            used_inodes: self.used_inodes,
        }
    }

    pub fn open(&mut self, path: &str, read: bool, write: bool) -> Result<Handle, StorageError> {
        self.open_file_handle(path, read, write, false)
    }

    pub(crate) fn open_content(&mut self, path: &str) -> Result<Handle, StorageError> {
        self.open_file_handle(path, true, false, true)
    }

    fn open_file_handle(
        &mut self,
        path: &str,
        read: bool,
        write: bool,
        es_content: bool,
    ) -> Result<Handle, StorageError> {
        let components = parse_path(path)?;
        let entry = self.lookup(&components).ok_or(StorageError::NotFound)?;
        if !self.is_file(entry) {
            return Err(StorageError::Denied);
        }
        if !read && !write {
            return Err(StorageError::Invalid);
        }
        if self
            .handles
            .values()
            .filter(|open| open.es_content == es_content)
            .count()
            >= MAX_OPEN_FILES
            || self.next_handle > u32::MAX as u64
        {
            return Err(StorageError::TooManyOpen);
        }

        let handle = Handle(self.next_handle as u32);
        self.next_handle += 1;
        self.handles.insert(
            handle,
            OpenFile {
                entry,
                read,
                write,
                position: 0,
                es_content,
            },
        );
        Ok(handle)
    }

    pub fn close(&mut self, handle: Handle) -> Result<(), StorageError> {
        let open = self.handles.remove(&handle).ok_or(StorageError::Invalid)?;
        if self.handles.values().any(|other| other.entry == open.entry) {
            return Ok(());
        }

        self.record_dirty(open.entry);
        Ok(())
    }

    pub fn flush(&mut self) {
        for entry in 0..self.entries.len() {
            if self.entries[entry].is_some() {
                self.record_dirty(entry);
            }
        }
    }

    fn record_dirty(&mut self, id: usize) {
        if !matches!(&self.entry(id).kind, EntryKind::File(file) if file.dirty) {
            return;
        }
        self.record_subtree(id, self.path_of(id));
    }

    pub fn read(&mut self, handle: Handle, length: u32) -> Result<Vec<u8>, StorageError> {
        let open = self.open_file(handle)?;
        if !open.read {
            return Err(StorageError::Denied);
        }
        let EntryKind::File(file) = &self.entry(open.entry).kind else {
            return Err(StorageError::Invalid);
        };
        let start = open.position as usize;
        let count = (length as usize).min(file.len() - start);
        let end = start + count;
        let mut result = file
            .contents
            .get(start..end.min(file.contents.len()))
            .unwrap_or_default()
            .to_vec();
        result.resize(count, 0);
        if let Some((offset, value)) = file.read_override
            && (start..end).contains(&offset)
        {
            result[offset - start] = value;
        }
        if let Some(current) = self.handles.get_mut(&handle) {
            current.position = end as u32;
        }
        Ok(result)
    }

    pub fn write(&mut self, handle: Handle, data: &[u8]) -> Result<u32, StorageError> {
        let open = self.open_file(handle)?;
        if !open.write {
            return Err(StorageError::Denied);
        }
        if data.is_empty() {
            return Ok(0);
        }

        let old_size = match &self.entry(open.entry).kind {
            EntryKind::File(file) => file.len() as u64,
            EntryKind::Directory(_) => return Err(StorageError::Invalid),
        };
        let start = open.position as u64;
        let end = start + data.len() as u64;
        if end > MAX_FILE_SIZE {
            return Err(StorageError::NoClusters);
        }
        let new_size = old_size.max(end);
        let old_clusters = clusters_for_len(old_size as usize);
        let new_clusters = clusters_for_len(new_size as usize);
        let additional = new_clusters - old_clusters;
        if additional > (USABLE_CLUSTERS - self.used_clusters) as u64 {
            return Err(StorageError::NoClusters);
        }

        let start = start as usize;
        let end = end as usize;
        {
            let EntryKind::File(file) = &mut self.entry_mut(open.entry).kind else {
                return Err(StorageError::Invalid);
            };
            if end > file.contents.len() {
                file.contents.resize(end, 0);
            }
            file.contents[start..end].copy_from_slice(data);
            // The guest owns the file once it writes it, including its item layout.
            file.read_override = None;
            if file.length.is_some() {
                file.length = Some(new_size as usize);
            }
            file.dirty = true;
        }
        self.used_clusters += additional as u32;
        if let Some(current) = self.handles.get_mut(&handle) {
            current.position = end as u32;
        }
        Ok(data.len() as u32)
    }

    pub fn seek(
        &mut self,
        handle: Handle,
        offset: i32,
        origin: Origin,
    ) -> Result<u32, StorageError> {
        let open = self.open_file(handle)?;
        let size = match &self.entry(open.entry).kind {
            EntryKind::File(file) => file.len() as i64,
            EntryKind::Directory(_) => return Err(StorageError::Invalid),
        };
        let base = match origin {
            Origin::Start => 0,
            Origin::Current => open.position as i64,
            Origin::End => size,
        };
        let position = base + offset as i64;
        if position < 0 || position > size {
            return Err(StorageError::Invalid);
        }
        if let Some(current) = self.handles.get_mut(&handle) {
            current.position = position as u32;
        }
        Ok(position as u32)
    }

    pub fn position(&self, handle: Handle) -> Result<(u32, u32), StorageError> {
        let open = self.open_file(handle)?;
        match &self.entry(open.entry).kind {
            EntryKind::File(file) => Ok((file.len() as u32, open.position)),
            EntryKind::Directory(_) => Err(StorageError::Invalid),
        }
    }

    pub fn import(&mut self, entry: Change) -> Result<(), StorageError> {
        match entry {
            Change::Keep { .. } => Ok(()),
            Change::Removed { path } => {
                let components = parse_path(&path)?;
                if components.is_empty() {
                    return Err(StorageError::Invalid);
                }
                let mut parent = 0;
                for (index, component) in components.iter().enumerate() {
                    let Some(child) = self.child(parent, component) else {
                        return Ok(());
                    };
                    if index + 1 == components.len() {
                        return self.delete_entry(child, &path, false);
                    }
                    if !self.is_directory(child) {
                        return Err(StorageError::NotFound);
                    }
                    parent = child;
                }
                Ok(())
            }
            Change::Directory { path, attributes } => {
                let components = parse_path(&path)?;
                self.import_entry(&path, &components, attributes, None)
            }
            Change::File {
                path,
                attributes,
                contents,
            } => {
                let components = parse_path(&path)?;
                self.import_entry(
                    &path,
                    &components,
                    attributes,
                    Some(FileData {
                        contents,
                        length: None,
                        dirty: false,
                        read_override: None,
                    }),
                )
            }
            Change::SparseFile {
                path,
                attributes,
                prefix,
                length,
            } => {
                if prefix.len() > length || length as u64 > MAX_FILE_SIZE {
                    return Err(StorageError::Invalid);
                }
                let components = parse_path(&path)?;
                self.import_entry(
                    &path,
                    &components,
                    attributes,
                    Some(FileData {
                        contents: prefix,
                        length: Some(length),
                        dirty: false,
                        read_override: None,
                    }),
                )
            }
        }
    }

    pub fn record_file(&mut self, path: &str) -> Result<(), StorageError> {
        let components = parse_path(path)?;
        let id = self.lookup(&components).ok_or(StorageError::NotFound)?;
        if !self.is_file(id) {
            return Err(StorageError::Invalid);
        }
        self.record_subtree(id, path.to_owned());
        Ok(())
    }

    /// The entry at `path` and everything in it. Nothing when it isn't there.
    pub(crate) fn records(&self, path: &str) -> Vec<Change> {
        let Some(root) = parse_path(path).ok().and_then(|parts| self.lookup(&parts)) else {
            return Vec::new();
        };
        let mut records = Vec::new();
        let mut pending = vec![root];
        while let Some(id) = pending.pop() {
            let entry = self.entry(id);
            let path = self.path_of(id);
            records.push(match &entry.kind {
                EntryKind::Directory(children) => {
                    pending.extend(children.iter().rev());
                    Change::Directory {
                        path,
                        attributes: entry.attributes,
                    }
                }
                EntryKind::File(file) => file.change(path, entry.attributes),
            });
        }
        records
    }

    pub(crate) fn has_file(&self, path: &str) -> bool {
        parse_path(path)
            .ok()
            .and_then(|components| self.lookup(&components))
            .is_some_and(|id| self.is_file(id))
    }

    /// Logical size of a file without opening it or materializing sparse bytes.
    pub fn file_size(&self, path: &str) -> Option<usize> {
        let id = self.lookup(&parse_path(path).ok()?)?;
        match &self.entry(id).kind {
            EntryKind::File(file) => Some(file.len()),
            EntryKind::Directory(_) => None,
        }
    }

    pub fn file_contents(&self, path: &str) -> Option<Cow<'_, [u8]>> {
        let id = self.lookup(&parse_path(path).ok()?)?;
        match &self.entry(id).kind {
            EntryKind::File(file) => {
                if file.len() == file.contents.len() {
                    Some(Cow::Borrowed(&file.contents))
                } else {
                    let mut contents = file.contents.clone();
                    contents.resize(file.len(), 0);
                    Some(Cow::Owned(contents))
                }
            }
            EntryKind::Directory(_) => None,
        }
    }

    pub(crate) fn override_read_byte(&mut self, path: &str, offset: usize, value: u8) {
        if let Some(id) = parse_path(path).ok().and_then(|parts| self.lookup(&parts))
            && let EntryKind::File(file) = &mut self.entry_mut(id).kind
        {
            file.read_override = Some((offset, value));
        }
    }

    pub fn take_changes(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.changes)
    }

    fn create_entry(
        &mut self,
        path: &str,
        attributes: Attributes,
        file: bool,
    ) -> Result<(), StorageError> {
        let components = parse_path(path)?;
        if components.is_empty() {
            return Err(StorageError::Exists);
        }
        let parent = self
            .lookup(&components[..components.len() - 1])
            .ok_or(StorageError::NotFound)?;
        if !self.is_directory(parent) {
            return Err(StorageError::NotFound);
        }
        let name = components[components.len() - 1];
        if self.child(parent, name).is_some() {
            return Err(StorageError::Exists);
        }
        if self.used_inodes >= TOTAL_INODES {
            return Err(StorageError::NoInodes);
        }

        let attributes = if file {
            let parent_attributes = self.entry(parent).attributes;
            Attributes {
                owner: parent_attributes.owner,
                group: parent_attributes.group,
                ..attributes
            }
        } else {
            attributes
        };
        let kind = if file {
            EntryKind::File(FileData {
                contents: Vec::new(),
                length: None,
                dirty: false,
                read_override: None,
            })
        } else {
            EntryKind::Directory(Vec::new())
        };
        self.insert_entry(parent, name.to_owned(), attributes, kind);
        self.record(if file {
            Change::File {
                path: path.to_owned(),
                attributes,
                contents: Vec::new(),
            }
        } else {
            Change::Directory {
                path: path.to_owned(),
                attributes,
            }
        });
        Ok(())
    }

    fn import_entry(
        &mut self,
        path: &str,
        components: &[&str],
        attributes: Attributes,
        contents: Option<FileData>,
    ) -> Result<(), StorageError> {
        if components.is_empty() {
            if contents.is_some() {
                return Err(StorageError::Exists);
            }
            self.entry_mut(0).attributes = attributes;
            return Ok(());
        }

        let mut parent = 0;
        let mut missing = None;
        let mut existing = None;
        for (index, component) in components.iter().enumerate() {
            let Some(child) = self.child(parent, component) else {
                missing = Some(index);
                break;
            };
            if index + 1 == components.len() {
                existing = Some(child);
                break;
            }
            if !self.is_directory(child) {
                return Err(StorageError::NotFound);
            }
            parent = child;
        }

        if let Some(existing) = existing {
            match (&self.entry(existing).kind, contents) {
                (EntryKind::Directory(_), None) => {
                    self.entry_mut(existing).attributes = attributes;
                    return Ok(());
                }
                (EntryKind::File(_), Some(contents)) => {
                    if self.handles.values().any(|open| open.entry == existing) {
                        return Err(StorageError::Busy);
                    }
                    let old_clusters = clusters_for_len(match &self.entry(existing).kind {
                        EntryKind::File(file) => file.len(),
                        EntryKind::Directory(_) => 0,
                    });
                    let new_clusters = clusters_for_len(contents.len());
                    let resulting = self.used_clusters as u64 - old_clusters + new_clusters;
                    if resulting > USABLE_CLUSTERS as u64 {
                        return Err(StorageError::NoClusters);
                    }
                    self.used_clusters = resulting as u32;
                    let entry = self.entry_mut(existing);
                    entry.attributes = attributes;
                    entry.kind = EntryKind::File(contents);
                    return Ok(());
                }
                _ => return Err(StorageError::Exists),
            }
        }

        let missing = missing.unwrap_or(components.len() - 1);
        let new_inodes = (components.len() - missing) as u32;
        if self.used_inodes as u64 + new_inodes as u64 > TOTAL_INODES as u64 {
            return Err(StorageError::NoInodes);
        }
        let new_clusters = contents
            .as_ref()
            .map_or(0, |contents| clusters_for_len(contents.len()));
        if new_clusters > (USABLE_CLUSTERS - self.used_clusters) as u64 {
            return Err(StorageError::NoClusters);
        }

        for component in &components[missing..components.len() - 1] {
            parent = self.insert_entry(
                parent,
                (*component).to_owned(),
                Attributes::default(),
                EntryKind::Directory(Vec::new()),
            );
        }
        let name = components[components.len() - 1].to_owned();
        let kind = match contents {
            Some(contents) => {
                self.used_clusters += new_clusters as u32;
                EntryKind::File(contents)
            }
            None => EntryKind::Directory(Vec::new()),
        };
        self.insert_entry(parent, name, attributes, kind);
        debug_assert_eq!(self.path_of(self.entries.len() - 1), path);
        Ok(())
    }

    fn delete_entry(&mut self, entry: usize, path: &str, record: bool) -> Result<(), StorageError> {
        if self
            .handles
            .values()
            .any(|open| self.is_within(open.entry, entry))
        {
            return Err(StorageError::InUse);
        }
        self.remove_subtree(entry);
        if record {
            self.record(Change::Removed {
                path: path.to_owned(),
            });
        }
        Ok(())
    }

    fn check_rename_geometry(
        &self,
        source: usize,
        destination: &[&str],
        destination_path: &str,
    ) -> Result<(), StorageError> {
        let mut too_long = false;
        let mut pending = vec![(source, 0_usize, 0_usize)];
        while let Some((current, relative_depth, suffix_length)) = pending.pop() {
            if destination.len() + relative_depth > MAX_DEPTH {
                return Err(StorageError::TooDeep);
            }
            if destination_path.len() + suffix_length > MAX_PATH_LENGTH {
                too_long = true;
            }
            if let EntryKind::Directory(children) = &self.entry(current).kind {
                for child in children {
                    let child_entry = self.entry(*child);
                    pending.push((
                        *child,
                        relative_depth + 1,
                        suffix_length + child_entry.name.len() + 1,
                    ));
                }
            }
        }
        if too_long {
            return Err(StorageError::Invalid);
        }
        Ok(())
    }

    fn record_subtree(&mut self, entry: usize, path: String) {
        let (change, children) = {
            let entry = self.entry_mut(entry);
            match &mut entry.kind {
                EntryKind::Directory(children) => (
                    Change::Directory {
                        path: path.clone(),
                        attributes: entry.attributes,
                    },
                    Some(children.clone()),
                ),
                EntryKind::File(file) => {
                    file.dirty = false;
                    (file.change(path.clone(), entry.attributes), None)
                }
            }
        };
        self.record(change);
        if let Some(children) = children {
            for child in children {
                let mut child_path = path.clone();
                if child_path != "/" {
                    child_path.push('/');
                }
                child_path.push_str(&self.entry(child).name);
                self.record_subtree(child, child_path);
            }
        }
    }

    fn insert_entry(
        &mut self,
        parent: usize,
        name: String,
        attributes: Attributes,
        kind: EntryKind,
    ) -> usize {
        let id = self.entries.len();
        self.entries.push(Some(Entry {
            name,
            parent: Some(parent),
            attributes,
            kind,
        }));
        if let Some(children) = self.children_mut(parent) {
            children.push(id);
        }
        self.used_inodes += 1;
        id
    }

    fn remove_subtree(&mut self, entry: usize) {
        if let Some(parent) = self.entry(entry).parent
            && let Some(children) = self.children_mut(parent)
        {
            children.retain(|child| *child != entry);
        }
        let mut pending = vec![entry];
        while let Some(current) = pending.pop() {
            let Some(removed) = self.entries[current].take() else {
                continue;
            };
            self.used_inodes -= 1;
            match removed.kind {
                EntryKind::Directory(children) => pending.extend(children),
                EntryKind::File(file) => {
                    self.used_clusters -= clusters_for_len(file.len()) as u32;
                }
            }
        }
    }

    fn lookup(&self, components: &[&str]) -> Option<usize> {
        let mut current = 0;
        for component in components {
            current = self.child(current, component)?;
        }
        Some(current)
    }

    fn child(&self, parent: usize, name: &str) -> Option<usize> {
        self.children(parent)?
            .iter()
            .copied()
            .find(|child| self.entry(*child).name == name)
    }

    fn children(&self, entry: usize) -> Option<&Vec<usize>> {
        match &self.entry(entry).kind {
            EntryKind::Directory(children) => Some(children),
            EntryKind::File(_) => None,
        }
    }

    fn children_mut(&mut self, entry: usize) -> Option<&mut Vec<usize>> {
        match &mut self.entry_mut(entry).kind {
            EntryKind::Directory(children) => Some(children),
            EntryKind::File(_) => None,
        }
    }

    fn is_directory(&self, entry: usize) -> bool {
        matches!(self.entry(entry).kind, EntryKind::Directory(_))
    }

    fn is_file(&self, entry: usize) -> bool {
        matches!(self.entry(entry).kind, EntryKind::File(_))
    }

    fn is_within(&self, mut entry: usize, ancestor: usize) -> bool {
        loop {
            if entry == ancestor {
                return true;
            }
            let Some(parent) = self.entry(entry).parent else {
                return false;
            };
            entry = parent;
        }
    }

    fn path_of(&self, mut entry: usize) -> String {
        let mut names = Vec::new();
        while entry != 0 {
            let current = self.entry(entry);
            names.push(current.name.as_str());
            entry = current.parent.unwrap_or(0);
        }
        names.reverse();
        let mut path = String::from("/");
        for (index, name) in names.iter().enumerate() {
            if index != 0 {
                path.push('/');
            }
            path.push_str(name);
        }
        path
    }

    fn open_file(&self, handle: Handle) -> Result<OpenFile, StorageError> {
        self.handles
            .get(&handle)
            .copied()
            .ok_or(StorageError::Invalid)
    }

    fn entry(&self, entry: usize) -> &Entry {
        self.entries[entry].as_ref().expect("live storage entry")
    }

    fn entry_mut(&mut self, entry: usize) -> &mut Entry {
        self.entries[entry].as_mut().expect("live storage entry")
    }
}

fn parse_path(path: &str) -> Result<Vec<&str>, StorageError> {
    if path.len() > MAX_PATH_LENGTH
        || !path.starts_with('/')
        || !path.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
    {
        return Err(StorageError::Invalid);
    }
    if path == "/" {
        return Ok(Vec::new());
    }

    let components: Vec<&str> = path[1..].split('/').collect();
    if components.iter().any(|component| {
        component.is_empty()
            || component.len() > MAX_COMPONENT_LENGTH
            || *component == "."
            || *component == ".."
    }) {
        return Err(StorageError::Invalid);
    }
    if components.len() > MAX_DEPTH {
        return Err(StorageError::TooDeep);
    }
    Ok(components)
}

fn clusters_for_len(length: usize) -> u64 {
    (length as u64).div_ceil(CLUSTER_SIZE as u64)
}

#[cfg(test)]
#[path = "storage_tests.rs"]
mod tests;
