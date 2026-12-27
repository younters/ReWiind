//! Guest-visible graphics storage and ordered rendering operations.
pub(crate) mod aspect;
pub(crate) mod copy;
mod indirect;
pub(crate) mod output;
mod raster;
mod sampler;

use alchemii_gx::State;
use serde::{Deserialize, Serialize};

pub(crate) const EFB: u32 = 0x0800_0000;
pub(crate) const EFB_END: u32 = 0x087f_ffff;

const WIDTH: usize = 640;
const HEIGHT: usize = 528;
const TEXTURE_BYTES: usize = 1024 * 1024;
const Z24: u32 = 0xff_ffff;
const COLOUR_MASK: u32 = 1 << 3;
const ALPHA_MASK: u32 = 1 << 4;

pub(crate) trait Memory {
    fn main_address_mask(&self) -> u32 {
        0x03ff_ffff
    }

    fn read(&self, address: u32, length: usize) -> Option<&[u8]>;
    fn read_tmem(&mut self, address: u32, length: usize) -> Option<&[u8]> {
        self.read(address, length)
    }

    fn track_tmem_load(&mut self, _address: u32, _offset: usize, _length: usize) {}

    fn write(&mut self, address: u32, data: &[u8]) -> bool;
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Renderer {
    buffer: Vec<Pixel>,
    texture: Vec<u8>,
    #[serde(default)]
    combiner: alchemii_pixel::Registers,
    #[serde(default)]
    fog_range_reported: bool,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct Pixel {
    /// The colour's 24 bits, as the pixel format that wrote them packs them ([`Format::pack`]).
    #[serde(rename = "argb")]
    colour: u32,
    z: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Rgb8,
    Rgba6,
    Rgb565,
    Depth,
}

impl Format {
    fn from_bp(state: &State) -> Self {
        match state.bp(0x43) & 7 {
            1 => Self::Rgba6,
            2 => Self::Rgb565,
            3 => Self::Depth,
            _ => Self::Rgb8,
        }
    }

    fn colour(self, [r, g, b, a]: [u8; 4]) -> [u8; 4] {
        let six = |v| widen6(v >> 2);
        let five = |v| widen5(v >> 3);
        match self {
            Self::Rgba6 => [six(r), six(g), six(b), six(a)],
            Self::Rgb565 => [five(r), six(g), five(b), 255],
            _ => [r, g, b, 255],
        }
    }

    /// The 24 bits the EFB keeps of a colour (02b-drawing section 8). They do not record their
    /// format, so a draw in the other 24-bit format finds the same bits as other channels.
    fn pack(self, rgba: [u8; 4]) -> u32 {
        if self == Self::Rgba6 {
            rgba.into_iter()
                .fold(0, |bits, v| bits << 6 | u32::from(v >> 2))
        } else {
            let [r, g, b, _] = rgba;
            u32::from_be_bytes([0, r, g, b])
        }
    }

    fn unpack(self, bits: u32) -> [u8; 4] {
        if self == Self::Rgba6 {
            [18, 12, 6, 0].map(|shift| widen6((bits >> shift & 63) as u8))
        } else {
            let [_, r, g, b] = bits.to_be_bytes();
            self.colour([r, g, b, 255])
        }
    }

    /// The bits the colour and alpha masks let a write change.
    fn writable(self, mask: u32) -> u32 {
        let (colour, alpha) = if self == Self::Rgba6 {
            (Z24 & !63, 63)
        } else {
            (Z24, 0)
        };
        (if mask & COLOUR_MASK != 0 { colour } else { 0 })
            | (if mask & ALPHA_MASK != 0 { alpha } else { 0 })
    }

    fn depth(self, value: u32) -> u32 {
        value
            & if self == Self::Rgb565 {
                Z24 & !0xff
            } else {
                Z24
            }
    }
}

fn widen5(v: u8) -> u8 {
    (v << 3) | (v >> 2)
}

fn widen6(v: u8) -> u8 {
    (v << 2) | (v >> 4)
}

impl Pixel {
    fn depth_test(&mut self, format: Format, mode: u32, z: u32) -> bool {
        if mode & 1 == 0 {
            return true;
        }
        let z = format.depth(z);
        let old = format.depth(self.z);
        let pass = match (mode >> 1) & 7 {
            0 => false,
            1 => z < old,
            2 => z == old,
            3 => z <= old,
            4 => z > old,
            5 => z != old,
            6 => z >= old,
            _ => true,
        };
        if pass && mode & 16 != 0 {
            self.z = z;
        }
        pass
    }

    fn colour(self, format: Format) -> [u8; 4] {
        format.unpack(if format == Format::Depth {
            self.z
        } else {
            self.colour
        })
    }

    fn write_colour(&mut self, format: Format, rgba: [u8; 4], mask: u32) {
        let bits = format.pack(format.colour(rgba));
        let writable = format.writable(mask);
        let stored = if format == Format::Depth {
            &mut self.z
        } else {
            &mut self.colour
        };
        *stored = *stored & !writable | bits & writable;
    }
}

impl Renderer {
    pub fn valid_state(&self) -> bool {
        (self.buffer.is_empty() || self.buffer.len() == WIDTH * HEIGHT)
            && (self.texture.is_empty() || self.texture.len() == TEXTURE_BYTES)
    }

    fn pixel(&self, x: usize, y: usize) -> Pixel {
        if x < WIDTH && y < HEIGHT {
            self.buffer.get(y * WIDTH + x).copied().unwrap_or_default()
        } else {
            Pixel::default()
        }
    }

    fn pixels_mut(&mut self) -> &mut [Pixel] {
        if self.buffer.is_empty() {
            self.buffer.resize(WIDTH * HEIGHT, Pixel::default());
        }
        &mut self.buffer
    }

    fn aperture(address: u32) -> (usize, usize, bool) {
        (
            ((address >> 2) & 1023) as usize,
            ((address >> 12) & 1023) as usize,
            address & (1 << 22) != 0,
        )
    }

    pub fn read(&self, state: &State, pe: &[u16; 5], address: u32) -> u32 {
        let (x, y, depth) = Self::aperture(address);
        if x >= WIDTH || y >= HEIGHT {
            return 0;
        }
        let pixel = self.pixel(x, y);
        let format = Format::from_bp(state);
        if depth {
            return format.depth(pixel.z);
        }
        let [r, g, b, a] = pixel.colour(format);
        let a = match pe[4] & 3 {
            1 => 255,
            2 => a,
            _ => 0,
        };
        u32::from_be_bytes([a, r, g, b])
    }

    pub fn write(&mut self, state: &State, pe: &[u16; 5], address: u32, value: u32) {
        let (x, y, depth) = Self::aperture(address);
        if x >= WIDTH || y >= HEIGHT {
            return;
        }
        let format = Format::from_bp(state);
        let pixel = &mut self.pixels_mut()[y * WIDTH + x];
        if depth {
            pixel.depth_test(format, pe[0].into(), value);
        } else {
            let [a, r, g, b] = value.to_be_bytes();
            let a = if pe[2] & 0x100 != 0 { pe[2] as u8 } else { a };
            pixel.write_colour(format, [r, g, b, a], pe[1].into());
        }
    }

    pub fn bp_write(
        &mut self,
        state: &State,
        register: u8,
        control: u32,
        memory: &mut impl Memory,
    ) {
        self.combiner.write(register, control);
        match register {
            0x52 => self.copy(state, control, memory),
            0x63 => self.preload(state, control, memory),
            0x65 => self.palette(state, control, memory),
            _ => {}
        }
    }

    fn load_texture(
        &mut self,
        address: u32,
        offset: usize,
        length: usize,
        memory: &mut impl Memory,
    ) {
        let length = length.min(TEXTURE_BYTES.saturating_sub(offset));
        if length == 0 {
            return;
        }
        if self.texture.is_empty() {
            self.texture.resize(TEXTURE_BYTES, 0);
        }
        memory.track_tmem_load(address, offset, length);
        let destination = &mut self.texture[offset..offset + length];
        if let Some(bytes) = memory.read_tmem(address, length) {
            destination.copy_from_slice(bytes);
            return;
        }
        for (i, line) in destination.as_chunks_mut::<32>().0.iter_mut().enumerate() {
            if let Some(bytes) = memory.read_tmem(address + (i * 32) as u32, 32) {
                line.copy_from_slice(bytes);
            } else {
                line.fill(0);
            }
        }
    }

    fn palette(&mut self, state: &State, control: u32, memory: &mut impl Memory) {
        self.load_texture(
            (state.bp(0x64) << 5) & memory.main_address_mask(),
            0x80000 + (control as usize & 1023) * 512,
            ((control >> 10) as usize & 2047) * 32,
            memory,
        );
    }

    fn preload(&mut self, state: &State, control: u32, memory: &mut impl Memory) {
        let count = (control & 0x7fff) as usize;
        let address = (state.bp(0x60) << 5) & memory.main_address_mask();
        let even = (state.bp(0x61) as usize & 0x7fff) * 32;
        if (control >> 15) & 3 == 3 {
            let odd = (state.bp(0x62) as usize & 0x7fff) * 32;
            for line in 0..count {
                let offset = if line.is_multiple_of(2) { even } else { odd };
                self.load_texture(
                    address + (line * 32) as u32,
                    offset + (line / 2) * 32,
                    32,
                    memory,
                );
            }
        } else {
            self.load_texture(address, even, count * 32, memory);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alchemii_gx::{Primitive, Vertex};

    struct Ram(Vec<u8>);

    impl Memory for Ram {
        fn read(&self, address: u32, length: usize) -> Option<&[u8]> {
            self.0.get(address as usize..address as usize + length)
        }

        fn write(&mut self, address: u32, data: &[u8]) -> bool {
            self.0[address as usize..address as usize + data.len()].copy_from_slice(data);
            true
        }
    }

    impl alchemii_gx::Memory for Ram {
        fn read(&self, address: u32, out: &mut [u8]) -> bool {
            if let Some(bytes) = Memory::read(self, address, out.len()) {
                out.copy_from_slice(bytes);
                true
            } else {
                out.fill(0);
                false
            }
        }
    }

    struct Loads<'a>(&'a mut Renderer, &'a mut Ram);

    impl alchemii_gx::Sink for Loads<'_> {
        fn draw(&mut self, _: &State, _: Primitive, _: &[Vertex]) {}
        fn display_list(&mut self, _: u32, _: u32) {}
        fn problem(&mut self, problem: alchemii_gx::Problem) {
            panic!("{problem:?}");
        }
        fn bp_write(&mut self, state: &State, register: u8, value: u32) {
            self.0.bp_write(state, register, value, self.1);
        }
    }

    #[test]
    fn palette_and_preload_write_tmem_banks_and_survive_serialization() {
        let mut memory = Ram([1, 2, 3, 4, 5].into_iter().flat_map(|i| [i; 32]).collect());
        let mut renderer = Renderer::default();
        let mut decoder = alchemii_gx::Decoder::new();
        let mut write = |writes: &[(u8, u32)]| {
            let stream: Vec<_> = writes
                .iter()
                .flat_map(|&(reg, value)| {
                    let [_, hi, mid, lo] = value.to_be_bytes();
                    [0x61, reg, hi, mid, lo]
                })
                .collect();
            decoder.feed(
                &stream,
                &Ram(Vec::new()),
                &mut Loads(&mut renderer, &mut memory),
            );
        };
        write(&[(0x64, 0xe0_0001), (0x65, 2 | (2 << 10))]);
        write(&[(0x60, 0), (0x61, 2), (0x62, 0x5000), (0x63, 4 | (3 << 15))]);
        write(&[(0x60, 0xe0_0004), (0x61, 4), (0x63, 2)]);
        let state = serde_json::to_vec(&renderer).unwrap();
        let restored: Renderer = serde_json::from_slice(&state).unwrap();
        assert!(restored.valid_state());
        let tmem = restored.texture;
        assert_eq!(&tmem[0x80400..0x80440], [&[2; 32][..], &[3; 32]].concat());
        assert_eq!(
            &tmem[0x40..0xc0],
            [&[1; 32][..], &[3; 32], &[5; 32], &[0; 32]].concat()
        );
        assert_eq!(&tmem[0xa0000..0xa0040], [&[2; 32][..], &[4; 32]].concat());
    }
}
