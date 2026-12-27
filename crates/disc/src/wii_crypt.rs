//! Decrypted reads of the game partition in a plain encrypted Wii ISO.
//!
//! nod decrypts whole 2 MiB sector groups and keeps up to 64 of them (128 MiB)
//! in an LRU for the life of the reader. In the browser that cache grows the
//! single linear memory, which never shrinks. Plain ISOs need no group
//! structure: each 0x8000-byte sector holds a 0x400-byte hash block and 0x7c00
//! bytes of AES-128-CBC data whose IV is stored in the hash block. This reader
//! decrypts only the sectors a read touches and keeps a few of them.

use crate::{ByteSource, Result, fail};
use aes::{
    Aes128,
    cipher::{BlockModeDecrypt, KeyIvInit, block_padding::NoPadding},
};
use std::{
    io::{self, Read, Seek, SeekFrom},
    sync::{Arc, Mutex},
};

const SECTOR: u64 = 0x8000;
const HASHES: usize = 0x400;
const DATA: u64 = SECTOR - HASHES as u64;
/// Decrypted sectors kept for small reads that revisit a sector (8 x 31 KiB).
const CACHED: usize = 8;
/// The largest run of raw sectors read from the source at once (1 MiB).
const RUN: u64 = 32;

pub(crate) struct WiiCrypt {
    source: Arc<Mutex<Box<dyn ByteSource>>>,
    /// Disc offset of the first data sector.
    base: u64,
    /// Decrypted partition data length.
    len: u64,
    key: [u8; 16],
    pos: u64,
    /// Most recently used first.
    cache: Vec<(u64, Box<[u8]>)>,
    raw: Vec<u8>,
}

impl WiiCrypt {
    pub(crate) fn new(
        source: Arc<Mutex<Box<dyn ByteSource>>>,
        base: u64,
        len: u64,
        key: [u8; 16],
    ) -> Self {
        Self {
            source,
            base,
            len,
            key,
            pos: 0,
            cache: Vec::with_capacity(CACHED),
            raw: Vec::new(),
        }
    }

    fn decrypt(key: &[u8; 16], sector: &mut [u8]) -> Result<()> {
        let (hashes, data) = sector.split_at_mut(HASHES);
        let iv: [u8; 16] = hashes[0x3d0..0x3e0].try_into().expect("fixed-width slice");
        cbc::Decryptor::<Aes128>::new(key.into(), &iv.into())
            .decrypt_padded::<NoPadding>(data)
            .map_err(|_| fail("invalid Wii sector size"))?;
        Ok(())
    }

    /// Copy decrypted bytes starting at `self.pos` into `output`; returns the count.
    fn fill(&mut self, output: &mut [u8]) -> Result<usize> {
        let first = self.pos / DATA;
        let within = (self.pos % DATA) as usize;
        if let Some(index) = self.cache.iter().position(|(sector, _)| *sector == first) {
            let entry = self.cache.remove(index);
            let count = output.len().min(DATA as usize - within);
            output[..count].copy_from_slice(&entry.1[within..within + count]);
            self.cache.insert(0, entry);
            return Ok(count);
        }
        let wanted = (within + output.len()).div_ceil(DATA as usize) as u64;
        let sectors = wanted.min(RUN);
        let raw_len = (sectors * SECTOR) as usize;
        let mut raw = std::mem::take(&mut self.raw);
        raw.resize(raw_len, 0);
        let read = self
            .source
            .lock()
            .map_err(|_| io::Error::other("disc source is unavailable"))?
            .read_exact_at(self.base + first * SECTOR, &mut raw);
        let result = read.and_then(|()| {
            let mut copied = 0;
            for (index, sector) in raw
                .as_chunks_mut::<{ SECTOR as usize }>()
                .0
                .iter_mut()
                .enumerate()
            {
                Self::decrypt(&self.key, sector)?;
                let data = &sector[HASHES..];
                let start = if index == 0 { within } else { 0 };
                let count = (output.len() - copied).min(data.len() - start);
                output[copied..copied + count].copy_from_slice(&data[start..start + count]);
                copied += count;
                // Keep a sector the read did not finish, for the next small read.
                if start + count < data.len() {
                    self.cache.truncate(CACHED - 1);
                    self.cache.insert(0, (first + index as u64, data.into()));
                }
            }
            Ok(copied)
        });
        self.raw = raw;
        result
    }
}

impl Read for WiiCrypt {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let available = self.len.saturating_sub(self.pos);
        let count = output.len().min(available.try_into().unwrap_or(usize::MAX));
        if count == 0 {
            return Ok(0);
        }
        let count = self.fill(&mut output[..count])?;
        self.pos += count as u64;
        Ok(count)
    }
}

impl Seek for WiiCrypt {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let target = match position {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
        };
        self.pos = target.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "seek before partition start")
        })?;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockModeEncrypt;
    use nod::read::{DiscOptions, DiscReader, PartitionOptions};

    const KEY: [u8; 16] = *b"alchemii-sectors";

    /// Encrypt `plain` (a multiple of 0x7c00 bytes) into raw sectors after `base` bytes of padding.
    fn image(plain: &[u8], base: usize) -> Vec<u8> {
        let mut raw = vec![0xa5; base];
        for (index, data) in plain.chunks(DATA as usize).enumerate() {
            let mut sector = vec![index as u8; SECTOR as usize];
            let iv = [index as u8 ^ 0x5a; 16];
            sector[0x3d0..0x3e0].copy_from_slice(&iv);
            sector[HASHES..].copy_from_slice(data);
            cbc::Encryptor::<Aes128>::new(&KEY.into(), &iv.into())
                .encrypt_padded::<NoPadding>(&mut sector[HASHES..], DATA as usize)
                .unwrap();
            raw.extend(sector);
        }
        raw
    }

    fn reader(raw: Vec<u8>, base: u64, len: u64) -> WiiCrypt {
        let source: Box<dyn ByteSource> = Box::new(raw);
        WiiCrypt::new(Arc::new(Mutex::new(source)), base, len, KEY)
    }

    #[test]
    fn reads_match_plaintext_across_sectors_runs_and_cache() {
        let sectors = RUN as usize + 5;
        let plain: Vec<u8> = (0..sectors * DATA as usize)
            .map(|index| (index * 7 + index / 251) as u8)
            .collect();
        let base = 0x1_8000;
        let mut crypt = reader(image(&plain, base), base as u64, plain.len() as u64);
        let data = DATA as usize;
        let cases = [
            (0, 0x20),
            (0x10, 0x440),
            (data - 3, 7),
            (data - 3, 7), // cached sector
            (data * 2 + 5, data * 3),
            (0, plain.len()),
            (data * 4 - 1, 1),
            (plain.len() - 9, 9),
            (data + 100, 50),
            (data + 200, data - 200),
        ];
        for (offset, size) in cases {
            let mut output = vec![0; size];
            crypt.seek(SeekFrom::Start(offset as u64)).unwrap();
            crypt.read_exact(&mut output).unwrap();
            assert!(
                output == plain[offset..offset + size],
                "{offset:#x}+{size:#x}"
            );
        }
        crypt.seek(SeekFrom::End(-4)).unwrap();
        let mut tail = [0; 8];
        assert_eq!(crypt.read(&mut tail).unwrap(), 4);
        assert_eq!(crypt.read(&mut tail).unwrap(), 0);
        assert!(crypt.cache.len() <= CACHED);
    }

    /// Set ALCHEMII_WII_ISO to a plain encrypted Wii ISO to compare against nod.
    #[test]
    fn matches_nod_on_a_real_iso_when_given_one() {
        let Some(path) = std::env::var_os("ALCHEMII_WII_ISO") else {
            return;
        };
        let file: Box<dyn ByteSource> = Box::new(std::fs::File::open(&path).unwrap());
        let source = Arc::new(Mutex::new(file));
        let nod = DiscReader::new_stream(
            Box::new(crate::NodSource(source.clone())),
            &DiscOptions::default(),
        )
        .unwrap();
        let game = nod
            .partitions()
            .iter()
            .find(|part| part.kind == nod::common::PartitionKind::Data)
            .unwrap()
            .clone();
        let len = u64::from(game.data_end_sector - game.data_start_sector) * DATA;
        let mut theirs = nod
            .open_partition(game.index, &PartitionOptions::default())
            .unwrap();
        let mut ours = WiiCrypt::new(
            source,
            u64::from(game.data_start_sector) * SECTOR,
            len,
            game.key,
        );
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut a = vec![0; 0x40_0000];
        let mut b = vec![0; 0x40_0000];
        for _ in 0..400 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let size = 1 + (state >> 40) as usize % (if state & 3 == 0 { a.len() } else { 0x2000 });
            let offset = (state >> 3) % (len - size as u64);
            for (reader, output) in [
                (&mut theirs as &mut dyn crate::ReadSeek, &mut a),
                (&mut ours, &mut b),
            ] {
                reader.seek(SeekFrom::Start(offset)).unwrap();
                reader.read_exact(&mut output[..size]).unwrap();
            }
            assert!(a[..size] == b[..size], "{offset:#x}+{size:#x}");
        }
    }
}
