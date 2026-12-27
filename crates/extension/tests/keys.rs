#![cfg_attr(test, allow(clippy::unwrap_used))]

use alchemii_extension::{KeyBlock, Tables};
use sha2::{Digest, Sha256};

fn fixture() -> [u8; KeyBlock::SIZE] {
    let mut state = 0x82c1_f61du32;
    let mut block = std::array::from_fn(|_| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 24) as u8
    });
    block[42..48].fill(0);
    block
}

#[test]
fn search_checks_alignment_padding_and_hash_with_or_without_a_cached_offset() {
    let block = fixture();
    let hash = Sha256::digest(block).into();
    let mut wrong_hash = block;
    wrong_hash[100] ^= 1;
    let mut section = vec![0xff; 7];
    section.extend_from_slice(&block);
    let sections = [
        (0x4000, block.as_slice()),
        (0x2021, section.as_slice()),
        (0x1001, block.as_slice()),
        (0x100, wrong_hash.as_slice()),
    ];
    for cache in [
        None,
        Some(0x100),
        Some(0x1001),
        Some(0x2028),
        Some(usize::MAX),
    ] {
        assert_eq!(KeyBlock::find(&sections, hash, cache).unwrap().0, 0x2028);
    }
    assert!(KeyBlock::find(&sections, [0; 32], None).is_none());
    assert!(KeyBlock::find(&[(0x100, &block[..1000])], hash, Some(0x100)).is_none());

    let mut bad_padding = block;
    bad_padding[47] = 1;
    let hash = Sha256::digest(bad_padding).into();
    let sections = [(0x100, bad_padding.as_slice())];
    assert!(KeyBlock::find(&sections, hash, Some(0x100)).is_none());
}

#[test]
fn schedule_matches_all_seven_rows_and_rejects_unknown_keys() {
    let block = fixture();
    let (_, found) = KeyBlock::find(&[(0, &block)], Sha256::digest(block).into(), None).unwrap();
    let rows: [([u8; 6], Tables); 7] = [
        (
            [64, 224, 231, 211, 170, 112],
            (
                [142, 246, 199, 14, 119, 247, 165, 32],
                [118, 137, 215, 190, 200, 188, 10, 103],
            ),
        ),
        (
            [208, 191, 197, 89, 134, 174],
            (
                [63, 40, 7, 78, 120, 72, 186, 121],
                [196, 62, 25, 91, 20, 140, 84, 181],
            ),
        ),
        (
            [173, 34, 214, 168, 232, 225],
            (
                [56, 254, 142, 182, 245, 169, 252, 209],
                [182, 181, 37, 182, 217, 16, 239, 92],
            ),
        ),
        (
            [54, 86, 11, 131, 23, 46],
            (
                [132, 97, 128, 133, 167, 52, 157, 99],
                [70, 47, 110, 135, 182, 223, 216, 10],
            ),
        ),
        (
            [211, 246, 214, 76, 154, 21],
            (
                [82, 202, 15, 186, 116, 115, 72, 204],
                [254, 95, 32, 238, 188, 196, 177, 211],
            ),
        ),
        (
            [48, 17, 27, 233, 191, 52],
            (
                [46, 154, 124, 215, 114, 80, 83, 2],
                [251, 168, 18, 255, 245, 29, 105, 104],
            ),
        ),
        (
            [83, 244, 1, 182, 123, 173],
            (
                [134, 170, 208, 89, 11, 209, 216, 117],
                [32, 179, 8, 229, 131, 27, 253, 136],
            ),
        ),
    ];
    let mut key = [7, 11, 32, 0, 81, 123, 55, 156, 231, 241, 0, 0, 0, 0, 0, 0];
    for (answer, tables) in rows {
        key[10..].copy_from_slice(&answer);
        assert_eq!(found.tables(&key), Some(tables));
    }
    key[15] ^= 1;
    assert_eq!(found.tables(&key), None);
    assert_eq!(found.tables(&[0; 16]), Some(([0x97; 8], [0x97; 8])));
}
