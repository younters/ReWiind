use super::{Format, HEIGHT, Memory, Renderer, WIDTH};
use alchemii_gx::State;

struct Rect {
    left: usize,
    top: usize,
    width: usize,
    height: usize,
}

impl Rect {
    fn from_bp(state: &State) -> Self {
        let origin = state.bp(0x49) as usize;
        let size = state.bp(0x4a) as usize;
        Self {
            left: origin & 1023,
            top: (origin >> 10) & 1023,
            width: (size & 1023) + 1,
            height: ((size >> 10) & 1023) + 1,
        }
    }
}

struct Source<'a> {
    renderer: &'a Renderer,
    rect: Rect,
    format: Format,
    clamp_top: bool,
    clamp_bottom: bool,
    step: usize,
    weights: [u32; 3],
    gamma: [u8; 256],
}

impl<'a> Source<'a> {
    fn new(renderer: &'a Renderer, state: &State, control: u32) -> Self {
        let lo = state.bp(0x53);
        let hi = state.bp(0x54);
        let w = |word, shift| (word >> shift) & 63u32;
        let gamma = match (control >> 7) & 3 {
            1 => 1.7,
            2 | 3 => 2.2,
            _ => 1.0,
        };
        Self {
            renderer,
            rect: Rect::from_bp(state),
            format: Format::from_bp(state),
            clamp_top: control & 1 != 0,
            clamp_bottom: control & 2 != 0,
            step: if control & (1 << 9) != 0 { 2 } else { 1 },
            weights: [
                w(lo, 0) + w(lo, 6),
                w(lo, 12) + w(lo, 18) + w(hi, 0),
                w(hi, 6) + w(hi, 12),
            ],
            gamma: std::array::from_fn(|i| {
                if gamma == 1.0 {
                    i as u8
                } else {
                    (255.0 * (i as f64 / 255.0).powf(1.0 / gamma)).round() as u8
                }
            }),
        }
    }

    fn width(&self) -> usize {
        self.rect.width.div_ceil(self.step)
    }

    fn height(&self) -> usize {
        self.rect.height.div_ceil(self.step)
    }

    fn filtered(&self, x: usize, y: usize) -> [u32; 4] {
        let above = if self.clamp_top && y == 0 {
            y
        } else {
            y.wrapping_sub(1)
        };
        let below = if self.clamp_bottom && y + 1 == self.rect.height {
            y
        } else {
            y + 1
        };
        let mut channels = [0; 4];
        for (line, weight) in [above, y, below].into_iter().zip(self.weights) {
            let physical = self.rect.top.wrapping_add(line);
            let pixel = self
                .renderer
                .pixel(self.rect.left + x, physical)
                .colour(self.format);
            for (sum, value) in channels.iter_mut().zip(pixel) {
                *sum += u32::from(value) * weight;
            }
        }
        channels.map(|sum| (sum / 64).min(255))
    }

    fn colour(&self, x: usize, y: usize) -> [u8; 4] {
        let x = x * self.step;
        let y = y * self.step;
        let mut rgba = [0; 4];
        for dy in 0..self.step {
            for dx in 0..self.step {
                let sample = self.filtered(
                    (x + dx).min(self.rect.width - 1),
                    (y + dy).min(self.rect.height - 1),
                );
                for (sum, value) in rgba.iter_mut().zip(sample) {
                    *sum += value;
                }
            }
        }
        let samples = (self.step * self.step) as u32;
        [
            self.gamma[(rgba[0] / samples) as usize],
            self.gamma[(rgba[1] / samples) as usize],
            self.gamma[(rgba[2] / samples) as usize],
            (rgba[3] / samples) as u8,
        ]
    }

    fn depth(&self, x: usize, y: usize) -> [u8; 4] {
        let [_, r, g, b] = self
            .renderer
            .pixel(
                self.rect.left + x * self.step,
                self.rect.top + y * self.step,
            )
            .z
            .to_be_bytes();
        [r, g, b, 255]
    }
}

pub(crate) struct CopyRows {
    pub last: usize,
    pub bytes: usize,
}

impl CopyRows {
    pub fn span(&self, stride: u32) -> Option<usize> {
        self.last
            .checked_mul(stride as usize)?
            .checked_add(self.bytes)
    }
}

impl Renderer {
    pub(crate) fn capture_copy(
        state: &State,
        control: u32,
        address_mask: u32,
    ) -> (
        alchemii_render::Copy,
        Option<alchemii_render::Clear>,
        Option<CopyRows>,
    ) {
        let Rect {
            left,
            top,
            width,
            height,
        } = Rect::from_bp(state);
        let rect = alchemii_render::Rect {
            x: left as u32,
            y: top as u32,
            width: width as u32,
            height: height as u32,
        };
        let format = Format::from_bp(state);
        let destination = (state.bp(0x4b) << 5) & address_mask;
        let stride = state.bp(0x4d) << 5;
        let step = if control & (1 << 9) != 0 { 2 } else { 1 };
        let (w, h) = (width.div_ceil(step), height.div_ceil(step));
        let geometry = if control & (1 << 14) != 0 {
            Some((
                (h - 1) * 256 / frame_scale(state, control) as usize,
                w.div_ceil(2) * 4,
            ))
        } else {
            TileFormat::new(copy_code(control), format == Format::Depth).map(|format| {
                let (tw, th, bytes) = format.dimensions();
                (h.div_ceil(th) - 1, w.div_ceil(tw) * bytes)
            })
        };
        let rows = geometry.map(|(last, bytes)| CopyRows { last, bytes });
        let clear = (control & (1 << 11) != 0).then(|| {
            let ar = state.bp(0x4f);
            let gb = state.bp(0x50);
            let mask = state.bp(0x41);
            alchemii_render::Clear {
                rect,
                colour: format.colour([ar as u8, (gb >> 8) as u8, gb as u8, (ar >> 8) as u8]),
                colour_mask: mask & super::COLOUR_MASK != 0,
                alpha_mask: mask & super::ALPHA_MASK != 0,
                depth: (state.bp(0x40) & 0x11 == 0x11).then(|| format.depth(state.bp(0x51))),
                format: state.bp(0x43) & 7,
            }
        });
        (
            alchemii_render::Copy {
                pending_ram: false,
                state: state.clone(),
                control,
                rect,
                destination,
                stride,
                range: None,
            },
            clear,
            rows,
        )
    }

    /// The source and format of a texture copy that cannot be made, for the log and report.
    pub(crate) fn unknown_copy_format(state: &State, control: u32) -> Option<String> {
        let code = copy_code(control);
        let depth = Format::from_bp(state) == Format::Depth;
        (control & (1 << 14) == 0 && TileFormat::new(code, depth).is_none())
            .then(|| format!("{} {code}", if depth { "depth" } else { "colour" }))
    }

    pub(super) fn copy(&mut self, state: &State, control: u32, memory: &mut impl Memory) {
        let source = Source::new(self, state, control);
        let destination = (state.bp(0x4b) << 5) & memory.main_address_mask();
        let stride = state.bp(0x4d) << 5;
        if control & (1 << 14) != 0 {
            copy_frame(
                &source,
                destination,
                stride,
                frame_scale(state, control),
                memory,
            );
        } else {
            let code = copy_code(control);
            if let Some(format) = TileFormat::new(code, source.format == Format::Depth) {
                copy_texture(
                    &source,
                    destination,
                    stride,
                    format,
                    code <= 3 && control & (1 << 15) != 0,
                    memory,
                );
            }
        }
        if control & (1 << 11) != 0 {
            self.clear(state);
        }
    }

    fn clear(&mut self, state: &State) {
        let rect = Rect::from_bp(state);
        let format = Format::from_bp(state);
        let mask = state.bp(0x41);
        let ar = state.bp(0x4f);
        let gb = state.bp(0x50);
        let rgba = [ar as u8, (gb >> 8) as u8, gb as u8, (ar >> 8) as u8];
        let z = format.depth(state.bp(0x51));
        let write_z = state.bp(0x40) & 0x11 == 0x11;
        let pixels = self.pixels_mut();
        for y in rect.top..(rect.top + rect.height).min(HEIGHT) {
            for x in rect.left..(rect.left + rect.width).min(WIDTH) {
                let pixel = &mut pixels[y * WIDTH + x];
                pixel.write_colour(format, rgba, mask);
                if write_z {
                    pixel.z = z;
                }
            }
        }
    }
}

fn luma([r, g, b, _]: [u8; 4]) -> u8 {
    let [r, g, b] = [r, g, b].map(i32::from);
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8
}

fn frame_pair(first: [u8; 4], second: [u8; 4]) -> [u8; 4] {
    let [r, g, b, _] = std::array::from_fn(|i| (i32::from(first[i]) + i32::from(second[i])) / 2);
    let cb = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
    let cr = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
    [luma(first), cb as u8, luma(second), cr as u8]
}

fn frame_scale(state: &State, control: u32) -> u32 {
    let scale = if control & (1 << 10) != 0 {
        state.bp(0x4e) & 511
    } else {
        256
    };
    if scale == 0 { 256 } else { scale }
}

fn copy_frame(
    source: &Source<'_>,
    destination: u32,
    stride: u32,
    scale: u32,
    memory: &mut impl Memory,
) {
    let last = (source.height() as u32 - 1) * 256 / scale;
    let mut row = vec![0; source.width().div_ceil(2) * 4];
    let mut previous = None;
    for j in if stride == 0 { last } else { 0 }..=last {
        let Some(address) = j
            .checked_mul(stride)
            .and_then(|offset| destination.checked_add(offset))
        else {
            break;
        };
        let y = (j * scale / 256) as usize;
        if Some(y) != previous {
            for (pair, bytes) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let x = pair * 2;
                let first = source.colour(x, y);
                let second = source.colour((x + 1).min(source.width() - 1), y);
                bytes.copy_from_slice(&frame_pair(first, second));
            }
            previous = Some(y);
        }
        memory.write(address, &row);
    }
}

/// The format field of a texture copy command.
fn copy_code(control: u32) -> u32 {
    ((control >> 4) & 7) | (control & 8)
}

#[derive(Clone, Copy)]
enum TileFormat {
    Nibble,
    Byte(usize),
    AlphaRedNibbles,
    Pair(usize, usize),
    Rgb565,
    Rgb5a3,
    Planar,
}

impl TileFormat {
    fn new(code: u32, depth: bool) -> Option<Self> {
        Some(if depth {
            match code {
                0 => Self::Nibble,
                1 | 8 => Self::Byte(0),
                3 => Self::Pair(0, 1),
                6 => Self::Planar,
                9 => Self::Byte(1),
                10 => Self::Byte(2),
                11 => Self::Pair(1, 0),
                12 => Self::Pair(1, 2),
                _ => return None,
            }
        } else {
            match code {
                0 => Self::Nibble,
                1 | 8 => Self::Byte(0),
                2 => Self::AlphaRedNibbles,
                3 => Self::Pair(3, 0),
                4 => Self::Rgb565,
                5 => Self::Rgb5a3,
                6 => Self::Planar,
                7 => Self::Byte(3),
                9 => Self::Byte(1),
                10 => Self::Byte(2),
                11 => Self::Pair(1, 0),
                12 => Self::Pair(2, 1),
                _ => return None,
            }
        })
    }

    fn dimensions(self) -> (usize, usize, usize) {
        match self {
            Self::Nibble => (8, 8, 32),
            Self::Byte(_) | Self::AlphaRedNibbles => (8, 4, 32),
            Self::Planar => (4, 4, 64),
            _ => (4, 4, 32),
        }
    }

    fn encode(self, tile: &mut [u8], i: usize, rgba: [u8; 4]) {
        let [r, g, b, a] = rgba.map(u16::from);
        let word = match self {
            Self::Nibble => {
                if i.is_multiple_of(2) {
                    tile[i / 2] = rgba[0] & 0xf0;
                } else {
                    tile[i / 2] |= rgba[0] >> 4;
                }
                return;
            }
            Self::Byte(channel) => {
                tile[i] = rgba[channel];
                return;
            }
            Self::AlphaRedNibbles => {
                tile[i] = (rgba[3] & 0xf0) | (rgba[0] >> 4);
                return;
            }
            Self::Pair(hi, lo) => u16::from_be_bytes([rgba[hi], rgba[lo]]),
            Self::Rgb565 => ((r >> 3) << 11) | ((g >> 2) << 5) | (b >> 3),
            Self::Rgb5a3 if a >= 224 => 0x8000 | ((r >> 3) << 10) | ((g >> 3) << 5) | (b >> 3),
            Self::Rgb5a3 => ((a >> 5) << 12) | ((r >> 4) << 8) | ((g >> 4) << 4) | (b >> 4),
            Self::Planar => {
                tile[2 * i..2 * i + 2].copy_from_slice(&[a as u8, r as u8]);
                tile[32 + 2 * i..34 + 2 * i].copy_from_slice(&[g as u8, b as u8]);
                return;
            }
        };
        tile[2 * i..2 * i + 2].copy_from_slice(&word.to_be_bytes());
    }
}

pub(crate) fn encode_retained(
    copy: &alchemii_render::Copy,
    pixels: &alchemii_render::CopyPixels,
    mut write: impl FnMut(u32, &[u8]),
) {
    let [width, height] = pixels.size;
    if width == 0
        || height == 0
        || width.checked_mul(height).and_then(|len| len.checked_mul(4)) != Some(pixels.rgba.len())
    {
        return;
    }
    if copy.control & (1 << 14) != 0 {
        let mut row = vec![0; width.div_ceil(2) * 4];
        for y in if copy.stride == 0 { height - 1 } else { 0 }..height {
            let Some(address) = (y as u32)
                .checked_mul(copy.stride)
                .and_then(|offset| copy.destination.checked_add(offset))
            else {
                break;
            };
            let at = |x| {
                let start = (y * width + x) * 4;
                pixels.rgba[start..start + 4]
                    .try_into()
                    .expect("fixed-width slice")
            };
            for (i, bytes) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                bytes.copy_from_slice(&frame_pair(at(i * 2), at((i * 2 + 1).min(width - 1))));
            }
            write(address, &row);
        }
        return;
    }
    let code = copy_code(copy.control);
    let depth = Format::from_bp(&copy.state) == Format::Depth;
    let Some(format) = TileFormat::new(code, depth) else {
        return;
    };
    copy_tiles(
        width,
        height,
        copy.destination,
        copy.stride,
        format,
        |x, y| {
            let at = (y * width + x) * 4;
            let [r, g, b, a] = pixels.rgba[at..at + 4]
                .try_into()
                .expect("fixed-width slice");
            match (depth, code) {
                (true, 3) => [a, r, 0, 255],
                (true, 9) => [0, r, 0, 255],
                (true, 10) => [0, 0, r, 255],
                (true, 12) => [0, a, r, 255],
                (_, 11) => [r, a, 0, 255],
                (false, 12) => [0, r, a, 255],
                _ => [r, g, b, a],
            }
        },
        &mut write,
    );
}

fn copy_texture(
    source: &Source<'_>,
    destination: u32,
    stride: u32,
    format: TileFormat,
    intensity: bool,
    memory: &mut impl Memory,
) {
    copy_tiles(
        source.width(),
        source.height(),
        destination,
        stride,
        format,
        |sx, sy| {
            if source.format == Format::Depth {
                source.depth(sx, sy)
            } else {
                let mut rgba = source.colour(sx, sy);
                if intensity {
                    rgba[0] = luma(rgba);
                }
                rgba
            }
        },
        |address, bytes| {
            memory.write(address, bytes);
        },
    );
}

fn copy_tiles(
    copy_width: usize,
    copy_height: usize,
    destination: u32,
    stride: u32,
    format: TileFormat,
    mut sample: impl FnMut(usize, usize) -> [u8; 4],
    mut write: impl FnMut(u32, &[u8]),
) {
    let (width, height, bytes) = format.dimensions();
    for row in 0..copy_height.div_ceil(height) {
        let Some(base) = (row as u32)
            .checked_mul(stride)
            .and_then(|offset| destination.checked_add(offset))
        else {
            break;
        };
        for column in 0..copy_width.div_ceil(width) {
            let mut tile = [0; 64];
            for y in 0..height {
                for x in 0..width {
                    let sx = (column * width + x).min(copy_width - 1);
                    let sy = (row * height + y).min(copy_height - 1);
                    format.encode(&mut tile, y * width + x, sample(sx, sy));
                }
            }
            if let Some(address) = base.checked_add((column * bytes) as u32) {
                write(address, &tile[..bytes]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alchemii_render::{Copy, CopyPixels};

    #[test]
    fn gpu_frame_copy_preserves_stride_and_repeats_the_odd_pixel() {
        let mut copy = Copy {
            pending_ram: false,
            state: alchemii_gx::Decoder::default().state().clone(),
            control: 1 << 14,
            rect: alchemii_render::Rect {
                x: 0,
                y: 0,
                width: 3,
                height: 2,
            },
            destination: 0x1000,
            stride: 32,
            range: None,
        };
        let pixels = CopyPixels {
            size: [3, 2],
            rgba: [0, 255, 0, 255, 0, 0]
                .into_iter()
                .flat_map(|grey| [grey, grey, grey, 255])
                .collect(),
        };
        let pack = |copy: &Copy| {
            let mut rows = Vec::new();
            encode_retained(copy, &pixels, |offset, row| {
                rows.push((offset, row.to_vec()))
            });
            rows
        };
        assert_eq!(
            pack(&copy),
            [
                (0x1000, vec![16, 128, 235, 128, 16, 128, 16, 128]),
                (0x1020, vec![235, 128, 16, 128, 16, 128, 16, 128]),
            ]
        );
        copy.stride = 0;
        assert_eq!(
            pack(&copy),
            [(0x1000, vec![235, 128, 16, 128, 16, 128, 16, 128])]
        );
    }
}
