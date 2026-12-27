use super::Memory;
use alchemii_gx::State;
use alchemii_texture::{Format, Palette, PaletteFormat, decode, level_dimensions, level_size};
use std::borrow::Cow;

#[derive(Default)]
pub(super) struct Sampler {
    levels: Vec<Level>,
    wrap: [u32; 2],
    magnify: bool,
    minify: bool,
    mip: u32,
    bias: i32,
    lod_bounds: [i32; 2],
}

#[derive(Default)]
struct Level {
    size: [i32; 2],
    rgba: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Image {
    pub code: u32,
    pub size: [u32; 2],
    pub highest: u32,
    pub key_extra: bool,
    pub dependency_levels: u8,
    pub base: u32,
    pub banks: Option<[usize; 2]>,
    pub tlut: u32,
}

impl Image {
    pub fn new(state: &State, map: usize, address_mask: u32) -> Option<Self> {
        let unit = (map / 4 * 32 + map % 4) as u8;
        let image = state.bp(0x88 + unit);
        let code = image >> 20;
        let format = Format::from_code(code)?;
        let size = [(image & 1023) + 1, (image >> 10 & 1023) + 1];
        let [_, mip, _, max] = sampling(state, unit, size);
        let highest = match mip {
            1 => (max + 8) / 16,
            2 => max.div_ceil(16),
            _ => 0,
        };
        let image1 = state.bp(0x8c + unit);
        let banks = (image1 & (1 << 21) != 0)
            .then(|| [image1, state.bp(0x90 + unit)].map(|word| ((word & 0x7fff) * 32) as usize));
        Some(Self {
            code,
            size,
            highest,
            key_extra: false,
            dependency_levels: 0,
            base: if banks.is_some() {
                0
            } else {
                (state.bp(0x94 + unit) << 5) & address_mask
            },
            banks,
            tlut: if format.uses_palette() {
                state.bp(0x98 + unit) & 0xfff
            } else {
                0
            },
        })
    }

    pub fn format(self) -> Format {
        Format::from_code(self.code).expect("validated texture layout")
    }

    pub fn dimensions(self, level: u32) -> (u32, u32) {
        level_dimensions(self.size[0], self.size[1], level).expect("validated texture layout")
    }

    pub fn level_size(self, level: u32) -> usize {
        let (w, h) = self.dimensions(level);
        level_size(self.format(), w, h).expect("validated texture layout")
    }

    pub fn key_bytes_available(self, bytes: usize, tmem: &[u8]) -> bool {
        if let Some([even, odd]) = self.banks
            && self.format() == Format::Rgba8
        {
            return even.max(odd) + bytes / 2 <= tmem.len();
        }
        true
    }

    pub fn palette(self, tmem: &[u8]) -> Option<Palette<'_>> {
        let format = PaletteFormat::from_code((self.tlut >> 10) & 3)?;
        self.format().uses_palette().then(|| Palette {
            format,
            bytes: tmem
                .get(0x80000 + (self.tlut as usize & 1023) * 512..)
                .unwrap_or_default(),
        })
    }

    pub fn bytes<'a>(
        self,
        offset: usize,
        size: usize,
        tmem: &'a [u8],
        memory: &'a impl Memory,
    ) -> Option<Cow<'a, [u8]>> {
        match self.banks {
            Some([even, odd]) if self.format() == Format::Rgba8 => {
                let mut interleaved = vec![0; size];
                for (tile, destination) in
                    interleaved.as_chunks_mut::<64>().0.iter_mut().enumerate()
                {
                    let tile_offset = offset / 2 + tile * 32;
                    for (bank, output) in [even, odd]
                        .into_iter()
                        .zip(destination.as_chunks_mut::<32>().0)
                    {
                        if let Some(line) = tmem.get(bank + tile_offset..bank + tile_offset + 32) {
                            output.copy_from_slice(line);
                        }
                    }
                }
                Some(Cow::Owned(interleaved))
            }
            Some([even, _]) => tmem
                .get(even + offset..even + offset + size)
                .map(Cow::Borrowed),
            None => memory
                .read(self.base + offset as u32, size)
                .map(Cow::Borrowed),
        }
    }
}

fn sampling(state: &State, unit: u8, [width, height]: [u32; 2]) -> [u32; 4] {
    let mode = state.bp(0x80 + unit);
    let lod = state.bp(0x84 + unit);
    let max_lod = (lod >> 8 & 255).min(width.max(height).ilog2() * 16);
    [mode, (mode >> 5) & 3, (lod & 255).min(max_lod), max_lod]
}

impl Sampler {
    pub fn prepare(state: &State, map: usize, tmem: &[u8], memory: &impl Memory) -> Self {
        let Some(image) = Image::new(state, map, memory.main_address_mask()) else {
            return Self::default();
        };
        let unit = (map / 4 * 32 + map % 4) as u8;
        let [mode, mip, min, max] = sampling(state, unit, image.size);
        let mut levels = Vec::with_capacity(image.highest as usize + 1);
        let mut offset = 0;
        for index in 0..=image.highest {
            let (w, h) = image.dimensions(index);
            let size = image.level_size(index);
            let rgba = image
                .bytes(offset, size, tmem, memory)
                .and_then(|bytes| decode(image.format(), w, h, &bytes, image.palette(tmem)).ok())
                .unwrap_or_default();
            levels.push(Level {
                size: [w as i32, h as i32],
                rgba,
            });
            offset += size;
        }
        Self {
            levels,
            wrap: [mode & 3, (mode >> 2) & 3],
            magnify: mode & 16 != 0,
            minify: mode & 128 != 0,
            mip,
            bias: i32::from((mode >> 9) as i8) >> 1,
            lod_bounds: [min as i32, max as i32],
        }
    }

    pub fn needs_derivatives(&self) -> bool {
        self.lod_bounds[0] != self.lod_bounds[1] && (self.mip != 0 || self.magnify != self.minify)
    }

    pub fn sample(&self, st: [i32; 2], lod: i32) -> [u8; 4] {
        let lod = lod
            .saturating_add(self.bias)
            .clamp(self.lod_bounds[0], self.lod_bounds[1]);
        if lod == 0 {
            return self.level(0, st, self.magnify);
        }
        match self.mip {
            1 => self.level(((lod + 8) >> 4) as usize, st, self.minify),
            2 => {
                let level = (lod >> 4) as usize;
                let first = self.level(level, st, self.minify);
                let weight = (lod & 15) as u32;
                if weight == 0 {
                    return first;
                }
                let second = self.level(level + 1, st, self.minify);
                std::array::from_fn(|c| {
                    ((u32::from(first[c]) * (16 - weight) + u32::from(second[c]) * weight) >> 4)
                        as u8
                })
            }
            _ => self.level(0, st, self.minify),
        }
    }

    fn level(&self, index: usize, st: [i32; 2], linear: bool) -> [u8; 4] {
        let Some(level) = self
            .levels
            .get(index)
            .filter(|level| !level.rgba.is_empty())
        else {
            return [0; 4];
        };
        let [s, t] = st.map(|v| (v >> index) - i32::from(linear) * 64);
        let (x, y) = (s >> 7, t >> 7);
        let x0 = wrap(x, level.size[0], self.wrap[0]);
        let y0 = wrap(y, level.size[1], self.wrap[1]);
        let a = level.texel(x0, y0);
        if !linear {
            return a;
        }
        let x1 = wrap(x + 1, level.size[0], self.wrap[0]);
        let y1 = wrap(y + 1, level.size[1], self.wrap[1]);
        let b = level.texel(x1, y0);
        let c = level.texel(x0, y1);
        let d = level.texel(x1, y1);
        let u = (s & 127) as u32;
        let v = (t & 127) as u32;
        let weights = [(128 - u) * (128 - v), u * (128 - v), (128 - u) * v, u * v];
        std::array::from_fn(|i| {
            ((u32::from(a[i]) * weights[0]
                + u32::from(b[i]) * weights[1]
                + u32::from(c[i]) * weights[2]
                + u32::from(d[i]) * weights[3])
                >> 14) as u8
        })
    }
}

impl Level {
    fn texel(&self, x: i32, y: i32) -> [u8; 4] {
        self.rgba.as_chunks::<4>().0[(y * self.size[0] + x) as usize]
    }
}

fn wrap(index: i32, size: i32, mode: u32) -> i32 {
    match mode {
        1 => index.rem_euclid(size),
        2 => {
            let i = index.rem_euclid(2 * size);
            i.min(2 * size - 1 - i)
        }
        _ => index.clamp(0, size - 1),
    }
}
