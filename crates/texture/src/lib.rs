//! Decoding of tiled texture formats to row-major RGBA8.

use core::cmp::max;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    I4,
    I8,
    Ia4,
    Ia8,
    Rgb565,
    Rgb5a3,
    Rgba8,
    C4,
    C8,
    C14x2,
    Cmpr,
}

impl Format {
    pub fn from_code(code: u32) -> Option<Self> {
        match code {
            0 => Some(Self::I4),
            1 => Some(Self::I8),
            2 => Some(Self::Ia4),
            3 => Some(Self::Ia8),
            4 => Some(Self::Rgb565),
            5 => Some(Self::Rgb5a3),
            6 => Some(Self::Rgba8),
            8 => Some(Self::C4),
            9 => Some(Self::C8),
            10 => Some(Self::C14x2),
            14 => Some(Self::Cmpr),
            _ => None,
        }
    }

    pub fn tile(self) -> (u32, u32, u32) {
        match self {
            Self::I4 | Self::C4 => (8, 8, 32),
            Self::I8 | Self::Ia4 | Self::C8 => (8, 4, 32),
            Self::Ia8 | Self::Rgb565 | Self::Rgb5a3 | Self::C14x2 => (4, 4, 32),
            Self::Rgba8 => (4, 4, 64),
            Self::Cmpr => (8, 8, 32),
        }
    }

    pub fn uses_palette(self) -> bool {
        matches!(self, Self::C4 | Self::C8 | Self::C14x2)
    }

    /// IA8 and RGBA8 both use 4x4 tiles. A smaller view with the same
    /// tile grid addresses exactly the top-left rectangle of the retained image.
    pub fn can_crop_copy(self, copied: [u32; 2], sampled: [u32; 2]) -> bool {
        matches!(self, Self::Ia8 | Self::Rgba8)
            && sampled.into_iter().zip(copied).all(|(sampled, copied)| {
                sampled != 0 && sampled <= copied && sampled.div_ceil(4) == copied.div_ceil(4)
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteFormat {
    Ia8,
    Rgb565,
    Rgb5a3,
}

impl PaletteFormat {
    pub fn from_code(code: u32) -> Option<Self> {
        match code {
            0 => Some(Self::Ia8),
            1 => Some(Self::Rgb565),
            2 => Some(Self::Rgb5a3),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Palette<'a> {
    pub format: PaletteFormat,
    pub bytes: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextureError {
    ZeroSize,
    TooLarge,
    ShortInput,
    MissingPalette,
}

impl core::fmt::Display for TextureError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::ZeroSize => "texture dimensions must be nonzero",
            Self::TooLarge => "texture dimensions exceed the maximum",
            Self::ShortInput => "texture data is shorter than one level",
            Self::MissingPalette => "an indexed texture requires a palette",
        })
    }
}

impl std::error::Error for TextureError {}
pub const MAX_DIMENSION: u32 = 1024;

fn check_size(width: u32, height: u32) -> Result<(), TextureError> {
    if width == 0 || height == 0 {
        return Err(TextureError::ZeroSize);
    }
    if width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(TextureError::TooLarge);
    }
    Ok(())
}

pub fn level_size(format: Format, width: u32, height: u32) -> Result<usize, TextureError> {
    check_size(width, height)?;
    let (tile_width, tile_height, tile_bytes) = format.tile();
    Ok((width.div_ceil(tile_width) * height.div_ceil(tile_height)) as usize * tile_bytes as usize)
}
/// The indices of in-bounds texels of an original tiled level.
pub fn indexed_texels(
    format: Format,
    width: u32,
    height: u32,
    data: &[u8],
) -> Option<impl Iterator<Item = u16> + '_> {
    if !format.uses_palette() || data.len() < level_size(format, width, height).ok()? {
        return None;
    }
    let (tile_width, tile_height, tile_bytes) = format.tile();
    let columns = width.div_ceil(tile_width);
    Some((0..height).flat_map(move |y| {
        (0..width).map(move |x| {
            let tile = ((y / tile_height) * columns + x / tile_width) * tile_bytes;
            let texel = ((y % tile_height) * tile_width + x % tile_width) as usize;
            let bytes = &data[tile as usize..];
            match format {
                Format::C4 => u16::from(bytes[texel / 2] >> (4 * (1 - texel % 2)) & 15),
                Format::C8 => u16::from(bytes[texel]),
                Format::C14x2 => {
                    let [high, low] = bytes.as_chunks::<2>().0[texel];
                    u16::from_be_bytes([high, low]) & 0x3fff
                }
                _ => unreachable!("validated indexed format"),
            }
        })
    }))
}

pub fn level_dimensions(width: u32, height: u32, level: u32) -> Result<(u32, u32), TextureError> {
    check_size(width, height)?;
    Ok((
        max(1, width >> level.min(31)),
        max(1, height >> level.min(31)),
    ))
}
pub fn level_offset(
    format: Format,
    width: u32,
    height: u32,
    level: u32,
) -> Result<usize, TextureError> {
    check_size(width, height)?;
    let mut offset = 0u64;
    for index in 0..level.min(31) {
        offset += level_size(format, max(1, width >> index), max(1, height >> index))? as u64;
    }
    if level > 31 {
        offset += (level - 31) as u64 * level_size(format, 1, 1)? as u64;
    }
    usize::try_from(offset).map_err(|_| TextureError::TooLarge)
}
fn widen(value: u32, bits: u32) -> u8 {
    match bits {
        3 => ((value << 5) | (value << 2) | (value >> 1)) as u8,
        4 => (value * 17) as u8,
        5 => ((value << 3) | (value >> 2)) as u8,
        6 => ((value << 2) | (value >> 4)) as u8,
        _ => 0,
    }
}
fn rgb565(word: u16) -> [u8; 4] {
    [
        widen(((word >> 11) & 0x1f) as u32, 5),
        widen(((word >> 5) & 0x3f) as u32, 6),
        widen((word & 0x1f) as u32, 5),
        255,
    ]
}
fn rgb5a3(word: u16) -> [u8; 4] {
    if word & 0x8000 != 0 {
        [
            widen(((word >> 10) & 0x1f) as u32, 5),
            widen(((word >> 5) & 0x1f) as u32, 5),
            widen((word & 0x1f) as u32, 5),
            255,
        ]
    } else {
        [
            widen(((word >> 8) & 0xf) as u32, 4),
            widen(((word >> 4) & 0xf) as u32, 4),
            widen((word & 0xf) as u32, 4),
            widen(((word >> 12) & 0x7) as u32, 3),
        ]
    }
}

fn palette_colour(palette: Option<Palette<'_>>, index: u16) -> [u8; 4] {
    let Some(palette) = palette else {
        return [0; 4];
    };
    let offset = index as usize * 2;
    let Some(bytes) = palette.bytes.get(offset..offset + 2) else {
        return [0; 4];
    };
    let word = u16::from_be_bytes([bytes[0], bytes[1]]);
    match palette.format {
        PaletteFormat::Ia8 => [word as u8, word as u8, word as u8, (word >> 8) as u8],
        PaletteFormat::Rgb565 => rgb565(word),
        PaletteFormat::Rgb5a3 => rgb5a3(word),
    }
}

fn decode_tiled<F>(format: Format, width: u32, height: u32, mut texel: F) -> Vec<u8>
where
    F: FnMut(usize, u32, u32) -> [u8; 4],
{
    let (tile_width, tile_height, tile_bytes) = format.tile();
    let tile_columns = width.div_ceil(tile_width);
    let mut out = vec![0; width as usize * height as usize * 4];
    for tile_y in 0..height.div_ceil(tile_height) {
        for tile_x in 0..tile_columns {
            let base =
                (tile_y as usize * tile_columns as usize + tile_x as usize) * tile_bytes as usize;
            for local_y in 0..tile_height {
                let y = tile_y * tile_height + local_y;
                if y >= height {
                    continue;
                }
                for local_x in 0..tile_width {
                    let x = tile_x * tile_width + local_x;
                    if x >= width {
                        continue;
                    }
                    let offset = (y as usize * width as usize + x as usize) * 4;
                    out[offset..offset + 4].copy_from_slice(&texel(base, local_x, local_y));
                }
            }
        }
    }
    out
}

fn source(format: Format, base: usize, x: u32, y: u32) -> usize {
    let step = match format {
        Format::Ia8 | Format::Rgb565 | Format::Rgb5a3 | Format::C14x2 => 2,
        _ => 1,
    };
    base + (y as usize * format.tile().0 as usize + x as usize) * step
}

pub fn decode(
    format: Format,
    width: u32,
    height: u32,
    data: &[u8],
    palette: Option<Palette<'_>>,
) -> Result<Vec<u8>, TextureError> {
    check_size(width, height)?;
    if format.uses_palette() && palette.is_none() {
        return Err(TextureError::MissingPalette);
    }
    if data.len() < level_size(format, width, height)? {
        return Err(TextureError::ShortInput);
    }
    match format {
        Format::I4 | Format::C4 => {
            let palette = if format == Format::C4 { palette } else { None };
            Ok(decode_tiled(format, width, height, |base, x, y| {
                let texel = y as usize * 8 + x as usize;
                let byte = data[base + texel / 2];
                let value = if texel.is_multiple_of(2) {
                    byte >> 4
                } else {
                    byte & 0xf
                };
                if palette.is_some() {
                    palette_colour(palette, value as u16)
                } else {
                    [value * 17; 4]
                }
            }))
        }
        Format::I8 => Ok(decode_tiled(format, width, height, |base, x, y| {
            [data[source(format, base, x, y)]; 4]
        })),
        Format::Ia4 => Ok(decode_tiled(format, width, height, |base, x, y| {
            let byte = data[source(format, base, x, y)];
            let intensity = (byte & 0xf) * 17;
            [
                intensity,
                intensity,
                intensity,
                widen((byte >> 4) as u32, 4),
            ]
        })),
        Format::Ia8 | Format::Rgb565 | Format::Rgb5a3 | Format::C14x2 => {
            Ok(decode_tiled(format, width, height, |base, x, y| {
                let source = source(format, base, x, y);
                let word = u16::from_be_bytes([data[source], data[source + 1]]);
                match format {
                    Format::Ia8 => [word as u8, word as u8, word as u8, (word >> 8) as u8],
                    Format::Rgb565 => rgb565(word),
                    Format::Rgb5a3 => rgb5a3(word),
                    Format::C14x2 => palette_colour(palette, word & 0x3fff),
                    _ => unreachable!(),
                }
            }))
        }
        Format::C8 => Ok(decode_tiled(format, width, height, |base, x, y| {
            palette_colour(palette, data[source(format, base, x, y)] as u16)
        })),
        Format::Rgba8 => Ok(decode_tiled(format, width, height, |base, x, y| {
            let pair = (y * 4 + x) as usize * 2;
            [
                data[base + pair + 1],
                data[base + 32 + pair],
                data[base + 33 + pair],
                data[base + pair],
            ]
        })),
        Format::Cmpr => {
            let mut out = vec![0; width as usize * height as usize * 4];
            for tile_y in 0..height.div_ceil(8) {
                for tile_x in 0..width.div_ceil(8) {
                    let base =
                        (tile_y as usize * width.div_ceil(8) as usize + tile_x as usize) * 32;
                    for quarter_y in 0..2 {
                        for quarter_x in 0..2 {
                            let block = base + (quarter_y * 2 + quarter_x) * 8;
                            let c0 = u16::from_be_bytes([data[block], data[block + 1]]);
                            let c1 = u16::from_be_bytes([data[block + 2], data[block + 3]]);
                            let a = rgb565(c0);
                            let b = rgb565(c1);
                            let (c, d) = if c0 > c1 {
                                (interpolate(a, b, 5, 3, 255), interpolate(a, b, 3, 5, 255))
                            } else {
                                let transparent = interpolate(a, b, 1, 1, 0);
                                (interpolate(a, b, 1, 1, 255), transparent)
                            };
                            let colours = [a, b, c, d];
                            for row in 0..4 {
                                let selectors = data[block + 4 + row];
                                for column in 0..4 {
                                    let x = tile_x * 8 + (quarter_x * 4 + column) as u32;
                                    let y = tile_y * 8 + (quarter_y * 4 + row) as u32;
                                    if x >= width || y >= height {
                                        continue;
                                    }
                                    let selector = (selectors >> (6 - column * 2)) & 0x3;
                                    let offset = (y as usize * width as usize + x as usize) * 4;
                                    out[offset..offset + 4]
                                        .copy_from_slice(&colours[selector as usize]);
                                }
                            }
                        }
                    }
                }
            }
            Ok(out)
        }
    }
}

fn interpolate(a: [u8; 4], b: [u8; 4], weight_a: u8, weight_b: u8, alpha: u8) -> [u8; 4] {
    let shift = if weight_a == 1 && weight_b == 1 { 1 } else { 3 };
    [
        ((u16::from(a[0]) * u16::from(weight_a) + u16::from(b[0]) * u16::from(weight_b)) >> shift)
            as u8,
        ((u16::from(a[1]) * u16::from(weight_a) + u16::from(b[1]) * u16::from(weight_b)) >> shift)
            as u8,
        ((u16::from(a[2]) * u16::from(weight_a) + u16::from(b[2]) * u16::from(weight_b)) >> shift)
            as u8,
        alpha,
    ]
}
