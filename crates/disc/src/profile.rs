//! Which disc blocks a game reads, in the order it first reads them.
//!
//! The read cache records every block a read touches with the guest time of its first touch.
//! The host saves the record per game and merges it with earlier runs, and the next run's
//! cache decodes those blocks in first-touch order before the game asks for them. The profile
//! only decides what is decoded early and what is kept longest; reads return the same bytes at
//! the same guest times with or without it.

use crate::cache::{BLOCK, Space};

const MAGIC: &[u8; 8] = b"PPDISC\x00\x01";
/// Bytes per entry: space, block index, first touch, hits.
const ENTRY: usize = 8 + 8 + 8 + 4;
/// The main space in the file's space field; partitions are stored by their disc offset.
const MAIN: u64 = u64::MAX;
const IMAGE: u64 = u64::MAX - 1;

/// One block a game read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileEntry {
    pub space: Space,
    /// Block index within its space, in units of [`BLOCK`].
    pub block: u64,
    /// Guest time of the first read that touched it (the earliest over merged runs).
    pub first: u64,
    /// Reads that touched it, summed over merged runs.
    pub hits: u32,
}

/// Blocks in first-touch order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    entries: Vec<ProfileEntry>,
}

impl Profile {
    /// Most entries kept: 2 GiB of blocks.
    pub const MAX_ENTRIES: usize = 16 << 10;

    /// Entries sorted by first touch; equal times keep their given order.
    pub fn new(mut entries: Vec<ProfileEntry>) -> Self {
        entries.sort_by_key(|entry| entry.first);
        let mut profile = Self { entries };
        profile.cap();
        profile
    }

    pub fn entries(&self) -> &[ProfileEntry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Bytes the profiled blocks take in the cache, at most.
    pub fn bytes(&self) -> u64 {
        self.entries.len() as u64 * BLOCK
    }

    /// Adds a later run: blocks in both keep the earlier first touch and sum their hits, new
    /// blocks join in first-touch order.
    pub fn merge(&mut self, newer: &Profile) {
        let mut index: std::collections::HashMap<(Space, u64), usize> = self
            .entries
            .iter()
            .enumerate()
            .map(|(position, entry)| ((entry.space, entry.block), position))
            .collect();
        for entry in &newer.entries {
            match index.get(&(entry.space, entry.block)) {
                Some(&position) => {
                    let kept = &mut self.entries[position];
                    kept.first = kept.first.min(entry.first);
                    kept.hits = kept.hits.saturating_add(entry.hits);
                }
                None => {
                    index.insert((entry.space, entry.block), self.entries.len());
                    self.entries.push(*entry);
                }
            }
        }
        // Stable: equal first touches keep the older run's order.
        self.entries.sort_by_key(|entry| entry.first);
        self.cap();
    }

    /// Drops the least read blocks (the later ones on ties) beyond [`Self::MAX_ENTRIES`].
    fn cap(&mut self) {
        if self.entries.len() <= Self::MAX_ENTRIES {
            return;
        }
        let mut ranked: Vec<usize> = (0..self.entries.len()).collect();
        ranked.sort_by_key(|&position| (std::cmp::Reverse(self.entries[position].hits), position));
        let mut keep = vec![false; self.entries.len()];
        for &position in &ranked[..Self::MAX_ENTRIES] {
            keep[position] = true;
        }
        let mut position = 0;
        self.entries.retain(|_| {
            position += 1;
            keep[position - 1]
        });
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(MAGIC.len() + 4 + self.entries.len() * ENTRY);
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for entry in &self.entries {
            let space = match entry.space {
                Space::Main => MAIN,
                Space::Image => IMAGE,
                Space::Partition(offset) => offset,
            };
            bytes.extend_from_slice(&space.to_le_bytes());
            bytes.extend_from_slice(&entry.block.to_le_bytes());
            bytes.extend_from_slice(&entry.first.to_le_bytes());
            bytes.extend_from_slice(&entry.hits.to_le_bytes());
        }
        bytes
    }

    /// `None` for anything but a whole profile file of this format.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let rest = bytes.strip_prefix(MAGIC)?;
        let (count, rest) = rest.split_first_chunk::<4>()?;
        let count = u32::from_le_bytes(*count) as usize;
        if count > Self::MAX_ENTRIES || rest.len() != count.checked_mul(ENTRY)? {
            return None;
        }
        let (chunks, _) = rest.as_chunks::<ENTRY>();
        let u64_at = |chunk: &[u8; ENTRY], at: usize| {
            let mut word = [0; 8];
            word.copy_from_slice(&chunk[at..at + 8]);
            u64::from_le_bytes(word)
        };
        let entries = chunks
            .iter()
            .map(|chunk| ProfileEntry {
                space: match u64_at(chunk, 0) {
                    MAIN => Space::Main,
                    IMAGE => Space::Image,
                    offset => Space::Partition(offset),
                },
                block: u64_at(chunk, 8),
                first: u64_at(chunk, 16),
                hits: u32::from_le_bytes([chunk[24], chunk[25], chunk[26], chunk[27]]),
            })
            .collect();
        Some(Self::new(entries))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(block: u64, first: u64, hits: u32) -> ProfileEntry {
        ProfileEntry {
            space: Space::Main,
            block,
            first,
            hits,
        }
    }

    #[test]
    fn round_trips_and_rejects_other_bytes() {
        let profile = Profile::new(vec![
            entry(3, 10, 1),
            ProfileEntry {
                space: Space::Image,
                ..entry(4, 11, 2)
            },
            ProfileEntry {
                space: Space::Partition(0x50000),
                block: 7,
                first: 5,
                hits: 9,
            },
        ]);
        let bytes = profile.encode();
        assert_eq!(Profile::decode(&bytes), Some(profile));
        assert_eq!(Profile::decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(Profile::decode(b"PPDISC\x00\x02\x00\x00\x00\x00"), None);
    }

    #[test]
    fn merge_keeps_earliest_touch_and_sums_hits() {
        let mut old = Profile::new(vec![entry(1, 100, 2), entry(2, 200, 1)]);
        let new = Profile::new(vec![entry(2, 50, 3), entry(3, 150, 1)]);
        old.merge(&new);
        assert_eq!(
            old.entries(),
            [entry(2, 50, 4), entry(1, 100, 2), entry(3, 150, 1)]
        );
    }

    #[test]
    fn cap_drops_least_read_blocks() {
        let entries = (0..Profile::MAX_ENTRIES as u64 + 2)
            .map(|block| entry(block, block, u32::from(block != 5 && block != 6)))
            .collect();
        let profile = Profile::new(entries);
        assert_eq!(profile.entries().len(), Profile::MAX_ENTRIES);
        assert!(
            profile
                .entries()
                .iter()
                .all(|e| e.block != 5 && e.block != 6)
        );
        assert!(
            profile
                .entries()
                .windows(2)
                .all(|w| w[0].first <= w[1].first)
        );
    }
}
