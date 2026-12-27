#![cfg_attr(test, allow(clippy::unwrap_used))]

use alchemii_extension::{Block, ClassicButtons, Input, KeySource, Kind, Port, Tables};

fn no_keys() -> KeySource<'static> {
    &|_| None
}

fn decrypt_facts(encrypted: u8, addr: usize, tables: &Tables) -> u8 {
    let idx = addr & 7;
    (encrypted ^ tables.0[idx]).wrapping_add(tables.1[idx])
}

#[test]
fn empty_port_errors_and_stream() {
    let mut port = Port::new();
    assert!(!port.present());
    assert_eq!(port.unknown_keys(), 0);
    assert_eq!(port.take_status_event(), None);

    let mut buf = [0xAA; 6];
    assert_eq!(port.read(Block::Standard, 0, &mut buf, no_keys()), Err(7));
    assert_eq!(port.read(Block::Motion, 0, &mut buf, no_keys()), Err(7));
    assert_eq!(port.read(Block::Standard, 0, &mut [], no_keys()), Err(7));
    assert_eq!(port.write(Block::Standard, 0, &[]), Err(7));
    assert_eq!(port.write(Block::Standard, 0, &[0x55]), Err(7));
    assert_eq!(port.write(Block::Motion, 0, &[0x55]), Err(7));
    // Read error leaves output buffer untouched.
    assert_eq!(buf, [0xAA; 6]);

    port.stream(&mut buf, no_keys());
    assert_eq!(buf, [0x00; 6]);
}

#[test]
fn bounds_and_empty_ops() {
    let mut port = Port::new();
    port.plug(Kind::Nunchuk, false);
    assert_eq!(port.take_status_event(), Some(true));
    assert!(port.present());

    // Empty read/write succeed without effect when block answers.
    assert_eq!(port.read(Block::Standard, 0xFF, &mut [], no_keys()), Ok(()));
    assert_eq!(port.write(Block::Standard, 0xFF, &[]), Ok(()));

    // Exact end of block succeeds (0xFF, len 1; 0x00, len 256).
    let mut one = [0u8; 1];
    assert_eq!(
        port.read(Block::Standard, 0xFF, &mut one, no_keys()),
        Ok(())
    );
    assert_eq!(one, [0xFF]);
    let mut full = [0u8; 256];
    assert_eq!(
        port.read(Block::Standard, 0x00, &mut full, no_keys()),
        Ok(())
    );

    // Crossing end of block gives error 8 without modifying state or output.
    let mut two = [0x42; 2];
    assert_eq!(
        port.read(Block::Standard, 0xFF, &mut two, no_keys()),
        Err(8)
    );
    assert_eq!(two, [0x42; 2]);
    let mut too_big = [0u8; 257];
    assert_eq!(
        port.read(Block::Standard, 0x00, &mut too_big, no_keys()),
        Err(8)
    );
    assert_eq!(port.write(Block::Standard, 0xFF, &[0x11, 0x22]), Err(8));
    assert_eq!(port.write(Block::Standard, 0xF0, &[0x55; 17]), Err(8));

    // The rejected write covering 0xF0 did not initialise the extension.
    let mut id = [0u8; 6];
    port.read(Block::Standard, 0xFA, &mut id, no_keys())
        .unwrap();
    assert_eq!(id, [0xFF; 6]);
}

#[test]
fn plug_events_and_queue_cap() {
    let mut port = Port::new();

    // Plugging same state produces no event.
    port.plug(Kind::None, false);
    assert_eq!(port.take_status_event(), None);

    port.plug(Kind::Nunchuk, false);
    port.plug(Kind::Nunchuk, false);
    assert_eq!(port.take_status_event(), Some(true));
    assert_eq!(port.take_status_event(), None);

    // Register changes are cleared when plug changes standard block.
    port.write(Block::Standard, 0xF0, &[0x55]).unwrap();
    port.write(Block::Standard, 0x50, &[0x12]).unwrap();
    port.plug(Kind::Classic, false);
    assert_eq!(port.take_status_event(), Some(true));
    let mut check = [0u8; 1];
    port.read(Block::Standard, 0x50, &mut check, no_keys())
        .unwrap();
    assert_eq!(check, [0xFF]);
    let mut id = [0u8; 6];
    port.read(Block::Standard, 0xFA, &mut id, no_keys())
        .unwrap();
    assert_eq!(id, [0xFF; 6]); // off again

    // Push 10 events: oldest 2 discarded, remaining 8 kept in order.
    let sequence = [
        Kind::None,    // false (discarded)
        Kind::Nunchuk, // true  (discarded)
        Kind::None,    // false
        Kind::Classic, // true
        Kind::None,    // false
        Kind::Nunchuk, // true
        Kind::Classic, // true
        Kind::None,    // false
        Kind::Nunchuk, // true
        Kind::None,    // false
    ];
    for kind in sequence {
        port.plug(kind, false);
    }
    let expected = [false, true, false, true, true, false, true, false];
    for exp in expected {
        assert_eq!(port.take_status_event(), Some(exp));
    }
    assert_eq!(port.take_status_event(), None);
}

#[test]
fn initialisations_and_identities() {
    // 0x00 to 0xFB alone does not initialise.
    let mut port = Port::new();
    port.plug(Kind::Nunchuk, false);
    port.write(Block::Standard, 0xFB, &[0x00]).unwrap();
    let mut id = [0u8; 6];
    port.read(Block::Standard, 0xFA, &mut id, no_keys())
        .unwrap();
    assert_eq!(id, [0xFF; 6]);

    // While off, data reads 0xFF and stream gives 0xFF data + 0x00 filler.
    let mut data = [0u8; 6];
    port.read(Block::Standard, 0x00, &mut data, no_keys())
        .unwrap();
    assert_eq!(data, [0xFF; 6]);
    port.read(Block::Standard, 0x08, &mut data, no_keys())
        .unwrap();
    assert_eq!(data, [0xFF; 6]);
    let mut streamed = [0xAA; 10];
    port.stream(&mut streamed, no_keys());
    assert_eq!(streamed, [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0]);

    // 0x55 to 0xF0 alone initialises plain.
    port.write(Block::Standard, 0xF0, &[0x55]).unwrap();
    port.read(Block::Standard, 0xFA, &mut id, no_keys())
        .unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA4, 0x20, 0x00, 0x00]);

    // Nunchuk ignores writes to its identity.
    port.write(Block::Standard, 0xFA, &[1, 2, 3, 4, 5, 6])
        .unwrap();
    port.read(Block::Standard, 0xFA, &mut id, no_keys())
        .unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA4, 0x20, 0x00, 0x00]);

    // Multi-byte write covering 0xF0 and 0xFB initialises plain.
    let mut port2 = Port::new();
    port2.plug(Kind::Classic, false);
    let mut block = [0xFF; 12];
    block[0] = 0x55; // 0xF0
    block[11] = 0x00; // 0xFB
    port2.write(Block::Standard, 0xF0, &block).unwrap();
    port2
        .read(Block::Standard, 0xFA, &mut id, no_keys())
        .unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA4, 0x20, 0x01, 0x01]);

    // Classic accepts 1, 2, 3 at 0xFE and ignores other values and other identity bytes.
    port2
        .write(Block::Standard, 0xFA, &[9, 9, 9, 9, 2, 9])
        .unwrap();
    port2
        .read(Block::Standard, 0xFA, &mut id, no_keys())
        .unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA4, 0x20, 0x02, 0x01]);
    port2.write(Block::Standard, 0xFE, &[0]).unwrap();
    port2.write(Block::Standard, 0xFE, &[4]).unwrap();
    port2
        .read(Block::Standard, 0xFA, &mut id, no_keys())
        .unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA4, 0x20, 0x02, 0x01]);
    port2.write(Block::Standard, 0xFE, &[3]).unwrap();
    port2
        .read(Block::Standard, 0xFA, &mut id, no_keys())
        .unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA4, 0x20, 0x03, 0x01]);
}

#[test]
fn zero_key_and_custom_key_transforms() {
    // Old init: single 0x00 byte to 0x40 => keyed with 16 zero bytes (tables all 0x97).
    let mut port = Port::new();
    port.plug(Kind::Nunchuk, false);
    port.write(Block::Standard, 0x40, &[0x00]).unwrap();

    // Check identity at 0xFA..=0xFF: plain [0x00, 0x00, 0xA4, 0x20, 0x00, 0x00]
    // sent = (plain - 0x97) ^ 0x97:
    // 0x00 -> (0x69) ^ 0x97 = 0xFE
    // 0xA4 -> (0x0D) ^ 0x97 = 0x9A
    // 0x20 -> (0x89) ^ 0x97 = 0x1E
    let mut id = [0u8; 6];
    port.read(Block::Standard, 0xFA, &mut id, no_keys())
        .unwrap();
    assert_eq!(id, [0xFE, 0xFE, 0x9A, 0x1E, 0xFE, 0xFE]);
    assert_eq!(port.unknown_keys(), 0);

    // Verify every offset mod 8 with a non-trivial pair of tables using facts decryption formula.
    let key: [u8; 16] = [
        0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87, 0x98, 0xA9, 0xBA, 0xCB, 0xDC, 0xED, 0xFE,
        0x0F,
    ];
    let tables: Tables = (
        [0x13, 0x27, 0x4B, 0x8F, 0xC5, 0x6A, 0xD1, 0x3E],
        [0x91, 0x04, 0x77, 0xE2, 0x58, 0xB9, 0x33, 0xAC],
    );
    let source = |k: &[u8; 16]| if *k == key { Some(tables) } else { None };

    // Write 0xAA to 0xF0, then key in 6, 6, 4 byte writes.
    port.write(Block::Standard, 0xF0, &[0xAA]).unwrap();
    port.write(Block::Standard, 0x40, &key[0..6]).unwrap();
    port.write(Block::Standard, 0x46, &key[6..12]).unwrap();
    port.write(Block::Standard, 0x4C, &key[12..16]).unwrap();

    // Write distinct known values at offsets 0x60..=0x67 (all 8 offsets mod 8).
    let plain = [0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77];
    port.write(Block::Standard, 0x60, &plain).unwrap();

    let mut enc = [0u8; 8];
    port.read(Block::Standard, 0x60, &mut enc, &source).unwrap();
    // Hand-computed: ((plain - t2) ^ t1)
    // i=0: (0x00 - 0x91 = 0x6F) ^ 0x13 = 0x7C
    // i=1: (0x11 - 0x04 = 0x0D) ^ 0x27 = 0x2A
    // i=2: (0x22 - 0x77 = 0xAB) ^ 0x4B = 0xE0
    // i=3: (0x33 - 0xE2 = 0x51) ^ 0x8F = 0xDE
    // i=4: (0x44 - 0x58 = 0xEC) ^ 0xC5 = 0x29
    // i=5: (0x55 - 0xB9 = 0x9C) ^ 0x6A = 0xF6
    // i=6: (0x66 - 0x33 = 0x33) ^ 0xD1 = 0xE2
    // i=7: (0x77 - 0xAC = 0xCB) ^ 0x3E = 0xF5
    assert_eq!(enc, [0x7C, 0x2A, 0xE0, 0xDE, 0x29, 0xF6, 0xE2, 0xF5]);
    for i in 0..8 {
        assert_eq!(decrypt_facts(enc[i], 0x60 + i, &tables), plain[i]);
    }

    // Stream transforms data bytes AND filler zeros by register offset (starting at offset 8).
    let mut streamed = [0u8; 10];
    port.stream(&mut streamed, &source);
    let expected_plain = [0x80, 0x80, 0x80, 0x80, 0xB2, 0x03, 0x00, 0x00, 0x00, 0x00];
    for i in 0..10 {
        assert_eq!(
            decrypt_facts(streamed[i], 8 + i, &tables),
            expected_plain[i]
        );
    }
    // Check filler bytes specifically: offset 14 (mod 8 = 6) and 15 (mod 8 = 7) and 16 (mod 8 = 0).
    // 0x00 at mod 6: (0x00 - 0x33 = 0xCD) ^ 0xD1 = 0x1C
    // 0x00 at mod 7: (0x00 - 0xAC = 0x54) ^ 0x3E = 0x6A
    // 0x00 at mod 0: (0x00 - 0x91 = 0x6F) ^ 0x13 = 0x7C
    // 0x00 at mod 1: (0x00 - 0x04 = 0xFC) ^ 0x27 = 0xDB
    assert_eq!(&streamed[6..10], &[0x1C, 0x6A, 0x7C, 0xDB]);
    assert_eq!(port.unknown_keys(), 0);

    // Without a matching key source: bytes sent untransformed, unknown_keys incremented once per op.
    let mut raw_read = [0u8; 8];
    port.read(Block::Standard, 0x60, &mut raw_read, no_keys())
        .unwrap();
    assert_eq!(raw_read, plain);
    assert_eq!(port.unknown_keys(), 1);

    let mut raw_stream = [0u8; 10];
    port.stream(&mut raw_stream, no_keys());
    assert_eq!(raw_stream, expected_plain);
    assert_eq!(port.unknown_keys(), 2);

    // Empty read does not increment unknown_keys.
    port.read(Block::Standard, 0x60, &mut [], no_keys())
        .unwrap();
    assert_eq!(port.unknown_keys(), 2);

    // 16-byte single write of key after 0xAA works identically, and switching to 0x55 disables keying.
    let mut port2 = Port::new();
    port2.plug(Kind::Nunchuk, false);
    port2.write(Block::Standard, 0xF0, &[0xAA]).unwrap();
    port2.write(Block::Standard, 0x40, &key).unwrap();
    port2.write(Block::Standard, 0x60, &plain).unwrap();
    let mut enc2 = [0u8; 8];
    port2
        .read(Block::Standard, 0x60, &mut enc2, &source)
        .unwrap();
    assert_eq!(enc2, enc);

    port2.write(Block::Standard, 0xF0, &[0x55]).unwrap();
    // Writing to 0x40 while Plain (without 0xAA) does not re-enable keying.
    port2.write(Block::Standard, 0x40, &key).unwrap();
    port2
        .read(Block::Standard, 0x60, &mut enc2, &source)
        .unwrap();
    assert_eq!(enc2, plain);
}

#[test]
fn nunchuk_layout_calibration_and_edge_inputs() {
    let mut port = Port::new();
    port.plug(Kind::Nunchuk, false);
    port.write(Block::Standard, 0xF0, &[0x55]).unwrap();

    // Calibration at 0x20..=0x2F and repeated at 0x30..=0x3F.
    let expected_cal: [u8; 16] = [
        0x80, 0x80, 0x80, 0x00, 0xB2, 0xB2, 0xB2, 0x00, 0xE4, 0x1C, 0x80, 0xE4, 0x1C, 0x80, 0xEB,
        0x40,
    ];
    let mut cal = [0u8; 32];
    port.read(Block::Standard, 0x20, &mut cal, no_keys())
        .unwrap();
    assert_eq!(&cal[0..16], &expected_cal);
    assert_eq!(&cal[16..32], &expected_cal);
    // Verify checksum rule directly.
    let sum: u8 = expected_cal[..14]
        .iter()
        .fold(0u8, |acc, &b| acc.wrapping_add(b));
    assert_eq!(sum.wrapping_add(0x55), expected_cal[14]);
    assert_eq!(expected_cal[14].wrapping_add(0x55), expected_cal[15]);

    // Every field with a distinct bit pattern:
    // stick X = 0.37 -> 165 (0xA5), stick Y = -0.38 -> 90 (0x5A)
    // ax = 365 (0x5B, low 01), ay = 658 (0xA4, low 10), az = 823 (0xCD, low 11)
    // Z pressed (bit 0 = 1 -> wire bit 0 = 0), C released (bit 1 = 0 -> wire bit 1 = 1)
    // byte 5 = (11 << 6) | (10 << 4) | (01 << 2) | 10 = 0xE6
    let input = Input {
        stick: [0.37, -0.38],
        acceleration: [-0.735, 0.73, 1.555],
        nunchuk_buttons: 0x01,
        ..Input::default()
    };
    port.set_input(input);

    let mut lo = [0u8; 6];
    let mut hi = [0u8; 6];
    let mut st = [0u8; 8];
    port.read(Block::Standard, 0x00, &mut lo, no_keys())
        .unwrap();
    port.read(Block::Standard, 0x08, &mut hi, no_keys())
        .unwrap();
    port.stream(&mut st, no_keys());
    assert_eq!(lo, [0xA5, 0x5A, 0x5B, 0xA4, 0xCD, 0xE6]);
    assert_eq!(hi, lo);
    assert_eq!(st, [0xA5, 0x5A, 0x5B, 0xA4, 0xCD, 0xE6, 0x00, 0x00]);

    // C pressed only -> byte 5 low bits 01 -> 0xE5; both -> 0xE4; none -> 0xE7.
    for (btns, b5) in [(0x02, 0xE5), (0x03, 0xE4), (0x00, 0xE7)] {
        port.set_input(Input {
            nunchuk_buttons: btns,
            ..input
        });
        port.read(Block::Standard, 0x08, &mut hi, no_keys())
            .unwrap();
        assert_eq!(hi[5], b5);
    }

    // NaN keeps previous values; exact halves round away from zero (distinguishing from ties-to-even); infinities clamp.
    port.set_input(Input {
        stick: [0.125, -0.125],
        acceleration: [0.0625, -0.0625, f32::NAN],
        nunchuk_buttons: 0,
        ..Input::default()
    });
    port.read(Block::Standard, 0x08, &mut hi, no_keys())
        .unwrap();
    // sx = 128 + round(12.5) = 128 + 13 = 141 (0x8D)
    // sy = 128 + round(-12.5) = 128 - 13 = 115 (0x73)
    // ax = round(512.0 + 12.5) = round(524.5) = 525 (0x83, low 01)
    // ay = round(512.0 - 12.5) = round(499.5) = 500 (0x7D, low 00)
    // az kept at 823 (0xCD, low 11)
    // b5 = (11 << 6) | (00 << 4) | (01 << 2) | 11 = 0xC7
    assert_eq!(hi, [0x8D, 0x73, 0x83, 0x7D, 0xCD, 0xC7]);

    port.set_input(Input {
        stick: [f32::INFINITY, f32::NEG_INFINITY],
        acceleration: [f32::INFINITY, f32::NEG_INFINITY, 10.0],
        nunchuk_buttons: 0,
        ..Input::default()
    });
    port.read(Block::Standard, 0x08, &mut hi, no_keys())
        .unwrap();
    assert_eq!(hi, [0xFF, 0x00, 0xFF, 0x00, 0xFF, 0xCF]);
}

#[test]
fn classic_formats_buttons_and_calibration() {
    let mut port = Port::new();
    port.plug(Kind::Classic, false);
    port.write(Block::Standard, 0xF0, &[0x55]).unwrap();

    // Calibration at 0x20..=0x2F and 0x30..=0x3F.
    let expected_cal: [u8; 16] = [
        0xE6, 0x1A, 0x80, 0xE6, 0x1A, 0x80, 0xE6, 0x1A, 0x80, 0xE6, 0x1A, 0x80, 0x00, 0x00, 0x55,
        0xAA,
    ];
    let mut cal = [0u8; 32];
    port.read(Block::Standard, 0x20, &mut cal, no_keys())
        .unwrap();
    assert_eq!(&cal[0..16], &expected_cal);
    assert_eq!(&cal[16..32], &expected_cal);
    let sum: u8 = expected_cal[..14]
        .iter()
        .fold(0u8, |acc, &b| acc.wrapping_add(b));
    assert_eq!(sum.wrapping_add(0x55), expected_cal[14]);
    assert_eq!(expected_cal[14].wrapping_add(0x55), expected_cal[15]);

    let buttons = ClassicButtons::RIGHT
        | ClassicButtons::LEFT_CLICK
        | ClassicButtons::HOME
        | ClassicButtons::RIGHT_CLICK
        | ClassicButtons::ZL
        | ClassicButtons::Y
        | ClassicButtons::X
        | ClassicButtons::UP;

    // lx = 747 (0x2EB), ly = 309 (0x135), rx = 882 (0x372), ry = 116 (0x074)
    // lt = 181 (0xB5), rt = 75 (0x4B)
    let input = Input {
        left: [235.0 / 408.0, -203.0 / 408.0],
        right: [370.0 / 408.0, -396.0 / 408.0],
        triggers: [181.0 / 255.0, 75.0 / 255.0],
        classic_buttons: buttons,
        ..Input::default()
    };
    port.set_input(input);

    // Format 1 (default, 6 bytes)
    let f1_expected = [0xEE, 0x53, 0xC3, 0xC9, 0x55, 0x56];
    let mut buf6 = [0u8; 6];
    port.read(Block::Standard, 0x00, &mut buf6, no_keys())
        .unwrap();
    assert_eq!(buf6, f1_expected);
    port.read(Block::Standard, 0x08, &mut buf6, no_keys())
        .unwrap();
    assert_eq!(buf6, f1_expected);
    let mut st = [0xAA; 10];
    port.stream(&mut st, no_keys());
    assert_eq!(&st[..6], &f1_expected);
    assert_eq!(&st[6..], &[0, 0, 0, 0]);

    // Format 2 (9 bytes; 0x00..=0x07 is first 8 bytes, 0x08..=0x10 is all 9 bytes with 0x08 taking precedence)
    port.write(Block::Standard, 0xFE, &[2]).unwrap();
    let f2_expected = [0xBA, 0xDC, 0x4D, 0x1D, 0x1B, 0xB5, 0x4B, 0x55, 0x56];
    let mut buf18 = [0u8; 18];
    port.read(Block::Standard, 0x00, &mut buf18, no_keys())
        .unwrap();
    assert_eq!(&buf18[0..8], &f2_expected[0..8]);
    assert_eq!(&buf18[8..17], &f2_expected);
    assert_eq!(buf18[17], 0xFF);
    let mut st11 = [0xAA; 11];
    port.stream(&mut st11, no_keys());
    assert_eq!(&st11[..9], &f2_expected);
    assert_eq!(&st11[9..], &[0, 0]);

    // Format 3 (8 bytes; 0x00..=0x07 and 0x08..=0x0F)
    port.write(Block::Standard, 0xFE, &[3]).unwrap();
    let f3_expected = [0xBA, 0xDC, 0x4D, 0x1D, 0xB5, 0x4B, 0x55, 0x56];
    let mut buf16 = [0u8; 16];
    port.read(Block::Standard, 0x00, &mut buf16, no_keys())
        .unwrap();
    assert_eq!(&buf16[0..8], &f3_expected);
    assert_eq!(&buf16[8..16], &f3_expected);
    let mut st10 = [0xAA; 10];
    port.stream(&mut st10, no_keys());
    assert_eq!(&st10[..8], &f3_expected);
    assert_eq!(&st10[8..], &[0, 0]);

    // Check every individual ClassicButtons constant in Format 1.
    port.write(Block::Standard, 0xFE, &[1]).unwrap();
    let all_buttons = [
        (ClassicButtons::RIGHT, 0x7F, 0xFF),
        (ClassicButtons::DOWN, 0xBF, 0xFF),
        (ClassicButtons::LEFT_CLICK, 0xDF, 0xFF),
        (ClassicButtons::MINUS, 0xEF, 0xFF),
        (ClassicButtons::HOME, 0xF7, 0xFF),
        (ClassicButtons::PLUS, 0xFB, 0xFF),
        (ClassicButtons::RIGHT_CLICK, 0xFD, 0xFF),
        (ClassicButtons::ZL, 0xFF, 0x7F),
        (ClassicButtons::B, 0xFF, 0xBF),
        (ClassicButtons::Y, 0xFF, 0xDF),
        (ClassicButtons::A, 0xFF, 0xEF),
        (ClassicButtons::X, 0xFF, 0xF7),
        (ClassicButtons::ZR, 0xFF, 0xFB),
        (ClassicButtons::LEFT, 0xFF, 0xFD),
        (ClassicButtons::UP, 0xFF, 0xFE),
    ];
    for (mask, exp4, exp5) in all_buttons {
        port.set_input(Input {
            classic_buttons: mask,
            ..Input::default()
        });
        port.read(Block::Standard, 0x08, &mut buf6, no_keys())
            .unwrap();
        assert_eq!((buf6[4], buf6[5]), (exp4, exp5));
    }
    // Setting unused bit 8 does not clear constant 1 in byte 4 bit 0.
    port.set_input(Input {
        classic_buttons: 0xFFFF,
        ..Input::default()
    });
    port.read(Block::Standard, 0x08, &mut buf6, no_keys())
        .unwrap();
    assert_eq!((buf6[4], buf6[5]), (0x01, 0x00));
}
