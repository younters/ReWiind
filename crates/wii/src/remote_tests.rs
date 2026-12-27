use crate::remote::{
    Buttons, EEPROM_SIZE, Input, PictureRow, PictureSettings, PictureView, Pointer, Remote,
    library_scale,
};

fn fresh() -> Remote {
    let mut remote = Remote::new();
    assert_eq!(remote.poll(), Some(vec![0x30, 0x00, 0x00]));
    assert_eq!(remote.poll(), None);
    remote
}

fn select_mode(remote: &mut Remote, mode: u8) -> Vec<u8> {
    remote.output(&[0x12, 0x00, mode]);
    remote.poll().expect("an accepted mode always sends data")
}

fn write_bytes(remote: &mut Remote, flags: u8, address: [u8; 3], data: &[u8]) {
    assert!((1..=16).contains(&data.len()));
    let mut report = vec![
        0x16,
        flags,
        address[0],
        address[1],
        address[2],
        data.len() as u8,
    ];
    report.extend_from_slice(data);
    report.resize(22, 0);
    remote.output(&report);
}

fn write_result(remote: &mut Remote, flags: u8, address: [u8; 3], data: &[u8], result: u8) {
    write_bytes(remote, flags, address, data);
    assert_eq!(remote.poll(), Some(vec![0x22, 0x00, 0x00, 0x16, result]));
}

fn request_read(remote: &mut Remote, flags: u8, address: [u8; 3], size: u16) {
    let [high, low] = size.to_be_bytes();
    remote.output(&[0x17, flags, address[0], address[1], address[2], high, low]);
}

fn prepared_remote(camera_format: Option<u8>) -> Remote {
    let mut remote = fresh();
    if let Some(format) = camera_format {
        remote.output(&[0x13, 0x04]);
        remote.output(&[0x1A, 0x04]);
        write_result(&mut remote, 0x04, [0xB0, 0x00, 0x33], &[format], 0);
    }
    remote.set_input(Input {
        buttons: Buttons(Buttons::LEFT | Buttons::A | Buttons::MINUS),
        acceleration: [-2.125, 1.75, 2.875],
        pointer: Some(Pointer::Plain([0.5, 0.5])),
        battery: 173,
        extension: Default::default(),
    });
    remote
}

#[test]
fn public_defaults_and_button_constants_match_the_core_layout() {
    assert_eq!(Buttons::default(), Buttons(0));
    assert_eq!(
        [
            Buttons::LEFT,
            Buttons::RIGHT,
            Buttons::DOWN,
            Buttons::UP,
            Buttons::PLUS,
            Buttons::TWO,
            Buttons::ONE,
            Buttons::B,
            Buttons::A,
            Buttons::MINUS,
            Buttons::HOME,
        ],
        [
            0x0100, 0x0200, 0x0400, 0x0800, 0x1000, 0x0001, 0x0002, 0x0004, 0x0008, 0x0010, 0x0080,
        ]
    );
    assert_eq!(
        Input::default(),
        Input {
            buttons: Buttons(0),
            acceleration: [0.0, 0.0, 1.0],
            pointer: None,
            battery: 200,
            extension: Default::default(),
        }
    );
    assert_eq!(Remote::default(), Remote::new());
    assert_eq!(Remote::new().eeprom().len(), EEPROM_SIZE);
    assert_eq!(Remote::new().mode(), (0x30, false));
}

#[test]
fn rumble_led_camera_speaker_and_optional_acknowledgements() {
    let cases: [(&[u8], u8); 8] = [
        (&[0x10, 0x03], 0x10),
        (&[0x11, 0xB2], 0x11),
        (&[0x12, 0x06, 0x31], 0x12),
        (&[0x13, 0x06], 0x13),
        (&[0x14, 0x06], 0x14),
        (&[0x19, 0x06], 0x19),
        (&[0x1A, 0x06], 0x1A),
        (&[0x12, 0x02, 0x29], 0x12),
    ];
    for (index, (report, id)) in cases.into_iter().enumerate() {
        let mut remote = fresh();
        remote.set_input(Input {
            buttons: Buttons(Buttons::A),
            ..Input::default()
        });
        assert_eq!(remote.poll(), Some(vec![0x30, 0x00, 0x08]));
        remote.output(report);
        assert_eq!(
            remote.poll(),
            Some(vec![
                0x22,
                0x00,
                0x08,
                id,
                if index == 7 { 0x05 } else { 0x00 },
            ])
        );
        if index != 2 {
            assert_eq!(remote.poll(), None);
        }
    }

    let mut remote = fresh();
    remote.output(&[0x10, 0x01]);
    assert!(remote.rumble());
    remote.output(&[0x11, 0xA0]);
    assert_eq!(remote.leds(), 0x0A);
    assert!(!remote.rumble());
    remote.output(&[0x13, 0x04]);
    remote.output(&[0x1A, 0x04]);
    remote.output(&[0x14, 0x04]);
    remote.set_input(Input {
        buttons: Buttons(Buttons::LEFT | Buttons::A),
        battery: 19,
        ..Input::default()
    });
    remote.output(&[0x15, 0x03]);
    assert!(remote.rumble());
    assert_eq!(
        remote.poll(),
        Some(vec![0x20, 0x01, 0x08, 0xAD, 0x00, 0x00, 19])
    );
}

#[test]
fn write_always_acknowledges_read_and_speaker_data_do_not() {
    let mut remote = fresh();
    write_bytes(&mut remote, 0x00, [0x00, 0x00, 0x2A], &[0x5C]);
    assert_eq!(remote.poll(), Some(vec![0x22, 0x00, 0x00, 0x16, 0x00]));

    request_read(&mut remote, 0x02, [0x00, 0x00, 0x2A], 1);
    let mut expected = vec![0x21, 0x00, 0x00, 0x00, 0x00, 0x2A, 0x5C];
    expected.resize(22, 0);
    assert_eq!(remote.poll(), Some(expected));

    let mut speaker_data = vec![0x18, 0x02];
    speaker_data.resize(22, 0xA5);
    remote.output(&speaker_data);
    assert_eq!(remote.poll(), None);
}

#[test]
fn invalid_modes_leave_the_mode_unchanged() {
    let mut remote = fresh();
    remote.output(&[0x12, 0x04, 0x37]);
    assert_eq!(remote.mode(), (0x37, true));
    assert!(remote.poll().is_some());
    remote.output(&[0x12, 0x00, 0x38]);
    assert_eq!(remote.mode(), (0x37, true));
    remote.output(&[0x12, 0x00, 0x3C]);
    assert_eq!(remote.mode(), (0x37, true));
}

#[test]
fn short_empty_and_unknown_reports_change_nothing() {
    let mut remote = fresh();
    remote.output(&[0x11, 0xF1]);
    remote.output(&[0x10, 0x00]);
    remote.output(&[0x10, 0x01]);
    let before = remote.clone();
    remote.output(&[]);
    remote.output(&[0x2F, 0xFF]);
    remote.output(&[0x10]);
    remote.output(&[0x11]);
    remote.output(&[0x12, 0x04]);
    remote.output(&[0x13]);
    remote.output(&[0x14]);
    remote.output(&[0x15]);
    remote.output(&[0x19]);
    remote.output(&[0x1A]);
    remote.output(&[0x16; 21]);
    remote.output(&[0x17; 6]);
    remote.output(&[0x18; 21]);
    assert_eq!(remote, before);
    assert_eq!(remote.poll(), None);
}

#[test]
fn longer_payloads_ignore_the_extra_bytes() {
    let mut remote = fresh();
    remote.output(&[0x11, 0x10, 0xFF]);
    assert_eq!(remote.leds(), 1);
    assert!(!remote.rumble());
    remote.output(&[0x12, 0x00, 0x31, 0xFF]);
    assert_eq!(remote.mode(), (0x31, false));
    assert_eq!(
        remote.poll(),
        Some(vec![0x31, 0x00, 0x00, 0x80, 0x80, 0x9A])
    );
}

#[test]
fn mode_30_has_only_button_bits() {
    let mut remote = prepared_remote(None);
    assert_eq!(select_mode(&mut remote, 0x30), vec![0x30, 0x01, 0x18]);
}

#[test]
fn mode_31_has_acceleration_and_its_low_bits() {
    let mut remote = prepared_remote(None);
    assert_eq!(
        select_mode(&mut remote, 0x31),
        vec![0x31, 0x61, 0x78, 0x48, 0xAD, 0xCA]
    );
}

#[test]
fn mode_32_has_eight_zero_extension_bytes() {
    let mut remote = prepared_remote(None);
    assert_eq!(
        select_mode(&mut remote, 0x32),
        vec![0x32, 0x01, 0x18, 0, 0, 0, 0, 0, 0, 0, 0]
    );
}

#[test]
fn mode_33_has_extended_camera_data() {
    let mut remote = prepared_remote(Some(3));
    assert_eq!(
        select_mode(&mut remote, 0x33),
        vec![
            0x33, 0x61, 0x78, 0x48, 0xAD, 0xCA, 0x80, 0x44, 0x52, 0x80, 0x44, 0x62, 0xFF, 0xFF,
            0xFF, 0xFF, 0xFF, 0xFF,
        ]
    );
}

#[test]
fn mode_34_has_nineteen_zero_extension_bytes() {
    let mut remote = prepared_remote(None);
    let mut expected = vec![0x34, 0x01, 0x18];
    expected.resize(22, 0);
    assert_eq!(select_mode(&mut remote, 0x34), expected);
}

#[test]
fn mode_35_has_acceleration_and_sixteen_zero_extension_bytes() {
    let mut remote = prepared_remote(None);
    let mut expected = vec![0x35, 0x61, 0x78, 0x48, 0xAD, 0xCA];
    expected.resize(22, 0);
    assert_eq!(select_mode(&mut remote, 0x35), expected);
}

#[test]
fn mode_36_has_basic_camera_data_without_acceleration_low_bits() {
    let mut remote = prepared_remote(Some(1));
    assert_eq!(
        select_mode(&mut remote, 0x36),
        vec![
            0x36, 0x01, 0x18, 0x80, 0x44, 0x56, 0x80, 0x44, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0,
            0, 0, 0, 0, 0, 0,
        ]
    );
}

#[test]
fn mode_37_has_acceleration_basic_camera_data_and_six_extension_bytes() {
    let mut remote = prepared_remote(Some(1));
    assert_eq!(
        select_mode(&mut remote, 0x37),
        vec![
            0x37, 0x61, 0x78, 0x48, 0xAD, 0xCA, 0x80, 0x44, 0x56, 0x80, 0x44, 0xFF, 0xFF, 0xFF,
            0xFF, 0xFF, 0, 0, 0, 0, 0, 0,
        ]
    );
}

#[test]
fn mode_3d_is_twenty_one_zero_payload_bytes() {
    let mut remote = prepared_remote(None);
    let mut expected = vec![0x3D];
    expected.resize(22, 0);
    assert_eq!(select_mode(&mut remote, 0x3D), expected);
    assert_eq!(remote.poll(), None);
}

#[test]
fn interleaved_modes_have_full_camera_data_and_spread_z_bits() {
    let mut remote = prepared_remote(Some(5));
    assert_eq!(
        select_mode(&mut remote, 0x3F),
        vec![
            0x3E, 0x01, 0x78, 0x48, 0x80, 0x44, 0x52, 0x2E, 0x26, 0x32, 0x2A, 0x00, 0x64, 0x80,
            0x44, 0x62, 0x4E, 0x26, 0x52, 0x2A, 0x00, 0x64,
        ]
    );
    assert_eq!(remote.mode(), (0x3E, false));
    let mut second = vec![0x3F, 0x41, 0x58, 0xAD];
    second.resize(22, 0xFF);
    assert_eq!(remote.poll(), Some(second));
    assert_eq!(remote.poll(), None);
}

#[test]
fn acceleration_rounds_nan_as_zero_g_and_clamps() {
    let mut remote = fresh();
    remote.set_input(Input {
        acceleration: [0.5625, -0.5625, f32::NAN],
        ..Input::default()
    });
    assert_eq!(
        select_mode(&mut remote, 0x31),
        vec![0x31, 0x60, 0x20, 0x8E, 0x71, 0x80]
    );

    remote.set_input(Input {
        acceleration: [100.0, -100.0, f32::INFINITY],
        ..Input::default()
    });
    assert_eq!(
        remote.poll(),
        Some(vec![0x31, 0x60, 0x40, 0xFF, 0x00, 0xFF])
    );

    remote.set_input(Input {
        acceleration: [f32::NEG_INFINITY, f32::NAN, f32::NAN],
        ..Input::default()
    });
    assert_eq!(
        remote.poll(),
        Some(vec![0x31, 0x00, 0x00, 0x00, 0x80, 0x80])
    );
}

#[test]
fn camera_with_no_pointer_nan_pointer_disabled_or_mismatched_is_all_ff() {
    for pointer in [
        None,
        Some(Pointer::Plain([f32::NAN, 0.5])),
        Some(Pointer::Plain([0.5, f32::NAN])),
    ] {
        let mut remote = prepared_remote(Some(3));
        remote.set_input(Input {
            pointer,
            ..Input::default()
        });
        let mut expected = vec![0x33, 0x00, 0x00, 0x80, 0x80, 0x9A];
        expected.resize(18, 0xFF);
        assert_eq!(select_mode(&mut remote, 0x33), expected);
    }

    let mut mismatch = prepared_remote(Some(3));
    mismatch.set_input(Input {
        pointer: Some(Pointer::Plain([0.5, 0.5])),
        ..Input::default()
    });
    let mut expected = vec![0x36, 0x00, 0x00];
    expected.resize(13, 0xFF);
    expected.resize(22, 0);
    assert_eq!(select_mode(&mut mismatch, 0x36), expected);

    let mut disabled = fresh();
    write_result(&mut disabled, 0x04, [0xB0, 0x00, 0x33], &[3], 0);
    disabled.set_input(Input {
        pointer: Some(Pointer::Plain([0.5, 0.5])),
        ..Input::default()
    });
    let mut expected = vec![0x33, 0x00, 0x00, 0x80, 0x80, 0x9A];
    expected.resize(18, 0xFF);
    assert_eq!(select_mode(&mut disabled, 0x33), expected);
}

#[test]
fn extended_camera_marks_only_the_absent_object_as_ff() {
    let mut remote = prepared_remote(Some(3));
    remote.set_input(Input {
        pointer: Some(Pointer::Plain([1.5, 0.5])),
        ..Input::default()
    });
    assert_eq!(
        select_mode(&mut remote, 0x33),
        vec![
            0x33, 0x00, 0x00, 0x80, 0x80, 0x9A, 0xFF, 0xFF, 0xFF, 0x80, 0x44, 0x42, 0xFF, 0xFF,
            0xFF, 0xFF, 0xFF, 0xFF,
        ]
    );
}

#[test]
fn basic_camera_combines_present_and_absent_high_bits() {
    let mut remote = prepared_remote(Some(1));
    remote.set_input(Input {
        pointer: Some(Pointer::Plain([1.5, 0.5])),
        ..Input::default()
    });
    assert_eq!(
        select_mode(&mut remote, 0x36),
        vec![
            0x36, 0x00, 0x00, 0xFF, 0xFF, 0xF4, 0x80, 0x44, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0,
            0, 0, 0, 0, 0, 0,
        ]
    );
}

#[test]
fn full_camera_marks_absent_objects_and_clamps_box_edges() {
    let mut remote = prepared_remote(Some(5));
    remote.set_input(Input {
        pointer: Some(Pointer::Plain([1.5, 0.5])),
        ..Input::default()
    });
    assert_eq!(
        select_mode(&mut remote, 0x3E),
        vec![
            0x3E, 0x20, 0x40, 0x80, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x80,
            0x44, 0x42, 0x0E, 0x26, 0x12, 0x2A, 0x00, 0x64,
        ]
    );

    let mut clamped = prepared_remote(Some(5));
    clamped.set_input(Input {
        pointer: Some(Pointer::Plain([1.25, -0.34375])),
        ..Input::default()
    });
    assert_eq!(
        select_mode(&mut clamped, 0x3E),
        vec![
            0x3E, 0x20, 0x40, 0x80, 0x00, 0x00, 0x02, 0x00, 0x00, 0x02, 0x02, 0x00, 0x64, 0x00,
            0x00, 0x12, 0x1E, 0x00, 0x22, 0x02, 0x00, 0x64,
        ]
    );
}

#[test]
fn picture_camera_matches_the_table_and_reports_loss_and_return() {
    // Spec 03c §1 midpoints at edges, centre, and held-out positions.
    let axes = [
        (
            [0., 0.5, 1., 0.125, 0.875, 0.0625, 0.6875],
            [
                [676, 512, 348, 635, 389, 656, 451],
                [758, 512, 267, 696, 328, 727, 420],
            ],
        ),
        (
            [0., 0.5, 1., 0.375, 0.625, 0.8125, 0.0625],
            [
                [46, 210, 374, 169, 251, 313, 67],
                [224, 469, 715, 408, 530, 622, 254],
            ],
        ),
    ];
    let points = (0..3)
        .flat_map(|x| (0..3).map(move |y| (x, y)))
        .chain((3..7).map(|i| (i, i)));
    for bar in 0..2 {
        for widescreen in [false, true] {
            let settings = PictureSettings {
                bar_above: bar == 1,
                widescreen,
            };
            for (format, mode, length) in [(1, 0x36, 10), (3, 0x33, 12), (5, 0x3E, 36)] {
                let mut remote = prepared_remote(Some(format));
                remote.output(&[0x12, 0, mode]);
                let set_pointer = |remote: &mut Remote, pointer| {
                    remote.set_input(Input {
                        pointer,
                        ..Input::default()
                    });
                };
                let read_camera = |remote: &mut Remote| {
                    let first = remote.poll_with_picture_settings(|| settings).unwrap();
                    match format {
                        1 => first[3..13].to_vec(),
                        3 => first[6..18].to_vec(),
                        5 => {
                            let second = remote.poll_with_picture_settings(|| settings).unwrap();
                            assert_eq!((first[0], second[0]), (0x3E, 0x3F));
                            [&first[4..], &second[4..]].concat()
                        }
                        _ => unreachable!(),
                    }
                };
                let mut centre = Vec::new();
                for (x, y) in points.clone() {
                    let mx = axes[0].1[bar][x];
                    let my = axes[1].1[bar][y];
                    let expected = expected_camera(format, mx, my);
                    set_pointer(&mut remote, Pointer::picture([axes[0].0[x], axes[1].0[y]]));
                    assert_eq!(read_camera(&mut remote), expected);
                    if (x, y) == (1, 1) {
                        centre = expected;
                    }
                }
                for coordinates in [
                    Some([-0.01, 0.5]),
                    Some([1.01, 0.5]),
                    Some([0.5, -0.01]),
                    Some([0.5, 1.01]),
                    Some([f32::INFINITY, 0.5]),
                    Some([0.5, f32::NAN]),
                    None,
                ] {
                    set_pointer(
                        &mut remote,
                        coordinates.map(|coordinates| Pointer::Picture { coordinates }),
                    );
                    assert_eq!(read_camera(&mut remote), vec![0xFF; length]);
                    set_pointer(&mut remote, Pointer::picture([0.5, 0.5]));
                    assert_eq!(read_camera(&mut remote), centre);
                }
                set_pointer(&mut remote, Some(Pointer::Plain([0.5, 0.5])));
                assert_eq!(read_camera(&mut remote), expected_camera(format, 512, 324));
            }
        }
    }
}

fn expected_camera(format: u8, mx: u16, y: u16) -> Vec<u8> {
    let [left, right] = [mx - 128, mx + 128];
    if format == 1 {
        let high = ((y >> 8) * 0x44) | ((left >> 8) * 0x10) | (right >> 8);
        return vec![
            left as u8,
            y as u8,
            high as u8,
            right as u8,
            y as u8,
            255,
            255,
            255,
            255,
            255,
        ];
    }
    let mut bytes = Vec::new();
    for x in [left, right] {
        bytes.extend([
            x as u8,
            y as u8,
            ((y >> 8) * 0x40 + (x >> 8) * 0x10 + 2) as u8,
        ]);
        if format == 5 {
            let [x, y] = [(x / 8) as u8, (y / 8) as u8];
            bytes.extend([
                x.saturating_sub(2),
                y.saturating_sub(2),
                x + 2,
                y + 2,
                0,
                100,
            ]);
        }
    }
    bytes.resize(bytes.len() * 2, 0xFF);
    bytes
}

#[test]
fn projected_camera_pair_keeps_slots_when_dots_leave_view() {
    let encode = super::encode_camera;
    assert_eq!(
        encode(1, Some([[-1., 128.], [256., 128.]])),
        [255, 255, 0xF1, 0, 128, 255, 255, 255, 255, 255],
    );
    assert_eq!(
        encode(3, Some([[767., 128.], [1023., -1.]])),
        [255, 128, 0x22, 255, 255, 255, 255, 255, 255, 255, 255, 255],
    );
    for (format, length) in [(1, 10), (3, 12), (5, 36)] {
        assert_eq!(
            encode(format, Some([[767., 768.], [1024., 128.]])),
            vec![0xFF; length]
        );
    }
}

#[test]
fn pointer_snapshots_preserve_the_old_array_and_round_trip_picture_coordinates() {
    let plain = Some(Pointer::Plain([0.25, 0.75]));
    let picture = Pointer::picture([0.25, 0.75]);
    assert_eq!(
        serde_json::from_str::<Option<Pointer>>("[0.25,0.75]").unwrap(),
        plain
    );
    assert_eq!(serde_json::to_string(&plain).unwrap(), "[0.25,0.75]");
    let json = serde_json::to_string(&picture).unwrap();
    assert_eq!(
        serde_json::from_str::<Option<Pointer>>(&json).unwrap(),
        picture
    );
}

#[test]
fn eeprom_calibration_and_checksums_match_the_specified_bytes() {
    let remote = Remote::new();
    assert_eq!(
        &remote.eeprom()[..0x2A],
        &[
            0x80, 0xA0, 0x8B, 0x80, 0xA0, 0x80, 0x60, 0x30, 0x80, 0x60, 0x10, 0x80, 0xA0, 0x8B,
            0x80, 0xA0, 0x80, 0x60, 0x30, 0x80, 0x60, 0x10, 0x80, 0x80, 0x80, 0x00, 0x9A, 0x9A,
            0x9A, 0x00, 0x40, 0xE3, 0x80, 0x80, 0x80, 0x00, 0x9A, 0x9A, 0x9A, 0x00, 0x40, 0xE3,
        ]
    );
    assert!(remote.eeprom()[0x2A..].iter().all(|byte| *byte == 0));
}

#[test]
fn the_old_sample_calibration_is_replaced_and_the_new_one_has_no_lens_offset() {
    let current = Remote::new().eeprom().to_vec();
    let points = |bytes: &[u8]| {
        let high = |shift: u8| u32::from(bytes[2] >> shift & 3) << 8;
        [
            [u32::from(bytes[0]) | high(4), u32::from(bytes[1]) | high(6)],
            [u32::from(bytes[3]) | high(0), u32::from(bytes[4]) | high(2)],
        ]
    };
    let all = [points(&current[..5]), points(&current[5..10])].concat();
    for (axis, centre) in [512, 384].into_iter().enumerate() {
        assert_eq!(all.iter().map(|point| point[axis]).sum::<u32>(), 4 * centre);
    }

    let mut old = current.clone();
    let sample = [
        0xA1, 0xAA, 0x8B, 0x99, 0xAE, 0x9E, 0x78, 0x30, 0xA7, 0x74, 0xD3,
    ];
    old[..11].copy_from_slice(&sample);
    old[11..22].copy_from_slice(&sample);
    old[0x30] = 0xAB;
    let mut remote = Remote::new();
    assert!(remote.load_eeprom(&old));
    assert_eq!(remote.eeprom()[..0x30], current[..0x30]);
    assert_eq!(remote.eeprom()[0x30], 0xAB);
}

#[test]
fn a_known_pointer_origin_places_the_mouse_on_the_guests_own_mapping() {
    // What the library computes from the camera midpoint, as fractions of the picture.
    let guest = |[x, y]: [f64; 2], origin: f32| {
        let scale = f64::from(library_scale(origin));
        [
            0.5 + (512.0 - x) / 512.0 * scale / 2.0,
            0.5 + ((y - 384.0) / 512.0 + f64::from(origin)) * scale / 2.0 - 1.0 / 60.0,
        ]
    };
    for (bar_above, origins) in [(false, [0.2, 0.35, 0.0]), (true, [-0.2, -0.15, 0.0])] {
        let settings = PictureSettings {
            bar_above,
            widescreen: true,
        };
        for origin in origins {
            let view = PictureView {
                settings,
                origin: Some(origin),
                gain: None,
            };
            for point in [
                [0.5, 0.5],
                [0.05, 0.05],
                [0.95, 0.05],
                [0.05, 0.95],
                [0.95; 2],
            ] {
                let coordinates = match view.mouse(point).unwrap() {
                    Pointer::Picture { coordinates } => coordinates,
                    Pointer::ExtendedPicture {
                        extended_coordinates,
                    } => extended_coordinates,
                    Pointer::Plain(_) => unreachable!(),
                };
                let shown = guest(settings.project(coordinates), origin);
                for axis in 0..2 {
                    let error = shown[axis] - f64::from(point[axis]);
                    assert!(error.abs() < 0.003, "{origin} {point:?} {shown:?}");
                }
            }
        }
        // Wii Sports' origins give the table's own rows.
        let (row, table) = (PictureRow::from_origin(origins[1]), settings.row());
        assert!((row.centre_y - table.centre_y).abs() < 0.5);
        assert!((row.span_x - table.span_x).abs() < 1.0);
        assert_eq!(
            PictureView::from(settings).mouse([0.3, 0.6]),
            Pointer::picture([0.3, 0.6])
        );
    }
}

#[test]
fn a_known_cursor_gain_shortens_the_way_and_keeps_both_dots_in_view() {
    let row = |origin, gain| {
        PictureView {
            settings: PictureSettings::default(),
            origin,
            gain: Some(gain),
        }
        .row()
    };
    // The spec's table for a picture of 608 or 832 by 456 with one scale for both axes.
    for (origin, gain, spans, centre) in [
        (0.2, [0.9, 1.2], [500.6, 375.5], 287.9),
        (-0.2, [0.9, 1.2], [500.6, 375.5], 492.7),
        (0.2, [0.7564, 1.38], [595.7, 326.5], 287.0),
        (-0.2, [0.7564, 1.38], [595.7, 326.5], 491.8),
    ] {
        let row = row(Some(origin), gain);
        assert!((row.span_x - spans[0]).abs() < 0.2, "{row:?}");
        assert!((row.span_y - spans[1]).abs() < 0.2, "{row:?}");
        assert!((row.centre_y - centre).abs() < 0.1, "{row:?}");
    }
    for origin in [-0.7f32, -0.2, 0., 0.2, 0.7] {
        let bits = |row: PictureRow| {
            [row.centre_x, row.span_x, row.centre_y, row.span_y].map(f64::to_bits)
        };
        let plain = PictureRow::from_origin(origin);
        assert_eq!(bits(row(Some(origin), [1., 1.])), bits(plain), "{origin}");
    }
    let wide = row(Some(0.0), [0.7, 0.7]);
    assert!(wide.centre_x + wide.span_x / 2. <= 895.);
    assert!(wide.centre_y + wide.span_y / 2. <= 767.);
    // Without the origin the settings' row is no title's, so a gain has nothing to work on.
    assert_eq!(row(None, [0.9, 1.2]), PictureSettings::default().row());
}

#[test]
fn multi_packet_eeprom_read_has_handwritten_calibration_packets() {
    let mut remote = fresh();
    request_read(&mut remote, 0x00, [0xFF, 0x00, 0x00], 42);
    assert_eq!(
        remote.poll(),
        Some(vec![
            0x21, 0x00, 0x00, 0xF0, 0x00, 0x00, 0x80, 0xA0, 0x8B, 0x80, 0xA0, 0x80, 0x60, 0x30,
            0x80, 0x60, 0x10, 0x80, 0xA0, 0x8B, 0x80, 0xA0,
        ])
    );
    assert_eq!(
        remote.poll(),
        Some(vec![
            0x21, 0x00, 0x00, 0xF0, 0x00, 0x10, 0x80, 0x60, 0x30, 0x80, 0x60, 0x10, 0x80, 0x80,
            0x80, 0x00, 0x9A, 0x9A, 0x9A, 0x00, 0x40, 0xE3,
        ])
    );
    assert_eq!(
        remote.poll(),
        Some(vec![
            0x21, 0x00, 0x00, 0x90, 0x00, 0x20, 0x80, 0x80, 0x80, 0x00, 0x9A, 0x9A, 0x9A, 0x00,
            0x40, 0xE3, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ])
    );
    assert_eq!(remote.poll(), None);
}

#[test]
fn eeprom_write_read_and_change_notification() {
    let mut remote = fresh();
    assert!(!remote.eeprom_changed());
    write_result(&mut remote, 0x00, [0xAA, 0x12, 0x34], &[1, 2, 3, 4], 0);
    assert_eq!(&remote.eeprom()[0x1234..0x1238], &[1, 2, 3, 4]);
    assert!(remote.eeprom_changed());
    assert!(!remote.eeprom_changed());

    request_read(&mut remote, 0x00, [0x00, 0x12, 0x34], 4);
    let mut expected = vec![0x21, 0x00, 0x00, 0x30, 0x12, 0x34, 1, 2, 3, 4];
    expected.resize(22, 0);
    assert_eq!(remote.poll(), Some(expected));

    write_result(&mut remote, 0x00, [0x00, 0x12, 0x34], &[1, 2, 3, 4], 0);
    assert!(!remote.eeprom_changed());
}

#[test]
fn eeprom_bad_sizes_and_ranges_do_not_write() {
    let mut remote = fresh();
    let before = remote.eeprom().to_vec();
    for size in [0, 17, 255] {
        let mut report = vec![0x16, 0x00, 0x00, 0x00, 0x2A, size];
        report.resize(22, 0xCC);
        remote.output(&report);
        assert_eq!(remote.poll(), Some(vec![0x22, 0x00, 0x00, 0x16, 0x04]));
    }
    write_result(&mut remote, 0x00, [0x00, 0x16, 0xFF], &[1, 2], 8);
    write_result(&mut remote, 0x00, [0x00, 0x17, 0x00], &[1], 8);
    write_result(&mut remote, 0x00, [0x00, 0xFF, 0xFF], &[1, 2], 8);
    assert_eq!(remote.eeprom(), before);
    assert!(!remote.eeprom_changed());
}

#[test]
fn eeprom_packets_fail_if_any_real_byte_is_outside() {
    let mut remote = fresh();
    request_read(&mut remote, 0x00, [0x00, 0x16, 0xF8], 16);
    let mut expected = vec![0x21, 0x00, 0x00, 0xF8, 0x16, 0xF8];
    expected.resize(22, 0);
    assert_eq!(remote.poll(), Some(expected));
    assert_eq!(remote.poll(), None);

    request_read(&mut remote, 0x00, [0x00, 0x16, 0xF0], 32);
    let mut first = vec![0x21, 0x00, 0x00, 0xF0, 0x16, 0xF0];
    first.resize(22, 0);
    assert_eq!(remote.poll(), Some(first));
    let mut second = vec![0x21, 0x00, 0x00, 0xF8, 0x17, 0x00];
    second.resize(22, 0);
    assert_eq!(remote.poll(), Some(second));
    assert_eq!(remote.poll(), None);

    request_read(&mut remote, 0x00, [0x00, 0xFF, 0xFF], 17);
    let mut wrapped = vec![0x21, 0x00, 0x00, 0xF8, 0xFF, 0xFF];
    wrapped.resize(22, 0);
    assert_eq!(remote.poll(), Some(wrapped));
    assert_eq!(remote.poll(), None);

    request_read(&mut remote, 0x00, [0x00, 0x16, 0xFF], 1);
    let mut last = vec![0x21, 0x00, 0x00, 0x00, 0x16, 0xFF, 0x00];
    last.resize(22, 0);
    assert_eq!(remote.poll(), Some(last));
}

#[test]
fn zero_length_read_has_no_reply_even_for_bad_flags() {
    let mut remote = fresh();
    request_read(&mut remote, 0x0C, [0xA4, 0x00, 0xFF], 0);
    assert_eq!(remote.poll(), None);
}

#[test]
fn speaker_registers_read_write_alias_and_range_errors() {
    let mut remote = fresh();
    write_result(
        &mut remote,
        0x04,
        [0xA2, 0x00, 0x00],
        &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
        0,
    );
    request_read(&mut remote, 0x08, [0xA3, 0xFF, 0x00], 1);
    let mut alias = vec![0x21, 0x00, 0x00, 0x00, 0xFF, 0x00, 1];
    alias.resize(22, 0);
    assert_eq!(remote.poll(), Some(alias));

    write_result(&mut remote, 0x04, [0xA2, 0x00, 0x09], &[88, 99], 8);
    request_read(&mut remote, 0x04, [0xA2, 0x00, 0x09], 1);
    let mut unchanged = vec![0x21, 0x00, 0x00, 0x00, 0x00, 0x09, 10];
    unchanged.resize(22, 0);
    assert_eq!(remote.poll(), Some(unchanged));

    request_read(&mut remote, 0x04, [0xA2, 0x00, 0x08], 3);
    let mut crossing = vec![0x21, 0x00, 0x00, 0xF8, 0x00, 0x08];
    crossing.resize(22, 0);
    assert_eq!(remote.poll(), Some(crossing));

    request_read(&mut remote, 0x04, [0xA2, 0x00, 0x0A], 1);
    let mut outside = vec![0x21, 0x00, 0x00, 0xF8, 0x00, 0x0A];
    outside.resize(22, 0);
    assert_eq!(remote.poll(), Some(outside));
}

#[test]
fn camera_register_multi_packet_read_and_late_error() {
    let mut remote = fresh();
    write_result(
        &mut remote,
        0x04,
        [0xB0, 0x00, 0x00],
        &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        0,
    );
    write_result(
        &mut remote,
        0x04,
        [0xB0, 0x00, 0x10],
        &[
            16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31,
        ],
        0,
    );
    write_result(
        &mut remote,
        0x04,
        [0xB0, 0x00, 0x20],
        &[
            32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47,
        ],
        0,
    );
    write_result(&mut remote, 0x04, [0xB0, 0x00, 0x30], &[48, 49, 50, 51], 0);

    request_read(&mut remote, 0x04, [0xB1, 0x00, 0x00], 52);
    assert_eq!(
        remote.poll(),
        Some(vec![
            0x21, 0, 0, 0xF0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
        ])
    );
    assert_eq!(
        remote.poll(),
        Some(vec![
            0x21, 0, 0, 0xF0, 0, 0x10, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30,
            31,
        ])
    );
    assert_eq!(
        remote.poll(),
        Some(vec![
            0x21, 0, 0, 0xF0, 0, 0x20, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46,
            47,
        ])
    );
    let mut last = vec![0x21, 0, 0, 0x30, 0, 0x30, 48, 49, 50, 51];
    last.resize(22, 0);
    assert_eq!(remote.poll(), Some(last));

    write_result(
        &mut remote,
        0x04,
        [0xB0, 0x00, 0x30],
        &[90, 91, 92, 93, 94],
        8,
    );
    request_read(&mut remote, 0x04, [0xB0, 0x00, 0x20], 21);
    assert_eq!(
        remote.poll(),
        Some(vec![
            0x21, 0, 0, 0xF0, 0, 0x20, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46,
            47,
        ])
    );
    let mut error = vec![0x21, 0, 0, 0xF8, 0, 0x30];
    error.resize(22, 0);
    assert_eq!(remote.poll(), Some(error));
    assert_eq!(remote.poll(), None);
}

#[test]
fn absent_unknown_and_both_flag_register_errors() {
    let mut remote = fresh();
    for first in [0xA4, 0xA5, 0xA6, 0xA7] {
        request_read(&mut remote, 0x04, [first, 0x00, 0x00], 1);
        let mut expected = vec![0x21, 0, 0, 0xF7, 0, 0];
        expected.resize(22, 0);
        assert_eq!(remote.poll(), Some(expected));
        write_result(&mut remote, 0x04, [first, 0x00, 0x00], &[1], 7);
    }

    request_read(&mut remote, 0x04, [0xA0, 0x00, 0x00], 1);
    let mut unknown = vec![0x21, 0, 0, 0xF8, 0, 0];
    unknown.resize(22, 0);
    assert_eq!(remote.poll(), Some(unknown));

    request_read(&mut remote, 0x0C, [0xA2, 0x00, 0x00], 1);
    let mut both = vec![0x21, 0, 0, 0xF8, 0, 0];
    both.resize(22, 0);
    assert_eq!(remote.poll(), Some(both));
    write_result(&mut remote, 0x0C, [0xA2, 0x00, 0x00], &[1], 4);
}

#[test]
fn queued_reports_use_current_buttons_but_fixed_contents() {
    let mut remote = fresh();
    remote.set_input(Input {
        battery: 19,
        ..Input::default()
    });
    remote.output(&[0x15, 0x00]);
    remote.set_input(Input {
        buttons: Buttons(Buttons::HOME | Buttons::TWO),
        battery: 200,
        ..Input::default()
    });
    remote.output(&[0x11, 0xF0]);
    assert_eq!(
        remote.poll(),
        Some(vec![0x20, 0x00, 0x81, 0x01, 0x00, 0x00, 19])
    );

    request_read(&mut remote, 0x00, [0x00, 0x00, 0x00], 1);
    write_bytes(&mut remote, 0x00, [0x00, 0x00, 0x00], &[0x55]);
    assert_eq!(
        remote.poll(),
        Some(vec![
            0x21, 0x00, 0x81, 0x00, 0x00, 0x00, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ])
    );
    assert_eq!(remote.poll(), Some(vec![0x22, 0x00, 0x81, 0x16, 0x00]));
}

#[test]
fn change_driven_and_continuous_reporting() {
    let mut remote = fresh();
    assert_eq!(remote.poll(), None);
    remote.set_input(Input {
        buttons: Buttons(Buttons::A),
        ..Input::default()
    });
    assert_eq!(remote.poll(), Some(vec![0x30, 0x00, 0x08]));
    assert_eq!(remote.poll(), None);
    remote.set_input(Input {
        buttons: Buttons(Buttons::A),
        acceleration: [1.0, 0.0, 0.0],
        ..Input::default()
    });
    assert_eq!(remote.poll(), None);

    assert_eq!(
        select_mode(&mut remote, 0x31),
        vec![0x31, 0x00, 0x08, 0x9A, 0x80, 0x80]
    );
    assert_eq!(remote.poll(), None);
    remote.output(&[0x12, 0x00, 0x31]);
    assert_eq!(
        remote.poll(),
        Some(vec![0x31, 0x00, 0x08, 0x9A, 0x80, 0x80])
    );
    remote.output(&[0x12, 0x04, 0x31]);
    let expected = vec![0x31, 0x00, 0x08, 0x9A, 0x80, 0x80];
    assert_eq!(remote.poll(), Some(expected.clone()));
    assert_eq!(remote.poll(), Some(expected));
}

#[test]
fn interleaved_second_half_uses_the_first_half_snapshot() {
    let mut remote = prepared_remote(Some(5));
    let first = select_mode(&mut remote, 0x3E);
    assert_eq!(first[0], 0x3E);
    let second = remote.poll().unwrap();
    assert_eq!(second[0], 0x3F);
    assert_eq!(remote.poll(), None);

    assert_eq!(select_mode(&mut remote, 0x3E), first);
    remote.set_input(Input {
        buttons: Buttons(Buttons::HOME),
        acceleration: [-2.125, 1.75, 2.875],
        pointer: Some(Pointer::Plain([0.5, 0.5])),
        battery: 173,
        extension: Default::default(),
    });
    assert_eq!(remote.poll(), Some(second));
    let changed = remote.poll().unwrap();
    assert_eq!(changed[0], 0x3E);
    assert_eq!(changed[2] & 0x80, 0x80);
    let changed_second = remote.poll().unwrap();
    assert_eq!(changed_second[0], 0x3F);
    assert_eq!(changed_second[2] & 0x80, 0x80);
}

#[test]
fn queued_status_and_reads_precede_due_data() {
    let mut remote = fresh();
    remote.output(&[0x12, 0x04, 0x30]);
    assert_eq!(remote.poll(), Some(vec![0x30, 0, 0]));
    remote.output(&[0x15, 0x00]);
    assert_eq!(remote.poll(), Some(vec![0x20, 0, 0, 0, 0, 0, 200]));
    assert_eq!(remote.poll(), Some(vec![0x30, 0, 0]));

    request_read(&mut remote, 0x00, [0x00, 0x00, 0x2A], 17);
    let mut first = vec![0x21, 0, 0, 0xF0, 0, 0x2A];
    first.resize(22, 0);
    assert_eq!(remote.poll(), Some(first));
    let mut second = vec![0x21, 0, 0, 0x00, 0, 0x3A, 0];
    second.resize(22, 0);
    assert_eq!(remote.poll(), Some(second));
    assert_eq!(remote.poll(), Some(vec![0x30, 0, 0]));
}

#[test]
fn queue_holds_at_most_sixty_four_entries() {
    let mut remote = fresh();
    for _ in 0..65 {
        remote.output(&[0x15, 0x00]);
    }
    for _ in 0..64 {
        assert_eq!(remote.poll(), Some(vec![0x20, 0, 0, 0, 0, 0, 200]));
    }
    assert_eq!(remote.poll(), None);
}

#[test]
fn one_long_read_counts_as_one_queue_entry() {
    let mut remote = fresh();
    request_read(&mut remote, 0x00, [0x00, 0x00, 0x2A], 32);
    for _ in 0..64 {
        remote.output(&[0x15, 0x00]);
    }
    for address in [0x002A_u16, 0x003A] {
        let mut packet = vec![0x21, 0, 0, 0xF0];
        packet.extend_from_slice(&address.to_be_bytes());
        packet.resize(22, 0);
        assert_eq!(remote.poll(), Some(packet));
    }
    for _ in 0..63 {
        assert_eq!(remote.poll(), Some(vec![0x20, 0, 0, 0, 0, 0, 200]));
    }
    assert_eq!(remote.poll(), None);
}

#[test]
fn clone_equality_holds_through_a_multi_packet_read() {
    let mut remote = fresh();
    request_read(&mut remote, 0x00, [0x00, 0x00, 0x00], 42);
    assert!(remote.poll().is_some());
    let mut cloned = remote.clone();
    assert_eq!(remote, cloned);
    let input = Input {
        buttons: Buttons(Buttons::PLUS | Buttons::B),
        ..Input::default()
    };
    remote.set_input(input);
    cloned.set_input(input);
    assert_eq!(remote.poll(), cloned.poll());
    assert_eq!(remote, cloned);
    assert_eq!(remote.poll(), cloned.poll());
    assert_eq!(remote, cloned);
    assert_eq!(remote.poll(), Some(vec![0x30, 0x10, 0x04]));
    assert_eq!(cloned.poll(), Some(vec![0x30, 0x10, 0x04]));
    assert_eq!(remote.poll(), None);
    assert_eq!(cloned.poll(), None);
}

#[test]
fn load_eeprom_validates_length_and_clears_program_change_notification() {
    let mut remote = fresh();
    let before = remote.clone();
    assert!(!remote.load_eeprom(&[0; EEPROM_SIZE - 1]));
    assert_eq!(remote, before);
    assert!(!remote.load_eeprom(&[0; EEPROM_SIZE + 1]));
    assert_eq!(remote, before);

    write_result(&mut remote, 0x00, [0x00, 0x01, 0x00], &[9], 0);
    assert!(remote.eeprom_changed());
    let replacement = vec![0xA5; EEPROM_SIZE];
    assert!(remote.load_eeprom(&replacement));
    assert_eq!(remote.eeprom(), replacement);
    assert!(!remote.eeprom_changed());
}

#[test]
fn disconnect_resets_link_state_but_keeps_eeprom() {
    let mut remote = fresh();
    write_result(&mut remote, 0x00, [0x00, 0x01, 0x00], &[0x5A], 0);
    write_result(&mut remote, 0x04, [0xA2, 0x00, 0x00], &[7], 0);
    write_result(&mut remote, 0x04, [0xB0, 0x00, 0x33], &[3], 0);
    remote.output(&[0x11, 0xF1]);
    remote.output(&[0x13, 0x05]);
    remote.output(&[0x1A, 0x05]);
    remote.output(&[0x14, 0x05]);
    remote.output(&[0x12, 0x05, 0x3E]);
    request_read(&mut remote, 0x00, [0x00, 0x00, 0x00], 42);

    remote.disconnect();
    assert_eq!(remote.mode(), (0x30, false));
    assert_eq!(remote.leds(), 0);
    assert!(!remote.rumble());
    assert_eq!(remote.eeprom()[0x100], 0x5A);
    assert_eq!(remote.poll(), Some(vec![0x30, 0x00, 0x00]));
    assert_eq!(remote.poll(), None);

    request_read(&mut remote, 0x04, [0xA2, 0x00, 0x00], 1);
    let mut speaker = vec![0x21, 0, 0, 0, 0, 0, 0];
    speaker.resize(22, 0);
    assert_eq!(remote.poll(), Some(speaker));
    request_read(&mut remote, 0x04, [0xB0, 0x00, 0x33], 1);
    let mut camera = vec![0x21, 0, 0, 0, 0, 0x33, 0];
    camera.resize(22, 0);
    assert_eq!(remote.poll(), Some(camera));
    remote.output(&[0x15, 0x00]);
    assert_eq!(remote.poll(), Some(vec![0x20, 0, 0, 0, 0, 0, 200]));
}

#[test]
fn deterministic_random_reports_and_inputs_never_panic() {
    let mut remote = Remote::new();
    let mut state = 0xD1B5_4A32_96C3_78E1_u64;
    for step in 0..5000 {
        let mut next = || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            state
        };
        let length = (next() % 30) as usize;
        let report: Vec<u8> = (0..length).map(|_| next() as u8).collect();
        remote.output(&report);
        let acceleration = [
            (next() as i32).wrapping_sub(i32::MAX) as f32 / 100_000_000.0,
            match step % 11 {
                0 => f32::NAN,
                1 => f32::INFINITY,
                2 => f32::NEG_INFINITY,
                _ => (next() as i32) as f32 / 50_000_000.0,
            },
            (next() as i32) as f32 / 80_000_000.0,
        ];
        let pointer = match step % 7 {
            0 => None,
            1 => Some(Pointer::Plain([f32::NAN, 0.5])),
            _ => Some(Pointer::Plain([
                (next() as i32) as f32 / 1_000_000_000.0,
                (next() as i32) as f32 / 1_000_000_000.0,
            ])),
        };
        remote.set_input(Input {
            buttons: Buttons(next() as u16),
            acceleration,
            pointer,
            battery: next() as u8,
            extension: Default::default(),
        });
        for _ in 0..3 {
            if let Some(report) = remote.poll() {
                assert!(!report.is_empty());
                assert!(report.len() <= 22);
            }
        }
        if step % 251 == 0 {
            remote.disconnect();
        }
    }
}

#[test]
fn speaker_mute_is_latched_independently_of_enable() {
    let mut remote = Remote::new();
    remote.output(&[0x14, 0x04]);
    remote.output(&[0x19, 0x06]);
    assert!(remote.speaker_enabled && remote.speaker_muted);
    assert_eq!(remote.poll(), Some(vec![0x22, 0, 0, 0x19, 0]));
    remote.output(&[0x19, 0]);
    assert!(remote.speaker_enabled && !remote.speaker_muted);
    remote.output(&[0x19, 0x04]);
    remote.disconnect();
    assert!(!remote.speaker_enabled && !remote.speaker_muted);
}

#[test]
fn extension_registers_and_status_gate_all_stream_modes() {
    use crate::remote::ExtensionKind;

    let mut remote = fresh();
    remote.plug_extension(ExtensionKind::Nunchuk, false);
    assert_eq!(remote.poll().unwrap(), [0x20, 0, 0, 2, 0, 0, 200]);
    assert_eq!(remote.poll(), None);
    remote.output(&[0x12, 2, 0x38]);
    assert_eq!(remote.poll().unwrap(), [0x22, 0, 0, 0x12, 5]);
    assert_eq!(remote.poll(), None);
    write_result(&mut remote, 4, [0xA5, 0xAE, 0xF0], &[0x55], 0);
    request_read(&mut remote, 4, [0xA4, 0xAB, 0xFA], 6);
    let identity = remote.poll().unwrap();
    assert_eq!(
        &identity[..12],
        &[0x21, 0, 0, 0x50, 0xAB, 0xFA, 0, 0, 0xA4, 0x20, 0, 0]
    );
    request_read(&mut remote, 4, [0xA4, 0x00, 0xF0], 17);
    let mut first = vec![
        0x21, 0, 0, 0xF0, 0x00, 0xF0, 0x55, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        0x00, 0x00, 0xA4, 0x20, 0x00, 0x00,
    ];
    assert_eq!(remote.poll(), Some(first.clone()));
    let mut late_error = vec![0x21, 0, 0, 0xF8, 0x01, 0x00];
    late_error.resize(22, 0);
    assert_eq!(remote.poll(), Some(late_error));
    assert_eq!(remote.poll(), None);
    request_read(&mut remote, 4, [0xA4, 0x00, 0xF8], 16);
    first = vec![0x21, 0, 0, 0xF8, 0x00, 0xF8];
    first.resize(22, 0);
    assert_eq!(remote.poll(), Some(first));
    assert_eq!(remote.poll(), None);
    request_read(&mut remote, 4, [0xA6, 0x00, 0xF0], 17);
    let mut absent_error = vec![0x21, 0, 0, 0xF7, 0x00, 0xF0];
    absent_error.resize(22, 0);
    assert_eq!(remote.poll(), Some(absent_error));
    assert_eq!(remote.poll(), None);
    write_result(&mut remote, 4, [0xA4, 0x00, 0xFF], &[1, 2], 8);
    write_result(&mut remote, 4, [0xA6, 0x00, 0xF0], &[0x55], 7);
    assert_eq!(remote.poll(), None);
    for (mode, offset) in [
        (0x32, 3),
        (0x34, 3),
        (0x35, 6),
        (0x36, 13),
        (0x37, 16),
        (0x3D, 1),
    ] {
        let report = select_mode(&mut remote, mode);
        assert_eq!(&report[offset..offset + 6], &[128, 128, 128, 128, 178, 3]);
        assert_eq!(remote.poll(), None);
    }
    remote.plug_extension(ExtensionKind::None, false);
    assert_eq!(remote.poll().unwrap()[3] & 2, 0);
    assert_eq!(remote.poll(), None);
}

#[test]
fn inactive_motion_plus_is_polled_without_interrupting_continuous_reports() {
    use crate::remote::ExtensionKind::{None as Bare, Nunchuk};

    let mut remote = fresh();
    remote.output(&[0x12, 4, 0x33]);
    let data = remote.poll().unwrap();
    assert_eq!(data[0], 0x33);
    for attached in [true, false] {
        remote.plug_extension(Bare, attached);
        assert_eq!(remote.extension(), (Bare, attached));
        assert_eq!(remote.poll().unwrap(), data);
        request_read(&mut remote, 4, [0xa6, 0, 0xfa], 6);
        let identity = remote.poll().unwrap();
        assert_eq!(identity[0], 0x21);
        if attached {
            assert_eq!(identity[3], 0x50);
            assert_eq!(&identity[6..12], &[0, 0, 0xa6, 0x20, 0, 5]);
        } else {
            assert_eq!(identity[3], 0xf7);
        }
        remote.output(&[0x15, 0]);
        assert_eq!(remote.poll().unwrap(), [0x20, 0, 0, 0, 0, 0, 200]);
        assert_eq!(remote.poll().unwrap(), data);
    }

    remote.plug_extension(Bare, true);
    write_result(&mut remote, 4, [0xa6, 0, 0xf0], &[0x55], 0);
    assert_eq!(remote.poll().unwrap(), data);
    write_result(&mut remote, 4, [0xa6, 0, 0xfe], &[5], 0);
    assert_eq!(remote.poll().unwrap(), data);
    remote.advance_time(20_000);
    assert_eq!(remote.poll().unwrap(), [0x20, 0, 0, 2, 0, 0, 200]);
    assert_eq!(remote.poll(), None);
    assert_eq!(select_mode(&mut remote, 0x37)[21] & 2, 2);
    remote.plug_extension(Bare, false);
    assert_eq!(remote.poll().unwrap(), [0x20, 0, 0, 0, 0, 0, 200]);
    assert_eq!(remote.poll(), None);

    // A visible back extension still reports both edges.
    remote.output(&[0x12, 4, 0x33]);
    remote.plug_extension(Bare, true);
    assert_eq!(remote.poll().unwrap(), data);
    for (kind, bit) in [(Nunchuk, 2), (Bare, 0)] {
        remote.plug_extension(kind, true);
        assert_eq!(remote.poll().unwrap(), [0x20, 0, 0, bit, 0, 0, 200]);
        assert_eq!(remote.poll(), None);
        remote.output(&[0x12, 4, 0x33]);
    }
}

#[test]
fn motion_plus_save_restores_status_gating_and_interleaved_samples() {
    use crate::remote::ExtensionKind;

    fn restore(remote: &Remote) -> Remote {
        let state = serde_json::to_vec(remote).unwrap();
        let restored: Remote = serde_json::from_slice(&state).unwrap();
        assert_eq!(remote, &restored);
        assert!(restored.valid_state());
        restored
    }

    let mut remote = fresh();
    remote.plug_extension(ExtensionKind::Nunchuk, true);
    remote = restore(&remote);
    assert_eq!(remote.poll().unwrap()[3] & 2, 2);
    assert_eq!(remote.poll(), None);
    write_result(&mut remote, 4, [0xA6, 0, 0xF0], &[0x55], 0);
    write_result(&mut remote, 4, [0xA4, 0, 0xF0], &[0x55], 0);
    write_result(&mut remote, 4, [0xA6, 0, 0xFE], &[5], 0);
    assert_eq!(remote.poll().unwrap(), [0x20, 0, 0, 0, 0, 0, 200]);
    assert_eq!(remote.poll(), None);
    remote.advance_time(20_000);
    assert_eq!(remote.poll().unwrap(), [0x20, 0, 0, 2, 0, 0, 200]);
    assert_eq!(remote.poll(), None);
    let first = select_mode(&mut remote, 0x37);
    assert_eq!(first[21] & 2, 2);
    let mut restored = restore(&remote);
    let next = remote.poll().unwrap();
    assert_eq!(next[21] & 2, 0);
    assert_eq!(restored.poll(), Some(next));
    assert_eq!(restored.poll(), remote.poll());

    write_result(&mut remote, 4, [0xA4, 0, 0xF0], &[0x55], 0);
    remote = restore(&remote);
    assert_eq!(remote.poll().unwrap()[3] & 2, 0);
    assert_eq!(remote.poll().unwrap()[3] & 2, 2);
    assert_eq!(remote.poll(), None);

    write_result(&mut remote, 4, [0xA4, 0, 0xF0], &[0xAA], 0);
    write_result(&mut remote, 4, [0xA4, 0, 0x40], &[1], 0);
    select_mode(&mut remote, 0x32);
    assert_eq!(remote.unknown_extension_keys(), 1);
    assert_eq!(remote.poll(), None);
    assert_eq!(remote.unknown_extension_keys(), 1);
    assert_eq!(restore(&remote).unknown_extension_keys(), 1);
}

#[test]
fn motion_plus_pending_activation_errors_and_cancel() {
    use crate::remote::ExtensionKind::None as Bare;

    let mut remote = fresh();
    remote.plug_extension(Bare, true);
    write_result(&mut remote, 4, [0xA6, 0, 0xF0], &[0x55], 0);
    write_result(&mut remote, 4, [0xA6, 0, 0xFE], &[5], 0);
    assert!(remote.motion_plus_activation_pending());
    let report = select_mode(&mut remote, 0x37);
    assert_eq!(&report[16..22], &[0; 6]);
    for port in [0xA4, 0xA6] {
        request_read(&mut remote, 4, [port, 0, 0xFA], 6);
        let mut error = vec![0x21, 0, 0, 0xF7, 0, 0xFA];
        error.resize(22, 0);
        assert_eq!(remote.poll().unwrap(), error);
        write_result(&mut remote, 4, [port, 0, 0xF0], &[0x55], 7);
    }
    remote.advance_time(19_999);
    assert!(remote.motion_plus_activation_pending());
    assert_eq!(remote.active_motion_plus_mode(), None);
    remote.disconnect();
    remote.advance_time(20_000);
    assert!(!remote.motion_plus_activation_pending());
    assert_eq!(remote.active_motion_plus_mode(), None);
    assert_eq!(remote.poll().unwrap(), [0x30, 0, 0]);
    assert_eq!(remote.poll(), None);
    remote.output(&[0x15, 0]);
    assert_eq!(remote.poll().unwrap(), [0x20, 0, 0, 0, 0, 0, 200]);
    request_read(&mut remote, 4, [0xA4, 0, 0xFA], 6);
    let mut error = vec![0x21, 0, 0, 0xF7, 0, 0xFA];
    error.resize(22, 0);
    assert_eq!(remote.poll().unwrap(), error);
    request_read(&mut remote, 4, [0xA6, 0, 0xFA], 6);
    let identity = remote.poll().unwrap();
    assert_eq!(
        &identity[..12],
        &[0x21, 0, 0, 0x50, 0, 0xFA, 0, 0, 0xA6, 0x20, 0, 5]
    );

    let mut removed = fresh();
    removed.plug_extension(Bare, true);
    write_result(&mut removed, 4, [0xA6, 0, 0xF0], &[0x55], 0);
    write_result(&mut removed, 4, [0xA6, 0, 0xFE], &[5], 0);
    removed.plug_extension(Bare, false);
    assert!(!removed.motion_plus_activation_pending());
    removed.advance_time(20_000);
    assert_eq!(removed.active_motion_plus_mode(), None);
    assert_eq!(removed.poll(), None);
    request_read(&mut removed, 4, [0xA6, 0, 0xFA], 6);
    let mut error = vec![0x21, 0, 0, 0xF7, 0, 0xFA];
    error.resize(22, 0);
    assert_eq!(removed.poll().unwrap(), error);
}

const MP_X: [u8; 64] = [
    0x10, 0xaa, 0xbc, 0x48, 0x37, 0x0d, 0xdf, 0xbc, 0x33, 0xa5, 0xcd, 0xf1, 0x40, 0x85, 0x57, 0x9f,
    0x78, 0x6c, 0x44, 0x3c, 0xd4, 0xd6, 0x29, 0x5f, 0x61, 0xe3, 0xae, 0xff, 0x17, 0x5e, 0x2c, 0xfd,
    0xe7, 0xc7, 0x50, 0xa4, 0x98, 0xf5, 0x05, 0xab, 0x8e, 0x9e, 0x51, 0xe3, 0xc5, 0x92, 0x71, 0x46,
    0x2b, 0xe8, 0x7a, 0xfa, 0xbc, 0x40, 0x49, 0x4f, 0x96, 0x19, 0x06, 0xac, 0x31, 0x19, 0x00, 0x00,
];

const MP_Y0: [u8; 64] = [
    0x44, 0x43, 0x42, 0x41, 0x2d, 0x36, 0x32, 0x30, 0x32, 0x2d, 0x45, 0x47, 0x4e, 0x45, 0x4c, 0x4c,
    0x41, 0x48, 0x43, 0x2d, 0x50, 0x4d, 0x2d, 0x45, 0x53, 0x49, 0x4f, 0x50, 0x52, 0x4f, 0x50, 0x00,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];

const MP_Y1: [u8; 64] = [
    0x6d, 0xae, 0x7a, 0x4e, 0x6a, 0x86, 0x53, 0x50, 0xa8, 0x18, 0xeb, 0x97, 0xe1, 0x26, 0x28, 0x51,
    0x6d, 0xb9, 0x23, 0x13, 0xc3, 0xb7, 0x89, 0xc7, 0x92, 0x5e, 0x21, 0x30, 0x02, 0x92, 0x48, 0x5b,
    0xf8, 0xac, 0x0c, 0xb6, 0xd5, 0x87, 0xe0, 0x4b, 0xf5, 0x2f, 0xf4, 0xa8, 0xa3, 0x27, 0xff, 0xfe,
    0xa0, 0x97, 0x48, 0x6d, 0x13, 0x6b, 0x2d, 0x65, 0x62, 0xcd, 0xdc, 0x7a, 0x83, 0x08, 0x02, 0x2e,
];

#[test]
fn motion_plus_challenge_is_readable_and_resets_on_activation() {
    use crate::remote::ExtensionKind::Nunchuk;

    let stage = |remote: &mut Remote| {
        request_read(remote, 4, [0xA4, 0, 0xF7], 1);
        let reply = remote.poll().unwrap();
        assert_eq!(reply.len(), 22);
        assert_eq!(&reply[..6], &[0x21, 0, 0, 0x00, 0, 0xF7]);
        reply[6]
    };
    let answers = |remote: &mut Remote| {
        request_read(remote, 4, [0xA4, 0, 0x50], 64);
        let mut out = Vec::new();
        for index in 0..4 {
            let reply = remote.poll().unwrap();
            assert_eq!(reply.len(), 22);
            assert_eq!(&reply[..4], &[0x21, 0, 0, 0xF0]);
            let address = (0x50 + index * 16) as u16;
            assert_eq!(&reply[4..6], &address.to_be_bytes());
            out.extend_from_slice(&reply[6..22]);
        }
        out
    };

    let mut remote = fresh();
    remote.plug_extension(Nunchuk, true);
    assert_eq!(remote.poll().unwrap(), [0x20, 0, 0, 2, 0, 0, 200]);
    write_result(&mut remote, 4, [0xA6, 0, 0xF0], &[0x55], 0);
    write_result(&mut remote, 4, [0xA6, 0, 0xFE], &[5], 0);
    assert_eq!(remote.poll().unwrap(), [0x20, 0, 0, 0, 0, 0, 200]);
    assert_eq!(remote.poll(), None);
    remote.advance_time(19_999);
    assert!(remote.motion_plus_activation_pending());
    remote.advance_time(1);
    assert_eq!(remote.poll().unwrap(), [0x20, 0, 0, 2, 0, 0, 200]);
    assert_eq!(remote.poll(), None);
    assert_eq!(remote.active_motion_plus_mode(), Some(5));

    assert_eq!(stage(&mut remote), 0x02);
    assert_eq!(answers(&mut remote), vec![0; 64]);
    write_result(&mut remote, 4, [0xA4, 0, 0xF1], &[0x33], 0);
    write_result(&mut remote, 4, [0xA4, 0, 0xF2], &[0x77], 0);
    request_read(&mut remote, 4, [0xA4, 0, 0xF1], 1);
    assert_eq!(
        &remote.poll().unwrap()[..7],
        &[0x21, 0, 0, 0x00, 0, 0xF1, 0x33]
    );
    request_read(&mut remote, 4, [0xA4, 0, 0xF2], 1);
    assert_eq!(
        &remote.poll().unwrap()[..7],
        &[0x21, 0, 0, 0x00, 0, 0xF2, 0x77]
    );
    assert_eq!(stage(&mut remote), 0x02);
    remote.advance_time(499_999);
    assert_eq!(stage(&mut remote), 0x02);
    assert_eq!(answers(&mut remote), vec![0; 64]);
    remote.advance_time(1);
    assert_eq!(stage(&mut remote), 0x0E);
    assert_eq!(answers(&mut remote), MP_X);

    write_result(&mut remote, 4, [0xA4, 0, 0xF1], &[0], 0);
    assert_eq!(stage(&mut remote), 0x14);
    assert_eq!(answers(&mut remote), MP_X);
    remote.advance_time(29_999);
    assert_eq!(stage(&mut remote), 0x14);
    assert_eq!(answers(&mut remote), MP_X);
    remote.advance_time(1);
    assert_eq!(stage(&mut remote), 0x1A);
    assert_eq!(answers(&mut remote), MP_Y0);
    write_result(&mut remote, 4, [0xA4, 0, 0xF1], &[0x99], 0);
    request_read(&mut remote, 4, [0xA4, 0, 0xF1], 1);
    assert_eq!(
        &remote.poll().unwrap()[..7],
        &[0x21, 0, 0, 0x00, 0, 0xF1, 0x99]
    );
    assert_eq!(stage(&mut remote), 0x1A);
    assert_eq!(answers(&mut remote), MP_Y0);

    write_result(&mut remote, 4, [0xA4, 0, 0xF0], &[0x55], 0);
    assert_eq!(remote.poll().unwrap(), [0x20, 0, 0, 0, 0, 0, 200]);
    assert_eq!(remote.poll().unwrap(), [0x20, 0, 0, 2, 0, 0, 200]);
    assert_eq!(remote.poll(), None);
    request_read(&mut remote, 4, [0xA6, 0, 0xF7], 1);
    assert_eq!(
        &remote.poll().unwrap()[..7],
        &[0x21, 0, 0, 0x00, 0, 0xF7, 0x1A]
    );
    write_result(&mut remote, 4, [0xA6, 0, 0xFE], &[5], 0);
    assert_eq!(remote.poll().unwrap(), [0x20, 0, 0, 0, 0, 0, 200]);
    assert_eq!(remote.poll(), None);
    remote.advance_time(20_000);
    assert_eq!(remote.poll().unwrap(), [0x20, 0, 0, 2, 0, 0, 200]);
    assert_eq!(remote.poll(), None);
    assert_eq!(stage(&mut remote), 0x02);
    assert_eq!(answers(&mut remote), MP_Y0);
    remote.advance_time(500_000);
    assert_eq!(stage(&mut remote), 0x0E);
    assert_eq!(answers(&mut remote), MP_X);
    write_result(&mut remote, 4, [0xA4, 0, 0xF1], &[1], 0);
    assert_eq!(stage(&mut remote), 0x14);
    assert_eq!(answers(&mut remote), MP_X);
    remote.advance_time(499_999);
    assert_eq!(stage(&mut remote), 0x14);
    assert_eq!(answers(&mut remote), MP_X);
    remote.advance_time(1);
    assert_eq!(stage(&mut remote), 0x1A);
    assert_eq!(answers(&mut remote), MP_Y1);
}
