#![cfg_attr(test, allow(clippy::unwrap_used))]

//! Owned commands sent from the machine to a display backend.

pub mod display;
pub mod stream;

use alchemii_gx::{DirectVertices, Primitive, State, Vertex, VertexBatch};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub const WIDTH: u32 = 640;
pub const HEIGHT: u32 = 528;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Frame {
    pub number: u64,
    pub time: u64,
    pub field_cycles: u64,
    pub width: usize,
    pub height: usize,
    pub even: bool,
    pub interlaced: bool,
    pub rgb: Vec<u8>,
}

impl Frame {
    /// Whether these two fields can supply alternating rows of one display picture.
    pub fn compatible_field(&self, other: &Self) -> bool {
        self.interlaced
            && other.interlaced
            && self.even != other.even
            && (self.width, self.height) == (other.width, other.height)
    }
}

/// A physical RAM range and the last write to any part of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Range {
    pub address: u32,
    pub bytes: usize,
    pub generation: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Image {
    /// Unique for this snapshot in a command stream.
    pub id: u64,
    pub size: [u32; 2],
    pub format: u32,
    /// RAM source of level zero, when the image is not preloaded.
    pub source: Option<Range>,
    /// Worker-only. Each level is resident in a separate, immutable RAM copy.
    /// The RAM snapshot can be stale until those generations are read back.
    #[serde(skip)]
    pub retained_mips: Option<Box<[Range]>>,
    pub levels: std::sync::Arc<[Vec<u8>]>,
    pub palette: Option<Palette>,
    /// Texture packs can key one more level than mip-nearest can sample.
    #[serde(skip)]
    pub key_mip: Option<Vec<u8>>,
    /// The renderer can synthesize missing preloaded bytes, but a key needs originals.
    #[serde(skip)]
    pub key_unavailable: bool,
}

impl Image {
    /// Palette interpretation and the bytes required to sample it.
    pub fn palette_contents(&self) -> Option<(u32, &[u8])> {
        self.palette
            .as_ref()
            .map(|palette| (palette.format, palette.bytes.as_slice()))
    }

    /// Whether two snapshots carry the same image format and encoded pixels.
    pub fn same_contents(&self, other: &Self) -> bool {
        self.format == other.format
            && self.size == other.size
            && self.levels.len() == other.levels.len()
            && self
                .levels
                .iter()
                .zip(other.levels.iter())
                .all(|(a, b)| image_bytes_equal(a, b))
            && match (self.palette_contents(), other.palette_contents()) {
                (None, None) => true,
                (Some((a_format, a)), Some((b_format, b))) => {
                    a_format == b_format && image_bytes_equal(a, b)
                }
                _ => false,
            }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn image_bytes_equal(a: &[u8], b: &[u8]) -> bool {
    a == b
}

/// Wasm's `memcmp` compares one byte at a time. Compare 64 bytes a step and stop at the first
/// block that differs: a changed picture usually differs early.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn image_bytes_equal(a: &[u8], b: &[u8]) -> bool {
    use core::arch::wasm32::{v128, v128_any_true, v128_load, v128_or, v128_xor};
    blocks_equal(a, b, |a, b| {
        let (a, _) = a.as_chunks::<16>();
        let (b, _) = b.as_chunks::<16>();
        let xor = |i: usize| {
            // SAFETY: Each chunk is 16 readable bytes, and `v128_load` needs no alignment.
            let (x, y) = unsafe {
                (
                    v128_load(a[i].as_ptr().cast::<v128>()),
                    v128_load(b[i].as_ptr().cast::<v128>()),
                )
            };
            v128_xor(x, y)
        };
        v128_any_true(v128_or(v128_or(xor(0), xor(1)), v128_or(xor(2), xor(3))))
    })
}

#[cfg(all(target_arch = "wasm32", not(target_feature = "simd128")))]
fn image_bytes_equal(a: &[u8], b: &[u8]) -> bool {
    blocks_equal(a, b, words_differ)
}

/// Whether `a` and `b` are equal, from `differ` on each 64-byte block, then the rest.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[inline(always)]
fn blocks_equal(a: &[u8], b: &[u8], differ: impl Fn(&[u8; 64], &[u8; 64]) -> bool) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let (a_blocks, a_tail) = a.as_chunks::<64>();
    let (b_blocks, b_tail) = b.as_chunks::<64>();
    a_blocks.iter().zip(b_blocks).all(|(a, b)| !differ(a, b)) && a_tail == b_tail
}

/// Whether two blocks differ, compared as 64-bit words.
#[cfg_attr(
    not(all(target_arch = "wasm32", not(target_feature = "simd128"))),
    allow(dead_code)
)]
#[inline(always)]
fn words_differ(a: &[u8; 64], b: &[u8; 64]) -> bool {
    let (a, _) = a.as_chunks::<8>();
    let (b, _) = b.as_chunks::<8>();
    a.iter().zip(b).fold(0, |different, (&a, &b)| {
        different | (u64::from_le_bytes(a) ^ u64::from_le_bytes(b))
    }) != 0
}

/// The texture pack's LOD range, which includes the ceiling even with mip-nearest.
pub fn keyed_levels(mode: u32, lod: u32, size: [u32; 2]) -> Option<usize> {
    let side = size[0].max(size[1]);
    match mode >> 5 & 7 {
        0 | 4 => Some(1),
        1 | 2 | 5 | 6 => {
            Some(1 + (lod >> 8 & 255).div_ceil(16).min(side.checked_ilog2()?) as usize)
        }
        _ => None,
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Palette {
    pub format: u32,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Draw<V = Vec<Vertex>> {
    pub state: State,
    pub primitive: Primitive,
    pub vertices: V,
    pub colours: [[i32; 4]; 4],
    pub constants: [[u8; 4]; 4],
    pub images: [Option<Arc<Image>>; 8],
    /// Generations of EFB texture copies whose bytes this draw uses (04c §2.2).
    #[serde(skip)]
    pub copy_dependencies: Vec<u64>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Copy {
    /// The machine still needs these pixels to materialize guest RAM.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_ram: bool,
    pub state: State,
    pub control: u32,
    pub rect: Rect,
    pub destination: u32,
    pub stride: u32,
    /// Range of bytes covered by the copy, with its generation after the writes.
    pub range: Option<Range>,
}

impl Copy {
    /// Guest-resolution dimensions of the retained RGBA image.
    pub fn retained_size(&self) -> [u32; 2] {
        let factor = if self.control & (1 << 9) != 0 { 2 } else { 1 };
        let width = self.rect.width.div_ceil(factor);
        let height = self.rect.height.div_ceil(factor);
        let scale = if self.control & ((1 << 14) | (1 << 10)) == ((1 << 14) | (1 << 10)) {
            match self.state.bp(0x4e) & 511 {
                0 => 256,
                n => n,
            }
        } else {
            256
        };
        [width, height.saturating_sub(1) * 256 / scale + 1]
    }

    /// EFB source rectangle plus any in-bounds filter taps outside it (04c §2.2).
    pub fn filter_footprint(&self) -> Rect {
        let frame = self.control & (1 << 14) != 0;
        if self.rect.height == 0 || (!frame && self.state.bp(0x43) & 7 == 3) {
            return self.rect;
        }
        let top_tap = self.control & 1 == 0 && self.state.bp(0x53) & 0xfff != 0;
        let bottom_tap = self.control & 2 == 0 && self.state.bp(0x54) & (0xfff << 6) != 0;
        let mut rect = self.rect;
        if top_tap && rect.y != 0 {
            rect.y -= 1;
            rect.height += 1;
        }
        if bottom_tap && self.rect.y + self.rect.height < HEIGHT {
            let step = if self.control & (1 << 9) != 0 { 2 } else { 1 };
            let yscale = match self.state.bp(0x4e) & 511 {
                scale if frame && self.control & (1 << 10) != 0 && scale != 0 => scale,
                _ => 256,
            };
            let last = self.rect.height.div_ceil(step) - 1;
            let last_output = last * 256 / yscale;
            if last_output * yscale / 256 == last {
                rect.height += 1;
            }
        }
        rect
    }

    /// Format and dimensions used when sampling a retained texture copy.
    pub fn texture_view(&self) -> Option<(u32, [u32; 2])> {
        if self.control & (1 << 14) != 0 {
            return None;
        }
        let format = ((self.control >> 4) & 7) | (self.control & 8);
        let sampling = match format {
            7..=10 => 1,
            11 | 12 => 3,
            n => n,
        };
        let step = if self.control & (1 << 9) != 0 { 2 } else { 1 };
        Some((
            sampling,
            [self.rect.width, self.rect.height].map(|n| n.div_ceil(step)),
        ))
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Clear {
    pub rect: Rect,
    pub colour: [u8; 4],
    pub colour_mask: bool,
    pub alpha_mask: bool,
    pub depth: Option<u32>,
    pub format: u32,
}

/// A VI field and the RAM range used to match retained GPU copies (spec 04a section 3).
#[derive(Debug, Serialize, Deserialize)]
pub struct Present {
    pub frame: Frame,
    pub range: Option<Range>,
    pub stride: u32,
    /// Owned YUYV fallback bytes including row gaps. When present, `frame.rgb` is empty. Both
    /// are missing when the field is one the sink holds ([`Sink::presents_retained_frames`]),
    /// whose pixels RAM does not have.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yuyv: Option<Vec<u8>>,
    /// The display copies the lines come from, top to bottom, when each line still is as one
    /// of them left it. Empty when a line is not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bands: Vec<Band>,
}

/// Successive lines of a field that one display copy supplied.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Band {
    pub copy: Range,
    /// The copy's row the first line shows, and the rows from one line to the next.
    pub first: u32,
    pub step: u32,
    pub lines: u32,
}

/// Decode the active pixels of a VI field using its byte stride (spec 02a).
///
/// A stride shorter than the active row makes the rows overlap, as in guest RAM.
pub fn decode_yuyv(pixels: &[u8], width: usize, height: usize, stride: usize) -> Option<Vec<u8>> {
    let bytes = yuyv_len(width, height, stride)?;
    if pixels.len() < bytes {
        return None;
    }
    let mut rgb = Vec::with_capacity(width.checked_mul(height)?.checked_mul(3)?);
    let row_bytes = width * 2;
    for line in 0..height {
        let start = line * stride;
        for &[y0, cb, y1, cr] in pixels[start..start + row_bytes].as_chunks::<4>().0 {
            let cb = i32::from(cb) - 128;
            let cr = i32::from(cr) - 128;
            for y in [y0, y1] {
                let y = 298 * (i32::from(y) - 16);
                for component in [y + 409 * cr, y - 100 * cb - 208 * cr, y + 516 * cb] {
                    rgb.push(((component + 128) >> 8).clamp(0, 255) as u8);
                }
            }
        }
    }
    Some(rgb)
}

fn yuyv_len(width: usize, height: usize, stride: usize) -> Option<usize> {
    if width == 0 || !width.is_multiple_of(2) {
        return None;
    }
    height
        .checked_sub(1)?
        .checked_mul(stride)?
        .checked_add(width.checked_mul(2)?)
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Command<V = Vec<Vertex>> {
    Reset,
    Draw(Box<Draw<V>>),
    Copy(Box<Copy>),
    ReleaseCopy(Range),
    Clear(Clear),
    Write {
        state: Box<State>,
        pe: [u16; 5],
        address: u32,
        value: u32,
    },
    Present(Present),
    /// Host-only snapshot of texture-copy generations with surviving RAM or TMEM bytes.
    #[serde(skip)]
    LiveCopyGenerations(Vec<u64>),
}

impl<V> Command<V> {
    pub fn map_vertices<T>(self, convert: impl FnOnce(V, &State) -> T) -> Command<T> {
        match self {
            Self::Draw(draw) => Command::Draw(Box::new(Draw {
                vertices: convert(draw.vertices, &draw.state),
                state: draw.state,
                primitive: draw.primitive,
                colours: draw.colours,
                constants: draw.constants,
                images: draw.images,
                copy_dependencies: draw.copy_dependencies,
            })),
            Self::Copy(copy) => Command::Copy(copy),
            Self::ReleaseCopy(range) => Command::ReleaseCopy(range),
            Self::Clear(clear) => Command::Clear(clear),
            Self::Write {
                state,
                pe,
                address,
                value,
            } => Command::Write {
                state,
                pe,
                address,
                value,
            },
            Self::Reset => Command::Reset,
            Self::Present(present) => Command::Present(present),
            Self::LiveCopyGenerations(generations) => Command::LiveCopyGenerations(generations),
        }
    }
}

/// Guest-resolution RGBA texels returned from a completed copy readback.
pub struct CopyPixels {
    pub size: [usize; 2],
    pub rgba: Vec<u8>,
}

/// Aspect evidence for the field selected by VI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowAspect {
    /// The selected field has no 4:3 projection evidence and no active wide determination.
    #[default]
    Unknown,
    /// The selected field has 4:3 projection evidence.
    Standard,
    /// Present the field at the guest's anamorphic 16:9 aspect.
    Anamorphic,
}

/// Host-only metadata for the field selected by VI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowField {
    /// Aspect evidence and the effective guest wide determination (04c §2.1).
    pub aspect: WindowAspect,
    /// The live XFB copy that supplied the active lines, if known. This can
    /// differ from a match against the generation of the whole field span.
    pub copy: Option<Range>,
}

impl From<WindowAspect> for WindowField {
    fn from(aspect: WindowAspect) -> Self {
        Self { aspect, copy: None }
    }
}

/// Receives render commands and applies host back-pressure when needed.
pub trait Sink {
    fn submit(&mut self, command: Command);

    fn submit_batch(&mut self, command: Command<VertexBatch>) {
        self.submit(command.map_vertices(VertexBatch::decode));
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_draw(
        &mut self,
        state: &State,
        primitive: Primitive,
        vertices: VertexBatch,
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: [Option<Arc<Image>>; 8],
        copy_dependencies: Vec<u64>,
    ) {
        self.submit_batch(Command::Draw(Box::new(Draw {
            state: state.clone(),
            primitive,
            vertices,
            colours,
            constants,
            images,
            copy_dependencies,
        })));
    }

    fn borrows_direct_vertices(&self) -> bool {
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_direct_draw(
        &mut self,
        state: &State,
        primitive: Primitive,
        format: u8,
        count: usize,
        bytes: &[u8],
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: &[Option<Arc<Image>>; 8],
        copy_dependencies: &[u64],
    ) {
        self.submit_draw(
            state,
            primitive,
            VertexBatch::Direct(DirectVertices::from_fifo(format, count, bytes.to_vec())),
            colours,
            constants,
            images.clone(),
            copy_dependencies.to_vec(),
        );
    }

    /// Direct draws that share everything but their vertices. `bytes` holds the vertices of
    /// them all, and `counts`, whose entries are not zero, how many each has.
    #[allow(clippy::too_many_arguments)]
    fn submit_direct_run(
        &mut self,
        state: &State,
        primitive: Primitive,
        format: u8,
        counts: &[u16],
        bytes: &[u8],
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: &[Option<Arc<Image>>; 8],
        copy_dependencies: &[u64],
    ) {
        for (count, bytes) in alchemii_gx::split_run(counts, bytes) {
            self.submit_direct_draw(
                state,
                primitive,
                format,
                count,
                bytes,
                colours,
                constants,
                images,
                copy_dependencies,
            );
        }
    }

    /// Whether [`Self::submit_new_run`] keeps what it is given.
    fn keeps_runs(&self) -> bool {
        false
    }

    /// A run like [`Self::submit_direct_run`] whose counts and vertices to keep. Returns the
    /// number that [`Self::submit_kept_run`] draws it again with, or none if it is not kept.
    #[allow(clippy::too_many_arguments)]
    fn submit_new_run(
        &mut self,
        state: &State,
        primitive: Primitive,
        format: u8,
        counts: &[u16],
        bytes: &[u8],
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: &[Option<Arc<Image>>; 8],
        copy_dependencies: &[u64],
    ) -> Option<u64> {
        self.submit_direct_run(
            state,
            primitive,
            format,
            counts,
            bytes,
            colours,
            constants,
            images,
            copy_dependencies,
        );
        None
    }

    /// The kept run `id`, of `vertices` vertices of `format`, with other state. Returns false,
    /// having submitted nothing, if it is no longer kept.
    #[allow(clippy::too_many_arguments)]
    fn submit_kept_run(
        &mut self,
        _state: &State,
        _primitive: Primitive,
        _format: u8,
        _vertices: usize,
        _id: u64,
        _colours: [[i32; 4]; 4],
        _constants: [[u8; 4]; 4],
        _images: &[Option<Arc<Image>>; 8],
        _copy_dependencies: &[u64],
    ) -> bool {
        false
    }

    /// Host-only aspect metadata for the next presentation. Recordings omit it.
    fn window_aspect(&mut self, _wide: bool) {}

    /// Evidence for synthetic widening. Older sinks only need the display aspect.
    fn window_field(&mut self, field: WindowField) {
        self.window_aspect(field.aspect == WindowAspect::Anamorphic);
    }

    /// The native shell can drain queued work before running the next guest slice.
    fn needs_drain(&self) -> bool {
        false
    }

    /// The machine is returning to its host, which may drain queued work from another handle.
    /// A sink that keeps commands to itself between calls makes them visible to that drain.
    fn returning_to_host(&mut self) {}

    /// The sink can sample a compatible retained copy directly as a texture.
    fn samples_retained_textures(&self) -> bool {
        false
    }

    /// The sink can assemble levels from separately retained RAM copies.
    fn samples_retained_mips(&self) -> bool {
        false
    }

    /// The sink can crop a retained IA8 or RGBA8 copy at guest resolution.
    fn samples_cropped_retained_textures(&self, _size: [u32; 2]) -> bool {
        false
    }

    fn tracks_copy_dependencies(&self) -> bool {
        false
    }

    fn captures_texture_keys(&self) -> bool {
        false
    }

    /// Track frame copies for CPU reads as well as texture copies.
    fn reads_frame_copies(&self) -> bool {
        false
    }

    /// A new copy of this size can coexist with older pending generations at
    /// overlapping RAM addresses. Each image remains readable until released.
    fn retains_overlapping_copies(&self, _size: [u32; 2]) -> bool {
        false
    }

    /// A matching VI field can be read directly from a retained frame.
    fn presents_retained_frames(&self) -> bool {
        false
    }

    /// Sinks can size pending retention by the space taken by the actual images.
    fn pending_copy_pixel_budget(&self) -> Option<usize> {
        None
    }

    /// The live RAM copy has been written back or superseded.
    fn release_copy(&mut self, _range: Range) {}

    /// Request the copy on first access and return available data without waiting.
    fn read_copy(&mut self, _range: Range) -> Option<CopyPixels> {
        None
    }

    /// Read the EFB. An asynchronous display sink may use its last available snapshot.
    fn read_efb(&mut self, _state: &State, _pe: &[u16; 5], _address: u32) -> u32 {
        0
    }
}

#[cfg(test)]
mod image_bytes_tests {
    use super::*;

    #[test]
    fn blocks_equal_stops_at_any_difference() {
        for len in [0, 1, 7, 8, 63, 64, 65, 127, 128, 200, 640 * 3 + 5] {
            let a: Vec<u8> = (0..len).map(|i| (i * 7 + 3) as u8).collect();
            assert!(blocks_equal(&a, &a.clone(), words_differ), "{len}");
            assert!(image_bytes_equal(&a, &a.clone()), "{len}");
            // Slices that start at an odd address.
            if len > 1 {
                let b = a.clone();
                assert!(blocks_equal(&a[1..], &b[1..], words_differ), "{len}");
                assert!(!blocks_equal(&a[1..], &b[..len - 1], words_differ), "{len}");
            }
            let mut longer = a.clone();
            longer.push(0);
            assert!(!blocks_equal(&a, &longer, words_differ), "{len}");
            assert!(!image_bytes_equal(&a, &longer), "{len}");
            let positions = [0, len / 2, len.saturating_sub(64), len.saturating_sub(1)];
            for at in positions.into_iter().filter(|&at| at < len) {
                for bit in [1u8, 0x80] {
                    let mut b = a.clone();
                    b[at] ^= bit;
                    assert!(!blocks_equal(&a, &b, words_differ), "{len} {at}");
                    assert!(!image_bytes_equal(&a, &b), "{len} {at}");
                }
            }
        }
    }

    #[test]
    fn words_differ_sees_every_byte() {
        let a = [0x5au8; 64];
        assert!(!words_differ(&a, &a));
        for at in 0..64 {
            let mut b = a;
            b[at] = 0xa5;
            assert!(words_differ(&a, &b), "{at}");
        }
    }
}
