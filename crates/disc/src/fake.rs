//! Packages and discs made for tests: nothing in them comes from a real one.

use crate::flash;
use aes::{
    Aes128,
    cipher::{BlockModeEncrypt, KeyIvInit, block_padding::NoPadding},
};
use nod::disc::wii::Ticket;
use sha1::{Digest, Sha1};
use zerocopy::FromBytes;

use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

const SECTOR: usize = 0x8000;

/// A content of a package.
pub struct FakeContent<'a> {
    pub id: u32,
    pub shared: bool,
    pub bytes: &'a [u8],
}

fn put(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
}

fn append(bytes: &mut Vec<u8>, data: &[u8]) {
    bytes.extend(data);
    bytes.resize(bytes.len().next_multiple_of(0x40), 0);
}

fn ticket(title: u64) -> Vec<u8> {
    let mut ticket = vec![0; 0x2a4];
    ticket[0x140..0x15a].copy_from_slice(b"Root-CA00000001-XS00000003");
    ticket[0x1dc..0x1e4].copy_from_slice(&title.to_be_bytes());
    ticket
}

/// An installable package (spec 03e section 1). Its title key is an arbitrary encrypted one.
pub fn package(title: u64, version: u16, contents: &[FakeContent<'_>], footer: &[u8]) -> Vec<u8> {
    let ticket = ticket(title);
    let key: [u8; 16] = Ticket::read_from_bytes(&ticket)
        .expect("a whole ticket")
        .decrypt_title_key()
        .expect("the first common key");
    let mut metadata = vec![0; 0x1e4];
    put(&mut metadata, 0x188, 58);
    metadata[0x18c..0x194].copy_from_slice(&title.to_be_bytes());
    metadata[0x1dc..0x1de].copy_from_slice(&version.to_be_bytes());
    metadata[0x1de..0x1e0].copy_from_slice(&(contents.len() as u16).to_be_bytes());
    // The last content starts the title.
    let boot = contents.len().saturating_sub(1) as u16;
    metadata[0x1e0..0x1e2].copy_from_slice(&boot.to_be_bytes());
    let mut data = Vec::new();
    for (index, content) in contents.iter().enumerate() {
        let index = index as u16;
        metadata.extend(content.id.to_be_bytes());
        metadata.extend(index.to_be_bytes());
        metadata.extend(if content.shared { 0x8001u16 } else { 1 }.to_be_bytes());
        metadata.extend((content.bytes.len() as u64).to_be_bytes());
        metadata.extend(Sha1::digest(content.bytes));
        let mut block = content.bytes.to_vec();
        block.resize(block.len().next_multiple_of(16), 0);
        let length = block.len();
        let mut iv = [0; 16];
        iv[..2].copy_from_slice(&index.to_be_bytes());
        cbc::Encryptor::<Aes128>::new(&key.into(), &iv.into())
            .encrypt_padded::<NoPadding>(&mut block, length)
            .expect("whole cipher blocks");
        append(&mut data, &block);
    }
    let mut wad = vec![0; 0x40];
    put(&mut wad, 0, 0x20);
    wad[4..6].copy_from_slice(b"Is");
    for (field, section) in [
        (0x10, &ticket[..]),
        (0x14, &metadata),
        (0x18, &data),
        (0x1c, footer),
    ] {
        put(&mut wad, field, section.len() as u32);
        append(&mut wad, section);
    }
    wad
}

/// A Wii disc without encryption. `packages` are the files in `_sys` of its update partition;
/// None makes a disc without one.
pub fn disc(packages: Option<&[(&str, Vec<u8>)]>) -> Vec<u8> {
    let mut disc = vec![0; 0x50000];
    header(&mut disc);
    let Some(packages) = packages else {
        return disc;
    };
    // One group with one partition of type 1.
    let start = disc.len();
    put(&mut disc, 0x40000, 1);
    put(&mut disc, 0x40004, 0x40020 / 4);
    put(&mut disc, 0x40020, start as u32 / 4);
    put(&mut disc, 0x40024, 1);
    let data = partition(packages);
    disc.extend(ticket(0));
    disc.resize(start + SECTOR, 0);
    put(&mut disc, start + 0x2b8, SECTOR as u32 / 4);
    put(&mut disc, start + 0x2bc, data.len() as u32 / 4);
    disc.extend(data);
    disc
}

fn header(bytes: &mut [u8]) {
    bytes[..6].copy_from_slice(b"RFAKE0");
    put(bytes, 0x18, 0x5d1c_9ea3);
    // Neither hashes nor encryption.
    bytes[0x60..0x62].fill(1);
}

fn partition(packages: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut names = b"_sys\0".to_vec();
    let count = packages.len() as u32 + 2;
    let mut table = vec![0; count as usize * 12];
    put(&mut table, 0, 0x0100_0000);
    put(&mut table, 8, count);
    put(&mut table, 12, 0x0100_0000);
    put(&mut table, 20, count);
    let mut files = Vec::new();
    const FILES: usize = 0x10000;
    for (index, (name, bytes)) in packages.iter().enumerate() {
        let entry = 24 + index * 12;
        put(&mut table, entry, names.len() as u32);
        put(&mut table, entry + 4, ((FILES + files.len()) / 4) as u32);
        put(&mut table, entry + 8, bytes.len() as u32);
        names.extend(name.bytes().chain([0]));
        append(&mut files, bytes);
    }
    table.extend(names);
    table.resize(table.len().next_multiple_of(4), 0);
    const TABLE: usize = 0x4000;
    assert!(TABLE + table.len() <= FILES, "too many packages");
    let mut data = vec![0; TABLE];
    header(&mut data);
    put(&mut data, 0x420, 0x3000 / 4);
    put(&mut data, 0x424, TABLE as u32 / 4);
    put(&mut data, 0x428, table.len() as u32 / 4);
    put(&mut data, 0x42c, table.len() as u32 / 4);
    data.extend(table);
    data.resize(FILES, 0);
    data.extend(files);
    data.resize(data.len().next_multiple_of(SECTOR), 0);
    data
}

/// The keys of [`FakeFlash`], as a key file has them.
pub const FAKE_KEYS: [u8; flash::KEY_BLOCK] = {
    let mut block = [0; flash::KEY_BLOCK];
    let text = b"BackupMii v1, ConsoleID: 0badcafe";
    let mut at = 0;
    while at < text.len() {
        block[at] = text[at];
        at += 1;
    }
    block[0x124] = 0x0b;
    block[0x125] = 0xad;
    block[0x126] = 0xca;
    block[0x127] = 0xfe;
    let mut at = 0;
    while at < 20 {
        block[0x144 + at] = 0xa0 + at as u8;
        at += 1;
    }
    let mut at = 0;
    while at < 16 {
        block[0x158 + at] = 0xc0 + at as u8;
        at += 1;
    }
    block
};

/// A console backup (spec 03h section 2) without keys at its end, mostly holes on the disk.
pub struct FakeFlash {
    file: File,
    spare: bool,
    next: u16,
    /// The first cluster of each file of the last superblock.
    files: BTreeMap<String, u16>,
}

impl FakeFlash {
    pub fn create(path: &Path, spare: bool) -> io::Result<Self> {
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        let image = Self {
            file,
            spare,
            next: 0x40,
            files: BTreeMap::new(),
        };
        image
            .file
            .set_len(flash::CLUSTERS as u64 * image.cluster_size())?;
        Ok(image)
    }

    fn cluster_size(&self) -> u64 {
        (8 * (flash::PAGE + if self.spare { flash::SPARE } else { 0 })) as u64
    }

    fn write(&mut self, cluster: u16, data: &[u8], code: Option<[u8; 20]>) -> io::Result<()> {
        let at = u64::from(cluster) * self.cluster_size();
        self.file.seek(SeekFrom::Start(at))?;
        for (index, page) in data.chunks(flash::PAGE).enumerate() {
            self.file.write_all(page)?;
            if !self.spare {
                continue;
            }
            let mut spare = [0; flash::SPARE];
            spare[0] = 0xff;
            match (index, code) {
                (6, Some(code)) => {
                    spare[1..0x15].copy_from_slice(&code);
                    spare[0x15..0x21].copy_from_slice(&code[..12]);
                }
                (7, Some(code)) => spare[1..9].copy_from_slice(&code[12..]),
                _ => {}
            }
            self.file.write_all(&spare)?;
        }
        Ok(())
    }

    /// Writes the superblock number `slot` with `files` and their directories. Between the
    /// clusters of the files is one in a bad block.
    pub fn superblock(
        &mut self,
        slot: u16,
        generation: u32,
        files: &[(&str, &[u8])],
    ) -> io::Result<()> {
        let integrity: [u8; 20] = FAKE_KEYS[0x144..0x158].try_into().expect("20 bytes");
        let key: [u8; 16] = FAKE_KEYS[0x158..0x168].try_into().expect("16 bytes");
        let mut block = vec![0; flash::CLUSTER * usize::from(flash::SUPERBLOCK)];
        block[..4].copy_from_slice(b"SFFS");
        put(&mut block, 4, generation);
        let link = |block: &mut Vec<u8>, from: u16, to: u16| {
            let at = flash::TABLE + usize::from(from) * 2;
            block[at..at + 2].copy_from_slice(&to.to_be_bytes());
        };
        // Every path with its contents; a directory has none.
        let mut all: BTreeMap<String, Option<&[u8]>> = BTreeMap::from([(String::new(), None)]);
        for (path, contents) in files {
            for (at, _) in path.match_indices('/') {
                all.insert(path[..at].to_owned(), None);
            }
            all.insert((*path).to_owned(), Some(contents));
        }
        let numbers: BTreeMap<String, u16> = all.keys().cloned().zip(0..).collect();
        self.files.clear();
        let mut last_child = BTreeMap::new();
        for (path, contents) in all {
            let number = numbers[&path];
            let mut entry = [0; flash::ENTRY];
            let (parent, name) = path.rsplit_once('/').unwrap_or(("", "/"));
            entry[..name.len()].copy_from_slice(name.as_bytes());
            entry[0x0c] = if contents.is_some() { 0xf5 } else { 0xf6 };
            entry[0x0e..0x12].fill(0xff);
            entry[0x16..0x1a].copy_from_slice(&0x1000u32.to_be_bytes());
            entry[0x1a..0x1c].copy_from_slice(b"01");
            entry[0x1c..].copy_from_slice(&(u32::from(number) ^ 0x55).to_be_bytes());
            if let Some(contents) = contents {
                entry[0x12..0x16].copy_from_slice(&(contents.len() as u32).to_be_bytes());
                let mut before = None;
                for (index, part) in contents.chunks(flash::CLUSTER).enumerate() {
                    let cluster = self.next;
                    link(&mut block, cluster + 1, 0xfffd);
                    self.next += 2;
                    match before {
                        Some(before) => link(&mut block, before, cluster),
                        None => {
                            entry[0x0e..0x10].copy_from_slice(&cluster.to_be_bytes());
                            self.files.insert(path.clone(), cluster);
                        }
                    }
                    link(&mut block, cluster, flash::LAST);
                    before = Some(cluster);
                    let mut data = part.to_vec();
                    data.resize(flash::CLUSTER, 0);
                    let about = flash::description(&entry, index as u32, number.into());
                    let code = flash::hmac(&integrity, &[&about, &data]);
                    cbc::Encryptor::<Aes128>::new(&key.into(), &[0; 16].into())
                        .encrypt_padded::<NoPadding>(&mut data, flash::CLUSTER)
                        .expect("whole cipher blocks");
                    self.write(cluster, &data, Some(code))?;
                }
            }
            let at = flash::ENTRIES + usize::from(number) * flash::ENTRY;
            block[at..at + flash::ENTRY].copy_from_slice(&entry);
            if number != 0 {
                // The first child is in its directory's entry, another in its neighbour's.
                let parent = numbers[parent];
                let (from, field) = match last_child.insert(parent, number) {
                    Some(neighbour) => (neighbour, 0x10),
                    None => (parent, 0x0e),
                };
                let at = flash::ENTRIES + usize::from(from) * flash::ENTRY + field;
                block[at..at + 2].copy_from_slice(&number.to_be_bytes());
            }
        }
        let first = flash::SUPERBLOCKS + slot * flash::SUPERBLOCK;
        let code = flash::hmac(&integrity, &[&flash::superblock_description(first), &block]);
        for (index, data) in block.chunks(flash::CLUSTER).enumerate() {
            let last = index + 1 == usize::from(flash::SUPERBLOCK);
            self.write(first + index as u16, data, last.then_some(code))?;
        }
        Ok(())
    }

    fn flip(&mut self, cluster: u16, at: u64) -> io::Result<()> {
        let at = SeekFrom::Start(u64::from(cluster) * self.cluster_size() + at);
        let mut byte = [0];
        self.file.seek(at)?;
        self.file.read_exact(&mut byte)?;
        self.file.seek(at)?;
        self.file.write_all(&[byte[0] ^ 1])
    }

    /// Changes one byte of a file of the last superblock.
    pub fn damage_file(&mut self, path: &str) -> io::Result<()> {
        let cluster = self.files.get(path).copied();
        self.flip(cluster.ok_or(io::ErrorKind::NotFound)?, 0)
    }

    pub fn damage_superblock(&mut self, slot: u16) -> io::Result<()> {
        self.flip(flash::SUPERBLOCKS + slot * flash::SUPERBLOCK, 0x700)
    }
}
