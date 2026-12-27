#![cfg_attr(test, allow(clippy::unwrap_used))]

use alchemii_card::{
    Card, Slot, flash_identifier, format, identifier_checksum, identifier_of, megabits,
};

const MBIT_BYTES: usize = 131_072;
const BLOCK_BYTES: usize = 8_192;

fn indep_checksum_pair(bytes: &[u8]) -> (u16, u16) {
    assert_eq!(bytes.len() % 2, 0);
    let mut sum = 0u32;
    let mut inv = 0u32;
    for &[hi, lo] in bytes.as_chunks::<2>().0 {
        let w = u32::from(u16::from_be_bytes([hi, lo]));
        sum = (sum + w) & 0xFFFF;
        inv = (inv + (w ^ 0xFFFF)) & 0xFFFF;
    }
    let s = if sum == 0xFFFF { 0 } else { sum as u16 };
    let i = if inv == 0xFFFF { 0 } else { inv as u16 };
    (s, i)
}

fn send_selection(card: &mut Card, now: u64, tx: &[u8]) -> Vec<u8> {
    card.select(now);
    let rx: Vec<u8> = tx.iter().map(|&b| card.exchange(now, b)).collect();
    card.deselect(now);
    rx
}

fn encode_addr(a: usize) -> [u8; 4] {
    [
        ((a >> 17) & 0x7F) as u8,
        ((a >> 9) & 0xFF) as u8,
        ((a >> 7) & 0x03) as u8,
        (a & 0x7F) as u8,
    ]
}

fn fresh_card(mbits: u32) -> Card {
    let id = flash_identifier(Slot::A, mbits);
    Card::new(format(&id, mbits).unwrap()).unwrap()
}

#[test]
fn sizes_identifiers_and_constructor() {
    let cases = [
        (59, 4),
        (123, 8),
        (251, 16),
        (507, 32),
        (1019, 64),
        (2043, 128),
    ];
    for (blocks, mbits) in cases {
        assert_eq!(megabits(blocks), Some(mbits));
        let img = format(&flash_identifier(Slot::A, mbits), mbits).unwrap();
        assert_eq!(img.len(), (mbits as usize) * MBIT_BYTES);
        assert!(Card::new(img).is_some());
    }
    for bad_blocks in [0, 1, 58, 60, 64, 256, 2042, 2044, u32::MAX] {
        assert_eq!(megabits(bad_blocks), None);
    }
    for bad_mbits in [0, 1, 2, 3, 5, 12, 24, 256, u32::MAX] {
        assert!(format(&[0; 12], bad_mbits).is_none());
    }
    assert!(Card::new(Vec::new()).is_none());
    assert!(Card::new(vec![0xFF; 4 * MBIT_BYTES - 1]).is_none());
    assert!(Card::new(vec![0xFF; 4 * MBIT_BYTES + 1]).is_none());
    assert!(Card::new(vec![0xFF; 6 * MBIT_BYTES]).is_none());

    assert_eq!(flash_identifier(Slot::A, 4), *b"ALCHEMII-A04");
    assert_eq!(flash_identifier(Slot::A, 8), *b"ALCHEMII-A08");
    assert_eq!(flash_identifier(Slot::A, 16), *b"ALCHEMII-A16");
    assert_eq!(flash_identifier(Slot::A, 32), *b"ALCHEMII-A32");
    assert_eq!(flash_identifier(Slot::A, 64), *b"ALCHEMII-A64");
    assert_eq!(flash_identifier(Slot::A, 128), *b"ALCHEMII-A28");
    assert_eq!(flash_identifier(Slot::B, 4), *b"ALCHEMII-B04");
    assert_eq!(flash_identifier(Slot::B, 128), *b"ALCHEMII-B28");

    // Hand sum of b"ALCHEMII-A04":
    // 0x50+0x4F+0x52+0x50+0x4F+0x49+0x53+0x45+0x2D+0x41+0x30+0x34 = 835
    // 835 mod 256 = 67 (0x43); bitwise complement !0x43 = 0xBC (188).
    assert_eq!(identifier_checksum(b"ALCHEMII-A04"), 0xBC);
    // All zeros -> sum 0 -> !0 = 0xFF.
    assert_eq!(identifier_checksum(&[0; 12]), 0xFF);
    // Single 0xFF -> sum 0xFF -> !0xFF = 0x00.
    assert_eq!(
        identifier_checksum(&[0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
        0x00
    );
}

#[test]
fn fresh_image_smallest_and_largest_hand_checked() {
    // Smallest: 4 Mbit (64 total blocks, 59 free blocks, 524,288 bytes)
    let id4 = flash_identifier(Slot::A, 4);
    let img4 = format(&id4, 4).unwrap();
    assert_eq!(img4.len(), 524_288);

    // Header (block 0):
    // Serial with format_time = 0: r starts at 0; (0 * 1103515245 + 12345) >> 16 == 0
    // on every step, so serial == id4 verbatim.
    assert_eq!(&img4[0x00..0x0C], b"ALCHEMII-A04");
    assert_eq!(&img4[0x0C..0x14], &[0; 8]); // format time 0
    assert_eq!(&img4[0x14..0x18], &[0; 4]); // clock bias 0
    assert_eq!(&img4[0x18..0x1C], &[0; 4]); // language 0
    assert_eq!(&img4[0x1C..0x20], &[0; 4]); // 0
    assert_eq!(&img4[0x20..0x22], &[0, 0]); // device 0
    assert_eq!(&img4[0x22..0x24], &[0, 4]); // 4 Mbit
    assert_eq!(&img4[0x24..0x26], &[0, 0]); // encoding 0
    assert!(img4[0x26..0x1FA].iter().all(|&b| b == 0xFF));
    assert_eq!(&img4[0x1FA..0x1FC], &[0xFF, 0xFF]); // update counter 0xFFFF
    // Hand checksum of header words 0..254:
    // 0x504F + 0x5250 + 0x4F49 + 0x5345 + 0x2D41 + 0x3034 + 0x0004 + 235*0xFFFF
    // = 0xA2A6 - 0x00EB = 0xA1BB (mod 65536).
    // inv = (-254 - 0xA1BB) mod 65536 = 0xFF02 - 0xA1BB = 0x5D47.
    assert_eq!(&img4[0x1FC..0x200], &[0xA1, 0xBB, 0x5D, 0x47]);
    assert_eq!(indep_checksum_pair(&img4[0x000..0x1FC]), (0xA1BB, 0x5D47));
    assert!(img4[0x200..BLOCK_BYTES].iter().all(|&b| b == 0xFF));

    // Directory block 1 (counter 0) and block 2 (counter 1):
    // Block 1: 4093 words of 0xFFFF + 1 word of 0x0000:
    //   sum = (-4093) mod 65536 = 61443 = 0xF003
    //   inv = 4093*0 + 0xFFFF = 0xFFFF -> replaced by 0x0000!
    let dir1 = &img4[BLOCK_BYTES..2 * BLOCK_BYTES];
    assert!(dir1[0..0x1FFA].iter().all(|&b| b == 0xFF));
    assert_eq!(&dir1[0x1FFA..0x1FFC], &[0x00, 0x00]);
    assert_eq!(&dir1[0x1FFC..0x2000], &[0xF0, 0x03, 0x00, 0x00]);
    assert_eq!(indep_checksum_pair(&dir1[0..0x1FFC]), (0xF003, 0x0000));

    // Block 2: 4093 words of 0xFFFF + 1 word of 0x0001:
    //   sum = (-4093 + 1) mod 65536 = 61444 = 0xF004
    //   inv = 0xFFFE
    let dir2 = &img4[2 * BLOCK_BYTES..3 * BLOCK_BYTES];
    assert!(dir2[0..0x1FFA].iter().all(|&b| b == 0xFF));
    assert_eq!(&dir2[0x1FFA..0x1FFC], &[0x00, 0x01]);
    assert_eq!(&dir2[0x1FFC..0x2000], &[0xF0, 0x04, 0xFF, 0xFE]);
    assert_eq!(indep_checksum_pair(&dir2[0..0x1FFC]), (0xF004, 0xFFFE));

    // Allocation block 3 (counter 0, free 59, last 4, rest 0):
    //   sum = 0 + 59 + 4 = 63 = 0x003F
    //   inv = (65536 - 4094 - 63) = 61379 = 0xEFC3
    let alloc1 = &img4[3 * BLOCK_BYTES..4 * BLOCK_BYTES];
    assert_eq!(&alloc1[0..4], &[0x00, 0x3F, 0xEF, 0xC3]);
    assert_eq!(&alloc1[4..10], &[0x00, 0x00, 0x00, 59, 0x00, 0x04]);
    assert!(alloc1[10..BLOCK_BYTES].iter().all(|&b| b == 0x00));
    assert_eq!(
        indep_checksum_pair(&alloc1[4..BLOCK_BYTES]),
        (0x003F, 0xEFC3)
    );

    // Allocation block 4 (counter 1, free 59, last 4, rest 0):
    //   sum = 1 + 59 + 4 = 64 = 0x0040
    //   inv = 61378 = 0xEFC2
    let alloc2 = &img4[4 * BLOCK_BYTES..5 * BLOCK_BYTES];
    assert_eq!(&alloc2[0..4], &[0x00, 0x40, 0xEF, 0xC2]);
    assert_eq!(&alloc2[4..10], &[0x00, 0x01, 0x00, 59, 0x00, 0x04]);
    assert!(alloc2[10..BLOCK_BYTES].iter().all(|&b| b == 0x00));
    assert_eq!(
        indep_checksum_pair(&alloc2[4..BLOCK_BYTES]),
        (0x0040, 0xEFC2)
    );

    // Data blocks (blocks 5..64): all 0xFF
    assert!(img4[5 * BLOCK_BYTES..].iter().all(|&b| b == 0xFF));

    // Largest: 128 Mbit (2048 total blocks, 2043 free blocks, 16,777,216 bytes)
    let id128 = flash_identifier(Slot::B, 128);
    let img128 = format(&id128, 128).unwrap();
    assert_eq!(img128.len(), 16_777_216);
    assert_eq!(&img128[0x00..0x0C], b"ALCHEMII-B28");
    assert_eq!(&img128[0x22..0x24], &[0x00, 0x80]);
    let (h128_sum, h128_inv) = indep_checksum_pair(&img128[0x000..0x1FC]);
    assert_eq!(
        &img128[0x1FC..0x200],
        &[
            (h128_sum >> 8) as u8,
            h128_sum as u8,
            (h128_inv >> 8) as u8,
            h128_inv as u8,
        ]
    );
    assert!(img128[0x200..BLOCK_BYTES].iter().all(|&b| b == 0xFF));

    // Directory blocks match the exact same hand values for all card sizes
    assert_eq!(
        &img128[BLOCK_BYTES + 0x1FFA..2 * BLOCK_BYTES],
        &[0x00, 0x00, 0xF0, 0x03, 0x00, 0x00]
    );
    assert_eq!(
        &img128[2 * BLOCK_BYTES + 0x1FFA..3 * BLOCK_BYTES],
        &[0x00, 0x01, 0xF0, 0x04, 0xFF, 0xFE]
    );

    // Allocation blocks for 128 Mbit (free = 2043 = 0x07FB):
    //   block 3: sum = 0 + 2043 + 4 = 2047 = 0x07FF; inv = 65536 - 4094 - 2047 = 59395 = 0xE803
    //   block 4: sum = 1 + 2043 + 4 = 2048 = 0x0800; inv = 59394 = 0xE802
    let a128_1 = &img128[3 * BLOCK_BYTES..4 * BLOCK_BYTES];
    assert_eq!(&a128_1[0..4], &[0x07, 0xFF, 0xE8, 0x03]);
    assert_eq!(&a128_1[4..10], &[0x00, 0x00, 0x07, 0xFB, 0x00, 0x04]);
    assert!(a128_1[10..BLOCK_BYTES].iter().all(|&b| b == 0x00));
    assert_eq!(
        indep_checksum_pair(&a128_1[4..BLOCK_BYTES]),
        (0x07FF, 0xE803)
    );

    let a128_2 = &img128[4 * BLOCK_BYTES..5 * BLOCK_BYTES];
    assert_eq!(&a128_2[0..4], &[0x08, 0x00, 0xE8, 0x02]);
    assert_eq!(&a128_2[4..10], &[0x00, 0x01, 0x07, 0xFB, 0x00, 0x04]);
    assert!(a128_2[10..BLOCK_BYTES].iter().all(|&b| b == 0x00));
    assert_eq!(
        indep_checksum_pair(&a128_2[4..BLOCK_BYTES]),
        (0x0800, 0xE802)
    );

    assert!(img128[5 * BLOCK_BYTES..].iter().all(|&b| b == 0xFF));
}

#[test]
fn identifier_roundtrip_nonzero_time_and_corrupted_headers() {
    for &mbits in &[4u32, 8, 16, 32, 64, 128] {
        for slot in [Slot::A, Slot::B] {
            let id = flash_identifier(slot, mbits);
            let img = format(&id, mbits).unwrap();
            assert_eq!(identifier_of(&img), Some(id));
        }
    }

    // Hand-worked serial bytes for format_time = 1:
    //   A = 1_103_515_245 (0x41C6_4E6D), C = 12_345 (0x3039)
    //   Byte 0: r = 1
    //     r = (1 * A + C) >> 16 = 1_103_527_590 >> 16 = 0x41C6 (16_838) -> key[0] = 0xC6
    //     r = ((16_838 * A + C) >> 16) & 0x7FFF = (18_580_989_707_655 >> 16) & 0x7FFF
    //       = 0x10E6_394A & 0x7FFF = 0x394A (14_666)
    //   Byte 1: r = 14_666
    //     r = (14_666 * A + C) >> 16 = 16_184_154_595_515 >> 16 = 0x0EB8_2AC9 -> key[1] = 0xC9
    //     r = ((0x0EB8_2AC9 * A + C) >> 16) & 0x7FFF = 0x...81E9 & 0x7FFF = 0x01E9 (489)
    //   Byte 2: r = 489
    //     r = (489 * A + C) >> 16 = 539_618_967_150 >> 16 = 8_233_931 -> key[2] = 0xCB
    //
    // Build a 4 Mbit image with format_time = 1 and serial = id + key (mod 256):
    let target_id = *b"CUSTOM-ID-01";
    let format_time = 1u64;
    let mut key = [0u8; 12];
    let mut r = format_time;
    for slot in &mut key {
        r = r.wrapping_mul(1_103_515_245).wrapping_add(12_345) >> 16;
        *slot = (r & 0xFF) as u8;
        r = (r.wrapping_mul(1_103_515_245).wrapping_add(12_345) >> 16) & 0x7FFF;
    }
    assert_eq!(&key[0..3], &[0xC6, 0xC9, 0xCB]);

    let mut img = format(&target_id, 4).unwrap();
    for i in 0..12 {
        img[i] = target_id[i].wrapping_add(key[i]);
    }
    assert_eq!(img[0], b'C'.wrapping_add(0xC6));
    assert_eq!(img[1], b'U'.wrapping_add(0xC9));
    assert_eq!(img[2], b'S'.wrapping_add(0xCB));
    img[0x0C..0x14].copy_from_slice(&format_time.to_be_bytes());
    let (sum, inv) = indep_checksum_pair(&img[0x000..0x1FC]);
    img[0x1FC..0x1FE].copy_from_slice(&sum.to_be_bytes());
    img[0x1FE..0x200].copy_from_slice(&inv.to_be_bytes());
    assert_eq!(identifier_of(&img), Some(target_id));

    // Also test a 64-bit format time with upper bits set (exercising u64 wrapping & logical >> 16)
    let big_time = 0xFEDC_BA98_7654_3210u64;
    let mut r = big_time;
    for i in 0..12 {
        r = r.wrapping_mul(1_103_515_245).wrapping_add(12_345) >> 16;
        img[i] = target_id[i].wrapping_add((r & 0xFF) as u8);
        r = (r.wrapping_mul(1_103_515_245).wrapping_add(12_345) >> 16) & 0x7FFF;
    }
    img[0x0C..0x14].copy_from_slice(&big_time.to_be_bytes());
    let (sum, inv) = indep_checksum_pair(&img[0x000..0x1FC]);
    img[0x1FC..0x1FE].copy_from_slice(&sum.to_be_bytes());
    img[0x1FE..0x200].copy_from_slice(&inv.to_be_bytes());
    assert_eq!(identifier_of(&img), Some(target_id));

    // Corrupted headers: flip data, flip sum, flip inv, swap sum/inv, wrong length
    let mut bad = img.clone();
    bad[0x00] ^= 1;
    assert_eq!(identifier_of(&bad), None);

    let mut bad = img.clone();
    bad[0x1FC] ^= 1;
    assert_eq!(identifier_of(&bad), None);

    let mut bad = img.clone();
    bad[0x1FF] ^= 1;
    assert_eq!(identifier_of(&bad), None);

    let mut bad = img.clone();
    bad[0x1FC..0x1FE].copy_from_slice(&inv.to_be_bytes());
    bad[0x1FE..0x200].copy_from_slice(&sum.to_be_bytes());
    assert_eq!(identifier_of(&bad), None);

    assert_eq!(identifier_of(&img[..img.len() - 1]), None);
    assert_eq!(identifier_of(&[]), None);
}

#[test]
fn commands_byte_by_byte_when_idle() {
    // Unselected exchange returns 0xFF and has no effect
    let mut card = fresh_card(16);
    assert_eq!(card.exchange(0, 0x00), 0xFF);
    assert_eq!(card.exchange(0, 0x83), 0xFF);
    assert_eq!(card.counts(), &[]);

    // 0x00 across all 6 sizes
    for &mbits in &[4u32, 8, 16, 32, 64, 128] {
        let mut c = fresh_card(mbits);
        let rx = send_selection(&mut c, 0, &[0x00, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x11, 0x22]);
        assert_eq!(
            rx,
            vec![0xFF, 0xFF, 0x00, 0x00, 0x00, mbits as u8, 0xFF, 0xFF]
        );
    }

    // 0x83: byte 1 -> 0xFF, byte 2 -> 0xFF, byte 3+ -> 0x41 while idle
    let rx = send_selection(&mut card, 0, &[0x83, 0x12, 0x34, 0x56, 0x78]);
    assert_eq!(rx, vec![0xFF, 0xFF, 0x41, 0x41, 0x41]);

    // 0x85: byte 1 -> 0xFF, byte 2 -> 0xFF, bytes 3-4 -> 0x00, 0x00, byte 5+ -> 0xFF
    let rx = send_selection(&mut card, 0, &[0x85, 0x99, 0x88, 0x77, 0x66, 0x55]);
    assert_eq!(rx, vec![0xFF, 0xFF, 0x00, 0x00, 0xFF, 0xFF]);

    // 0x87 (wake), 0x88 (sleep), unknown command 0x99: all return 0xFF, no effect
    assert_eq!(
        send_selection(&mut card, 0, &[0x87, 0x00, 0x01]),
        vec![0xFF, 0xFF, 0xFF]
    );
    assert_eq!(
        send_selection(&mut card, 0, &[0x88, 0x00, 0x01]),
        vec![0xFF, 0xFF, 0xFF]
    );
    assert_eq!(
        send_selection(&mut card, 0, &[0x99, 0x01, 0x02]),
        vec![0xFF, 0xFF, 0xFF]
    );
    assert_eq!(card.busy_until(), None);
    assert!(!card.changed());
    assert!(!card.interrupt_pending());
}

#[test]
fn read_block_wraps_and_addresses() {
    // 4 Mbit card (524,288 bytes = 0x80000) with distinct bytes per offset
    let mut raw = vec![0u8; 4 * MBIT_BYTES];
    for (i, slot) in raw.iter_mut().enumerate() {
        *slot = ((i * 7 + (i >> 9) * 13) & 0xFF) as u8;
    }
    let mut card = Card::new(raw.clone()).unwrap();

    // Read starting near the end of block 0 (offset 510 = 0x1FE), read 6 bytes:
    // bytes 1..=9 return 0xFF, then offsets 510, 511, 0, 1, 2, 3 of block 0.
    let addr = encode_addr(510);
    let mut tx = vec![0x52, addr[0], addr[1], addr[2], addr[3], 0, 0, 0, 0];
    tx.extend([0xAA; 6]);
    let rx = send_selection(&mut card, 0, &tx);
    assert_eq!(&rx[0..9], &[0xFF; 9]);
    assert_eq!(
        &rx[9..15],
        &[raw[510], raw[511], raw[0], raw[1], raw[2], raw[3]]
    );

    // Read starting at the very last byte of the 4 Mbit image (0x7FFFF = 0x7FE00 + 511):
    // wraps within the last 512-byte block (0x7FE00..0x80000).
    let last_block = 4 * MBIT_BYTES - 512;
    let addr = encode_addr(4 * MBIT_BYTES - 1);
    let mut tx = vec![
        0x52, addr[0], addr[1], addr[2], addr[3], 0x11, 0x22, 0x33, 0x44,
    ];
    tx.extend([0; 4]);
    let rx = send_selection(&mut card, 0, &tx);
    assert_eq!(&rx[0..9], &[0xFF; 9]);
    assert_eq!(
        &rx[9..13],
        &[
            raw[last_block + 511],
            raw[last_block],
            raw[last_block + 1],
            raw[last_block + 2],
        ]
    );

    // Address beyond card size (0x80000 + 0x205 -> wraps mod 0x80000 to 0x205)
    // and ignored high bits in address bytes (b1 bit 7, b3 bits 2..7, b4 bit 7).
    let raw_addr = [
        0x80 | 0x04, // bit 7 ignored -> 0x04 << 17 = 0x80000
        0x01,        // 0x01 << 9 = 0x200
        0xFC,        // low 2 bits = 0
        0x80 | 0x05, // bit 7 ignored -> 5
    ];
    let mut tx = vec![
        0x52,
        raw_addr[0],
        raw_addr[1],
        raw_addr[2],
        raw_addr[3],
        0,
        0,
        0,
        0,
    ];
    tx.extend([0; 3]);
    let rx = send_selection(&mut card, 0, &tx);
    assert_eq!(&rx[9..12], &[raw[0x205], raw[0x206], raw[0x207]]);

    // Full 514-byte read from offset 0 wraps back to offset 0 and 1
    let mut tx = vec![0x52, 0, 0, 0, 0, 0, 0, 0, 0];
    tx.extend([0; 514]);
    let rx = send_selection(&mut card, 0, &tx);
    assert_eq!(&rx[9..9 + 512], &raw[0..512]);
    assert_eq!(&rx[9 + 512..9 + 514], &raw[0..2]);
}

#[test]
fn program_page_wrap_overwrite_partial_and_empty() {
    let mut card = Card::new(vec![0xAA; 4 * MBIT_BYTES]).unwrap();

    // 0xF2 with no data bytes does nothing
    send_selection(&mut card, 10, &[0xF2, 0, 0, 0, 0]);
    assert_eq!(card.busy_until(), None);
    assert!(!card.changed());

    // 0xF2 with truncated address does nothing
    send_selection(&mut card, 10, &[0xF2, 0, 0, 0]);
    assert_eq!(card.busy_until(), None);

    // Partial write at page offset 126 (4 bytes -> 126, 127, 0, 1 within page 0x100..0x180)
    let page_base = 0x100usize;
    let addr = encode_addr(page_base + 126);
    let rx = send_selection(
        &mut card,
        100,
        &[
            0xF2, addr[0], addr[1], addr[2], addr[3], 0x11, 0x22, 0x33, 0x44,
        ],
    );
    assert!(rx.iter().all(|&b| b == 0xFF));
    // Starts at deselect (100), ends at 1100; image not modified yet!
    assert_eq!(card.busy_until(), Some(1_100));
    assert_eq!(card.image()[page_base + 126], 0xAA);
    assert!(!card.changed());

    assert!(!card.advance(1_099));
    assert_eq!(card.busy_until(), Some(1_100));
    assert_eq!(card.image()[page_base + 126], 0xAA);

    assert!(!card.advance(1_100)); // interrupt disabled
    assert_eq!(card.busy_until(), None);
    assert!(card.changed());
    assert!(!card.changed()); // cleared after returning true once
    assert_eq!(card.image()[page_base + 126], 0x11);
    assert_eq!(card.image()[page_base + 127], 0x22);
    assert_eq!(card.image()[page_base], 0x33);
    assert_eq!(card.image()[page_base + 1], 0x44);
    assert_eq!(card.image()[page_base + 2], 0xAA); // untouched byte in same page
    assert_eq!(card.image()[page_base + 128], 0xAA); // next page untouched

    // Bytes after the first 128 do not enter the page buffer.
    let page2 = 0x200usize;
    let addr = encode_addr(page2);
    let mut tx = vec![0xF2, addr[0], addr[1], addr[2], addr[3]];
    for i in 0u8..130 {
        tx.push(i);
    }
    send_selection(&mut card, 2_000, &tx);
    assert_eq!(card.busy_until(), Some(3_000));
    card.advance(3_000);
    assert!(card.changed());
    assert_eq!(card.image()[page2], 0);
    assert_eq!(card.image()[page2 + 1], 1);
    for i in 2usize..128 {
        assert_eq!(card.image()[page2 + i], i as u8);
    }

    // Writing identical bytes leaves the image clean.
    let addr = encode_addr(page2);
    send_selection(
        &mut card,
        4_000,
        &[0xF2, addr[0], addr[1], addr[2], addr[3], 0],
    );
    card.advance(5_000);
    assert!(!card.changed());
    assert!(!card.changed());

    // Address beyond card size wraps modulo image size
    let beyond = [0x04, 0x00, 0x00, 0x07]; // 0x80007 mod 0x80000 = 7
    send_selection(
        &mut card,
        6_000,
        &[0xF2, beyond[0], beyond[1], beyond[2], beyond[3], 0x5A],
    );
    card.advance(7_000);
    assert_eq!(card.image()[7], 0x5A);
}

#[test]
fn erase_sector_and_whole_card() {
    let mut card = Card::new(vec![0x55; 4 * MBIT_BYTES]).unwrap();

    // Truncated 0xF1 (only 1 address byte) does nothing
    send_selection(&mut card, 0, &[0xF1, 0x00]);
    assert_eq!(card.busy_until(), None);

    // 0xF1 with b1=0x00, b2=0x1F -> a = 0x3E00 -> low 13 bits cleared -> sector 1 (0x2000..0x4000)
    let rx = send_selection(&mut card, 100, &[0xF1, 0x80, 0x1F]); // bit 7 of b1 masked off
    assert_eq!(rx, vec![0xFF, 0xFF, 0xFF]);
    assert_eq!(card.busy_until(), Some(10_100));
    assert_eq!(card.image()[0x2000], 0x55);

    card.advance(10_099);
    assert_eq!(card.busy_until(), Some(10_100));
    card.advance(10_100);
    assert_eq!(card.busy_until(), None);
    assert!(card.changed());
    assert!(card.image()[0x0000..0x2000].iter().all(|&b| b == 0x55));
    assert!(card.image()[0x2000..0x4000].iter().all(|&b| b == 0xFF));
    assert!(card.image()[0x4000..0x6000].iter().all(|&b| b == 0x55));

    // 0xF1 beyond card size (b1=0x04, b2=0x0F -> 0x81E00 -> sector 0x80000 mod 0x80000 = 0x0000)
    send_selection(&mut card, 20_000, &[0xF1, 0x04, 0x0F]);
    card.advance(30_000);
    assert!(card.changed());
    assert!(card.image()[0x0000..0x2000].iter().all(|&b| b == 0xFF));
    assert!(card.image()[0x4000..0x6000].iter().all(|&b| b == 0x55));

    // 0xF4 with fewer than 2 trailing bytes does nothing
    send_selection(&mut card, 31_000, &[0xF4]);
    assert_eq!(card.busy_until(), None);
    send_selection(&mut card, 31_000, &[0xF4, 0x00]);
    assert_eq!(card.busy_until(), None);

    // 0xF4 with 2 trailing bytes (values ignored) erases entire card in 100,000 us
    let rx = send_selection(&mut card, 40_000, &[0xF4, 0x12, 0x34]);
    assert_eq!(rx, vec![0xFF, 0xFF, 0xFF]);
    assert_eq!(card.busy_until(), Some(140_000));
    assert_eq!(card.image()[0x4000], 0x55);

    card.advance(139_999);
    assert_eq!(card.busy_until(), Some(140_000));
    card.advance(140_000);
    assert_eq!(card.busy_until(), None);
    assert!(card.changed());
    assert!(card.image().iter().all(|&b| b == 0xFF));
}

#[test]
fn busy_behaviour_for_every_command_and_completion_via_other_methods() {
    let mut card = fresh_card(4);

    // Enable interrupts so we also check remembered interrupt edge
    send_selection(&mut card, 0, &[0x81, 0x01]);

    // Start a sector erase of sector 5 (0xA000..0xC000) at t=1000 -> ends at 11_000
    send_selection(&mut card, 1_000, &[0xF1, 0x00, 0x50]);
    assert_eq!(card.busy_until(), Some(11_000));

    // While busy: 0x00 works
    let rx = send_selection(&mut card, 2_000, &[0x00, 0x00, 0, 0, 0, 0, 0]);
    assert_eq!(rx, vec![0xFF, 0xFF, 0x00, 0x00, 0x00, 0x04, 0xFF]);

    // While busy: 0x83 works and reports 0xC0
    let rx = send_selection(&mut card, 2_000, &[0x83, 0x00, 0x00, 0x00]);
    assert_eq!(rx, vec![0xFF, 0xFF, 0xC0, 0xC0]);

    // While busy: EVERY other command is ignored for its whole selection
    assert_eq!(
        send_selection(&mut card, 2_000, &[0x85, 0, 0, 0]),
        vec![0xFF; 4]
    );
    assert_eq!(
        send_selection(&mut card, 2_000, &[0x52, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
        vec![0xFF; 11]
    );
    // 0x81 0x00 ignored while busy -> interrupts remain enabled
    assert_eq!(
        send_selection(&mut card, 2_000, &[0x81, 0x00]),
        vec![0xFF, 0xFF]
    );
    assert_eq!(
        send_selection(&mut card, 2_000, &[0x87, 0x00]),
        vec![0xFF, 0xFF]
    );
    assert_eq!(
        send_selection(&mut card, 2_000, &[0x88, 0x00]),
        vec![0xFF, 0xFF]
    );
    assert_eq!(send_selection(&mut card, 2_000, &[0x89]), vec![0xFF]);
    // Write/erase commands ignored while busy -> busy_until unchanged
    send_selection(&mut card, 2_000, &[0xF1, 0x00, 0x00]);
    send_selection(&mut card, 2_000, &[0xF2, 0, 0, 0, 0, 0x42]);
    send_selection(&mut card, 2_000, &[0xF4, 0, 0]);
    assert_eq!(card.busy_until(), Some(11_000));

    // Ignored command started while busy stays ignored for its WHOLE selection even if op finishes mid-selection
    card.select(10_500);
    assert_eq!(card.exchange(10_500, 0x52), 0xFF);
    for _ in 0..8 {
        assert_eq!(card.exchange(10_500, 0x00), 0xFF);
    }
    // Cross end time (11_000) during the ignored 0x52 selection!
    assert_eq!(card.exchange(11_000, 0x00), 0xFF); // still ignored for this selection!
    assert_eq!(card.busy_until(), None); // op DID take effect at t=11_000!
    assert!(card.interrupt_pending()); // interrupt became pending (0x81 0x00 was ignored!)
    card.deselect(11_000);
    // Next `advance` returns true once because the interrupt was raised during `exchange`!
    assert!(card.advance(11_000));
    assert!(!card.advance(11_000));

    // 0x83 transitions from 0xC0 to 0x41 mid-selection when the operation finishes!
    send_selection(&mut card, 12_000, &[0xF2, 0, 0, 0, 0, 0x99]); // ends at 13_000
    card.select(12_500);
    assert_eq!(card.exchange(12_500, 0x83), 0xFF);
    assert_eq!(card.exchange(12_500, 0x00), 0xFF);
    assert_eq!(card.exchange(12_999, 0x00), 0xC0);
    assert_eq!(card.exchange(13_000, 0x00), 0x41);
    assert_eq!(card.image()[0], 0x99);
    card.deselect(13_000);
    assert!(card.advance(13_000));
    assert!(!card.advance(13_000));
}

#[test]
fn interrupt_rules() {
    let mut card = fresh_card(4);
    assert!(!card.interrupt_pending());

    // Power-up: interrupt disabled -> op end does not raise interrupt
    send_selection(&mut card, 0, &[0xF2, 0, 0, 0, 0, 0x01]);
    assert!(!card.advance(1_000));
    assert!(!card.interrupt_pending());

    // 0x81 without second byte has no effect
    send_selection(&mut card, 1_000, &[0x81]);
    send_selection(&mut card, 1_000, &[0xF2, 0, 0, 0, 0, 0x02]);
    assert!(!card.advance(2_000));
    assert!(!card.interrupt_pending());

    // 0x81 with bit 0 set takes effect on byte 2 (extra bytes in same selection ignored!)
    card.select(2_000);
    assert_eq!(card.exchange(2_000, 0x81), 0xFF);
    assert_eq!(card.exchange(2_000, 0x01), 0xFF);
    assert_eq!(card.exchange(2_000, 0x00), 0xFF); // 3rd byte must NOT disable it
    card.deselect(2_000);

    send_selection(&mut card, 2_000, &[0xF2, 0, 0, 0, 0, 0x03]);
    assert!(card.advance(3_000));
    assert!(card.interrupt_pending());
    assert!(!card.advance(3_001));
    assert!(card.interrupt_pending());

    // 0x89 clears pending interrupt immediately on its first byte, without disabling future interrupts
    card.select(3_100);
    assert_eq!(card.exchange(3_100, 0x89), 0xFF);
    assert!(!card.interrupt_pending());
    card.deselect(3_100);

    // Another op still raises interrupt because 0x89 did not disable it
    send_selection(&mut card, 3_200, &[0xF2, 0, 0, 0, 0, 0x04]);
    assert!(card.advance(4_200));
    assert!(card.interrupt_pending());

    // 0x81 with bit 0 clear (e.g. 0xFE) takes effect on byte 2: disables AND clears pending
    card.select(4_300);
    assert_eq!(card.exchange(4_300, 0x81), 0xFF);
    assert!(card.interrupt_pending()); // not cleared yet on byte 1
    assert_eq!(card.exchange(4_300, 0xFE), 0xFF);
    assert!(!card.interrupt_pending()); // cleared on byte 2
    card.deselect(4_300);

    // Subsequent op does not raise interrupt
    send_selection(&mut card, 4_400, &[0xF2, 0, 0, 0, 0, 0x05]);
    assert!(!card.advance(5_400));
    assert!(!card.interrupt_pending());
}

#[test]
fn counts_clone_equality_serde_and_backwards_time() {
    fn assert_serde<T: serde::Serialize + for<'de> serde::Deserialize<'de>>() {}
    assert_serde::<Card>();

    let mut card = fresh_card(4);

    // Empty selection does not count
    card.select(0);
    card.deselect(0);
    assert_eq!(card.counts(), &[]);

    // Order of first use, including ignored commands while busy
    send_selection(&mut card, 0, &[0x85, 0, 0, 0]);
    send_selection(&mut card, 0, &[0x00, 0, 0, 0, 0, 0]);
    send_selection(&mut card, 0, &[0x85, 0, 0, 0]);
    send_selection(&mut card, 100, &[0xF1, 0x00, 0x50]); // busy until 10_100
    send_selection(&mut card, 200, &[0x52, 0, 0, 0, 0]); // ignored while busy, still counted
    send_selection(&mut card, 200, &[0xAB]); // unknown & ignored while busy, still counted
    send_selection(&mut card, 200, &[0x83, 0, 0]);
    assert_eq!(
        card.counts(),
        &[
            (0x85, 2),
            (0x00, 1),
            (0xF1, 1),
            (0x52, 1),
            (0xAB, 1),
            (0x83, 1)
        ]
    );

    // Clone equality mid-operation and mid-selection
    card.select(500);
    assert_eq!(card.exchange(500, 0x83), 0xFF);
    let cloned = card.clone();
    assert_eq!(card, cloned);

    // Advancing the clone diverges from the original, then advancing original matches again
    let mut clone2 = card.clone();
    clone2.deselect(500);
    clone2.advance(10_100);
    assert_ne!(card, clone2);
    card.deselect(500);
    card.advance(10_100);
    assert_eq!(card, clone2);

    // Backwards time: treated as no time passed, never panics
    send_selection(&mut card, 20_000, &[0xF2, 0, 0, 0, 0, 0x77]); // ends at 21_000
    assert_eq!(card.busy_until(), Some(21_000));
    assert!(!card.advance(0)); // backwards -> treated as 20_000
    assert!(!card.advance(19_999));
    assert_eq!(card.busy_until(), Some(21_000));
    assert!(!card.advance(21_000));
    assert_eq!(card.busy_until(), None);
    assert_eq!(card.image()[0], 0x77);

    // Near u64::MAX must not panic
    send_selection(&mut card, u64::MAX - 10, &[0xF4, 0, 0]);
    assert_eq!(card.busy_until(), Some(u64::MAX));
    card.advance(u64::MAX);
    assert_eq!(card.busy_until(), None);
}

#[test]
fn deterministic_random_traffic_no_panic() {
    let mut card = fresh_card(4);
    let mut state = 0x1234_5678_9ABC_DEF0u64;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    let mut now = 0u64;
    let cmds = [
        0x00, 0x52, 0x81, 0x83, 0x85, 0x87, 0x88, 0x89, 0xF1, 0xF2, 0xF4, 0xFF,
    ];

    for _ in 0..2_000 {
        let r = next_u64();
        // Mix forward jumps, zero steps, and occasional backwards timestamps
        match r & 7 {
            0 => now = now.saturating_sub((r >> 8) & 0xFFFF),
            1 => {}
            _ => now = now.saturating_add((r >> 8) & 0x3FFF),
        }
        match (r >> 3) & 7 {
            0 => card.select(now),
            1 => card.deselect(now),
            2 => {
                let _ = card.advance(now);
            }
            3 => {
                let _ = card.changed();
                let _ = card.busy_until();
                let _ = card.interrupt_pending();
                let _ = card.counts();
            }
            _ => {
                card.select(now);
                let cmd = cmds[((r >> 16) as usize) % cmds.len()];
                let _ = card.exchange(now, cmd);
                let extra = ((r >> 24) as usize) % 200;
                for _ in 0..extra {
                    let b = (next_u64() & 0xFF) as u8;
                    let _ = card.exchange(now, b);
                }
                if (next_u64() & 3) != 0 {
                    card.deselect(now);
                }
            }
        }
    }
}
