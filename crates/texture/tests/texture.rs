#![cfg_attr(test, allow(clippy::unwrap_used))]

use alchemii_texture::*;

fn packed(words: &[u16]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_be_bytes()).collect()
}

fn nibbles(values: &[u8]) -> Vec<u8> {
    values
        .chunks(2)
        .map(|pair| pair[0] << 4 | pair[1])
        .collect()
}

fn expected_i4() -> Vec<u8> {
    let mut out = Vec::new();
    for row in 0..8 {
        for column in 0..8 {
            let value = row * 8 + column;
            out.extend([(value as u8 & 0xf) * 17; 4]);
        }
    }
    out
}

fn expected_i4_partial() -> Vec<u8> {
    let mut out = Vec::new();
    for row in 0..3 {
        for column in 0..5 {
            let value = row * 8 + column;
            out.extend([(value as u8 & 0xf) * 17; 4]);
        }
    }
    out
}

#[test]
fn codes_tiles_and_palette_flags() {
    let cases = [
        (0, Format::I4, (8, 8, 32), false),
        (1, Format::I8, (8, 4, 32), false),
        (2, Format::Ia4, (8, 4, 32), false),
        (3, Format::Ia8, (4, 4, 32), false),
        (4, Format::Rgb565, (4, 4, 32), false),
        (5, Format::Rgb5a3, (4, 4, 32), false),
        (6, Format::Rgba8, (4, 4, 64), false),
        (8, Format::C4, (8, 8, 32), true),
        (9, Format::C8, (8, 4, 32), true),
        (10, Format::C14x2, (4, 4, 32), true),
        (14, Format::Cmpr, (8, 8, 32), false),
    ];
    for (code, format, tile, indexed) in cases {
        assert_eq!(Format::from_code(code), Some(format));
        assert_eq!(format.tile(), tile);
        assert_eq!(format.uses_palette(), indexed);
    }
    for code in [7, 11, 12, 13, 15, u32::MAX] {
        assert_eq!(Format::from_code(code), None);
    }
    assert_eq!(PaletteFormat::from_code(0), Some(PaletteFormat::Ia8));
    assert_eq!(PaletteFormat::from_code(1), Some(PaletteFormat::Rgb565));
    assert_eq!(PaletteFormat::from_code(2), Some(PaletteFormat::Rgb5a3));
    assert_eq!(PaletteFormat::from_code(3), None);
}

#[test]
fn i4_tile_uses_high_nibble_first() {
    let values: Vec<u8> = (0..64).map(|index| (index % 16) as u8).collect();
    let actual = decode(Format::I4, 8, 8, &nibbles(&values), None).unwrap();
    assert_eq!(actual, expected_i4());
}

#[test]
fn i8_tile_is_row_major() {
    let values: Vec<u8> = (0..32).collect();
    let expected = values
        .iter()
        .flat_map(|value| [*value; 4])
        .collect::<Vec<_>>();
    assert_eq!(decode(Format::I8, 8, 4, &values, None).unwrap(), expected);
}

#[test]
fn ia4_tile_splits_alpha_and_intensity() {
    let mut data = Vec::new();
    let mut expected = Vec::new();
    for index in 0..32 {
        let alpha = index & 0xf;
        let intensity = 15 - alpha;
        data.push(alpha << 4 | intensity);
        expected.extend([intensity * 17, intensity * 17, intensity * 17, alpha * 17]);
    }
    assert_eq!(decode(Format::Ia4, 8, 4, &data, None).unwrap(), expected);
}

#[test]
fn ia8_tile_is_big_endian() {
    let words: Vec<u16> = (0..16).map(|index| index << 8 | (15 - index)).collect();
    let mut expected = Vec::new();
    for &word in &words {
        expected.extend([word as u8, word as u8, word as u8, (word >> 8) as u8]);
    }
    assert_eq!(
        decode(Format::Ia8, 4, 4, &packed(&words), None).unwrap(),
        expected
    );
}

#[test]
fn rgb565_tile_is_big_endian_and_channel_order_is_rgb() {
    let words = [
        0xf800, 0x07e0, 0x001f, 0x8410, 0x0000, 0xffff, 0x7bef, 0x39e7, 0x1234, 0xabcd, 0x5555,
        0xaaaa, 0x0f0f, 0xf0f0, 0x2222, 0xdddd,
    ];
    let expected = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [132, 130, 132, 255],
        [0, 0, 0, 255],
        [255, 255, 255, 255],
        [123, 125, 123, 255],
        [57, 60, 57, 255],
        [16, 69, 165, 255],
        [173, 121, 107, 255],
        [82, 170, 173, 255],
        [173, 85, 82, 255],
        [8, 227, 123, 255],
        [247, 28, 132, 255],
        [33, 69, 16, 255],
        [222, 186, 239, 255],
    ];
    assert_eq!(
        decode(Format::Rgb565, 4, 4, &packed(&words), None).unwrap(),
        expected.into_iter().flatten().collect::<Vec<_>>()
    );
}

#[test]
fn rgb5a3_tile_covers_both_modes() {
    let words = [
        0x0000, 0x1111, 0x2222, 0x3333, 0x4444, 0x5555, 0x6666, 0x7777, 0x8000, 0xfc00, 0x83e0,
        0x801f, 0xffff, 0xd545, 0xaaaa, 0x9555,
    ];
    let expected = [
        [0, 0, 0, 0],
        [17, 17, 17, 36],
        [34, 34, 34, 73],
        [51, 51, 51, 109],
        [68, 68, 68, 146],
        [85, 85, 85, 182],
        [102, 102, 102, 219],
        [119, 119, 119, 255],
        [0, 0, 0, 255],
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 255, 255],
        [173, 82, 41, 255],
        [82, 173, 82, 255],
        [41, 82, 173, 255],
    ];
    assert_eq!(
        decode(Format::Rgb5a3, 4, 4, &packed(&words), None).unwrap(),
        expected.into_iter().flatten().collect::<Vec<_>>()
    );
}

#[test]
fn rgba8_tile_stores_interleaved_channel_pairs() {
    let mut data = vec![0; 64];
    let mut expected = Vec::new();
    for index in 0..16 {
        let alpha = (index * 13 + 1) as u8;
        let red = (index * 7 + 2) as u8;
        let green = (index * 5 + 3) as u8;
        let blue = (index * 3 + 4) as u8;
        data[index * 2] = alpha;
        data[index * 2 + 1] = red;
        data[32 + index * 2] = green;
        data[33 + index * 2] = blue;
        expected.extend([red, green, blue, alpha]);
    }
    assert_eq!(decode(Format::Rgba8, 4, 4, &data, None).unwrap(), expected);
}

fn palette_words() -> Vec<u8> {
    packed(&[
        0xf800, 0x07e0, 0x001f, 0xffff, 0x0000, 0x8410, 0x4208, 0x39e7, 0x8001, 0x8123, 0xa456,
        0xb789, 0xcabc, 0xddef, 0xf123, 0x7bef,
    ])
}

fn palette_colours() -> [[u8; 4]; 16] {
    [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 255, 255],
        [0, 0, 0, 255],
        [132, 130, 132, 255],
        [66, 65, 66, 255],
        [57, 60, 57, 255],
        [132, 0, 8, 255],
        [132, 36, 24, 255],
        [165, 138, 181, 255],
        [181, 243, 74, 255],
        [206, 85, 231, 255],
        [222, 190, 123, 255],
        [247, 36, 24, 255],
        [123, 125, 123, 255],
    ]
}

#[test]
fn c4_tile_uses_palette_indices_in_order() {
    let values: Vec<u8> = (0..64).map(|index| (index % 16) as u8).collect();
    let palette = palette_words();
    let expected = values
        .iter()
        .flat_map(|index| palette_colours()[*index as usize % 16])
        .collect::<Vec<_>>();
    assert_eq!(
        decode(
            Format::C4,
            8,
            8,
            &nibbles(&values),
            Some(Palette {
                format: PaletteFormat::Rgb565,
                bytes: &palette
            })
        )
        .unwrap(),
        expected
    );
}

#[test]
fn c8_tile_is_row_major() {
    let data: [u8; 32] = std::array::from_fn(|index| index as u8);
    let palette = packed(
        &(0..32)
            .map(|index| 0xff00 | index as u16)
            .collect::<Vec<_>>(),
    );
    let expected = data
        .iter()
        .flat_map(|index| [*index, *index, *index, 255])
        .collect::<Vec<_>>();
    assert_eq!(
        decode(
            Format::C8,
            8,
            4,
            &data,
            Some(Palette {
                format: PaletteFormat::Ia8,
                bytes: &palette
            })
        )
        .unwrap(),
        expected
    );
}

#[test]
fn c14x2_ignores_top_two_bits() {
    let words: Vec<u16> = (0..16).map(|index| index | 0xc000).collect();
    let palette = palette_words();
    let expected = palette_colours().into_iter().flatten().collect::<Vec<_>>();
    assert_eq!(
        decode(
            Format::C14x2,
            4,
            4,
            &packed(&words),
            Some(Palette {
                format: PaletteFormat::Rgb565,
                bytes: &palette
            })
        )
        .unwrap(),
        expected
    );
}

#[test]
fn widening_hand_computed_values() {
    let cases = [
        (3, vec![0, 36, 73, 109, 146, 182, 219, 255]),
        (
            4,
            vec![
                0, 17, 34, 51, 68, 85, 102, 119, 136, 153, 170, 187, 204, 221, 238, 255,
            ],
        ),
        (
            5,
            vec![
                0, 8, 16, 24, 33, 41, 49, 57, 66, 74, 82, 90, 99, 107, 115, 123, 132, 140, 148,
                156, 165, 173, 181, 189, 198, 206, 214, 222, 231, 239, 247, 255,
            ],
        ),
        (
            6,
            vec![
                0, 4, 8, 12, 16, 20, 24, 28, 32, 36, 40, 44, 48, 52, 56, 60, 65, 69, 73, 77, 81,
                85, 89, 93, 97, 101, 105, 109, 113, 117, 121, 125, 130, 134, 138, 142, 146, 150,
                154, 158, 162, 166, 170, 174, 178, 182, 186, 190, 195, 199, 203, 207, 211, 215,
                219, 223, 227, 231, 235, 239, 243, 247, 251, 255,
            ],
        ),
    ];
    for (bits, values) in cases {
        for (index, expected) in values.into_iter().enumerate() {
            let alpha_word = match bits {
                3 => (index as u16) << 12 | 0x00ff,
                4 => (index as u16) << 8 | 0x0f00,
                _ => 0xffff,
            };
            let mut input = [0; 32];
            input[..2].copy_from_slice(&alpha_word.to_be_bytes());
            if bits == 3 {
                assert_eq!(
                    decode(Format::Rgb5a3, 4, 4, &input, None).unwrap()[3],
                    expected
                );
            }
            if bits == 4 {
                let word = (index as u16) << 8 | 0x0033;
                input[..2].copy_from_slice(&word.to_be_bytes());
                assert_eq!(
                    decode(Format::Rgb5a3, 4, 4, &input, None).unwrap()[0],
                    expected
                );
            }
            if bits == 5 {
                let word = (index as u16) << 11 | 0x001f;
                input[..2].copy_from_slice(&word.to_be_bytes());
                assert_eq!(
                    decode(Format::Rgb565, 4, 4, &input, None).unwrap()[0],
                    expected
                );
            }
            if bits == 6 {
                let word = (index as u16) << 5 | 0x001f;
                input[..2].copy_from_slice(&word.to_be_bytes());
                assert_eq!(
                    decode(Format::Rgb565, 4, 4, &input, None).unwrap()[1],
                    expected
                );
            }
        }
    }
}

fn cmpr_block(c0: u16, c1: u16, rows: [u8; 4]) -> [u8; 8] {
    let mut block = [0; 8];
    block[..2].copy_from_slice(&c0.to_be_bytes());
    block[2..4].copy_from_slice(&c1.to_be_bytes());
    block[4..].copy_from_slice(&rows);
    block
}

#[test]
fn cmpr_quarter_order_and_partial_tile() {
    let mut data = vec![0; 32];
    data[..8].copy_from_slice(&cmpr_block(0xf800, 0x001f, [0x1b; 4]));
    data[8..16].copy_from_slice(&cmpr_block(0x07e0, 0x0000, [0xe4; 4]));
    data[16..24].copy_from_slice(&cmpr_block(0x001f, 0xf800, [0x1b; 4]));
    data[24..32].copy_from_slice(&cmpr_block(0xf800, 0xf800, [0xe4; 4]));
    let top_left = [
        [255, 0, 0, 255],
        [0, 0, 255, 255],
        [159, 0, 95, 255],
        [95, 0, 159, 255],
    ];
    let top_right = [
        [0, 95, 0, 255],
        [0, 159, 0, 255],
        [0, 0, 0, 255],
        [0, 255, 0, 255],
    ];
    let bottom_left = [
        [0, 0, 255, 255],
        [255, 0, 0, 255],
        [127, 0, 127, 255],
        [127, 0, 127, 0],
    ];
    let bottom_right = [
        [255, 0, 0, 0],
        [255, 0, 0, 255],
        [255, 0, 0, 255],
        [255, 0, 0, 255],
    ];
    let row = |left: &[[u8; 4]; 4], right: &[[u8; 4]; 4]| {
        left.iter()
            .chain(right)
            .flat_map(|colour| *colour)
            .collect::<Vec<_>>()
    };
    let top = row(&top_left, &top_right);
    let bottom = row(&bottom_left, &bottom_right);
    let actual = decode(Format::Cmpr, 4, 4, &data, None).unwrap();
    assert_eq!(
        actual,
        top_left.into_iter().flatten().collect::<Vec<_>>().repeat(4)
    );
    assert_eq!(
        decode(Format::Cmpr, 8, 4, &data, None).unwrap(),
        top.repeat(4)
    );
    assert_eq!(
        decode(Format::Cmpr, 8, 8, &data, None).unwrap(),
        top.repeat(4)
            .into_iter()
            .chain(bottom.repeat(4))
            .collect::<Vec<_>>()
    );
}

#[test]
fn cmpr_three_selector_mode_and_equal_colours() {
    let rows = [0b00011011, 0b11100100, 0b01001101, 0b10110010];
    let mut data = vec![0; 32];
    data[..8].copy_from_slice(&cmpr_block(0x001f, 0xf800, rows));
    let colours = [
        [0, 0, 255, 255],
        [255, 0, 0, 255],
        [127, 0, 127, 255],
        [127, 0, 127, 0],
    ];
    let expected = rows
        .iter()
        .flat_map(|row| (0..4).map(move |column| colours[((row >> (6 - column * 2)) & 3) as usize]))
        .flatten()
        .collect::<Vec<_>>();
    assert_eq!(decode(Format::Cmpr, 4, 4, &data, None).unwrap(), expected);

    let mut equal_data = vec![0; 32];
    equal_data[..8].copy_from_slice(&cmpr_block(0xf800, 0xf800, [0xe4; 4]));
    let colours = [
        [255, 0, 0, 255],
        [255, 0, 0, 255],
        [255, 0, 0, 255],
        [255, 0, 0, 0],
    ];
    let expected = [0xe4; 4]
        .iter()
        .flat_map(|row| (0..4).map(move |column| colours[((row >> (6 - column * 2)) & 3) as usize]))
        .flatten()
        .collect::<Vec<_>>();
    assert_eq!(
        decode(Format::Cmpr, 4, 4, &equal_data, None).unwrap(),
        expected
    );
}

#[test]
fn palette_formats_and_out_of_range_entries() {
    let ia8 = packed(&[0x1234, 0x5678]);
    let indices = [0, 1, 2, 255]
        .into_iter()
        .cycle()
        .take(32)
        .collect::<Vec<_>>();
    let expected = indices
        .iter()
        .flat_map(|index| match index {
            0 => [52, 52, 52, 18],
            1 => [120, 120, 120, 86],
            _ => [0; 4],
        })
        .collect::<Vec<_>>();
    assert_eq!(
        decode(
            Format::C8,
            8,
            4,
            &indices,
            Some(Palette {
                format: PaletteFormat::Ia8,
                bytes: &ia8
            })
        )
        .unwrap(),
        expected
    );

    let rgb565 = packed(&[0x1234]);
    let indices = [0, 1].into_iter().cycle().take(32).collect::<Vec<_>>();
    let expected = indices
        .iter()
        .flat_map(|index| {
            if *index == 0 {
                [16, 69, 165, 255]
            } else {
                [0; 4]
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(
        decode(
            Format::C8,
            8,
            4,
            &indices,
            Some(Palette {
                format: PaletteFormat::Rgb565,
                bytes: &rgb565
            })
        )
        .unwrap(),
        expected
    );

    let rgb5a3 = packed(&[0x1234, 0xd545]);
    let indices = [0, 1, 2].into_iter().cycle().take(32).collect::<Vec<_>>();
    let expected = indices
        .iter()
        .flat_map(|index| match index {
            0 => [34, 51, 68, 36],
            1 => [173, 82, 41, 255],
            _ => [0; 4],
        })
        .collect::<Vec<_>>();
    assert_eq!(
        decode(
            Format::C8,
            8,
            4,
            &indices,
            Some(Palette {
                format: PaletteFormat::Rgb5a3,
                bytes: &rgb5a3
            })
        )
        .unwrap(),
        expected
    );

    assert_eq!(
        decode(
            Format::C8,
            8,
            4,
            &[
                0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1,
                0, 1, 0, 1
            ],
            Some(Palette {
                format: PaletteFormat::Rgb565,
                bytes: &[0x12, 0x34, 0xab]
            })
        )
        .unwrap(),
        [16, 69, 165, 255, 0, 0, 0, 0]
            .into_iter()
            .cycle()
            .take(128)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        decode(
            Format::C8,
            8,
            4,
            &[0; 32],
            Some(Palette {
                format: PaletteFormat::Rgb565,
                bytes: &[]
            })
        )
        .unwrap(),
        [0; 128]
    );
}

#[test]
fn partial_i4_tile_skips_padding() {
    let values: Vec<u8> = (0..64).map(|index| (index % 16) as u8).collect();
    assert_eq!(
        decode(Format::I4, 5, 3, &nibbles(&values), None).unwrap(),
        expected_i4_partial()
    );
}

#[test]
fn partial_c8_tile_skips_padding() {
    let data: [u8; 32] = std::array::from_fn(|index| index as u8);
    let palette = palette_words();
    let expected = [0, 1, 2, 3, 4, 8, 9, 10, 11, 12]
        .into_iter()
        .flat_map(|index| palette_colours()[index])
        .chain([0; 20])
        .collect::<Vec<_>>();
    assert_eq!(
        decode(
            Format::C8,
            5,
            3,
            &data,
            Some(Palette {
                format: PaletteFormat::Rgb565,
                bytes: &palette
            })
        )
        .unwrap(),
        expected
    );
}

#[test]
fn partial_cmpr_skips_unused_quarters_and_padding() {
    let mut data = vec![0; 32];
    let rows = [0b00011011, 0b11100100, 0b01001101, 0b10110010];
    data[..8].copy_from_slice(&cmpr_block(0xf800, 0x001f, rows));
    data[8..16].copy_from_slice(&cmpr_block(0x001f, 0xf800, [0; 4]));
    data[16..24].copy_from_slice(&cmpr_block(0x001f, 0xf800, [0xff; 4]));
    data[24..32].copy_from_slice(&cmpr_block(0xffff, 0x0000, [0x55; 4]));
    let colours = [
        [255, 0, 0, 255],
        [0, 0, 255, 255],
        [159, 0, 95, 255],
        [95, 0, 159, 255],
    ];
    let mut expected = Vec::new();
    for y in 0..3 {
        for x in 0..5 {
            if x < 4 {
                expected.extend(colours[((rows[y] >> (6 - x * 2)) & 3) as usize]);
            } else {
                expected.extend([0, 0, 255, 255]);
            }
        }
    }
    assert_eq!(decode(Format::Cmpr, 5, 3, &data, None).unwrap(), expected);
}

#[test]
fn adjacent_tiles_are_read_left_to_right() {
    let mut data = vec![0; 64];
    for tile in 0..2 {
        for index in 0..32 {
            data[tile * 32 + index] = (tile * 32 + index) as u8;
        }
    }
    let mut expected = Vec::new();
    for y in 0..4 {
        for tile in 0..2 {
            for x in 0..8 {
                expected.extend([(tile * 32 + y * 8 + x) as u8; 4]);
            }
        }
    }
    assert_eq!(decode(Format::I8, 16, 4, &data, None).unwrap(), expected);
}

#[test]
fn adjacent_tiles_are_read_top_to_bottom() {
    let mut data = vec![0; 64];
    for tile in 0..2 {
        for index in 0..32 {
            data[tile * 32 + index] = (tile * 32 + index) as u8;
        }
    }
    let expected = data
        .iter()
        .flat_map(|value| [*value; 4])
        .collect::<Vec<_>>();
    assert_eq!(decode(Format::I8, 8, 8, &data, None).unwrap(), expected);

    let rgba = (0..=255).collect::<Vec<_>>();
    let mut expected = Vec::new();
    for y in 0..8 {
        for x in 0..8 {
            let base = ((y / 4) * 2 + x / 4) * 64;
            let pair = (y % 4) * 8 + (x % 4) * 2;
            expected.extend([
                rgba[base + pair + 1],
                rgba[base + 32 + pair],
                rgba[base + 33 + pair],
                rgba[base + pair],
            ]);
        }
    }
    assert_eq!(decode(Format::Rgba8, 8, 8, &rgba, None).unwrap(), expected);
}

#[test]
fn level_dimensions_and_offsets() {
    for (level, dimensions) in [
        (0, (64, 16)),
        (1, (32, 8)),
        (2, (16, 4)),
        (3, (8, 2)),
        (4, (4, 1)),
        (5, (2, 1)),
        (6, (1, 1)),
        (32, (1, 1)),
        (u32::MAX, (1, 1)),
    ] {
        assert_eq!(level_dimensions(64, 16, level), Ok(dimensions));
    }
    for (level, offset) in [
        (0, 0),
        (1, 512),
        (2, 640),
        (3, 704),
        (4, 736),
        (5, 768),
        (6, 800),
        (32, 1_632),
        (u32::MAX, 137_438_954_048),
    ] {
        assert_eq!(level_offset(Format::Cmpr, 64, 16, level), Ok(offset));
    }
    for (level, dimensions) in [(0, (5, 5)), (1, (2, 2)), (2, (1, 1)), (3, (1, 1))] {
        assert_eq!(level_dimensions(5, 5, level), Ok(dimensions));
    }
    for (level, offset) in [(0, 0), (1, 256), (2, 320), (3, 384)] {
        assert_eq!(level_offset(Format::Rgba8, 5, 5, level), Ok(offset));
    }
}

#[test]
fn sizes_and_error_check_order() {
    assert_eq!(level_size(Format::I4, 5, 3), Ok(32));
    assert_eq!(level_size(Format::C8, 5, 3), Ok(32));
    assert_eq!(level_size(Format::Cmpr, 5, 3), Ok(32));
    assert_eq!(level_size(Format::Rgba8, 5, 3), Ok(128));
    assert_eq!(level_size(Format::Cmpr, 1024, 1024), Ok(524_288));
    assert_eq!(level_size(Format::I4, 1025, 0), Err(TextureError::ZeroSize));
    assert_eq!(level_dimensions(0, 1025, 0), Err(TextureError::ZeroSize));
    assert_eq!(level_dimensions(1025, 1, 0), Err(TextureError::TooLarge));
    assert_eq!(
        level_offset(Format::I8, 0, 1025, 3),
        Err(TextureError::ZeroSize)
    );
    assert_eq!(
        level_offset(Format::I8, 1025, 1, 3),
        Err(TextureError::TooLarge)
    );
    assert_eq!(
        decode(Format::C8, 0, 1025, &[], None),
        Err(TextureError::ZeroSize)
    );
    assert_eq!(
        decode(Format::C8, 1025, 1, &[], None),
        Err(TextureError::TooLarge)
    );
    assert_eq!(
        decode(Format::C8, 1, 1, &[], None),
        Err(TextureError::MissingPalette)
    );
    let palette = Palette {
        format: PaletteFormat::Rgb565,
        bytes: &[],
    };
    assert_eq!(
        decode(Format::C8, 1, 1, &[], Some(palette)),
        Err(TextureError::ShortInput)
    );
    assert_eq!(
        decode(Format::I8, 8, 4, &[0; 31], None),
        Err(TextureError::ShortInput)
    );
    let _: &dyn std::error::Error = &TextureError::ZeroSize;
}

#[test]
fn non_palette_formats_ignore_palettes_and_extra_data() {
    let palette = Palette {
        format: PaletteFormat::Rgb5a3,
        bytes: &[0xff, 0xff],
    };
    let input = (0..40).collect::<Vec<_>>();
    let expected = input
        .iter()
        .take(32)
        .flat_map(|value| [*value; 4])
        .collect::<Vec<_>>();
    assert_eq!(
        decode(Format::I8, 8, 4, &input, Some(palette)).unwrap(),
        expected
    );
}

#[test]
fn random_short_input_never_panics() {
    let mut state = 0x9e37_79b9u32;
    for code in 0..16 {
        let Some(format) = Format::from_code(code) else {
            continue;
        };
        for (width, height) in [(1, 1), (3, 2), (5, 3), (9, 8), (16, 16)] {
            for length in [0, 1, 2, 7, 31, 63, 64, 65, 127, 128, 129] {
                let mut data = vec![0; length];
                for byte in &mut data {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    *byte = (state >> 24) as u8;
                }
                let palette = Palette {
                    format: PaletteFormat::Rgb565,
                    bytes: &data,
                };
                let _ = decode(format, width, height, &data, Some(palette));
                if format.uses_palette() {
                    let _ = decode(format, width, height, &data, None);
                }
            }
        }
    }
}
