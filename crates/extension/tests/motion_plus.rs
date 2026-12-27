#![cfg_attr(test, allow(clippy::unwrap_used))]

use alchemii_extension::{Block, ClassicButtons, Input, KeySource, Kind, Port, Tables};

fn no_keys() -> KeySource<'static> {
    &|_| None
}

fn crc32_bit_by_bit(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        for bit in 0..8 {
            let lsb = (crc ^ u32::from((byte >> bit) & 1)) & 1;
            crc >>= 1;
            if lsb != 0 {
                crc ^= 0xEDB8_8320;
            }
        }
    }
    !crc
}

#[test]
fn motion_plus_transitions_identities_and_events() {
    let mut port = Port::new();

    // The standard port stays empty while an inactive MotionPlus comes and goes.
    for attached in [true, false, true] {
        port.plug(Kind::None, attached);
        assert_eq!(port.plugged(), (Kind::None, attached));
        assert!(!port.present());
        assert_eq!(port.take_status_event(), None);
    }

    // Motion block answers with inactive identity; 0xF7 is 0x00 before init; 0xFE ignored before init.
    let mut id = [0u8; 6];
    port.read(Block::Motion, 0xFA, &mut id, no_keys()).unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA6, 0x20, 0x00, 0x05]);
    let mut f7 = [0u8; 1];
    port.read(Block::Motion, 0xF7, &mut f7, no_keys()).unwrap();
    assert_eq!(f7, [0x00]);
    port.write(Block::Motion, 0xFE, &[0x04]).unwrap();
    assert!(!port.present());
    assert_eq!(port.take_status_event(), None);

    // Initialise MotionPlus: 0x55 to motion 0xF0 does not change 0xF7.
    port.write(Block::Motion, 0xF0, &[0x55]).unwrap();
    port.read(Block::Motion, 0xF7, &mut f7, no_keys()).unwrap();
    assert_eq!(f7, [0x00]);

    // Invalid activation modes ignored.
    for bad in [0x00, 0x01, 0x02, 0x03, 0x06, 0x08, 0xFF] {
        port.write(Block::Motion, 0xFE, &[bad]).unwrap();
        assert!(!port.present());
    }

    // Activate mode 4 with empty back port: 20 ms pending, then one true status event.
    port.write(Block::Motion, 0xFE, &[0x04]).unwrap();
    assert!(!port.present());
    assert_eq!(port.take_status_event(), None);
    assert_eq!(port.read(Block::Standard, 0xFA, &mut id, no_keys()), Err(7));
    assert_eq!(port.read(Block::Motion, 0xFA, &mut id, no_keys()), Err(7));
    port.advance(19_999);
    assert!(!port.present());
    port.advance(1);
    assert!(port.present());
    assert_eq!(port.take_status_event(), Some(true));
    assert_eq!(port.take_status_event(), None);
    assert_eq!(port.read(Block::Motion, 0xFA, &mut id, no_keys()), Err(7));
    assert_eq!(port.write(Block::Motion, 0xF0, &[0x55]), Err(7));
    port.read(Block::Standard, 0xFA, &mut id, no_keys())
        .unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA4, 0x20, 0x04, 0x05]);

    // Other writes to standard while active are kept without effect (never keyed).
    port.write(Block::Standard, 0xF0, &[0xAA]).unwrap();
    port.write(Block::Standard, 0x40, &[0x00]).unwrap();
    port.write(Block::Standard, 0x90, &[0xAB]).unwrap();
    let mut b = [0u8; 1];
    port.read(Block::Standard, 0x90, &mut b, no_keys()).unwrap();
    assert_eq!(b, [0xAB]);
    port.read(Block::Standard, 0xFA, &mut id, no_keys())
        .unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA4, 0x20, 0x04, 0x05]);

    // Deactivate with empty back port: two events (false, false), motion gets "no longer active" identity.
    port.write(Block::Standard, 0xF0, &[0x55]).unwrap();
    assert!(!port.present());
    assert_eq!(port.take_status_event(), Some(false));
    assert_eq!(port.take_status_event(), Some(false));
    assert_eq!(port.take_status_event(), None);
    assert_eq!(port.read(Block::Standard, 0xFA, &mut id, no_keys()), Err(7));
    port.read(Block::Motion, 0xFA, &mut id, no_keys()).unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA6, 0x20, 0x04, 0x05]);
    // Still initialised; deactivation cancelled the challenge at stage 0x02, so 0xF7 keeps 0x02.
    port.read(Block::Motion, 0xF7, &mut f7, no_keys()).unwrap();
    assert_eq!(f7, [0x02]);

    // Plug Nunchuk behind inactive MotionPlus: emits true event.
    port.plug(Kind::Nunchuk, true);
    assert_eq!(port.take_status_event(), Some(true));
    assert_eq!(port.take_status_event(), None);

    port.read(Block::Motion, 0xFA, &mut id, no_keys()).unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA6, 0x20, 0x00, 0x05]);

    // Activate mode 5 with Nunchuk in back port: disconnected then connected status events.
    port.write(Block::Motion, 0xFE, &[0x05]).unwrap();
    assert_eq!(port.take_status_event(), Some(false));
    assert_eq!(port.take_status_event(), None);
    assert!(!port.present());
    port.advance(20_000);
    assert_eq!(port.take_status_event(), Some(true));
    assert_eq!(port.take_status_event(), None);
    port.read(Block::Standard, 0xFA, &mut id, no_keys())
        .unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA4, 0x20, 0x05, 0x05]);

    // Plugging back port while active produces NO status event, and ext-connected bit follows.
    let mut s = [0u8; 6];
    port.stream(&mut s, no_keys());
    assert_eq!(s[4] & 1, 1);
    port.plug(Kind::None, true);
    assert_eq!(port.take_status_event(), None);
    port.stream(&mut s, no_keys());
    assert_eq!(s[4] & 1, 0);
    port.plug(Kind::Classic, true);
    assert_eq!(port.take_status_event(), None);
    port.stream(&mut s, no_keys());
    assert_eq!(s[4] & 1, 1);

    // Deactivate mode 5 with Classic in back port: two events (false, true),
    // motion gets 05 05 "no longer" identity, and back Classic is initialised plain by that same 0x55 write.
    port.write(Block::Standard, 0xF0, &[0x55]).unwrap();
    assert_eq!(port.take_status_event(), Some(false));
    assert_eq!(port.take_status_event(), Some(true));
    assert_eq!(port.take_status_event(), None);
    port.read(Block::Motion, 0xFA, &mut id, no_keys()).unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA6, 0x20, 0x05, 0x05]);
    port.read(Block::Standard, 0xFA, &mut id, no_keys())
        .unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA4, 0x20, 0x01, 0x01]);

    // Activate mode 7, deactivate => motion gets 07 05 "no longer" identity.
    port.write(Block::Motion, 0xFE, &[0x07]).unwrap();
    assert_eq!(port.take_status_event(), Some(false));
    port.advance(20_000);
    assert_eq!(port.take_status_event(), Some(true));
    port.read(Block::Standard, 0xFA, &mut id, no_keys())
        .unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA4, 0x20, 0x07, 0x05]);
    port.write(Block::Standard, 0xF0, &[0x55]).unwrap();
    assert_eq!(port.take_status_event(), Some(false));
    assert_eq!(port.take_status_event(), Some(true));
    port.read(Block::Motion, 0xFA, &mut id, no_keys()).unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA6, 0x20, 0x07, 0x05]);

    // Unplugging MotionPlus (keeping Classic) gives one event with true, makes Classic off and fresh.
    port.plug(Kind::Classic, false);
    assert_eq!(port.take_status_event(), Some(true));
    assert_eq!(port.take_status_event(), None);
    assert_eq!(port.read(Block::Motion, 0xFA, &mut id, no_keys()), Err(7));
    port.read(Block::Standard, 0xFA, &mut id, no_keys())
        .unwrap();
    assert_eq!(id, [0xFF; 6]);

    // Replugging MotionPlus makes it fresh (inactive, not initialised, 00 05 identity) + event true.
    port.plug(Kind::Classic, true);
    assert_eq!(port.take_status_event(), Some(true));
    port.read(Block::Motion, 0xFA, &mut id, no_keys()).unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA6, 0x20, 0x00, 0x05]);
    port.read(Block::Motion, 0xF7, &mut f7, no_keys()).unwrap();
    assert_eq!(f7, [0x00]);
}

#[test]
fn motion_plus_rates_ranges_and_clamps() {
    let mut port = Port::new();
    port.plug(Kind::None, true);
    port.write(Block::Motion, 0xF0, &[0x55]).unwrap();
    port.write(Block::Motion, 0xFE, &[0x04]).unwrap();
    port.advance(20_000);

    // At rest: 8063 (0x1F7F) on all axes, all slow=1, ext=0.
    let mut s = [0xAA; 10];
    port.stream(&mut s, no_keys());
    assert_eq!(
        s,
        [0x7F, 0x7F, 0x7F, 0x7F, 0x7E, 0x7E, 0x00, 0x00, 0x00, 0x00]
    );

    // Distinct axes and ranges:
    // yaw = 100.0 (slow): 8063 - 1377 = 6686 (0x1A1E)
    // roll = -1000.0 (fast): 8063 - 3029 = 5034 (0x13AA)
    // pitch = 440.0 (slow boundary): 8063 - 6058 = 2005 (0x07D5)
    port.set_input(Input {
        rates: [100.0, -1000.0, 440.0],
        ..Input::default()
    });
    let mut s6 = [0u8; 6];
    port.stream(&mut s6, no_keys());
    assert_eq!(s6, [0x1E, 0xAA, 0xD5, 0x6B, 0x4C, 0x1E]);

    // Reading 0x08..=0x0D returns the last sample sent even after input changes.
    port.set_input(Input {
        rates: [0.0, 0.0, 0.0],
        ..Input::default()
    });
    let mut r6 = [0u8; 6];
    port.read(Block::Standard, 0x08, &mut r6, no_keys())
        .unwrap();
    assert_eq!(r6, [0x1E, 0xAA, 0xD5, 0x6B, 0x4C, 0x1E]);

    // Negative slow boundary (-440.0) vs just past boundary (441.0 fast).
    // Yaw rises by 6058 counts, roll rises by 1336 and pitch falls by 1336.
    port.set_input(Input {
        rates: [-440.0, 441.0, 441.0],
        ..Input::default()
    });
    port.stream(&mut s6, no_keys());
    assert_eq!(s6, [0x29, 0xB7, 0x47, 0xDE, 0x90, 0x6A]);

    // Clamps to 0..16383 and infinities.
    port.set_input(Input {
        rates: [5000.0, -5000.0, f32::INFINITY],
        ..Input::default()
    });
    port.stream(&mut s6, no_keys());
    assert_eq!(s6, [0x00, 0x00, 0x00, 0x00, 0x00, 0x02]);

    port.set_input(Input {
        rates: [f32::NEG_INFINITY, f32::NAN, -5000.0],
        ..Input::default()
    });
    port.stream(&mut s6, no_keys());
    assert_eq!(s6, [0xFF, 0x00, 0xFF, 0xFC, 0x00, 0xFE]);
}

#[test]
fn motion_plus_passthrough_interleaving() {
    // Mode 5: Nunchuk passthrough.
    let mut port = Port::new();
    port.plug(Kind::Nunchuk, true);
    port.write(Block::Motion, 0xF0, &[0x55]).unwrap();
    port.write(Block::Motion, 0xFE, &[0x05]).unwrap();
    port.advance(20_000);

    port.set_input(Input {
        stick: [0.37, -0.38],
        acceleration: [-0.73, 0.73, 1.555],
        nunchuk_buttons: 0x01,
        rates: [100.0, -1000.0, 440.0],
        ..Input::default()
    });

    // 1st sample: MotionPlus (ext_connected = 1 => byte 4 is 0x4D, byte 5 bit 1 = 1).
    let mut s = [0u8; 6];
    port.stream(&mut s, no_keys());
    assert_eq!(s, [0x1E, 0xAA, 0xD5, 0x6B, 0x4D, 0x1E]);
    let mut r = [0u8; 6];
    port.read(Block::Standard, 0x08, &mut r, no_keys()).unwrap();
    assert_eq!(r, s);

    // 2nd sample: Nunchuk passthrough (byte 5 bit 1 = 0).
    // sx=0xA5, sy=0x5A, ax=366 (0x5B, bit1=1), ay=658 (0xA4, bit1=1), az=823 (bits 9..3=0xCC, bits 2..1=11),
    // ext=1, Z pressed (0), C released (1) => b4=0xCD, b5=0xF8.
    port.stream(&mut s, no_keys());
    assert_eq!(s, [0xA5, 0x5A, 0x5B, 0xA4, 0xCD, 0xF8]);
    port.read(Block::Standard, 0x08, &mut r, no_keys()).unwrap();
    assert_eq!(r, s);

    // 3rd sample: MotionPlus again.
    port.stream(&mut s, no_keys());
    assert_eq!(s, [0x1E, 0xAA, 0xD5, 0x6B, 0x4D, 0x1E]);

    // Mismatched back extension (Classic in mode 5): every sample is MotionPlus.
    port.plug(Kind::Classic, true);
    for _ in 0..4 {
        port.stream(&mut s, no_keys());
        assert_eq!(s, [0x1E, 0xAA, 0xD5, 0x6B, 0x4D, 0x1E]);
    }

    // Mode 7: Classic passthrough (format 1).
    port.write(Block::Standard, 0xF0, &[0x55]).unwrap();
    port.write(Block::Motion, 0xFE, &[0x07]).unwrap();
    port.advance(20_000);

    let buttons = ClassicButtons::RIGHT
        | ClassicButtons::LEFT_CLICK
        | ClassicButtons::HOME
        | ClassicButtons::RIGHT_CLICK
        | ClassicButtons::ZL
        | ClassicButtons::Y
        | ClassicButtons::X
        | ClassicButtons::UP;
    port.set_input(Input {
        left: [235.0 / 408.0, -203.0 / 408.0],
        right: [370.0 / 408.0, -396.0 / 408.0],
        triggers: [181.0 / 255.0, 75.0 / 255.0],
        classic_buttons: buttons,
        rates: [100.0, -1000.0, 440.0],
        ..Input::default()
    });

    // 1st sample: MotionPlus.
    port.stream(&mut s, no_keys());
    assert_eq!(s, [0x1E, 0xAA, 0xD5, 0x6B, 0x4D, 0x1E]);
    // 2nd sample: Classic passthrough (Up=0 in byte 0 bit 0, Left=1 in byte 1 bit 0, ext=1 in byte 4 bit 0, byte 5 low bits 0).
    port.stream(&mut s, no_keys());
    assert_eq!(s, [0xEE, 0x53, 0xC3, 0xC9, 0x55, 0x54]);

    // Flip Up (released) and Left (pressed) to verify both relocated D-pad bits.
    port.set_input(Input {
        left: [235.0 / 408.0, -203.0 / 408.0],
        right: [370.0 / 408.0, -396.0 / 408.0],
        triggers: [181.0 / 255.0, 75.0 / 255.0],
        classic_buttons: (buttons & !ClassicButtons::UP) | ClassicButtons::LEFT,
        rates: [100.0, -1000.0, 440.0],
        ..Input::default()
    });
    port.stream(&mut s, no_keys()); // MotionPlus
    port.stream(&mut s, no_keys()); // Classic passthrough
    assert_eq!(s, [0xEF, 0x52, 0xC3, 0xC9, 0x55, 0x54]);

    // Classic switched to format 2 is not of mode 7 (Classic format 1): every sample is MotionPlus.
    port.write(Block::Standard, 0xF0, &[0x55]).unwrap();
    port.write(Block::Standard, 0xFE, &[2]).unwrap();
    port.write(Block::Motion, 0xFE, &[0x07]).unwrap();
    port.advance(20_000);
    for _ in 0..4 {
        port.stream(&mut s, no_keys());
        assert_eq!(s, [0x1E, 0xAA, 0xD5, 0x6B, 0x4D, 0x1E]);
    }
}

#[test]
fn motion_plus_calibration_and_crc32() {
    let mut port = Port::new();
    port.plug(Kind::None, true);

    let mut cal_inactive = [0u8; 32];
    port.read(Block::Motion, 0x20, &mut cal_inactive, no_keys())
        .unwrap();

    // Hand-worked first 14 bytes of each half:
    // zero = 8063 * 4 = 32252 = 0x7DFC
    // fast references = (8063 ± round(1200 * 13.768 * 440 / 2000)) * 4
    // slow references = (8063 ± round(270 * 13.768)) * 4
    let fast14: [u8; 14] = [
        0x7D, 0xFC, 0x7D, 0xFC, 0x7D, 0xFC, 0x45, 0x30, 0xB6, 0xC8, 0x45, 0x30, 200, 1,
    ];
    let slow14: [u8; 14] = [
        0x7D, 0xFC, 0x7D, 0xFC, 0x7D, 0xFC, 0x43, 0xE8, 0xB8, 0x10, 0x43, 0xE8, 45, 2,
    ];
    assert_eq!(&cal_inactive[0..14], &fast14);
    assert_eq!(&cal_inactive[16..30], &slow14);

    let mut joined = [0u8; 28];
    joined[0..14].copy_from_slice(&fast14);
    joined[14..28].copy_from_slice(&slow14);
    let expected_crc = crc32_bit_by_bit(&joined);
    // Sanity check our test CRC against standard "123456789" check value 0xCBF43926.
    assert_eq!(crc32_bit_by_bit(b"123456789"), 0xCBF4_3926);

    assert_eq!(
        &cal_inactive[14..16],
        &((expected_crc >> 16) as u16).to_be_bytes()
    );
    assert_eq!(&cal_inactive[30..32], &(expected_crc as u16).to_be_bytes());

    // Same calibration appears at 0x20 of standard block while active.
    port.write(Block::Motion, 0xF0, &[0x55]).unwrap();
    port.write(Block::Motion, 0xFE, &[0x04]).unwrap();
    port.advance(20_000);
    let mut cal_active = [0u8; 32];
    port.read(Block::Standard, 0x20, &mut cal_active, no_keys())
        .unwrap();
    assert_eq!(cal_active, cal_inactive);
}

#[test]
fn motion_plus_samples_decode_using_the_advertised_calibration() {
    let mut port = Port::new();
    port.plug(Kind::None, true);
    port.write(Block::Motion, 0xF0, &[0x55]).unwrap();
    port.write(Block::Motion, 0xFE, &[4]).unwrap();
    port.advance(20_000);
    let mut cal = [0; 32];
    port.read(Block::Standard, 0x20, &mut cal, no_keys())
        .unwrap();

    for rates in [
        [0.0; 3],
        [270.0; 3],
        [1200.0; 3],
        [-100.0, 440.0, -270.0],
        [1000.0, -441.0, -1600.0],
        [-900.0, 310.0, 440.0],
        [100.0, -1000.0, 441.0],
    ] {
        port.set_input(Input {
            rates,
            ..Input::default()
        });
        let mut sample = [0; 6];
        port.stream(&mut sample, no_keys());
        let slow = [sample[3] & 2 != 0, sample[4] & 2 != 0, sample[3] & 1 != 0];
        for (axis, rate) in rates.into_iter().enumerate() {
            assert_eq!(slow[axis], rate.abs() <= 440.0);
            let half = &cal[if slow[axis] { 16 } else { 0 }..];
            let word =
                |offset: usize| f64::from(u16::from_be_bytes([half[offset], half[offset + 1]]));
            let zero = word(2 * axis);
            let reference = word(6 + 2 * axis);
            assert_eq!((reference - zero).signum(), [-1.0, 1.0, -1.0][axis]);
            let raw = u16::from_le_bytes([sample[axis], sample[axis + 3] >> 2]);
            let reference_rate = f64::from(half[12]) * 6.0;
            let dps_per_count = reference_rate * 4.0 / (reference - zero);
            let decoded = (f64::from(raw) - zero / 4.0) * dps_per_count;
            assert!(
                (decoded - f64::from(rate)).abs() <= dps_per_count.abs(),
                "axis {axis} decoded {decoded} for {rate} deg/s"
            );
            if f64::from(rate) == reference_rate {
                assert_eq!(f64::from(raw) * 4.0, reference);
            }
        }
    }
}

#[test]
fn random_sequences_determinism_and_clone_save_restore() {
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            // xorshift64*
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn byte(&mut self) -> u8 {
            (self.next() >> 24) as u8
        }
    }

    let tables_a: Tables = (
        [0x5A, 0xC3, 0x11, 0x88, 0x42, 0xE7, 0x09, 0xF1],
        [0x33, 0x7E, 0xB4, 0x20, 0x6D, 0x9A, 0x01, 0xCF],
    );
    let key_source = |k: &[u8; 16]| {
        if k[0] & 1 == 0 { Some(tables_a) } else { None }
    };

    fn run_sequence(seed: u64, key_source: KeySource<'_>) -> (Port, Vec<u8>) {
        let mut rng = Rng(seed);
        let mut port = Port::new();
        let mut clone_port: Option<Port> = None;
        let mut transcript = Vec::new();
        let interesting_offsets = [
            0x00, 0x08, 0x20, 0x40, 0x46, 0x4C, 0xF0, 0xF7, 0xFA, 0xFB, 0xFE, 0xFF,
        ];
        let interesting_vals = [0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x07, 0x55, 0xAA, 0xFF];

        for step in 0..400 {
            if step == 200 {
                clone_port = Some(port.clone());
            }
            let op = rng.next() % 6;
            match op {
                0 => {
                    let kind = match rng.next() % 3 {
                        0 => Kind::None,
                        1 => Kind::Nunchuk,
                        _ => Kind::Classic,
                    };
                    let mp = (rng.next() & 1) != 0;
                    port.plug(kind, mp);
                    if let Some(c) = clone_port.as_mut() {
                        c.plug(kind, mp);
                    }
                }
                1 => {
                    let input = Input {
                        stick: [
                            ((rng.byte() as i8) as f32) / 100.0,
                            ((rng.byte() as i8) as f32) / 100.0,
                        ],
                        acceleration: [
                            ((rng.byte() as i8) as f32) / 50.0,
                            ((rng.byte() as i8) as f32) / 50.0,
                            ((rng.byte() as i8) as f32) / 50.0,
                        ],
                        nunchuk_buttons: rng.byte(),
                        left: [
                            ((rng.byte() as i8) as f32) / 100.0,
                            ((rng.byte() as i8) as f32) / 100.0,
                        ],
                        right: [
                            ((rng.byte() as i8) as f32) / 100.0,
                            ((rng.byte() as i8) as f32) / 100.0,
                        ],
                        triggers: [(rng.byte() as f32) / 255.0, (rng.byte() as f32) / 255.0],
                        classic_buttons: (rng.next() & 0xFFFF) as u16,
                        rates: [
                            ((rng.byte() as i8) as f32) * 10.0,
                            ((rng.byte() as i8) as f32) * 10.0,
                            ((rng.byte() as i8) as f32) * 10.0,
                        ],
                    };
                    port.set_input(input);
                    if let Some(c) = clone_port.as_mut() {
                        c.set_input(input);
                    }
                }
                2 => {
                    let block = if (rng.next() & 1) == 0 {
                        Block::Standard
                    } else {
                        Block::Motion
                    };
                    let offset = if (rng.next() & 1) == 0 {
                        interesting_offsets[(rng.next() as usize) % interesting_offsets.len()]
                    } else {
                        rng.byte()
                    };
                    let len = (rng.next() as usize) % 20;
                    let mut data = vec![0u8; len];
                    for b in &mut data {
                        *b = if (rng.next() & 1) == 0 {
                            interesting_vals[(rng.next() as usize) % interesting_vals.len()]
                        } else {
                            rng.byte()
                        };
                    }
                    let r1 = port.write(block, offset, &data);
                    if let Some(c) = clone_port.as_mut() {
                        let r2 = c.write(block, offset, &data);
                        assert_eq!(r1, r2);
                    }
                    transcript.push(match r1 {
                        Ok(()) => 0,
                        Err(e) => e,
                    });
                }
                3 => {
                    let block = if (rng.next() & 1) == 0 {
                        Block::Standard
                    } else {
                        Block::Motion
                    };
                    let offset = if (rng.next() & 1) == 0 {
                        interesting_offsets[(rng.next() as usize) % interesting_offsets.len()]
                    } else {
                        rng.byte()
                    };
                    let len = (rng.next() as usize) % 20;
                    let mut out1 = vec![0xCC; len];
                    let r1 = port.read(block, offset, &mut out1, key_source);
                    if let Some(c) = clone_port.as_mut() {
                        let mut out2 = vec![0xCC; len];
                        let r2 = c.read(block, offset, &mut out2, key_source);
                        assert_eq!(r1, r2);
                        assert_eq!(out1, out2);
                    }
                    transcript.push(match r1 {
                        Ok(()) => 0,
                        Err(e) => e,
                    });
                    transcript.extend_from_slice(&out1);
                }
                4 => {
                    let len = (rng.next() as usize) % 24;
                    let mut out1 = vec![0xDD; len];
                    port.stream(&mut out1, key_source);
                    if let Some(c) = clone_port.as_mut() {
                        let mut out2 = vec![0xDD; len];
                        c.stream(&mut out2, key_source);
                        assert_eq!(out1, out2);
                    }
                    transcript.extend_from_slice(&out1);
                }
                _ => {
                    let e1 = port.take_status_event();
                    if let Some(c) = clone_port.as_mut() {
                        assert_eq!(e1, c.take_status_event());
                    }
                    transcript.push(match e1 {
                        None => 2,
                        Some(false) => 0,
                        Some(true) => 1,
                    });
                }
            }
            if let Some(c) = clone_port.as_ref() {
                assert_eq!(&port, c);
            }
        }
        (port, transcript)
    }

    for seed in [1u64, 0xDEAD_BEEF, 0x1234_5678_9ABC_DEF0, 999_999] {
        let (p1, t1) = run_sequence(seed, &key_source);
        let (p2, t2) = run_sequence(seed, &key_source);
        assert_eq!(p1, p2);
        assert_eq!(t1, t2);
    }
}

#[test]
fn restored_port_in_every_state_continues_identically() {
    let input = Input {
        stick: [0.5, -0.25],
        acceleration: [0.25, -0.5, 1.0],
        nunchuk_buttons: 0x02,
        left: [0.25, -0.5],
        right: [-0.25, 0.5],
        triggers: [0.5, 0.75],
        classic_buttons: ClassicButtons::A | ClassicButtons::PLUS | ClassicButtons::UP,
        rates: [250.0, -600.0, 120.0],
    };

    let check_restore = |port: &Port| {
        let mut a = port.clone();
        let mut b: Port = serde_json::from_slice(&serde_json::to_vec(port).unwrap()).unwrap();
        assert!(b.valid_state());
        assert_eq!(a, b);
        a.set_input(input);
        b.set_input(input);
        for _ in 0..4 {
            let mut sa = [0u8; 16];
            let mut sb = [0u8; 16];
            a.stream(&mut sa, no_keys());
            b.stream(&mut sb, no_keys());
            assert_eq!(sa, sb);
        }
        for block in [Block::Standard, Block::Motion] {
            let mut ra = [0u8; 16];
            let mut rb = [0u8; 16];
            assert_eq!(
                a.read(block, 0x00, &mut ra, no_keys()),
                b.read(block, 0x00, &mut rb, no_keys())
            );
            assert_eq!(ra, rb);
            let mut ida = [0u8; 6];
            let mut idb = [0u8; 6];
            assert_eq!(
                a.read(block, 0xFA, &mut ida, no_keys()),
                b.read(block, 0xFA, &mut idb, no_keys())
            );
            assert_eq!(ida, idb);
        }
        assert_eq!(a.present(), b.present());
        assert_eq!(a.unknown_keys(), b.unknown_keys());
        while let Some(ea) = a.take_status_event() {
            assert_eq!(Some(ea), b.take_status_event());
        }
        assert_eq!(b.take_status_event(), None);
        assert_eq!(a, b);
    };

    let mut p = Port::new();
    check_restore(&p); // empty

    p.plug(Kind::Nunchuk, false);
    check_restore(&p); // Nunchuk off + pending event
    p.write(Block::Standard, 0xF0, &[0x55]).unwrap();
    check_restore(&p); // Nunchuk plain
    p.write(Block::Standard, 0xF0, &[0xAA]).unwrap();
    p.write(Block::Standard, 0x40, &[0x00]).unwrap();
    check_restore(&p); // Nunchuk zero-keyed
    p.write(Block::Standard, 0x40, &[0x01]).unwrap();
    check_restore(&p); // Nunchuk unknown-keyed

    p.plug(Kind::Classic, false);
    check_restore(&p); // Classic off
    p.write(Block::Standard, 0xF0, &[0x55]).unwrap();
    check_restore(&p); // Classic format 1
    p.write(Block::Standard, 0xFE, &[2]).unwrap();
    check_restore(&p); // Classic format 2
    p.write(Block::Standard, 0xFE, &[3]).unwrap();
    check_restore(&p); // Classic format 3

    p.plug(Kind::Nunchuk, true);
    check_restore(&p); // MP inactive uninit
    p.write(Block::Motion, 0xF0, &[0x55]).unwrap();
    check_restore(&p); // MP inactive init
    p.write(Block::Motion, 0xFE, &[0x04]).unwrap();
    check_restore(&p); // MP activation pending
    p.advance(20_000);
    check_restore(&p); // MP active mode 4, challenge stage 0x02
    p.advance(500_000);
    check_restore(&p); // challenge stage 0x0E with x
    p.write(Block::Standard, 0xF1, &[1]).unwrap();
    check_restore(&p); // challenge stage 0x14 preparing y1
    p.advance(500_000);
    check_restore(&p); // challenge stage 0x1A with y1
    p.write(Block::Standard, 0xF0, &[0x55]).unwrap();
    check_restore(&p); // MP deactivated ("no longer active")
    p.write(Block::Motion, 0xFE, &[0x05]).unwrap();
    p.advance(20_000);
    let mut s = [0u8; 6];
    p.stream(&mut s, no_keys());
    check_restore(&p); // MP active mode 5 mid-interleave (next is Nunchuk)

    p.plug(Kind::Classic, true);
    p.write(Block::Standard, 0xF0, &[0x55]).unwrap();
    p.write(Block::Motion, 0xFE, &[0x07]).unwrap();
    p.advance(20_000);
    p.stream(&mut s, no_keys());
    check_restore(&p); // MP active mode 7 mid-interleave (next is Classic)
}
