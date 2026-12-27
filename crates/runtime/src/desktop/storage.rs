use super::save_writer;
use alchemii_wii::storage::{Attributes, Change};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
};

pub(super) const LOCK_FILE: &str = ".alchemii-install.lock";

pub(super) struct StorageArea {
    root: PathBuf,
    order: BTreeMap<String, u64>,
    next: u64,
    kept: bool,
}

/// Where the copies of [`Change::Keep`] go, and how many of each file stay.
const ASIDE: &str = "before-load";
const ASIDES: usize = 10;

/// Another process has the storage area.
pub(super) const IN_USE: &str = "Close the game first.";

/// Holds the storage lock. Queued saves reach the disk before it is released.
pub(super) struct StorageLock(#[allow(dead_code)] fs::File);

impl Drop for StorageLock {
    fn drop(&mut self) {
        // An error stays queued for the next save, which reports it.
        if let Err(error) = save_writer::flush() {
            save_writer::submit_error(error);
        }
    }
}

impl StorageArea {
    pub(super) fn lock_session(root: &Path) -> Result<StorageLock, String> {
        let lock = Self::lock(root)?;
        super::save_data::recover(root)
            .map_err(|error| format!("storage {}: {error}", root.display()))?;
        Ok(lock)
    }

    pub(super) fn lock(root: &Path) -> Result<StorageLock, String> {
        let lock = (|| -> io::Result<fs::File> {
            fs::create_dir_all(root)?;
            let lock = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(root.join(LOCK_FILE))?;
            match lock.try_lock() {
                Ok(()) => {}
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err(io::Error::new(io::ErrorKind::WouldBlock, IN_USE));
                }
                Err(std::fs::TryLockError::Error(error)) => return Err(error),
            }
            Ok(lock)
        })();
        let lock = lock.map(StorageLock).map_err(|error| {
            if error.kind() == io::ErrorKind::WouldBlock {
                IN_USE.into()
            } else {
                format!("storage {}: {error}", root.display())
            }
        })?;
        save_writer::flush()?;
        Ok(lock)
    }

    pub fn load(root: &Path) -> Result<(Self, Vec<Change>), String> {
        Self::load_some(root, |_| true)
    }

    /// The storage area as `title` needs it: without the contents of other titles, which only
    /// the Wii Menu reads. They stay on the disk as they are.
    pub(super) fn load_for(root: &Path, title: u64) -> Result<(Self, Vec<Change>), String> {
        let own = format!("/title/{:08x}/{:08x}/", title >> 32, title as u32);
        Self::load_some(root, |path| {
            let content = path.starts_with("/title/") && path.ends_with(".app")
                || path.starts_with("/shared1/") && path.ends_with(".app");
            !content || title == super::HOME_TITLE || path.starts_with(&own)
        })
    }

    fn load_some(
        root: &Path,
        wanted: impl Fn(&str) -> bool,
    ) -> Result<(Self, Vec<Change>), String> {
        // Read back what this process saved, not the files before it.
        save_writer::flush()?;
        Self::read(root, wanted).map_err(|error| format!("storage {}: {error}", root.display()))
    }

    #[cfg(any(feature = "window-shell", test))]
    pub(super) fn next_order(&self) -> u64 {
        self.next
    }

    #[cfg(any(feature = "window-shell", test))]
    pub(super) fn record_order(&self, path: &str) -> Option<u64> {
        self.order.get(path).copied()
    }

    fn read(root: &Path, wanted: impl Fn(&str) -> bool) -> io::Result<(Self, Vec<Change>)> {
        fs::create_dir_all(root)?;
        let root = root.canonicalize()?;
        let mut area = Self {
            root,
            order: BTreeMap::new(),
            next: 0,
            kept: false,
        };
        let mut entries = BTreeMap::new();
        for entry in fs::read_dir(&area.root)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(path) = name.to_str().and_then(decode) else {
                continue;
            };
            if !entry.file_type()?.is_file() {
                return Err(io::Error::other("storage record is not a regular file"));
            }
            if !wanted(&path) {
                // Its place in the order is taken.
                let mut order = [0; 8];
                io::Read::read_exact(&mut fs::File::open(entry.path())?, &mut order)?;
                let order = u64::from_be_bytes(order);
                area.order.insert(path, order);
                area.next = area.next.max(order.saturating_add(1));
                continue;
            }
            let bytes = fs::read(entry.path())?;
            let (order, change) = read_record(path.clone(), bytes)
                .ok_or_else(|| io::Error::other("invalid storage record"))?;
            if entries.insert(order, change).is_some() {
                return Err(io::Error::other("duplicate storage record order"));
            }
            area.order.insert(path, order);
            area.next = area.next.max(
                order
                    .checked_add(1)
                    .ok_or_else(|| io::Error::other("storage order exhausted"))?,
            );
        }
        Ok((area, entries.into_values().collect()))
    }

    /// Copies a file to `before-load` in the storage area, before a loaded state's guest writes
    /// over it (spec 06e section 6).
    fn keep(&mut self, path: &str) -> Result<(), String> {
        save_writer::flush()?;
        copy_aside(&self.root, &encode(path)).map_err(|error| {
            format!(
                "storage {}: keeping a copy of {path}: {error}",
                self.root.display()
            )
        })?;
        self.kept = true;
        Ok(())
    }

    /// Whether a newer file was copied aside since the last call.
    #[cfg(feature = "window-shell")]
    pub(super) fn take_kept(&mut self) -> bool {
        std::mem::take(&mut self.kept)
    }

    /// Queues the files for one change on the save writer.
    fn apply(&mut self, change: Change) -> Result<(), String> {
        let context = format!("storage {}", self.root.display());
        let (path, attributes, contents, sparse_length) = match change {
            Change::Removed { path } => {
                let prefix = format!("{path}/");
                for name in self
                    .order
                    .keys()
                    .filter(|name| **name == path || name.starts_with(&prefix))
                    .cloned()
                    .collect::<Vec<_>>()
                {
                    save_writer::submit(
                        self.root.join(encode(&name)),
                        save_writer::Job::Remove,
                        context.clone(),
                    );
                    self.order.remove(&name);
                }
                return Ok(());
            }
            Change::Keep { path } => return self.keep(&path),
            Change::Directory { path, attributes } => (path, attributes, None, None),
            Change::File {
                path,
                attributes,
                contents,
            } => (path, attributes, Some(contents), None),
            Change::SparseFile {
                path,
                attributes,
                prefix,
                length,
            } => (path, attributes, Some(prefix), Some(length)),
        };
        let order = self.order.get(&path).copied().unwrap_or(self.next);
        let parts = record_parts(order, attributes, contents, sparse_length);
        save_writer::submit(
            self.root.join(encode(&path)),
            save_writer::Job::Write(parts),
            context,
        );
        if self.order.insert(path, order).is_none() {
            self.next += 1;
        }
        Ok(())
    }
}

pub(super) fn record_parts(
    order: u64,
    attributes: Attributes,
    contents: Option<Vec<u8>>,
    sparse_length: Option<usize>,
) -> Vec<Vec<u8>> {
    let mut header = [0; 19];
    header[..8].copy_from_slice(&order.to_be_bytes());
    header[8] = if sparse_length.is_some() {
        2
    } else {
        u8::from(contents.is_some())
    };
    header[9..13].copy_from_slice(&attributes.owner.to_be_bytes());
    header[13..15].copy_from_slice(&attributes.group.to_be_bytes());
    header[15..].copy_from_slice(&[
        attributes.owner_access,
        attributes.group_access,
        attributes.other_access,
        attributes.flags,
    ]);
    let mut parts = vec![header.to_vec()];
    if let Some(length) = sparse_length {
        parts[0].extend_from_slice(&(length as u64).to_be_bytes());
    }
    parts.extend(contents);
    parts
}

pub(super) fn atomic_write(
    destination: &Path,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let root = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(root)?;
    let (temp, file) = (0..)
        .find_map(|index| {
            let temp = root.join(format!(".alchemii-pending-{}-{index}", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&temp) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => None,
                result => Some(result.map(|file| (temp, file))),
            }
        })
        .ok_or_else(|| io::Error::other("temporary file names exhausted"))??;
    let result = (|| {
        {
            let mut file = file;
            write(&mut file)?;
            file.sync_all()?;
        }
        fs::rename(&temp, destination)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

pub(super) fn persist(
    area: &mut Option<StorageArea>,
    machine: &mut impl super::session::SessionMachine,
    flush: bool,
) -> Result<(), String> {
    let span = super::io_trace::start();
    let mut bytes = 0;
    for change in machine.wii_storage_changes(flush) {
        if let Some(area) = area {
            bytes += 1;
            area.apply(change)?;
        }
    }
    // A guest flush (a reboot or the end of a run) waits for the files; otherwise the writer
    // works in the background and any error surfaces at the next save.
    let outcome = if flush {
        save_writer::flush()
    } else {
        save_writer::check()
    };
    span.end(super::io_trace::Kind::Storage, 0, bytes);
    outcome
}

/// Copies the record `file` of the area at `root` to its `before-load` directory.
pub(super) fn copy_aside(root: &Path, file: &str) -> io::Result<()> {
    let from = root.join(file);
    if !from.exists() {
        return Ok(());
    }
    let directory = root.join(ASIDE);
    fs::create_dir_all(&directory)?;
    let mut earlier: Vec<(u64, PathBuf)> = fs::read_dir(&directory)?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let (name, time) = name.split_once('.')?;
            (name == file).then_some((time.parse().ok()?, entry.path()))
        })
        .collect();
    earlier.sort();
    let time = super::states::now_ms().max(earlier.last().map_or(0, |(time, _)| time + 1));
    let bytes = fs::read(from)?;
    atomic_write(&directory.join(format!("{file}.{time}")), |copy| {
        io::Write::write_all(copy, &bytes)
    })?;
    for (_, old) in earlier.iter().rev().skip(ASIDES - 1) {
        fs::remove_file(old)?;
    }
    Ok(())
}

pub(super) fn encode(path: &str) -> String {
    let mut name = String::from("n");
    for byte in path.bytes() {
        write!(name, "{byte:02x}").expect("writing to a String cannot fail");
    }
    name
}

/// Copies every record of the storage area at `from` to `to`. The files keep their names, which
/// is all a record is.
pub(super) fn copy_records(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_str().and_then(decode).is_some() {
            fs::copy(entry.path(), to.join(name))?;
        }
    }
    Ok(())
}

pub(super) fn decode(name: &str) -> Option<String> {
    let digits = name.strip_prefix('n')?.as_bytes();
    let (pairs, tail) = digits.as_chunks::<2>();
    if !tail.is_empty() {
        return None;
    }
    let bytes = pairs
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect::<Option<Vec<_>>>()?;
    let path = String::from_utf8(bytes).ok()?;
    (encode(&path) == name).then_some(path)
}

fn read_record(path: String, mut bytes: Vec<u8>) -> Option<(u64, Change)> {
    let header = bytes.get(..19)?;
    let order = u64::from_be_bytes(header[..8].try_into().expect("fixed-width slice"));
    let attributes = Attributes {
        owner: u32::from_be_bytes(header[9..13].try_into().expect("fixed-width slice")),
        group: u16::from_be_bytes(header[13..15].try_into().expect("fixed-width slice")),
        owner_access: header[15],
        group_access: header[16],
        other_access: header[17],
        flags: header[18],
    };
    let change = match header[8] {
        0 if bytes.len() == 19 => Change::Directory { path, attributes },
        1 => {
            bytes.drain(..19);
            Change::File {
                path,
                attributes,
                contents: bytes,
            }
        }
        2 => {
            let length = u64::from_be_bytes(bytes.get(19..27)?.try_into().ok()?)
                .try_into()
                .ok()?;
            bytes.drain(..27);
            Change::SparseFile {
                path,
                attributes,
                prefix: bytes,
                length,
            }
        }
        _ => return None,
    };
    Some((order, change))
}

pub(super) fn save_bytes(root: &Path, title: u64) -> io::Result<u64> {
    use std::io::Read as _;

    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let prefix = encode(&format!(
        "/title/{:08x}/{:08x}/data/",
        title >> 32,
        title as u32
    ));
    let mut total = 0u64;
    for entry in entries {
        let entry = entry?;
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(&prefix))
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        let mut file = fs::File::open(entry.path())?;
        let mut header = [0; 19];
        file.read_exact(&mut header)?;
        let length = match header[8] {
            1 => file.metadata()?.len().saturating_sub(19),
            2 => {
                let mut size = [0; 8];
                file.read_exact(&mut size)?;
                u64::from_be_bytes(size)
            }
            _ => 0,
        };
        total = total.saturating_add(length);
    }
    Ok(total)
}
