use alchemii_accelerator::{Accelerator, Memory, Overflow};
use std::collections::BTreeMap;

#[derive(Debug, Default, PartialEq, Eq)]
struct Bytes(BTreeMap<u32, u8>);

impl Bytes {
    fn put(&mut self, address: u32, value: u8) {
        self.0.insert(address, value);
    }

    fn put_word(&mut self, address: u32, value: u16) {
        self.put(address, (value >> 8) as u8);
        self.put(address + 1, value as u8);
    }
}

impl Memory for Bytes {
    fn read(&self, address: u32) -> u8 {
        self.0.get(&address).copied().unwrap_or(0)
    }

    fn write(&mut self, address: u32, value: u8) {
        self.put(address, value);
    }
}

fn set_addresses(accelerator: &mut Accelerator, start: u32, end: u32, current: u32) {
    accelerator.write(0xFFD4, (start >> 16) as u16, &mut Bytes::default());
    accelerator.write(0xFFD5, start as u16, &mut Bytes::default());
    accelerator.write(0xFFD6, (end >> 16) as u16, &mut Bytes::default());
    accelerator.write(0xFFD7, end as u16, &mut Bytes::default());
    accelerator.write(0xFFD8, (current >> 16) as u16, &mut Bytes::default());
    accelerator.write(0xFFD9, current as u16, &mut Bytes::default());
}

fn current(accelerator: &mut Accelerator) -> u32 {
    let high = accelerator.read(0xFFD8, &Bytes::default()).0;
    let low = accelerator.read(0xFFD9, &Bytes::default()).0;
    (u32::from(high) << 16) | u32::from(low)
}

#[test]
fn ownership_and_unmapped_accesses() {
    for address in 0..=u16::MAX {
        let expected = (0xFFA0..=0xFFAF).contains(&address) || (0xFFD1..=0xFFDF).contains(&address);
        assert_eq!(
            Accelerator::owns(address),
            expected,
            "address {address:#06X}"
        );
    }

    let mut accelerator = Accelerator::default();
    let mut memory = Bytes::default();
    for address in [0, 0xFFAF + 1, 0xFFD0, 0xFFE0, 0xFFFF] {
        assert_eq!(accelerator.read(address, &memory), (0, None));
        assert_eq!(accelerator.write(address, 0xABCD, &mut memory), None);
    }
    assert!(memory.0.is_empty());
    assert_eq!(accelerator, Accelerator::default());
    assert_eq!(Overflow::RawRead.level(), 3);
    assert_eq!(Overflow::RawWrite.level(), 4);
    assert_eq!(Overflow::Sample.level(), 5);
}

#[test]
fn every_stored_register_round_trips() {
    let mut accelerator = Accelerator::default();
    let mut memory = Bytes::default();
    let stored = (0xFFA0..=0xFFAF)
        .chain(0xFFD1..=0xFFDF)
        .filter(|address| *address != 0xFFD3 && *address != 0xFFDD)
        .collect::<Vec<_>>();
    for address in stored {
        assert_eq!(accelerator.read(address, &memory), (0, None));
    }

    for address in 0xFFA0..=0xFFAF {
        let value = 0x8100 + (address - 0xFFA0);
        assert_eq!(accelerator.write(address, value, &mut memory), None);
        assert_eq!(accelerator.read(address, &memory), (value, None));
    }

    let values = [
        (0xFFD1, 0x1234),
        (0xFFD2, 0x5678),
        (0xFFD4, 0x9ABC),
        (0xFFD5, 0xDEF0),
        (0xFFD6, 0x1357),
        (0xFFD7, 0x2468),
        (0xFFD8, 0xFEDC),
        (0xFFD9, 0xBA98),
        (0xFFDA, 0xFEDC),
        (0xFFDB, 0x8123),
        (0xFFDC, 0x7456),
        (0xFFDE, 0x9ABC),
        (0xFFDF, 0xDEF0),
    ];
    for (address, value) in values {
        assert_eq!(accelerator.write(address, value, &mut memory), None);
        assert_eq!(accelerator.read(address, &memory), (value, None));
    }
    assert_eq!(current(&mut accelerator), 0xFEDC_BA98);

    accelerator.write(0xFFD5, 0x0001, &mut memory);
    assert_eq!(accelerator.read(0xFFD4, &memory), (0x9ABC, None));
    accelerator.write(0xFFD4, 0x1111, &mut memory);
    assert_eq!(accelerator.read(0xFFD5, &memory), (0x0001, None));
    assert_eq!(accelerator.read(0xFFD6, &memory), (0x1357, None));
    assert_eq!(accelerator.read(0xFFD7, &memory), (0x2468, None));
    assert_eq!(accelerator.read(0xFFD8, &memory), (0xFEDC, None));
    assert_eq!(accelerator.read(0xFFD9, &memory), (0xBA98, None));

    let before = accelerator.clone();
    assert_eq!(accelerator.write(0xFFDD, 0xFFFF, &mut memory), None);
    assert_eq!(accelerator, before);
    assert!(memory.0.is_empty());
}

#[test]
fn adpcm_frame_headers_history_and_both_clamps() {
    let mut accelerator = Accelerator::default();
    let mut memory = Bytes::default();
    set_addresses(&mut accelerator, 0, 15, 0);
    accelerator.write(0xFFD1, 0x0003, &mut memory); // ADPCM ignores s = 3.
    accelerator.write(0xFFDA, 0xFFFF, &mut memory);
    accelerator.write(0xFFA0, 0x0001, &mut memory); // Pair 0 differs.
    accelerator.write(0xFFA1, 0xFFFF, &mut memory);
    accelerator.write(0xFFA2, 0xC000, &mut memory); // Pair 1: -8 * YN1.
    accelerator.write(0xFFA3, 0x4000, &mut memory); // Pair 1: +8 * YN2.

    // Header followed by fourteen nibbles: 7, 7, 7, -8, -8, 7, 7, -8,
    // -8, 7, -8, 7, -8, 7.
    for (address, value) in [
        (0, 0x10), // Pair 1, scale 0.
        (1, 0x77),
        (2, 0x78),
        (3, 0x87),
        (4, 0x78),
        (5, 0x78),
        (6, 0x78),
        (7, 0x87),
    ] {
        memory.put(address, value);
    }

    // result = n + 8 * (YN2 - YN1), saturated after each sample.
    let expected = [
        7, -49, 455, -4040, 32767, -32768, 32767, -32768, 32767, -32768, 32767, -32768, 32767,
        -32768,
    ];
    let mut previous_yn1 = 0;
    for (index, expected_sample) in expected.into_iter().enumerate() {
        let overflow = if index + 1 == expected.len() {
            Some(Overflow::Sample)
        } else {
            None
        };
        assert_eq!(
            accelerator.read(0xFFDD, &memory),
            (expected_sample as u16, overflow)
        );
        assert_eq!(
            current(&mut accelerator),
            if index + 1 == expected.len() {
                0
            } else {
                index as u32 + 3
            }
        );
        assert_eq!(accelerator.read(0xFFDA, &memory), (0x10, None));
        assert_eq!(
            accelerator.read(0xFFDB, &memory),
            (expected_sample as u16, None)
        );
        assert_eq!(accelerator.read(0xFFDC, &memory), (previous_yn1, None));
        previous_yn1 = expected_sample as u16;
    }

    let stopped = accelerator.clone();
    memory.put(0, 0x01); // Pair 0, scale 1, for the next frame.
    memory.put(1, 0x12);
    assert_eq!(accelerator.read(0xFFDD, &memory), (0, None));
    assert_eq!(accelerator, stopped);

    // YN2 = 0 restarts at current = start = 0, so the new header is consumed.
    // With YN1 = -32768, n = 1: 2*n + 0.5 + YN1/2048 - YN2/2048 = -13.5.
    accelerator.write(0xFFDC, 0, &mut memory);
    assert_eq!(accelerator.read(0xFFDD, &memory), ((-14_i16) as u16, None));
    assert_eq!(current(&mut accelerator), 3);
    assert_eq!(accelerator.read(0xFFDA, &memory), (0x01, None));
    assert_eq!(accelerator.read(0xFFDB, &memory), ((-14_i16) as u16, None));
    assert_eq!(accelerator.read(0xFFDC, &memory), (0x8000, None));

    // Second nibble is 2: 2*2 + 0.5 + (-14)/2048 - (-32768)/2048 = 20.49...
    assert_eq!(accelerator.read(0xFFDD, &memory), (20, None));
    assert_eq!(current(&mut accelerator), 4);
    assert_eq!(accelerator.read(0xFFDB, &memory), (20, None));
    assert_eq!(accelerator.read(0xFFDC, &memory), ((-14_i16) as u16, None));
}

#[test]
fn pcm_memory_sizes_and_all_gain_shifts() {
    let cases = [
        (0_u16, 0x08_u32, 0xDF, 0x00), // 4-bit -3 in the high nibble at byte 8.
        (1, 0x10, 0xFD, 0x00),         // 8-bit -3.
        (2, 0x20, 0xFF, 0xFD),         // 16-bit 0xFFFD at bytes 0x20..=0x21.
    ];
    let expected = [
        (0_u16, (-6_i16) as u16),
        (1, (-12288_i16) as u16),
        (2, (-1_i16) as u16),
        (3, (-12288_i16) as u16),
    ];

    for (size, high_address, high_byte, low_byte) in cases {
        for (gain_shift, expected_sample) in expected {
            let mut accelerator = Accelerator::default();
            let mut memory = Bytes::default();
            set_addresses(&mut accelerator, 0x10, 0x10, 0x10);
            accelerator.write(0xFFD1, (gain_shift << 4) | 0x08 | size, &mut memory);
            accelerator.write(0xFFDE, 0x1000, &mut memory);
            memory.put(high_address, high_byte);
            memory.put(high_address + 1, low_byte);

            assert_eq!(
                accelerator.read(0xFFDD, &memory),
                (expected_sample, Some(Overflow::Sample)),
                "size {size}, gain shift {gain_shift}"
            );
            assert_eq!(current(&mut accelerator), 0x10);
            assert_eq!(accelerator.read(0xFFDB, &memory), (expected_sample, None));
            assert_eq!(accelerator.read(0xFFDC, &memory), (0, None));
        }
    }
}

#[test]
fn pcm_coefficients_history_and_negative_gain() {
    let mut accelerator = Accelerator::default();
    let mut memory = Bytes::default();
    set_addresses(&mut accelerator, 0x40, 0x41, 0x40);
    accelerator.write(0xFFD1, 0x001A, &mut memory); // PCM ARAM, 16-bit, shift 0.
    accelerator.write(0xFFDA, 0x0030, &mut memory); // Pair 3.
    accelerator.write(0xFFA6, 0x0003, &mut memory);
    accelerator.write(0xFFA7, 0xFFFB, &mut memory); // -5.
    accelerator.write(0xFFA0, 0x7FFF, &mut memory); // Unused pair 0.
    accelerator.write(0xFFA1, 0x8000, &mut memory);
    accelerator.write(0xFFDB, 7, &mut memory);
    accelerator.write(0xFFDC, 11, &mut memory);
    accelerator.write(0xFFDE, 1, &mut memory);
    memory.put_word(0x80, 2);
    assert_eq!(current(&mut accelerator), 0x40);
    assert_eq!(accelerator.read(0xFFD1, &memory), (0x001A, None));
    assert_eq!(accelerator.read(0xFFDE, &memory), (1, None));
    assert_eq!(memory.read(0x80), 0);
    assert_eq!(memory.read(0x81), 2);
    assert_eq!(accelerator.read(0xFFD3, &memory), (2, None));
    accelerator.write(0xFFD9, 0x40, &mut memory);

    // 2*1 + 3*7 - 5*11 = -32.
    assert_eq!(accelerator.read(0xFFDD, &memory), ((-32_i16) as u16, None));
    assert_eq!(current(&mut accelerator), 0x41);
    assert_eq!(accelerator.read(0xFFDB, &memory), ((-32_i16) as u16, None));
    assert_eq!(accelerator.read(0xFFDC, &memory), (7, None));

    memory.put_word(0x82, 0xFFFF);
    assert_eq!(current(&mut accelerator), 0x41);
    assert_eq!(accelerator.read(0xFFDA, &memory), (0x0030, None));
    assert_eq!(accelerator.read(0xFFA6, &memory), (3, None));
    assert_eq!(accelerator.read(0xFFA7, &memory), (0xFFFB, None));
    assert_eq!(accelerator.read(0xFFDB, &memory), ((-32_i16) as u16, None));
    assert_eq!(accelerator.read(0xFFDC, &memory), (7, None));
    assert_eq!(memory.read(0x82), 0xFF);
    assert_eq!(memory.read(0x83), 0xFF);
    // -1*1 + 3*(-32) - 5*7 = -132.
    assert_eq!(
        accelerator.read(0xFFDD, &memory),
        ((-132_i16) as u16, Some(Overflow::Sample))
    );
    assert_eq!(current(&mut accelerator), 0x40);

    let mut negative_gain = Accelerator::default();
    set_addresses(&mut negative_gain, 0x55, 0x55, 0x55);
    negative_gain.write(0xFFD1, 0x001E, &mut memory);
    negative_gain.write(0xFFDF, 3, &mut memory);
    negative_gain.write(0xFFDE, 0xFFFE, &mut memory);
    assert_eq!(
        negative_gain.read(0xFFDD, &memory),
        ((-6_i16) as u16, Some(Overflow::Sample))
    );
}

#[test]
fn pcm_clamps_both_directions() {
    let cases = [
        (0x8000_u16, 0xFFFF_u16, 0x7FFF_u16),
        (0x7FFF, 0x0002, 0x7FFF),
        (0x7FFF, 0xFFFE, 0x8000),
    ];
    for (raw, gain, expected) in cases {
        let mut accelerator = Accelerator::default();
        let mut memory = Bytes::default();
        set_addresses(&mut accelerator, 0x10, 0x10, 0x10);
        accelerator.write(0xFFD1, 0x001A, &mut memory);
        accelerator.write(0xFFDE, gain, &mut memory);
        memory.put_word(0x20, raw);
        assert_eq!(current(&mut accelerator), 0x10);
        assert_eq!(accelerator.read(0xFFD1, &memory), (0x001A, None));
        assert_eq!(accelerator.read(0xFFDE, &memory), (gain, None));
        assert_eq!(memory.read(0x20), (raw >> 8) as u8);
        assert_eq!(memory.read(0x21), raw as u8);
        assert_eq!(
            accelerator.read(0xFFD3, &memory),
            (raw, Some(Overflow::RawRead))
        );
        accelerator.write(0xFFD9, 0x10, &mut memory);
        assert_eq!(
            accelerator.read(0xFFDD, &memory),
            (expected, Some(Overflow::Sample))
        );
    }
}

#[test]
fn acin_modes_step_only_for_mode_three() {
    for mode in [1_u16, 3] {
        let mut accelerator = Accelerator::default();
        let mut memory = Bytes::default();
        set_addresses(&mut accelerator, 0x20, 0x20, 0x20);
        accelerator.write(0xFFD1, 0x0010 | (mode << 2) | 2, &mut memory);
        accelerator.write(0xFFDF, 0xFFFD, &mut memory); // -3, regardless of s.
        accelerator.write(0xFFDE, 2, &mut memory);
        accelerator.write(0xFFDA, 0, &mut memory);
        accelerator.write(0xFFA0, 1, &mut memory);
        accelerator.write(0xFFA1, 0xFFFF, &mut memory);
        accelerator.write(0xFFDB, 5, &mut memory);
        accelerator.write(0xFFDC, 7, &mut memory);
        memory.put_word(0x40, 0x7F7F); // Must not be used.

        let first_overflow = if mode == 3 {
            Some(Overflow::Sample)
        } else {
            None
        };
        assert_eq!(
            accelerator.read(0xFFDD, &memory),
            ((-8_i16) as u16, first_overflow)
        );
        assert_eq!(current(&mut accelerator), 0x20);
        assert_eq!(accelerator.read(0xFFDB, &memory), ((-8_i16) as u16, None));
        assert_eq!(accelerator.read(0xFFDC, &memory), (5, None));

        if mode == 1 {
            // -3*2 + 1*(-8) - 1*5 = -19; still no address movement.
            assert_eq!(accelerator.read(0xFFDD, &memory), ((-19_i16) as u16, None));
            assert_eq!(current(&mut accelerator), 0x20);
        } else {
            let stopped = accelerator.clone();
            assert_eq!(accelerator.read(0xFFDD, &memory), (0, None));
            assert_eq!(accelerator, stopped);

            // Raw reads still work while sample reads are stopped.
            accelerator.write(0xFFD1, 0x0012, &mut memory);
            memory.put_word(0x40, 0x1234);
            assert_eq!(
                accelerator.read(0xFFD3, &memory),
                (0x1234, Some(Overflow::RawRead))
            );
            assert_eq!(current(&mut accelerator), 0x20);
        }
    }
}

#[test]
fn sample_stop_restarts_only_when_yn2_is_written() {
    let mut accelerator = Accelerator::default();
    let mut memory = Bytes::default();
    set_addresses(&mut accelerator, 0x20, 0x20, 0x20);
    accelerator.write(0xFFD1, 0x001E, &mut memory);
    accelerator.write(0xFFDF, 1, &mut memory);
    accelerator.write(0xFFDE, 1, &mut memory);
    assert_eq!(
        accelerator.read(0xFFDD, &memory),
        (1, Some(Overflow::Sample))
    );

    accelerator.write(0xFFDB, 99, &mut memory);
    accelerator.write(0xFFD9, 0x20, &mut memory);
    accelerator.write(0xFFDD, 0x4321, &mut memory);
    assert_eq!(accelerator.read(0xFFDD, &memory), (0, None));
    assert_eq!(current(&mut accelerator), 0x20);
    assert_eq!(accelerator.read(0xFFDB, &memory), (99, None));

    accelerator.write(0xFFDC, 0, &mut memory);
    assert_eq!(
        accelerator.read(0xFFDD, &memory),
        (1, Some(Overflow::Sample))
    );
}

#[test]
fn raw_reads_each_size_and_overflow() {
    let cases = [
        (0_u16, &[(8_u32, 0xAB_u8)][..], &[0x000A_u16, 0x000B][..]),
        (1, &[(0x10, 0x80), (0x11, 0x7F)], &[0x0080, 0x007F]),
        (
            2,
            &[(0x20, 0xAB), (0x21, 0xCD), (0x22, 0x80), (0x23, 0x00)],
            &[0xABCD, 0x8000],
        ),
        (
            3,
            &[(0x20, 0xAB), (0x21, 0xCD), (0x22, 0x80), (0x23, 0x00)],
            &[0xABCD, 0x8000],
        ),
    ];

    for (size, bytes, expected) in cases {
        let mut accelerator = Accelerator::default();
        let mut memory = Bytes::default();
        set_addresses(&mut accelerator, 0x10, 0x11, 0x10);
        accelerator.write(0xFFD1, size, &mut memory);
        for &(address, value) in bytes {
            memory.put(address, value);
        }
        assert_eq!(accelerator.read(0xFFD3, &memory), (expected[0], None));
        assert_eq!(current(&mut accelerator), 0x11);
        assert_eq!(
            accelerator.read(0xFFD3, &memory),
            (expected[1], Some(Overflow::RawRead))
        );
        assert_eq!(current(&mut accelerator), 0x10);
        assert_eq!(accelerator.read(0xFFD3, &memory), (expected[0], None));
    }
}

#[test]
fn raw_writes_require_bit31_and_overflow() {
    let mut accelerator = Accelerator::default();
    let mut memory = Bytes::default();
    set_addresses(&mut accelerator, 0x10, 0x10, 0x10);
    assert_eq!(accelerator.write(0xFFD3, 0x1234, &mut memory), None);
    assert!(memory.0.is_empty());
    assert_eq!(current(&mut accelerator), 0x10);

    set_addresses(&mut accelerator, 0x8000_0010, 0x8000_0011, 0x8000_0010);
    assert_eq!(accelerator.write(0xFFD3, 0x1234, &mut memory), None);
    assert_eq!(memory.read(0x20), 0x12);
    assert_eq!(memory.read(0x21), 0x34);
    assert_eq!(current(&mut accelerator), 0x8000_0011);
    assert_eq!(
        accelerator.write(0xFFD3, 0xABCD, &mut memory),
        Some(Overflow::RawWrite)
    );
    assert_eq!(memory.read(0x22), 0xAB);
    assert_eq!(memory.read(0x23), 0xCD);
    assert_eq!(current(&mut accelerator), 0x8000_0010);

    set_addresses(&mut accelerator, 0x8000_0000, 0x8000_0000, 0x8000_0000);
    assert_eq!(
        accelerator.write(0xFFD3, 0x1234, &mut memory),
        Some(Overflow::RawWrite)
    );
    assert_eq!(memory.read(0), 0x12);
    assert_eq!(memory.read(1), 0x34);

    set_addresses(&mut accelerator, 0xFFFF_FFFF, 0xFFFF_FFFF, 0xFFFF_FFFF);
    assert_eq!(
        accelerator.write(0xFFD3, 0xBEEF, &mut memory),
        Some(Overflow::RawWrite)
    );
    assert_eq!(memory.read(0xFFFF_FFFE), 0xBE);
    assert_eq!(memory.read(0xFFFF_FFFF), 0xEF);
    assert_eq!(current(&mut accelerator), 0xFFFF_FFFF);
}

#[test]
fn sample_addresses_wrap_but_out_of_range_byte_addresses_read_zero() {
    let mut accelerator = Accelerator::default();
    let mut memory = Bytes::default();
    set_addresses(&mut accelerator, 1, 0, 0xFFFF_FFFF);
    accelerator.write(0xFFD1, 0x001E, &mut memory);
    accelerator.write(0xFFDF, 7, &mut memory);
    accelerator.write(0xFFDE, 1, &mut memory);
    assert_eq!(accelerator.read(0xFFDD, &memory), (7, None));
    assert_eq!(current(&mut accelerator), 0);
    assert_eq!(
        accelerator.read(0xFFDD, &memory),
        (7, Some(Overflow::Sample))
    );
    assert_eq!(current(&mut accelerator), 1);

    // A 16-bit unit at 0x80000000 is beyond the byte-addressable memory.
    set_addresses(&mut accelerator, 0x8000_0000, 0x8000_0000, 0x8000_0000);
    accelerator.write(0xFFD1, 2, &mut memory);
    memory.put(0, 0x12);
    memory.put(1, 0x34);
    assert_eq!(
        accelerator.read(0xFFD3, &memory),
        (0, Some(Overflow::RawRead))
    );
    assert_eq!(current(&mut accelerator), 0x8000_0000);
}

#[test]
fn deterministic_random_register_traffic_never_panics() {
    let addresses = (0xFFA0..=0xFFAF).chain(0xFFD1..=0xFFDF).collect::<Vec<_>>();
    let mut runs = Vec::new();
    for _ in 0..2 {
        let mut state = 0x8F2A_DD4B_4824_43FB_u64;
        let mut accelerator = Accelerator::default();
        let mut memory = Bytes::default();
        for _ in 0..20_000 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            let address = match state % 37 {
                0 => 0,
                1 => 0xFFD0,
                2 => 0xFFE0,
                slot => addresses[(slot as usize - 3) % addresses.len()],
            };
            if state & 1 == 0 {
                let _ = accelerator.write(address, state as u16, &mut memory);
            } else {
                let _ = accelerator.read(address, &memory);
            }
            if state.is_multiple_of(7) {
                memory.write(state as u32, (state >> 32) as u8);
            }
        }
        runs.push((accelerator, memory));
    }
    assert_eq!(runs[0], runs[1]);
}

#[test]
fn pcm_input_uses_the_selected_sample_width() {
    let mut accelerator = Accelerator::default();
    let mut memory = Bytes::default();
    accelerator.write(0xFFDE, 1, &mut memory);
    accelerator.write(0xFFDF, 0x128F, &mut memory);
    for (format, expected) in [(0x14, -1_i16), (0x15, -113), (0x16, 0x128F)] {
        accelerator.write(0xFFD1, format, &mut memory);
        assert_eq!(accelerator.read(0xFFDD, &memory), (expected as u16, None));
    }
}
