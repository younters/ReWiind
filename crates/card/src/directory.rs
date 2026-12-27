//! Directory and allocation inspection and editing (spec 02b sections 2 and 5).

use super::{SECTOR_SIZE, checksum_pair, identifier_of, write_checksum_pair};
use std::collections::BTreeSet;

const RECORD_SIZE: usize = 64;
const RECORDS: usize = 127;
const USABLE_START: usize = 5;

fn word(bytes: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([bytes[offset], bytes[offset + 1]])
}

fn newest<T>(a: Option<(u16, T)>, b: Option<(u16, T)>) -> Option<T> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if (b.0.wrapping_sub(a.0) as i16) > 0 {
            b.1
        } else {
            a.1
        }),
        (Some((_, value)), None) | (None, Some((_, value))) => Some(value),
        _ => None,
    }
}

fn allocation(image: &[u8]) -> Option<&[u8]> {
    identifier_of(image)?;
    let usable = image.len() / SECTOR_SIZE - USABLE_START;
    let read = |block: usize| {
        let table = &image[block * SECTOR_SIZE..(block + 1) * SECTOR_SIZE];
        let (sum, inv) = checksum_pair(&table[4..]);
        let free = word(table, 6);
        let links = &table[10..10 + usable * 2];
        let unused = links
            .as_chunks::<2>()
            .0
            .iter()
            .filter(|link| **link == [0, 0])
            .count();
        ((sum, inv) == (word(table, 0), word(table, 2)) && usize::from(free) == unused)
            .then_some((word(table, 4), table))
    };
    newest(read(3), read(4))
}

/// Free blocks from the newest readable allocation table.
pub fn free_blocks(image: &[u8]) -> Option<u16> {
    Some(word(allocation(image)?, 6))
}

pub struct DirectoryEntry<'a> {
    slot: usize,
    header: &'a [u8; RECORD_SIZE],
    image: &'a [u8],
    blocks: Vec<usize>,
}

impl DirectoryEntry<'_> {
    /// The complete directory record carried with an individual save backup.
    pub fn header(&self) -> &[u8; RECORD_SIZE] {
        self.header
    }

    /// The four-byte game code and its two-byte maker code.
    pub fn code(&self) -> [u8; 6] {
        std::array::from_fn(|i| self.header[i])
    }

    pub fn file_name(&self) -> [u8; 32] {
        std::array::from_fn(|i| self.header[8 + i])
    }

    pub fn size(&self) -> usize {
        self.blocks.len() * SECTOR_SIZE
    }

    /// Read consecutive logical bytes, including across nonconsecutive physical blocks.
    pub fn read(&self, offset: usize, length: usize) -> Option<Vec<u8>> {
        let end = offset.checked_add(length)?;
        if end > self.size() {
            return None;
        }
        let mut out = Vec::with_capacity(length);
        let mut at = offset;
        while at < end {
            let block = self.blocks[at / SECTOR_SIZE] * SECTOR_SIZE;
            let inside = at % SECTOR_SIZE;
            let count = (end - at).min(SECTOR_SIZE - inside);
            out.extend_from_slice(&self.image[block + inside..block + inside + count]);
            at += count;
        }
        Some(out)
    }
}

fn directory_table(image: &[u8]) -> Option<&[u8]> {
    let read = |block: usize| {
        let bytes = &image[block * SECTOR_SIZE..(block + 1) * SECTOR_SIZE];
        let check = (word(bytes, 0x1ffc), word(bytes, 0x1ffe));
        (check == checksum_pair(&bytes[..0x1ffc])).then_some((word(bytes, 0x1ffa), bytes))
    };
    newest(read(1), read(2))
}

/// Entries of the newest readable directory. Reject inconsistent chains and never alter the
/// card. Directory and allocation copies have independent update counters.
pub fn directory(image: &[u8]) -> Option<Vec<DirectoryEntry<'_>>> {
    let table = allocation(image)?;
    let limit = image.len() / SECTOR_SIZE;
    let directory = directory_table(image)?;
    let mut claimed = vec![false; limit];
    let mut entries = Vec::new();
    let mut identities = BTreeSet::new();
    for (slot, header) in directory[..RECORDS * RECORD_SIZE]
        .as_chunks::<RECORD_SIZE>()
        .0
        .iter()
        .enumerate()
    {
        if header[..4] == [0xff; 4] {
            continue;
        }
        let count = usize::from(word(header, 0x38));
        if count == 0 || count > limit - USABLE_START {
            return None;
        }
        let mut block = usize::from(word(header, 0x36));
        let mut blocks = Vec::with_capacity(count);
        for _ in 0..count {
            if !(USABLE_START..limit).contains(&block) || claimed[block] {
                return None;
            }
            claimed[block] = true;
            blocks.push(block);
            block = usize::from(word(table, 10 + (block - USABLE_START) * 2));
        }
        if block != usize::from(u16::MAX) {
            return None;
        }
        let entry = DirectoryEntry {
            slot,
            header,
            image,
            blocks,
        };
        if !identities.insert((entry.code(), entry.file_name())) {
            return None;
        }
        entries.push(entry);
    }
    Some(entries)
}

/// Make a replacement image for one entry. Other saves' records and payload blocks
/// are copied verbatim. The caller publishes the returned image as one file.
pub fn edit_save(
    image: &[u8],
    code: [u8; 6],
    file_name: [u8; 32],
    replacement: Option<(&[u8; RECORD_SIZE], &[u8])>,
) -> Result<Vec<u8>, &'static str> {
    let damaged = "The memory card directory could not be read.";
    let entries = directory(image).ok_or(damaged)?;
    let current = entries
        .iter()
        .find(|entry| entry.code() == code && entry.file_name() == file_name);
    let mut dir = directory_table(image).ok_or(damaged)?.to_vec();
    let mut table = allocation(image).ok_or(damaged)?.to_vec();
    let limit = image.len() / SECTOR_SIZE;
    let link_offset = |block| 10 + 2 * (block - USABLE_START);
    let mut result = image.to_vec();
    let old_blocks = current.map_or(&[][..], |entry| entry.blocks.as_slice());
    for &block in old_blocks {
        put_word(&mut table, link_offset(block), 0);
    }

    if let Some((header, data)) = replacement {
        let count = usize::from(word(header, 0x38));
        if header[..6] != code
            || header[8..40] != file_name
            || header[..4] == [0xff; 4]
            || count == 0
            || data.len() != count * SECTOR_SIZE
        {
            return Err("The backup does not contain a valid copy of this save.");
        }
        let slot = current
            .map(|entry| entry.slot)
            .or_else(|| {
                dir[..RECORDS * RECORD_SIZE]
                    .as_chunks::<RECORD_SIZE>()
                    .0
                    .iter()
                    .position(|header| header[..4] == [0xff; 4])
            })
            .ok_or("The memory card directory is full.")?;
        let blocks: Vec<_> = old_blocks
            .iter()
            .copied()
            .chain((USABLE_START..limit).filter(|block| {
                !old_blocks.contains(block) && word(&table, link_offset(*block)) == 0
            }))
            .take(count)
            .collect();
        if blocks.len() != count {
            return Err("There are not enough free blocks on the memory card.");
        }
        let start = slot * RECORD_SIZE;
        dir[start..start + RECORD_SIZE].copy_from_slice(header);
        put_word(&mut dir, start + 0x36, blocks[0] as u16);
        for (i, &block) in blocks.iter().enumerate() {
            let next = blocks.get(i + 1).map_or(u16::MAX, |&block| block as u16);
            put_word(&mut table, link_offset(block), next);
            result[block * SECTOR_SIZE..(block + 1) * SECTOR_SIZE]
                .copy_from_slice(&data[i * SECTOR_SIZE..(i + 1) * SECTOR_SIZE]);
        }
        put_word(&mut table, 8, blocks[count - 1] as u16);
    } else if let Some(entry) = current {
        let start = entry.slot * RECORD_SIZE;
        dir[start..start + RECORD_SIZE].fill(0xff);
    } else {
        return Ok(result);
    }
    for &block in old_blocks {
        if word(&table, link_offset(block)) == 0 {
            result[block * SECTOR_SIZE..(block + 1) * SECTOR_SIZE].fill(0xff);
        }
    }

    let free = (USABLE_START..limit)
        .filter(|&block| word(&table, link_offset(block)) == 0)
        .count();
    put_word(&mut table, 6, free as u16);
    let dir_counter = word(&dir, 0x1ffa);
    let table_counter = word(&table, 4);
    for copy in 1..=2 {
        put_word(&mut dir, 0x1ffa, dir_counter.wrapping_add(copy as u16));
        write_checksum_pair(&mut dir, 0x1ffc, 0..0x1ffc);
        result[copy * SECTOR_SIZE..(copy + 1) * SECTOR_SIZE].copy_from_slice(&dir);
        put_word(&mut table, 4, table_counter.wrapping_add(copy as u16));
        write_checksum_pair(&mut table, 0, 4..SECTOR_SIZE);
        result[(copy + 2) * SECTOR_SIZE..(copy + 3) * SECTOR_SIZE].copy_from_slice(&table);
    }
    directory(&result).ok_or(damaged)?;
    Ok(result)
}

fn put_word(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{Slot, flash_identifier, format, write_checksum_pair};

    #[test]
    fn save_data_edits_keep_unrelated_blocks_and_both_directory_copies() {
        let empty = format(&flash_identifier(Slot::A, 4), 4).unwrap();
        let mut first = [0; RECORD_SIZE];
        first[..6].copy_from_slice(b"XYZ001");
        first[8..12].copy_from_slice(b"Save");
        put_word(&mut first, 0x38, 1);
        let first_name: [u8; 32] = first[8..40].try_into().unwrap();
        let mut second = first;
        second[..6].copy_from_slice(b"XYZ002");
        let card = edit_save(
            &empty,
            *b"XYZ001",
            first_name,
            Some((&first, &[7; SECTOR_SIZE])),
        )
        .unwrap();
        let mut card = edit_save(
            &card,
            *b"XYZ002",
            first_name,
            Some((&second, &[9; SECTOR_SIZE])),
        )
        .unwrap();
        let second_before = directory(&card).unwrap().remove(1);
        let second_header = *second_before.header();
        let second_slot = second_before.blocks[0];
        let payload = card[second_slot * SECTOR_SIZE..(second_slot + 1) * SECTOR_SIZE].to_vec();

        put_word(&mut first, 0x38, 59);
        assert!(
            edit_save(
                &card,
                *b"XYZ001",
                first_name,
                Some((&first, &vec![1; 59 * SECTOR_SIZE]))
            )
            .is_err()
        );
        put_word(&mut first, 0x38, 2);
        card = edit_save(
            &card,
            *b"XYZ001",
            first_name,
            Some((&first, &[3; 2 * SECTOR_SIZE])),
        )
        .unwrap();
        for copy in [1, 2] {
            let start = copy * SECTOR_SIZE;
            let block = &card[start..start + SECTOR_SIZE];
            assert_eq!(
                checksum_pair(&block[..0x1ffc]),
                (word(block, 0x1ffc), word(block, 0x1ffe))
            );
            assert_eq!(&block[RECORD_SIZE..2 * RECORD_SIZE], &second_header);
        }
        assert_eq!(
            &card[second_slot * SECTOR_SIZE..(second_slot + 1) * SECTOR_SIZE],
            payload.as_slice()
        );
        assert_eq!(free_blocks(&card), Some(56));
        let removed = edit_save(&card, *b"XYZ001", first_name, None).unwrap();
        assert_eq!(free_blocks(&removed), Some(58));
        assert_eq!(directory(&removed).unwrap()[0].header(), &second_header);
    }

    #[test]
    fn save_data_directory_reads_discontiguous_chains_and_rejects_cycles() {
        let mut image = format(&flash_identifier(Slot::A, 4), 4).unwrap();
        assert_eq!(free_blocks(&image), Some(59));
        assert!(directory(&image).unwrap().is_empty());

        let dir = 2 * SECTOR_SIZE;
        let alloc = 4 * SECTOR_SIZE;
        image[dir..dir + 6].copy_from_slice(b"GXAE00");
        image[dir + 8..dir + 40].fill(0);
        image[dir + 8..dir + 12].copy_from_slice(b"Race");
        image[dir + 0x36..dir + 0x3a].copy_from_slice(&[0, 5, 0, 2]);
        write_checksum_pair(&mut image, dir + 0x1ffc, dir..dir + 0x1ffc);
        image[alloc + 6..alloc + 8].copy_from_slice(&57u16.to_be_bytes());
        image[alloc + 10..alloc + 12].copy_from_slice(&7u16.to_be_bytes());
        image[alloc + 14..alloc + 16].copy_from_slice(&u16::MAX.to_be_bytes());
        write_checksum_pair(&mut image, alloc, alloc + 4..alloc + SECTOR_SIZE);
        image[5 * SECTOR_SIZE..6 * SECTOR_SIZE].fill(3);
        image[7 * SECTOR_SIZE..8 * SECTOR_SIZE].fill(9);

        assert_eq!(free_blocks(&image), Some(57));
        let entries = directory(&image).unwrap();
        assert_eq!(entries[0].code(), *b"GXAE00");
        assert_eq!(&entries[0].file_name()[..4], b"Race");
        assert_eq!(entries[0].read(SECTOR_SIZE - 2, 4).unwrap(), [3, 3, 9, 9]);
        assert!(entries[0].read(usize::MAX, 4).is_none());
        image[alloc + 14..alloc + 16].copy_from_slice(&5u16.to_be_bytes());
        write_checksum_pair(&mut image, alloc, alloc + 4..alloc + SECTOR_SIZE);
        assert!(directory(&image).is_none());
    }
}
