use crate::{Tables, encode::ZERO_KEY_TABLES};
use sha2::{Digest, Sha256};
use std::fmt;

const ANSWER_ROWS: usize = 7;
const BOX_OFFSET: usize = 48;
const BOX_SIZE: usize = 256;
pub const KEY_BLOCK_SHA256: [u8; 32] = [
    0x8d, 0x31, 0xfe, 0xcf, 0xa5, 0xd5, 0xa5, 0x56, 0x60, 0x19, 0x9b, 0xf9, 0x6f, 0x51, 0x1a, 0x8c,
    0x51, 0x5f, 0x28, 0x8a, 0x85, 0x85, 0xb3, 0xad, 0xc2, 0x89, 0x51, 0xf8, 0x47, 0x40, 0x14, 0x28,
];

/// The schedule's immutable input, retained only in memory.
#[derive(PartialEq, Eq)]
pub struct KeyBlock([u8; Self::SIZE]);

impl fmt::Debug for KeyBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyBlock").finish_non_exhaustive()
    }
}

impl KeyBlock {
    pub const SIZE: usize = BOX_OFFSET + 9 * BOX_SIZE;

    /// Section offsets and cache offsets are relative to the executable file.
    pub fn find(
        sections: &[(usize, &[u8])],
        hash: [u8; 32],
        cached_offset: Option<usize>,
    ) -> Option<(usize, Self)> {
        let matches = |block: &[u8]| {
            block[42..BOX_OFFSET] == [0; 6] && Sha256::digest(block).as_slice() == hash
        };
        if let Some(offset) = cached_offset.filter(|offset| offset.is_multiple_of(8))
            && let Some(block) = sections.iter().find_map(|&(start, data)| {
                let relative = offset.checked_sub(start)?;
                data.get(relative..)?.first_chunk::<{ Self::SIZE }>()
            })
            && matches(block)
        {
            return Some((offset, Self(*block)));
        }
        sections
            .iter()
            .filter_map(|&(start, data)| {
                let first = (8 - start % 8) % 8;
                let (relative, block) = data
                    .windows(Self::SIZE)
                    .enumerate()
                    .skip(first)
                    .step_by(8)
                    .find(|(_, block)| matches(block))?;
                Some((start.checked_add(relative)?, block))
            })
            .min_by_key(|&(offset, _)| offset)
            .map(|(offset, block)| {
                (
                    offset,
                    Self(block.try_into().expect("window has key length")),
                )
            })
    }

    pub fn tables(&self, key: &[u8; 16]) -> Option<Tables> {
        if *key == [0; 16] {
            return Some(ZERO_KEY_TABLES);
        }
        let random: [u8; 10] = std::array::from_fn(|i| key[9 - i]);
        let answer: [u8; 6] = std::array::from_fn(|i| key[15 - i]);
        let [r0, r1, r2, r3, r4, r5, r6, r7, r8, r9] = random;
        let [y0, y1, y2, y3, y4, y5] = answer;
        let [u0, u1, u2, u3, u4, u5, u6, u7, u8, u9] = random.map(|byte| self.lookup(0, byte));
        let candidate = |value: u8, xor: u8, rotate: u8, subtract: u8, end: u8| {
            (value ^ xor)
                .rotate_right(u32::from(rotate))
                .wrapping_sub(subtract)
                ^ end
        };
        let row = self.0[..ANSWER_ROWS * 6]
            .as_chunks::<6>()
            .0
            .iter()
            .position(|a| {
                [
                    candidate(a[0], u5, u2, u9, u4),
                    candidate(a[1], u1, u0, u5, u7),
                    candidate(a[2], u6, u8, u2, u0),
                    candidate(a[3], u4, u7, u3, u2),
                    candidate(a[4], u1, u6, u3, u4),
                    candidate(a[5], u7, u8, u5, u9),
                ] == answer
            })?;
        let combine = |p, q| self.lookup(row + 1, p) ^ self.lookup(row + 2, q);
        let xor = [
            (y0, r1),
            (y5, r4),
            (y3, r0),
            (y2, r9),
            (y4, r7),
            (y1, r8),
            (r3, r5),
            (r2, r6),
        ];
        let add = [
            (y4, r3),
            (y2, r5),
            (y5, r7),
            (y0, r2),
            (y1, r4),
            (y3, r9),
            (r0, r6),
            (r1, r8),
        ];
        Some((
            xor.map(|(p, q)| combine(p, q)),
            add.map(|(p, q)| combine(p, q)),
        ))
    }

    fn lookup(&self, box_index: usize, byte: u8) -> u8 {
        self.0[BOX_OFFSET + box_index * BOX_SIZE + usize::from(byte)]
    }
}
