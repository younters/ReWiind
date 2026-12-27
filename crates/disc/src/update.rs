//! The update partition of a Wii disc and the packages in it (spec 03h section 1).

use crate::{
    Console, FileEntry, Result, Wad, buffer, fail, fst_fields, image_error, open_file, parse_fst,
    range, word,
};
use nod::{
    common::PartitionKind,
    read::{DiscOptions, DiscReader, PartitionOptions, PartitionReader},
};
use std::{
    io::{Read, Seek, SeekFrom},
    path::Path,
};

/// Title metadata up to the content records, in a package after its header.
const METADATA: usize = 0x1e4;
/// The largest package read into memory; the largest one seen is a fifth of it.
const LIMIT: u32 = 256 << 20;

/// A package's own word on what it holds. File names say nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    pub title: u64,
    pub version: u16,
    file: FileEntry,
}

pub struct Update {
    partition: Box<dyn PartitionReader>,
    pub packages: Vec<Package>,
    /// Files that hold no title to install, and why.
    pub notes: Vec<String>,
}

impl Update {
    /// The update partition of the disc at `path`. None when it has none, which is no damage.
    pub fn open(path: &Path) -> Result<Option<Self>> {
        if path.is_dir() || Wad::is_path(path) {
            return Ok(None);
        }
        let mut header = [0; 0x20];
        if open_file(path)?.read_exact(&mut header).is_err() {
            return Ok(None);
        }
        let reader = DiscReader::new(path, &DiscOptions::default()).map_err(image_error)?;
        let Some(index) = reader
            .partitions()
            .iter()
            .find(|part| part.kind == PartitionKind::Update)
            .map(|part| part.index)
        else {
            return Ok(None);
        };
        let mut partition = reader
            .open_partition(index, &PartitionOptions::default())
            .map_err(image_error)?;
        let files = files(&mut partition)?;
        let (packages, notes) = packages(&mut partition, files);
        Ok(Some(Self {
            partition,
            packages,
            notes,
        }))
    }

    /// Reads and checks a package.
    pub fn read(&mut self, package: &Package) -> Result<Wad> {
        if package.file.size > LIMIT {
            return Err(fail(format!("package {} is too large", package.file.path)));
        }
        let mut bytes = buffer(package.file.size.into())?;
        self.partition.seek(SeekFrom::Start(package.file.offset))?;
        self.partition.read_exact(&mut bytes)?;
        Wad::from_bytes(&bytes)
    }
}

fn files(partition: &mut (impl Read + Seek)) -> Result<Vec<FileEntry>> {
    let mut boot = [0; 0x440];
    partition.seek(SeekFrom::Start(0))?;
    partition.read_exact(&mut boot)?;
    let (offset, size) = fst_fields(&boot, Console::Wii)?;
    // Far more than any disc has.
    if size > 16 << 20 {
        return Err(fail("the update partition's file table is too large"));
    }
    let mut fst = buffer(size)?;
    partition.seek(SeekFrom::Start(offset))?;
    partition.read_exact(&mut fst)?;
    Ok(parse_fst(&fst, Console::Wii)?.0)
}

fn packages(
    partition: &mut (impl Read + Seek),
    files: Vec<FileEntry>,
) -> (Vec<Package>, Vec<String>) {
    let mut found = Vec::new();
    let mut notes = Vec::new();
    for file in files {
        if !file.path.starts_with("_sys/") {
            continue;
        }
        let path = file.path.clone();
        match package(partition, file) {
            Ok(Some(package)) => found.push(package),
            Ok(None) => {}
            Err(error) => notes.push(format!("{path}: {error}")),
        }
    }
    (found, notes)
}

/// None for a file that is no package at all.
fn package(partition: &mut (impl Read + Seek), file: FileEntry) -> Result<Option<Package>> {
    let size = u64::from(file.size);
    let mut header = [0; 0x20];
    if size < header.len() as u64 {
        return Ok(None);
    }
    partition.seek(SeekFrom::Start(file.offset))?;
    partition.read_exact(&mut header)?;
    match (word(&header, 0)?, word(&header, 4)?) {
        (0x20, 0x4973_0000) => {}
        (0x20, 0x6962_0000) => return Err(fail("the boot program is left out")),
        _ => return Ok(None),
    }
    let aligned =
        |field| Ok::<_, std::io::Error>(u64::from(word(&header, field)?).next_multiple_of(0x40));
    let start = 0x40 + aligned(8)? + aligned(0x10)?;
    range(start, METADATA as u64, size)?;
    let mut metadata = [0; METADATA];
    partition.seek(SeekFrom::Start(file.offset + start))?;
    partition.read_exact(&mut metadata)?;
    Ok(Some(Package {
        title: u64::from(word(&metadata, 0x18c)?) << 32 | u64::from(word(&metadata, 0x190)?),
        version: (word(&metadata, 0x1dc)? >> 16) as u16,
        file,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn wad(title: u64, version: u16) -> Vec<u8> {
        let mut wad = vec![0; 0x40 + 0x40 + 0x2c0 + METADATA];
        for (at, value) in [(0, 0x20u32), (4, 0x4973_0000), (8, 5), (0x10, 0x2a4)] {
            wad[at..at + 4].copy_from_slice(&value.to_be_bytes());
        }
        let metadata = 0x40 + 0x40 + 0x2c0;
        wad[metadata + 0x18c..][..8].copy_from_slice(&title.to_be_bytes());
        wad[metadata + 0x1dc..][..2].copy_from_slice(&version.to_be_bytes());
        wad
    }

    /// `files` in a partition's `_sys`, as their entries and the bytes they are in.
    fn disc(files: &[(&str, Vec<u8>)]) -> (Cursor<Vec<u8>>, Vec<FileEntry>) {
        let mut bytes = vec![0xee; 0x100];
        let mut entries = Vec::new();
        for (path, file) in files {
            entries.push(FileEntry {
                path: (*path).into(),
                offset: bytes.len() as u64,
                size: file.len() as u32,
            });
            bytes.extend(file);
            bytes.resize(bytes.len().next_multiple_of(0x20), 0);
        }
        (Cursor::new(bytes), entries)
    }

    #[test]
    fn a_package_is_known_by_its_metadata_whatever_its_name() {
        let mut boot2 = wad(1, 4);
        boot2[4..6].copy_from_slice(b"ib");
        let (mut partition, files) = disc(&[
            ("_sys/any.wad.out.wad", wad(0x0000_0001_0000_0002, 481)),
            ("_sys/boot.wad", boot2),
            ("_sys/note", b"text".to_vec()),
            ("elsewhere.wad", wad(7, 7)),
        ]);
        let (packages, notes) = packages(&mut partition, files);
        assert_eq!(notes, ["_sys/boot.wad: the boot program is left out"]);
        assert_eq!(packages.len(), 1);
        assert_eq!(
            (packages[0].title, packages[0].version),
            (0x1_0000_0002, 481)
        );
    }

    #[test]
    fn a_damaged_package_is_named_and_the_others_are_found() {
        let mut short = wad(5, 1);
        short.truncate(0x200);
        let mut wild = wad(5, 1);
        wild[8..12].fill(0xff);
        let (mut partition, files) = disc(&[
            ("_sys/short", short),
            ("_sys/wild", wild),
            ("_sys/good", wad(9, 3)),
        ]);
        let (packages, notes) = packages(&mut partition, files);
        assert_eq!(packages.len(), 1);
        assert_eq!(notes.len(), 2);
        assert!(notes[0].contains("short") && notes[1].contains("wild"));
    }
}
