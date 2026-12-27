//! Substitute EXI font data (spec 02a §11.8).
use super::ipl_glyphs::{BOX, ansi};
use std::{collections::HashMap, sync::LazyLock};

pub(super) const ROM_END: usize = 0x20_0000;
pub(super) const SJIS_OFFSET: usize = 0x1a_ff00;
pub(super) const ANSI_OFFSET: usize = 0x1f_cf00;

static ANSI: LazyLock<Vec<u8>> = LazyLock::new(|| {
    Font {
        kind: 0,
        first: 0x20,
        last: 0xff,
        invalid: b'?'.into(),
        cell_width: 12,
        columns: 16,
        rows: 14,
    }
    .encode(|index| ansi(0x20 + index as u8), ROM_END - ANSI_OFFSET)
});

static SJIS: LazyLock<Vec<u8>> = LazyLock::new(|| {
    Font {
        kind: 2,
        first: 0x8140,
        last: 0x9872,
        invalid: 0x81ac, // Replacement mark, drawn as a box.
        cell_width: 24,
        columns: 20,
        rows: 20,
    }
    .encode(sjis_glyph, ANSI_OFFSET - SJIS_OFFSET)
});

pub(super) fn read(offset: usize, out: &mut [u8]) {
    let end = offset.saturating_add(out.len());
    for (start, limit, font) in [
        (SJIS_OFFSET, ANSI_OFFSET, &SJIS),
        (ANSI_OFFSET, ROM_END, &ANSI),
    ] {
        if offset < limit && end > start {
            let first = offset.max(start);
            let last = end.min(start + font.len());
            if first < last {
                out[first - offset..last - offset]
                    .copy_from_slice(&font[first - start..last - start]);
            }
        }
    }
}

struct Font {
    kind: u16,
    first: u16,
    last: u16,
    invalid: u16,
    cell_width: usize,
    columns: usize,
    rows: usize,
}

impl Font {
    fn encode(&self, glyph: impl Fn(usize) -> [u8; 10], capacity: usize) -> Vec<u8> {
        const CELL_HEIGHT: usize = 24;
        let glyphs = if self.kind == 0 { 224 } else { SJIS_GLYPHS };
        let cells_per_sheet = self.columns * self.rows;
        let sheets = glyphs.div_ceil(cells_per_sheet);
        let width = self.columns * self.cell_width;
        let height = self.rows * CELL_HEIGHT;
        let sheet_size = width * height / 2;
        let image_offset = (0x30 + glyphs).next_multiple_of(32);
        let mut data = vec![0; image_offset + sheets * (sheet_size / 2)];
        for (offset, value) in [
            (0, self.kind),
            (2, self.first),
            (4, self.last),
            (6, self.invalid),
            (8, 20),
            (10, 4),
            (12, self.cell_width as u16),
            (14, 24),
            (16, self.cell_width as u16),
            (18, CELL_HEIGHT as u16),
            (24, 0),
            (26, self.columns as u16),
            (28, self.rows as u16),
            (30, width as u16),
            (32, height as u16),
            (34, 0x30),
        ] {
            data[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
        }
        for (offset, value) in [
            (20, sheet_size),
            (36, image_offset),
            (40, sheets * sheet_size),
        ] {
            data[offset..offset + 4].copy_from_slice(&(value as u32).to_be_bytes());
        }
        data[44..48].copy_from_slice(&[0x00, 0x55, 0xaa, 0xff]);
        data[0x30..0x30 + glyphs].fill(self.cell_width as u8);

        for index in 0..glyphs {
            let sheet = index / cells_per_sheet;
            let cell = index % cells_per_sheet;
            let x = cell % self.columns * self.cell_width + (self.cell_width - 10) / 2;
            let y = cell / self.columns * CELL_HEIGHT + 2;
            let start = image_offset + sheet * (sheet_size / 2);
            let image = &mut data[start..start + sheet_size / 2];
            for (row, bits) in glyph(index).into_iter().enumerate() {
                for (column, bit) in (0..5).rev().enumerate() {
                    if bits & (1 << bit) == 0 {
                        continue;
                    }
                    for py in y + row * 2..y + row * 2 + 2 {
                        for px in x + column * 2..x + column * 2 + 2 {
                            // The loader addresses 8×8 tiles with four pixels per byte.
                            let tile = py / 8 * (width / 8) + px / 8;
                            let pixel = py % 8 * 8 + px % 8;
                            image[tile * 16 + pixel / 4] |= 3 << (2 * (3 - pixel % 4));
                        }
                    }
                }
            }
        }

        let encoded = yay0(&data);
        assert!(
            encoded.len() <= capacity,
            "substitute font exceeds ROM region"
        );
        encoded
    }
}

const SJIS_GLYPHS: usize = 3761;

fn sjis_glyph(index: usize) -> [u8; 10] {
    // The font layout starts with JIS row 1, followed by other symbol rows.
    // Full-width Latin letters and digits also have separate single-byte ASCII counterparts.
    let code = match index {
        0 => b' ',
        1 => b',',
        2 => b'.',
        3 => b',',
        4 => b'.',
        5 => 0xb7,
        6 => b':',
        7 => b';',
        8 => b'?',
        9 => b'!',
        10 | 14 => 0xa8,
        11 | 74 => 0xb0,
        12 => 0xb4,
        13 => b'`',
        15 => b'^',
        16 => 0xaf,
        17 => b'_',
        22 | 39 | 40 | 76 => b'"',
        26 | 90 => b'O',
        27..=29 | 60 => b'-',
        30 => b'/',
        31 => b'\\',
        32 => b'~',
        33 | 34 => b'|',
        35 | 36 => 0x85,
        37 | 38 | 75 => b'\'',
        41 => b'(',
        42 => b')',
        43 | 45 | 53 | 55 | 57 => b'[',
        44 | 46 | 54 | 56 | 58 => b']',
        47 => b'{',
        48 => b'}',
        49 | 51 | 66 | 68 => b'<',
        50 | 52 | 67 | 69 => b'>',
        59 => b'+',
        61 => 0xb1,
        62 => 0xd7,
        63 => 0xf7,
        64 => b'=',
        78 => 0xa5,
        79 => b'$',
        80 => 0xa2,
        81 => 0xa3,
        82 => b'%',
        83 => b'#',
        84 => b'&',
        85 | 88 | 89 => b'*',
        86 => b'@',
        87 => 0xa7,
        91 | 92 => b'o',
        93 => b'+',
        147..=156 => b'0' + (index - 147) as u8,
        157..=182 => b'A' + (index - 157) as u8,
        183..=208 => b'a' + (index - 183) as u8,
        524..=618 => b' ' + (index - 524) as u8,
        _ => return BOX,
    };
    ansi(code)
}

/// Greedy LZ matching on three-byte prefixes, followed by the Yay0 stream layout.
fn yay0(data: &[u8]) -> Vec<u8> {
    let prefix = |i: usize| data.get(i..i + 3).map(|s| [s[0], s[1], s[2]]);
    let mut previous = HashMap::new();
    let mut masks = Vec::new();
    let mut links = Vec::new();
    let mut literals = Vec::new();
    let mut position = 0;
    let mut items = 0usize;
    while position < data.len() {
        if items.is_multiple_of(32) {
            masks.extend([0; 4]);
        }
        let back = prefix(position).and_then(|key| previous.get(&key).copied());
        let mut count = 0;
        if let Some(back) = back.filter(|&i| position - i <= 0x1000) {
            count = data[position..]
                .iter()
                .zip(&data[back..])
                .take(0x111)
                .take_while(|(a, b)| a == b)
                .count();
            let distance = (position - back - 1) as u16;
            let length = if count >= 0x12 {
                literals.push((count - 0x12) as u8);
                0
            } else {
                ((count - 2) as u16) << 12
            };
            links.extend((distance | length).to_be_bytes());
        } else {
            masks[items / 8] |= 0x80 >> (items % 8);
            literals.push(data[position]);
            count += 1;
        }
        for i in position..position + count {
            if let Some(key) = prefix(i) {
                previous.insert(key, i);
            }
        }
        position += count;
        items += 1;
    }
    let links_offset = 16 + masks.len();
    let literals_offset = links_offset + links.len();
    let mut encoded = Vec::with_capacity(literals_offset + literals.len());
    encoded.extend(b"Yay0");
    for value in [data.len(), links_offset, literals_offset] {
        encoded.extend((value as u32).to_be_bytes());
    }
    encoded.extend(masks);
    encoded.extend(links);
    encoded.extend(literals);
    encoded
}
