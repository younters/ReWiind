//! A player's backup of their console's flash memory (spec 03h section 2): its files, decrypted
//! and checked. The image is only read. Its keys stay in here: no message, no `Debug` and no
//! return value has them, nor the console's identifier.

use crate::{
    Result, Wad, WadContent, fail,
    installed::{SHARED_MAP, shared_content},
    wad,
};
use aes::{
    Aes128,
    cipher::{BlockModeDecrypt, KeyIvInit, block_padding::NoPadding},
};
use sha1::{Digest, Sha1};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

pub(crate) const PAGE: usize = 0x800;
pub(crate) const SPARE: usize = 0x40;
pub(crate) const CLUSTER: usize = 0x4000;
const PAGES: usize = CLUSTER / PAGE;
pub(crate) const CLUSTERS: usize = 0x8000;
pub(crate) const KEY_BLOCK: usize = 0x400;
/// The clusters files can be in: after the boot area and before the superblocks.
const DATA: std::ops::Range<u16> = 0x40..SUPERBLOCKS;
pub(crate) const SUPERBLOCKS: u16 = 0x7F00;
/// Clusters of one superblock.
pub(crate) const SUPERBLOCK: u16 = 16;
pub(crate) const LAST: u16 = 0xFFFB;
const NONE: u16 = 0xFFFF;
pub(crate) const TABLE: usize = 0xC;
pub(crate) const ENTRIES: usize = 0x1000C;
pub(crate) const ENTRY: usize = 0x20;
const ENTRY_COUNT: usize = 6143;
/// As deep, and as long, as a path of the console's storage can be.
const DEPTH: usize = 8;
const PATH: usize = 63;

struct Keys {
    integrity: [u8; 20],
    encryption: [u8; 16],
}

impl Keys {
    fn new(block: &[u8; KEY_BLOCK]) -> Option<Self> {
        let once = &block[0x100..0x180];
        let text = std::str::from_utf8(block.get(25..33)?).ok()?;
        let console = u32::from_str_radix(text, 16).ok()?;
        (block.starts_with(b"BackupMii") && once[0x24..0x28] == console.to_be_bytes()).then(|| {
            Self {
                integrity: once[0x44..0x58].try_into().expect("20 bytes"),
                encryption: once[0x58..0x68].try_into().expect("16 bytes"),
            }
        })
    }
}

/// HMAC-SHA1 of `parts` in a row.
pub(crate) fn hmac(key: &[u8; 20], parts: &[&[u8]]) -> [u8; 20] {
    let pad = |with: u8| {
        let mut block = [with; 64];
        for (byte, key) in block.iter_mut().zip(key) {
            *byte ^= key;
        }
        block
    };
    let mut inner = Sha1::new_with_prefix(pad(0x36));
    for part in parts {
        inner.update(part);
    }
    let mut outer = Sha1::new_with_prefix(pad(0x5C));
    outer.update(inner.finalize());
    outer.finalize().into()
}

/// What the integrity code of a file's cluster covers before its data.
pub(crate) fn description(entry: &[u8], cluster: u32, number: u32) -> [u8; 0x40] {
    let mut bytes = [0; 0x40];
    bytes[..4].copy_from_slice(&entry[0x16..0x1A]);
    bytes[4..16].copy_from_slice(&entry[..12]);
    bytes[16..20].copy_from_slice(&cluster.to_be_bytes());
    bytes[20..24].copy_from_slice(&number.to_be_bytes());
    bytes[24..28].copy_from_slice(&entry[0x1C..0x20]);
    bytes
}

/// The same for a superblock, by its first cluster.
pub(crate) fn superblock_description(first: u16) -> [u8; 0x40] {
    let mut bytes = [0; 0x40];
    bytes[16..20].copy_from_slice(&u32::from(first).to_be_bytes());
    bytes
}

struct Pages {
    file: File,
    spare: bool,
}

/// The two copies of an integrity code.
type Codes = [[u8; 20]; 2];

impl Pages {
    /// The data of a cluster, and its integrity codes if the image has them.
    fn cluster(&mut self, cluster: u16) -> Result<(Vec<u8>, Option<Codes>)> {
        let page = PAGE + if self.spare { SPARE } else { 0 };
        let mut raw = vec![0; page * PAGES];
        self.file
            .seek(SeekFrom::Start(u64::from(cluster) * raw.len() as u64))?;
        self.file.read_exact(&mut raw)?;
        if !self.spare {
            return Ok((raw, None));
        }
        let mut data = Vec::with_capacity(CLUSTER);
        for page in raw.chunks_exact(page) {
            data.extend(&page[..PAGE]);
        }
        let spare = |index: usize| &raw[index * page + PAGE..][..SPARE];
        let (seventh, eighth) = (spare(6), spare(7));
        let mut codes = [[0; 20]; 2];
        codes[0].copy_from_slice(&seventh[1..0x15]);
        codes[1][..12].copy_from_slice(&seventh[0x15..0x21]);
        codes[1][12..].copy_from_slice(&eighth[1..9]);
        Ok((data, Some(codes)))
    }

    /// The superblock at `first`, unless its code does not match.
    fn superblock(&mut self, first: u16, keys: &Keys) -> Result<Option<Vec<u8>>> {
        let mut data = Vec::with_capacity(CLUSTER * usize::from(SUPERBLOCK));
        let mut codes = None;
        for cluster in first..first + SUPERBLOCK {
            let (bytes, own) = self.cluster(cluster)?;
            data.extend(bytes);
            codes = own;
        }
        let good = codes.is_none_or(|codes| {
            codes.contains(&hmac(
                &keys.integrity,
                &[&superblock_description(first), &data],
            ))
        });
        Ok(good.then_some(data))
    }
}

/// A file or a directory in the image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Item {
    number: u16,
    pub directory: bool,
    pub size: u32,
    pub owner: u32,
    pub group: u16,
    /// Bit 0 is read and bit 1 write, for the owner, the group and others.
    pub access: [u8; 3],
    pub flags: u8,
}

/// An installed title in the image.
pub enum Title {
    Whole(Box<Wad>),
    /// Something it needs isn't there.
    Incomplete,
    /// Something it needs can't be read as it was written, and what.
    Damaged(String),
}

pub struct Flash {
    pages: Pages,
    keys: Keys,
    superblock: Vec<u8>,
    items: BTreeMap<String, Item>,
    shared: Option<Vec<u8>>,
}

impl Flash {
    /// Opens the image at `path`. `key_file` is for an image without its keys at its end.
    pub fn open(path: &Path, key_file: Option<&Path>) -> Result<Self> {
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        let whole = |page: usize| (CLUSTERS * PAGES * page) as u64;
        let (spared, plain, block) = (whole(PAGE + SPARE), whole(PAGE), KEY_BLOCK as u64);
        let (spare, own_keys) = match size {
            _ if size == spared + block => (true, true),
            _ if size == spared => (true, false),
            _ if size == plain + block => (false, true),
            _ if size == plain => (false, false),
            _ => {
                return Err(fail(format!(
                    "This file has {size} bytes. A console backup has {}, {spared}, {} or {plain}.",
                    spared + block,
                    plain + block,
                )));
            }
        };
        let mut keys = [0; KEY_BLOCK];
        if own_keys {
            file.seek(SeekFrom::Start(size - block))?;
            file.read_exact(&mut keys)?;
        } else {
            let path = key_file.ok_or_else(|| {
                fail("This backup has no keys in it. Give the key file that was saved with it.")
            })?;
            let mut file = File::open(path)?;
            if file.metadata()?.len() != block {
                return Err(fail(format!("A key file has {KEY_BLOCK} bytes.")));
            }
            file.read_exact(&mut keys)?;
        }
        let keys =
            Keys::new(&keys).ok_or_else(|| fail("These are not the keys of a console backup."))?;
        let mut pages = Pages { file, spare };
        let superblock = newest(&mut pages, &keys)?;
        let items = items(&superblock)?;
        Ok(Self {
            pages,
            keys,
            superblock,
            items,
            shared: None,
        })
    }

    /// Every file and directory by its path, but the root.
    pub fn items(&self) -> &BTreeMap<String, Item> {
        &self.items
    }

    /// Reads and checks a file. None when there is none.
    pub fn read(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        let Some(item) = self.items.get(path).filter(|item| !item.directory) else {
            return Ok(None);
        };
        let damaged = || fail(format!("{path} is damaged"));
        let entry: [u8; ENTRY] = entry(&self.superblock, item.number)
            .try_into()
            .expect("a whole entry");
        let size = item.size as usize;
        let chain = chain(&self.superblock, half(&entry, 0x0E), size).ok_or_else(damaged)?;
        let mut contents = Vec::with_capacity(chain.len() * CLUSTER);
        for (index, cluster) in chain.into_iter().enumerate() {
            let (mut data, codes) = self.pages.cluster(cluster)?;
            cbc::Decryptor::<Aes128>::new(&self.keys.encryption.into(), &[0; 16].into())
                .decrypt_padded::<NoPadding>(&mut data)
                .map_err(|_| damaged())?;
            let described = description(&entry, index as u32, item.number.into());
            if codes.is_some_and(|codes| {
                !codes.contains(&hmac(&self.keys.integrity, &[&described, &data]))
            }) {
                return Err(damaged());
            }
            contents.extend(data);
        }
        contents.truncate(size);
        Ok(Some(contents))
    }

    /// The titles with metadata in the image.
    pub fn titles(&self) -> Vec<u64> {
        self.items
            .keys()
            .filter_map(|path| {
                let digits = path
                    .strip_prefix("/title/")?
                    .strip_suffix("/content/title.tmd")?;
                title_number(digits)
            })
            .collect()
    }

    /// Reads and checks an installed title.
    pub fn title(&mut self, title: u64) -> Title {
        match self.whole_title(title) {
            Ok(Some(wad)) => Title::Whole(Box::new(wad)),
            Ok(None) => Title::Incomplete,
            Err(error) => Title::Damaged(error.to_string()),
        }
    }

    fn whole_title(&mut self, title: u64) -> Result<Option<Wad>> {
        let name = format!("{:08x}/{:08x}", title >> 32, title as u32);
        let content = format!("/title/{name}/content");
        let Some(metadata) = self.read(&format!("{content}/title.tmd"))? else {
            return Ok(None);
        };
        let Some(ticket) = self.read(&format!("/ticket/{name}.tik"))? else {
            return Ok(None);
        };
        if metadata.get(0x18C..0x194) != Some(&title.to_be_bytes()[..]) {
            return Err(fail("its metadata is another title's"));
        }
        let records = wad::records(&metadata)?;
        if records.is_empty() {
            return Ok(None);
        }
        if self.shared.is_none() {
            self.shared = Some(self.read(SHARED_MAP)?.unwrap_or_default());
        }
        let mut contents = Vec::new();
        for record in records {
            let own = format!("{content}/{:08x}.app", record.id);
            let map = self.shared.as_deref().unwrap_or_default();
            let path = Some(own.clone())
                .filter(|own| self.items.contains_key(own))
                .or_else(|| shared_content(map, &record.sha1).filter(|_| record.shared));
            let bytes = match path {
                Some(path) => self.read(&path)?,
                None => None,
            };
            let Some(bytes) = bytes else {
                if record.optional {
                    continue;
                }
                return Ok(None);
            };
            if Sha1::digest(&bytes)[..] != record.sha1 {
                return Err(fail(format!("{own} is damaged")));
            }
            contents.push(WadContent {
                id: record.id,
                index: record.index,
                shared: record.shared,
                sha1: record.sha1,
                bytes,
            });
        }
        let banner = self
            .read(&format!("/meta/{name}/title.met"))?
            .unwrap_or_default();
        Wad::from_parts(title, metadata, ticket, contents, banner).map(Some)
    }
}

/// The title of `<hi>/<lo>`.
pub fn title_number(digits: &str) -> Option<u64> {
    let (high, low) = digits.split_once('/')?;
    let half = |digits: &str| {
        (digits.len() == 8 && digits.bytes().all(|digit| digit.is_ascii_hexdigit()))
            .then(|| u32::from_str_radix(digits, 16).ok())
            .flatten()
    };
    Some(u64::from(half(high)?) << 32 | u64::from(half(low)?))
}

fn half(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

fn long(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
}

fn entry(superblock: &[u8], number: u16) -> &[u8] {
    &superblock[ENTRIES + usize::from(number) * ENTRY..][..ENTRY]
}

/// The newest superblock that is whole. Its place among them says nothing.
fn newest(pages: &mut Pages, keys: &Keys) -> Result<Vec<u8>> {
    let mut found = Vec::new();
    for first in (SUPERBLOCKS..=0x7FFF).step_by(SUPERBLOCK.into()) {
        let (data, _) = pages.cluster(first)?;
        if data.starts_with(b"SFFS") {
            found.push((long(&data, 4), first));
        }
    }
    if found.is_empty() {
        return Err(fail("This file is not a console backup."));
    }
    found.sort_by(|a, b| b.cmp(a));
    for (_, first) in found {
        if let Some(superblock) = pages.superblock(first, keys)? {
            return Ok(superblock);
        }
    }
    Err(fail("The keys do not belong to this backup."))
}

/// The files and directories of a superblock.
fn items(superblock: &[u8]) -> Result<BTreeMap<String, Item>> {
    let damaged = || fail("The list of files in this backup is damaged.");
    let root = entry(superblock, 0);
    if root[0x0C] & 3 != 2 {
        return Err(damaged());
    }
    let mut items = BTreeMap::new();
    let mut seen = vec![false; ENTRY_COUNT];
    seen[0] = true;
    let mut open = vec![(String::new(), 1, half(root, 0x0E))];
    while let Some((parent, depth, mut number)) = open.pop() {
        while number != NONE {
            let seen = seen.get_mut(usize::from(number)).ok_or_else(damaged)?;
            if std::mem::replace(seen, true) {
                return Err(damaged());
            }
            let entry = entry(superblock, number);
            let name = entry[..12].split(|&byte| byte == 0).next();
            let name = name
                .filter(|name| {
                    !name.is_empty()
                        && !matches!(*name, b"." | b"..")
                        && name
                            .iter()
                            .all(|byte| byte.is_ascii_graphic() && *byte != b'/')
                })
                .and_then(|name| std::str::from_utf8(name).ok())
                .ok_or_else(damaged)?;
            let path = format!("{parent}/{name}");
            let mode = entry[0x0C];
            let directory = match mode & 3 {
                1 => false,
                2 => true,
                _ => return Err(damaged()),
            };
            if depth > DEPTH || path.len() > PATH {
                return Err(damaged());
            }
            if directory {
                open.push((path.clone(), depth + 1, half(entry, 0x0E)));
            }
            let item = Item {
                number,
                directory,
                size: long(entry, 0x12),
                owner: long(entry, 0x16),
                group: half(entry, 0x1A),
                access: [mode >> 6, mode >> 4 & 3, mode >> 2 & 3],
                flags: entry[0x0D],
            };
            if items.insert(path, item).is_some() {
                return Err(damaged());
            }
            number = half(entry, 0x10);
        }
    }
    Ok(items)
}

/// The clusters of a file with `size` bytes that starts at `first`. None when they are damaged.
fn chain(superblock: &[u8], first: u16, size: usize) -> Option<Vec<u16>> {
    let count = size.div_ceil(CLUSTER);
    if count > DATA.len() {
        return None;
    }
    if count == 0 {
        return Some(Vec::new());
    }
    let mut chain = Vec::with_capacity(count);
    let mut cluster = first;
    // One that goes on for longer than there are clusters is a loop.
    while cluster != LAST {
        if !DATA.contains(&cluster) || chain.len() == DATA.len() {
            return None;
        }
        chain.push(cluster);
        cluster = half(superblock, TABLE + usize::from(cluster) * 2);
    }
    if chain.len() < count {
        return None;
    }
    chain.truncate(count);
    Some(chain)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FAKE_KEYS, FakeFlash};

    #[test]
    fn the_integrity_code_is_hmac_sha1() {
        // RFC 2202, test case 1.
        let expected = [
            0xb6, 0x17, 0x31, 0x86, 0x55, 0x05, 0x72, 0x64, 0xe2, 0x8b, 0xc0, 0xb6, 0xfb, 0x37,
            0x8c, 0x8e, 0xf1, 0x46, 0xbe, 0x00,
        ];
        assert_eq!(hmac(&[0x0b; 20], &[b"Hi ", b"There"]), expected);
    }

    #[test]
    fn a_backup_gives_the_files_of_its_newest_whole_superblock() {
        let folder = std::env::temp_dir().join(format!("alchemii-flash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("nand.bin");
        let long = vec![0x5A; CLUSTER * 2 + 3];
        for spare in [true, false] {
            let mut image = FakeFlash::create(&path, spare).unwrap();
            image
                .superblock(9, 4, &[("/a/file", b"older"), ("/a/none", b"")])
                .unwrap();
            image
                .superblock(3, 5, &[("/a/file", b"newer"), ("/b/c/long", &long)])
                .unwrap();
            let error = Flash::open(&path, None).err().unwrap().to_string();
            assert!(error.contains("key file"), "{error}");
            let keys = folder.join("keys.bin");
            std::fs::write(&keys, FAKE_KEYS).unwrap();
            let mut flash = Flash::open(&path, Some(&keys)).unwrap();
            assert_eq!(flash.read("/a/file").unwrap().unwrap(), b"newer");
            assert!(flash.read("/b/c/long").unwrap().unwrap() == long);
            assert_eq!(flash.read("/a").unwrap(), None);
            assert!(flash.items()["/b/c"].directory);
            assert_eq!(flash.items()["/a/file"].access, [3, 3, 1]);
            if !spare {
                continue;
            }
            // A changed file is damaged. A changed superblock gives way to the one before it.
            image.damage_file("/a/file").unwrap();
            let mut flash = Flash::open(&path, Some(&keys)).unwrap();
            let error = flash.read("/a/file").unwrap_err().to_string();
            assert_eq!(error, "/a/file is damaged");
            image.damage_superblock(3).unwrap();
            let mut flash = Flash::open(&path, Some(&keys)).unwrap();
            assert_eq!(flash.read("/a/file").unwrap().unwrap(), b"older");
            assert_eq!(flash.read("/a/none").unwrap().unwrap(), b"");
        }
        std::fs::write(&path, b"short").unwrap();
        let error = Flash::open(&path, None).err().unwrap().to_string();
        assert!(error.contains("5 bytes") && error.contains("553649152"));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn loops_and_wild_numbers_are_damage() {
        let mut superblock = vec![0; CLUSTER * usize::from(SUPERBLOCK)];
        let link = |superblock: &mut Vec<u8>, from: u16, to: u16| {
            superblock[TABLE + usize::from(from) * 2..][..2].copy_from_slice(&to.to_be_bytes());
        };
        link(&mut superblock, 0x40, 0x41);
        link(&mut superblock, 0x41, LAST);
        let two = CLUSTER + 1;
        assert_eq!(chain(&superblock, 0x40, two), Some(vec![0x40, 0x41]));
        assert_eq!(chain(&superblock, 0x40, 2 * CLUSTER + 1), None);
        assert_eq!(chain(&superblock, 0x7F00, 1), None);
        link(&mut superblock, 0x41, 0x40);
        assert_eq!(chain(&superblock, 0x40, two), None);

        assert!(items(&superblock).is_err());
        superblock[ENTRIES + 0x0C] = 2;
        superblock[ENTRIES + 0x0E..][..2].copy_from_slice(&1u16.to_be_bytes());
        let first = ENTRIES + ENTRY;
        superblock[first] = b'a';
        superblock[first + 0x0C] = 1;
        superblock[first + 0x10..][..2].copy_from_slice(&NONE.to_be_bytes());
        assert_eq!(items(&superblock).unwrap().len(), 1);
        for wrong in [1u16, 6143] {
            superblock[first + 0x10..][..2].copy_from_slice(&wrong.to_be_bytes());
            assert!(items(&superblock).is_err());
        }
    }
}
