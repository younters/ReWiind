use super::{MAX_RECORD, invalid};
use crate::{Copy, Image, Palette, Range, Rect};
use alchemii_gx::{Primitive, State, Vertex};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, Read, Write};

const BYTE_FIELDS: usize = 1 + 8 + 2 * 4;
const VERTEX_BYTES: usize = BYTE_FIELDS + 4 * (3 + 3 * 3 + 8 * 2);

/// The worker can reconstruct trailing groups containing only positive zero.
/// The low bit indicates one normal, and the remaining bits count texture coordinates.
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(transparent)]
pub(super) struct VertexLayout(u8);

pub(super) const FIFO_HEADER_MARKER: &[u8] = b"\"PackedFifoDraw\"\n";
pub(super) const DRAW_HEADER_MARKER: &[u8] = b"\"PackedDrawBinary\"\n";
pub(super) const STATE_FULL_MARKER: &[u8] = b"\"PackedState\"\n";
pub(super) const STATE_DELTA_MARKER: &[u8] = b"\"PackedStateDeltaBin\"\n";
pub(super) const COPY_MARKER: &[u8] = b"\"PackedCopy\"\n";

/// Compact 1-byte binary tags for the internal worker stream. JSON lines always start
/// with printable ASCII (`{`, `"`), so control bytes 1..=6 never collide with JSON.
pub(super) const TAG_FIFO_DRAW: u8 = 1;
pub(super) const TAG_STATE_DELTA: u8 = 2;
pub(super) const TAG_DRAW_BINARY: u8 = 3;
pub(super) const TAG_COPY: u8 = 4;
pub(super) const TAG_STATE_FULL: u8 = 5;
/// Direct draws that share everything but their vertices. The header counts the vertices of
/// them all. Between it and their bytes come a u16 number of draws and a u16 count for each.
pub(super) const TAG_FIFO_RUN: u8 = 6;
/// A [`TAG_FIFO_RUN`] whose counts and vertices the reader keeps, in order.
pub(super) const TAG_NEW_RUN: u8 = 7;
/// A kept run with another header. Its number among those kept follows in four bytes, in the
/// place of the length of the vertices.
pub(super) const TAG_KEPT_RUN: u8 = 8;
/// Forget the runs kept so far; the next one kept is number 0.
pub(super) const TAG_FORGET_RUNS: u8 = 9;

pub(super) const COMPACT_HAS_COLOURS: u8 = 1 << 3;
pub(super) const COMPACT_HAS_CONSTANTS: u8 = 1 << 4;
pub(super) const COMPACT_HAS_IMAGES: u8 = 1 << 5;
const COMPACT_HAS_DEPS: u8 = 1 << 6;
const COMPACT_HAS_EXTRA: u8 = 1 << 7;

pub(super) struct CompactDrawMeta {
    pub state: usize,
    pub primitive: Primitive,
    pub vertex_count: usize,
    pub layout: Option<VertexLayout>,
    pub flags: u8,
}

#[derive(Default)]
pub(super) struct DrawCache {
    pub valid: bool,
    pub colours: [[i32; 4]; 4],
    pub constants: [[u8; 4]; 4],
    pub images: [Option<u64>; 8],
}

impl DrawCache {
    pub fn reset(&mut self) {
        self.valid = false;
    }
}
const COPY_BYTES: usize = 2 + 7 * 4 + 4 + 8 + 8;
// State ID, vertex count, primitive, vertex layout, image mask, dependency count,
// colour words and constants. The selected image IDs and dependencies follow.
const DRAW_HEADER_BYTES: usize = 3 * 4 + 3 + 16 * 4 + 16;
const PRIMITIVES: [Primitive; 7] = [
    Primitive::Quads,
    Primitive::Triangles,
    Primitive::TriangleStrip,
    Primitive::TriangleFan,
    Primitive::Lines,
    Primitive::LineStrip,
    Primitive::Points,
];

#[inline]
pub(super) fn primitive_code(primitive: Primitive) -> u8 {
    match primitive {
        Primitive::Quads => 0,
        Primitive::Triangles => 1,
        Primitive::TriangleStrip => 2,
        Primitive::TriangleFan => 3,
        Primitive::Lines => 4,
        Primitive::LineStrip => 5,
        Primitive::Points => 6,
    }
}

pub(super) struct DrawHeader {
    pub state: usize,
    pub primitive: Primitive,
    pub vertex_count: usize,
    pub layout: Option<VertexLayout>,
    pub colours: [[i32; 4]; 4],
    pub constants: [[u8; 4]; 4],
    pub images: [Option<u64>; 8],
}

impl DrawHeader {
    #[allow(clippy::too_many_arguments)]
    pub fn write_compact_parts(
        output: &mut impl Write,
        tag: u8,
        state: usize,
        primitive: Primitive,
        vertex_count: usize,
        layout: Option<VertexLayout>,
        colours: &[[i32; 4]; 4],
        constants: &[[u8; 4]; 4],
        images: &[Option<u64>; 8],
        copy_dependencies: &[u64],
        fifo_meta: Option<(u8, u32)>,
        cache: &mut DrawCache,
    ) -> io::Result<()> {
        if let Some((format, byte_len)) = fifo_meta
            && state == 0
            && vertex_count <= usize::from(u16::MAX)
            && layout.is_none()
            && copy_dependencies.is_empty()
            && cache.valid
            && cache.colours == *colours
            && cache.constants == *constants
            && cache.images == *images
        {
            let count = (vertex_count as u16).to_le_bytes();
            let length = byte_len.to_le_bytes();
            let head = [
                tag,
                primitive_code(primitive),
                count[0],
                count[1],
                format,
                length[0],
                length[1],
                length[2],
                length[3],
            ];
            return output.write_all(&head);
        }

        let state = u32::try_from(state).map_err(|_| invalid("invalid draw state"))?;
        let count = u32::try_from(vertex_count).map_err(|_| invalid("oversized draw"))?;
        let dependencies = u32::try_from(copy_dependencies.len())
            .map_err(|_| invalid("oversized copy dependency list"))?;
        if u64::from(dependencies) > MAX_RECORD / 8 {
            return Err(invalid("oversized copy dependency list"));
        }
        let primitive = primitive_code(primitive);
        let has_colours = !cache.valid || cache.colours != *colours;
        let has_constants = !cache.valid || cache.constants != *constants;
        let has_images = !cache.valid || cache.images != *images;
        let has_deps = dependencies != 0;
        let has_extra = state != 0 || count > u32::from(u16::MAX) || layout.is_some();

        let mut flags = primitive;
        if has_colours {
            flags |= COMPACT_HAS_COLOURS;
            cache.colours = *colours;
        }
        if has_constants {
            flags |= COMPACT_HAS_CONSTANTS;
            cache.constants = *constants;
        }
        if has_images {
            flags |= COMPACT_HAS_IMAGES;
            cache.images = *images;
        }
        if has_deps {
            flags |= COMPACT_HAS_DEPS;
        }
        if has_extra {
            flags |= COMPACT_HAS_EXTRA;
        }
        cache.valid = true;

        let mut buf = [0u8; 1 + 1 + 9 + 64 + 16 + 1 + 64 + 4 + 5];
        let mut pos = 0usize;
        buf[pos] = tag;
        buf[pos + 1] = flags;
        pos += 2;
        if has_extra {
            buf[pos..pos + 4].copy_from_slice(&state.to_le_bytes());
            buf[pos + 4..pos + 8].copy_from_slice(&count.to_le_bytes());
            buf[pos + 8] = layout.map_or(255, |layout| layout.0);
            pos += 9;
        } else {
            buf[pos..pos + 2].copy_from_slice(&(count as u16).to_le_bytes());
            pos += 2;
        }
        if has_colours {
            for &colour in colours.as_flattened() {
                buf[pos..pos + 4].copy_from_slice(&colour.to_le_bytes());
                pos += 4;
            }
        }
        if has_constants {
            buf[pos..pos + 16].copy_from_slice(constants.as_flattened());
            pos += 16;
        }
        if has_images {
            let mask = images
                .iter()
                .enumerate()
                .fold(0u8, |m, (slot, img)| m | (u8::from(img.is_some()) << slot));
            buf[pos] = mask;
            pos += 1;
            for &id in images.iter().flatten() {
                buf[pos..pos + 8].copy_from_slice(&id.to_le_bytes());
                pos += 8;
            }
        }
        if has_deps {
            buf[pos..pos + 4].copy_from_slice(&dependencies.to_le_bytes());
            pos += 4;
            output.write_all(&buf[..pos])?;
            for generation in copy_dependencies {
                output.write_all(&generation.to_le_bytes())?;
            }
            if let Some((format, byte_len)) = fifo_meta {
                let mut meta = [0u8; 5];
                meta[0] = format;
                meta[1..5].copy_from_slice(&byte_len.to_le_bytes());
                output.write_all(&meta)?;
            }
        } else {
            if let Some((format, byte_len)) = fifo_meta {
                buf[pos] = format;
                buf[pos + 1..pos + 5].copy_from_slice(&byte_len.to_le_bytes());
                pos += 5;
            }
            output.write_all(&buf[..pos])?;
        }
        Ok(())
    }

    pub fn read_compact(
        input: &mut impl BufRead,
        cache: &mut DrawCache,
    ) -> io::Result<(Self, Vec<u64>)> {
        let mut deps = Vec::new();
        let meta = Self::read_compact_meta(input, cache, &mut deps)?;
        Ok((
            DrawHeader {
                state: meta.state,
                primitive: meta.primitive,
                vertex_count: meta.vertex_count,
                layout: meta.layout,
                colours: cache.colours,
                constants: cache.constants,
                images: cache.images,
            },
            deps,
        ))
    }

    pub fn read_compact_meta(
        input: &mut impl BufRead,
        cache: &mut DrawCache,
        copy_dependencies: &mut Vec<u64>,
    ) -> io::Result<CompactDrawMeta> {
        // Fast path for the most common compact draw: unchanged colours/constants/images,
        // no copy dependencies, state 0, u16 vertex count, and already buffered.
        let available = input.fill_buf()?;
        if available.len() >= 3
            && (available[0]
                & (COMPACT_HAS_EXTRA
                    | COMPACT_HAS_COLOURS
                    | COMPACT_HAS_CONSTANTS
                    | COMPACT_HAS_IMAGES
                    | COMPACT_HAS_DEPS))
                == 0
            && cache.valid
        {
            let flags = available[0];
            let primitive = *PRIMITIVES
                .get(usize::from(flags & 7))
                .ok_or_else(|| invalid("unknown primitive"))?;
            let vertex_count = usize::from(u16::from_le_bytes([available[1], available[2]]));
            input.consume(3);
            copy_dependencies.clear();
            return Ok(CompactDrawMeta {
                state: 0,
                primitive,
                vertex_count,
                layout: None,
                flags,
            });
        }
        let mut flags_buf = [0u8; 1];
        input.read_exact(&mut flags_buf)?;
        let flags = flags_buf[0];
        let primitive = *PRIMITIVES
            .get(usize::from(flags & 7))
            .ok_or_else(|| invalid("unknown primitive"))?;
        let (state, vertex_count, layout) = if flags & COMPACT_HAS_EXTRA != 0 {
            let mut extra = [0u8; 9];
            input.read_exact(&mut extra)?;
            let state =
                u32::from_le_bytes(extra[0..4].try_into().expect("fixed-width slice")) as usize;
            let count =
                u32::from_le_bytes(extra[4..8].try_into().expect("fixed-width slice")) as usize;
            let layout = (extra[8] != 255).then_some(VertexLayout(extra[8]));
            (state, count, layout)
        } else {
            let mut count = [0u8; 2];
            input.read_exact(&mut count)?;
            (0, usize::from(u16::from_le_bytes(count)), None)
        };
        if flags & COMPACT_HAS_COLOURS != 0 {
            let mut raw = [0u8; 64];
            input.read_exact(&mut raw)?;
            let chunks = raw.as_chunks::<4>().0;
            for (dst, src) in cache.colours.as_flattened_mut().iter_mut().zip(chunks) {
                *dst = i32::from_le_bytes(*src);
            }
        } else if !cache.valid {
            return Err(invalid("missing cached draw colours"));
        }
        if flags & COMPACT_HAS_CONSTANTS != 0 {
            let mut raw = [0u8; 16];
            input.read_exact(&mut raw)?;
            cache.constants.as_flattened_mut().copy_from_slice(&raw);
        } else if !cache.valid {
            return Err(invalid("missing cached draw constants"));
        }
        if flags & COMPACT_HAS_IMAGES != 0 {
            let mut mask = [0u8; 1];
            input.read_exact(&mut mask)?;
            let image_mask = mask[0];
            let mut images = [None; 8];
            for (slot, image) in images.iter_mut().enumerate() {
                if image_mask & (1 << slot) != 0 {
                    let mut bytes = [0u8; 8];
                    input.read_exact(&mut bytes)?;
                    *image = Some(u64::from_le_bytes(bytes));
                }
            }
            cache.images = images;
        } else if !cache.valid {
            return Err(invalid("missing cached draw images"));
        }
        cache.valid = true;
        copy_dependencies.clear();
        if flags & COMPACT_HAS_DEPS != 0 {
            let mut dep_buf = [0u8; 4];
            input.read_exact(&mut dep_buf)?;
            let dependency_count = u32::from_le_bytes(dep_buf);
            if u64::from(dependency_count) > MAX_RECORD / 8 {
                return Err(invalid("oversized copy dependency list"));
            }
            copy_dependencies.reserve((dependency_count as usize).min(64));
            for _ in 0..dependency_count {
                let mut bytes = [0u8; 8];
                input.read_exact(&mut bytes)?;
                copy_dependencies.push(u64::from_le_bytes(bytes));
            }
        }
        Ok(CompactDrawMeta {
            state,
            primitive,
            vertex_count,
            layout,
            flags,
        })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn write(
        &self,
        output: &mut impl Write,
        marker: &[u8],
        copy_dependencies: &[u64],
    ) -> io::Result<()> {
        let state = u32::try_from(self.state).map_err(|_| invalid("invalid draw state"))?;
        let count = u32::try_from(self.vertex_count).map_err(|_| invalid("oversized draw"))?;
        let dependencies = u32::try_from(copy_dependencies.len())
            .map_err(|_| invalid("oversized copy dependency list"))?;
        if u64::from(dependencies) > MAX_RECORD / 8 {
            return Err(invalid("oversized copy dependency list"));
        }
        let mut header = [0u8; DRAW_HEADER_BYTES + 8 * 8];
        let mut pos = 0usize;
        header[pos..pos + 4].copy_from_slice(&state.to_le_bytes());
        pos += 4;
        header[pos..pos + 4].copy_from_slice(&count.to_le_bytes());
        pos += 4;
        let images = self
            .images
            .iter()
            .enumerate()
            .fold(0u8, |mask, (slot, image)| {
                mask | (u8::from(image.is_some()) << slot)
            });
        let primitive = PRIMITIVES
            .iter()
            .position(|known| *known == self.primitive)
            .expect("every primitive has a packed code") as u8;
        header[pos] = primitive;
        header[pos + 1] = self.layout.map_or(255, |layout| layout.0);
        header[pos + 2] = images;
        pos += 3;
        header[pos..pos + 4].copy_from_slice(&dependencies.to_le_bytes());
        pos += 4;
        for &colour in self.colours.as_flattened() {
            header[pos..pos + 4].copy_from_slice(&colour.to_le_bytes());
            pos += 4;
        }
        header[pos..pos + 16].copy_from_slice(self.constants.as_flattened());
        pos += 16;
        for &image in self.images.iter().flatten() {
            header[pos..pos + 8].copy_from_slice(&image.to_le_bytes());
            pos += 8;
        }
        output.write_all(marker)?;
        output.write_all(&header[..pos])?;
        for generation in copy_dependencies {
            output.write_all(&generation.to_le_bytes())?;
        }
        Ok(())
    }

    pub fn read(input: &mut impl Read) -> io::Result<(Self, Vec<u64>)> {
        let mut header = [0; DRAW_HEADER_BYTES];
        input.read_exact(&mut header)?;
        let mut start = 0usize;
        fn take<const N: usize>(header: &[u8], start: &mut usize) -> [u8; N] {
            let end = *start + N;
            let bytes = header[*start..end].try_into().expect("fixed draw header");
            *start = end;
            bytes
        }
        let state = u32::from_le_bytes(take(&header, &mut start)) as usize;
        let vertex_count = u32::from_le_bytes(take(&header, &mut start)) as usize;
        let [primitive, layout, image_mask] = take(&header, &mut start);
        let primitive = *PRIMITIVES
            .get(usize::from(primitive))
            .ok_or_else(|| invalid("unknown primitive"))?;
        let dependency_count = u32::from_le_bytes(take(&header, &mut start));
        if u64::from(dependency_count) > MAX_RECORD / 8 {
            return Err(invalid("oversized copy dependency list"));
        }
        let colours = std::array::from_fn(|_| {
            std::array::from_fn(|_| i32::from_le_bytes(take(&header, &mut start)))
        });
        let constants = std::array::from_fn(|_| take(&header, &mut start));
        let mut images = [None; 8];
        for (slot, image) in images.iter_mut().enumerate() {
            if image_mask & (1 << slot) != 0 {
                let mut bytes = [0; 8];
                input.read_exact(&mut bytes)?;
                *image = Some(u64::from_le_bytes(bytes));
            }
        }
        // Grow as values arrive, so a corrupt count can't reserve a large buffer up front.
        let mut copy_dependencies = Vec::with_capacity((dependency_count as usize).min(64));
        for _ in 0..dependency_count {
            let mut bytes = [0; 8];
            input.read_exact(&mut bytes)?;
            copy_dependencies.push(u64::from_le_bytes(bytes));
        }
        Ok((
            DrawHeader {
                state,
                primitive,
                vertex_count,
                layout: (layout != 255).then_some(VertexLayout(layout)),
                colours,
                constants,
                images,
            },
            copy_dependencies,
        ))
    }
}

impl VertexLayout {
    pub(super) fn compact(vertices: &[Vertex]) -> Option<Self> {
        let mut normal = 0;
        let mut textures = [0; 2];
        for vertex in vertices {
            let extras = vertex.normals[1..]
                .as_flattened()
                .iter()
                .chain(vertex.textures[2..].as_flattened())
                .fold(0, |bits, value| bits | value.to_bits());
            if extras != 0 {
                return None;
            }
            let [x, y, z] = vertex.normals[0];
            normal |= x.to_bits() | y.to_bits() | z.to_bits();
            for (bits, &[s, t]) in textures.iter_mut().zip(vertex.textures[..2].iter()) {
                *bits |= s.to_bits() | t.to_bits();
            }
        }
        let texture_count = textures
            .iter()
            .rposition(|&bits| bits != 0)
            .map_or(0, |last| last as u8 + 1);
        (!vertices.is_empty()).then_some(Self((texture_count << 1) | u8::from(normal != 0)))
    }
}

const STATE_BYTES: usize = State::REGISTER_SNAPSHOT_WORDS * 4;
const STATE_CHANGE_BYTES: usize = 6;
// Leave room for the delta record's metadata even at the largest admitted count.
const MAX_STATE_CHANGES: usize = State::REGISTER_SNAPSHOT_WORDS / 2;

pub(super) fn write_state(out: &mut impl Write, state: &State) -> io::Result<()> {
    if !state.valid_state() {
        return Err(invalid("invalid packed register snapshot"));
    }
    let mut bytes = [0; STATE_BYTES];
    for (dst, word) in bytes
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(state.register_words())
    {
        *dst = word.to_le_bytes();
    }
    out.write_all(&bytes)
}

pub(super) fn read_state(input: &mut impl Read) -> io::Result<State> {
    let mut bytes = [0; STATE_BYTES];
    input.read_exact(&mut bytes)?;
    let chunks = bytes.as_chunks::<4>().0;
    let words = std::array::from_fn(|i| u32::from_le_bytes(chunks[i]));
    State::from_register_words(&words).ok_or_else(|| invalid("invalid packed register snapshot"))
}

#[derive(Default)]
pub(super) struct StateDelta {
    bytes: Vec<u8>,
    changes: Vec<(usize, u32)>,
}

impl StateDelta {
    /// Diff `state` against a flat shadow of the worker's current register snapshot,
    /// skipping banks and 64-word quarters whose version stamp has not changed. Updates
    /// `shadow`, `shadow_versions`, and `shadow_quarters` in place. Returns `Ok(Some(0))`
    /// if identical, `Ok(Some(n))` for a delta of `n` changed words, or `Ok(None)` if a
    /// full snapshot is smaller.
    pub(super) fn encode_against_shadow(
        &mut self,
        state: &State,
        shadow: &mut [u32],
        shadow_versions: &mut [u64; 7],
        shadow_quarters: &mut [[u64; 4]; 7],
    ) -> io::Result<Option<usize>> {
        let versions = state.bank_versions();
        if versions == *shadow_versions
            && state.bp_mask() == shadow[State::REGISTER_SNAPSHOT_WORDS - 1]
        {
            return Ok(Some(0));
        }
        let quarters = state.quarter_versions();
        let banks = state.register_banks();
        self.bytes.clear();
        let mut count = 0usize;
        let mut offset = 0usize;
        let mut overflowed = false;
        for b in 0..7 {
            let words = banks[b];
            let end = offset + words.len();
            if versions[b] != shadow_versions[b] {
                let dst = &mut shadow[offset..end];
                if overflowed {
                    dst.copy_from_slice(words);
                    shadow_quarters[b] = quarters[b];
                } else {
                    for q in 0..4 {
                        let q_start = q * 64;
                        if q_start >= words.len() {
                            break;
                        }
                        if quarters[b][q] == shadow_quarters[b][q] {
                            continue;
                        }
                        let q_end = (q_start + 64).min(words.len());
                        let q_words = &words[q_start..q_end];
                        let q_dst = &mut dst[q_start..q_end];
                        if overflowed {
                            q_dst.copy_from_slice(q_words);
                        } else {
                            let (w_chunks, w_tail) = q_words.as_chunks::<4>();
                            let (d_chunks, d_tail) = q_dst.as_chunks_mut::<4>();
                            let mut idx = q_start;
                            for (wc, dc) in w_chunks.iter().zip(d_chunks.iter_mut()) {
                                let diff = (wc[0] ^ dc[0])
                                    | (wc[1] ^ dc[1])
                                    | (wc[2] ^ dc[2])
                                    | (wc[3] ^ dc[3]);
                                if diff != 0 {
                                    for k in 0..4 {
                                        let word = wc[k];
                                        if word != dc[k] {
                                            dc[k] = word;
                                            if count == MAX_STATE_CHANGES {
                                                overflowed = true;
                                            } else if !overflowed {
                                                let i = ((offset + idx + k) as u16).to_le_bytes();
                                                let w = word.to_le_bytes();
                                                self.bytes.extend_from_slice(&[
                                                    i[0], i[1], w[0], w[1], w[2], w[3],
                                                ]);
                                                count += 1;
                                            }
                                        }
                                    }
                                }
                                idx += 4;
                            }
                            for (k, (&word, prev)) in
                                w_tail.iter().zip(d_tail.iter_mut()).enumerate()
                            {
                                if word != *prev {
                                    *prev = word;
                                    if count == MAX_STATE_CHANGES {
                                        overflowed = true;
                                    } else if !overflowed {
                                        let i = ((offset + idx + k) as u16).to_le_bytes();
                                        let w = word.to_le_bytes();
                                        self.bytes.extend_from_slice(&[
                                            i[0], i[1], w[0], w[1], w[2], w[3],
                                        ]);
                                        count += 1;
                                    }
                                }
                            }
                        }
                        shadow_quarters[b][q] = quarters[b][q];
                    }
                }
                shadow_versions[b] = versions[b];
            }
            offset = end;
        }
        let bp_mask = banks[7][0];
        if bp_mask != shadow[offset] {
            shadow[offset] = bp_mask;
            if count == MAX_STATE_CHANGES {
                overflowed = true;
            } else if !overflowed {
                let i = (offset as u16).to_le_bytes();
                let w = bp_mask.to_le_bytes();
                self.bytes
                    .extend_from_slice(&[i[0], i[1], w[0], w[1], w[2], w[3]]);
                count += 1;
            }
        }
        if overflowed {
            Ok(None)
        } else {
            Ok(Some(count))
        }
    }

    pub(super) fn write_binary(&self, output: &mut impl Write, words: usize) -> io::Result<()> {
        let count = u16::try_from(words).map_err(|_| invalid("oversized packed register delta"))?;
        let mut head = [0u8; 3];
        head[0] = TAG_STATE_DELTA;
        head[1..3].copy_from_slice(&count.to_le_bytes());
        output.write_all(&head)?;
        output.write_all(&self.bytes)
    }

    pub(super) fn read_into_mut(
        &mut self,
        input: &mut impl BufRead,
        state: &mut State,
        words: usize,
    ) -> io::Result<()> {
        if words > MAX_STATE_CHANGES {
            return Err(invalid("oversized packed register delta"));
        }
        let byte_len = words * STATE_CHANGE_BYTES;
        self.changes.clear();
        let available = input.fill_buf()?;
        if let Some(raw) = available.get(..byte_len) {
            self.changes
                .extend(raw.as_chunks::<6>().0.iter().map(|&[a, b, c, d, e, f]| {
                    (
                        usize::from(u16::from_le_bytes([a, b])),
                        u32::from_le_bytes([c, d, e, f]),
                    )
                }));
            input.consume(byte_len);
        } else {
            self.bytes.resize(byte_len, 0);
            input.read_exact(&mut self.bytes)?;
            self.changes
                .extend(self.bytes.as_chunks().0.iter().map(|&[a, b, c, d, e, f]| {
                    (
                        usize::from(u16::from_le_bytes([a, b])),
                        u32::from_le_bytes([c, d, e, f]),
                    )
                }));
        }
        if !state.apply_register_changes_mut(&self.changes) {
            return Err(invalid("invalid packed register delta"));
        }
        Ok(())
    }

    pub(super) fn read_binary_into_mut(
        &mut self,
        input: &mut impl BufRead,
        state: &mut State,
    ) -> io::Result<()> {
        let mut len = [0u8; 2];
        input.read_exact(&mut len)?;
        let words = usize::from(u16::from_le_bytes(len));
        self.read_into_mut(input, state, words)
    }

    #[cfg(test)]
    pub(super) fn read(
        &mut self,
        input: &mut impl Read,
        previous: &State,
        words: usize,
    ) -> io::Result<State> {
        if words > MAX_STATE_CHANGES {
            return Err(invalid("oversized packed register delta"));
        }
        self.bytes.resize(words * STATE_CHANGE_BYTES, 0);
        input.read_exact(&mut self.bytes)?;
        self.changes.clear();
        self.changes
            .extend(self.bytes.as_chunks().0.iter().map(|&[a, b, c, d, e, f]| {
                (
                    usize::from(u16::from_le_bytes([a, b])),
                    u32::from_le_bytes([c, d, e, f]),
                )
            }));
        previous
            .with_register_changes(&self.changes)
            .ok_or_else(|| invalid("invalid packed register delta"))
    }
}

pub(super) fn write_vertices(
    out: &mut impl Write,
    vertices: &[Vertex],
    layout: Option<VertexLayout>,
) -> io::Result<()> {
    match layout {
        Some(VertexLayout(0)) => write_vertex_groups::<0, 0>(out, vertices),
        Some(VertexLayout(1)) => write_vertex_groups::<1, 0>(out, vertices),
        Some(VertexLayout(2)) => write_vertex_groups::<0, 1>(out, vertices),
        Some(VertexLayout(3)) => write_vertex_groups::<1, 1>(out, vertices),
        Some(VertexLayout(4)) => write_vertex_groups::<0, 2>(out, vertices),
        Some(VertexLayout(5)) => write_vertex_groups::<1, 2>(out, vertices),
        None => write_vertex_groups::<3, 8>(out, vertices),
        Some(_) => Err(invalid("invalid packed vertex layout")),
    }
}

fn write_vertex_groups<const NORMALS: usize, const TEXTURES: usize>(
    out: &mut impl Write,
    vertices: &[Vertex],
) -> io::Result<()> {
    let normal_bytes = 12 * NORMALS;
    let texture_bytes = 8 * TEXTURES;
    let size = BYTE_FIELDS + 4 * 3 + normal_bytes + texture_bytes;
    for vertex in vertices {
        let mut bytes = [0; VERTEX_BYTES];
        bytes[0] = vertex.position_matrix;
        bytes[1..9].copy_from_slice(&vertex.texture_matrices);
        bytes[9..BYTE_FIELDS].copy_from_slice(vertex.colours.as_flattened());
        // Fixed groups let Wasm copy the lane bits without a chained iterator
        // or a branch per component. The packed format is still little-endian.
        let position = vertex.position.map(f32::to_le_bytes);
        let normals = vertex.normals.map(|axis| axis.map(f32::to_le_bytes));
        let textures = vertex
            .textures
            .map(|coordinate| coordinate.map(f32::to_le_bytes));
        let position = position.as_flattened();
        let normals = normals.as_flattened().as_flattened();
        let textures = textures.as_flattened().as_flattened();
        let (position_out, rest) = bytes[BYTE_FIELDS..size].split_at_mut(position.len());
        let (normals_out, textures_out) = rest.split_at_mut(normal_bytes);
        position_out.copy_from_slice(position);
        normals_out.copy_from_slice(&normals[..normal_bytes]);
        textures_out.copy_from_slice(&textures[..texture_bytes]);
        out.write_all(&bytes[..size])?;
    }
    Ok(())
}

pub(super) fn read_vertices(
    input: &mut impl Read,
    count: usize,
    layout: Option<VertexLayout>,
    vertices: Vec<Vertex>,
) -> io::Result<Vec<Vertex>> {
    if count > MAX_RECORD as usize / VERTEX_BYTES {
        return Err(invalid("oversized packed draw"));
    }
    match layout {
        Some(VertexLayout(0)) => read_vertex_groups::<0, 0>(input, count, vertices),
        Some(VertexLayout(1)) => read_vertex_groups::<1, 0>(input, count, vertices),
        Some(VertexLayout(2)) => read_vertex_groups::<0, 1>(input, count, vertices),
        Some(VertexLayout(3)) => read_vertex_groups::<1, 1>(input, count, vertices),
        Some(VertexLayout(4)) => read_vertex_groups::<0, 2>(input, count, vertices),
        Some(VertexLayout(5)) => read_vertex_groups::<1, 2>(input, count, vertices),
        None => read_vertex_groups::<3, 8>(input, count, vertices),
        Some(_) => Err(invalid("invalid packed vertex layout")),
    }
}

fn read_vertex_groups<const NORMALS: usize, const TEXTURES: usize>(
    input: &mut impl Read,
    count: usize,
    mut vertices: Vec<Vertex>,
) -> io::Result<Vec<Vertex>> {
    vertices.reserve(count);
    let mut bytes = [0; VERTEX_BYTES];
    let size = BYTE_FIELDS + 4 * 3 + 12 * NORMALS + 8 * TEXTURES;
    for _ in 0..count {
        input.read_exact(&mut bytes[..size])?;
        let mut words = bytes[BYTE_FIELDS..size].as_chunks::<4>().0.iter();
        let mut next = || f32::from_le_bytes(*words.next().expect("one word per vertex component"));
        let mut vertex = Vertex {
            position_matrix: bytes[0],
            texture_matrices: bytes[1..9].try_into().expect("fixed-width slice"),
            colours: [
                bytes[9..13].try_into().expect("fixed-width slice"),
                bytes[13..17].try_into().expect("fixed-width slice"),
            ],
            position: std::array::from_fn(|_| next()),
            ..Vertex::default()
        };
        for normal in &mut vertex.normals[..NORMALS] {
            *normal = std::array::from_fn(|_| next());
        }
        for texture in &mut vertex.textures[..TEXTURES] {
            *texture = std::array::from_fn(|_| next());
        }
        vertices.push(vertex);
    }
    Ok(vertices)
}

pub(super) fn write_copy(output: &mut impl Write, copy: &Copy) -> io::Result<()> {
    let mut buf = [0u8; COPY_BYTES];
    buf[0] = u8::from(copy.pending_ram);
    buf[1] = u8::from(copy.range.is_some());
    buf[2..6].copy_from_slice(&copy.control.to_le_bytes());
    buf[6..10].copy_from_slice(&copy.rect.x.to_le_bytes());
    buf[10..14].copy_from_slice(&copy.rect.y.to_le_bytes());
    buf[14..18].copy_from_slice(&copy.rect.width.to_le_bytes());
    buf[18..22].copy_from_slice(&copy.rect.height.to_le_bytes());
    buf[22..26].copy_from_slice(&copy.destination.to_le_bytes());
    buf[26..30].copy_from_slice(&copy.stride.to_le_bytes());
    if let Some(range) = copy.range {
        let bytes = u64::try_from(range.bytes).map_err(|_| invalid("oversized copy range"))?;
        buf[30..34].copy_from_slice(&range.address.to_le_bytes());
        buf[34..42].copy_from_slice(&bytes.to_le_bytes());
        buf[42..50].copy_from_slice(&range.generation.to_le_bytes());
    }
    output.write_all(&[TAG_COPY])?;
    output.write_all(&buf)
}

pub(super) fn read_copy(input: &mut impl Read, state: State) -> io::Result<Copy> {
    let mut buf = [0u8; COPY_BYTES];
    input.read_exact(&mut buf)?;
    let pending_ram = match buf[0] {
        0 => false,
        1 => true,
        _ => return Err(invalid("invalid packed copy pending flag")),
    };
    let has_range = match buf[1] {
        0 => false,
        1 => true,
        _ => return Err(invalid("invalid packed copy range flag")),
    };
    let u32_at =
        |at: usize| u32::from_le_bytes(buf[at..at + 4].try_into().expect("fixed-width slice"));
    let u64_at =
        |at: usize| u64::from_le_bytes(buf[at..at + 8].try_into().expect("fixed-width slice"));
    let range = if has_range {
        let bytes = usize::try_from(u64_at(34)).map_err(|_| invalid("oversized copy range"))?;
        Some(Range {
            address: u32_at(30),
            bytes,
            generation: u64_at(42),
        })
    } else {
        None
    };
    Ok(Copy {
        pending_ram,
        state,
        control: u32_at(2),
        rect: Rect {
            x: u32_at(6),
            y: u32_at(10),
            width: u32_at(14),
            height: u32_at(18),
        },
        destination: u32_at(22),
        stride: u32_at(26),
        range,
    })
}

pub(super) fn read_image(
    input: &mut impl Read,
    id: u64,
    size: [u32; 2],
    format: u32,
    source: Option<Range>,
    level_sizes: Vec<usize>,
    palette: Option<(u32, usize)>,
) -> io::Result<Image> {
    if !super::valid_image_layout(id, size, format, level_sizes.len()) {
        return Err(invalid("invalid packed image"));
    }
    let mut remaining = MAX_RECORD as usize;
    let mut read = |size| {
        remaining = remaining
            .checked_sub(size)
            .ok_or_else(|| invalid("oversized packed image"))?;
        let mut bytes = vec![0; size];
        input.read_exact(&mut bytes)?;
        Ok::<_, io::Error>(bytes)
    };
    let levels = level_sizes
        .into_iter()
        .map(&mut read)
        .collect::<io::Result<_>>()?;
    let palette = palette
        .map(|(format, size)| read(size).map(|bytes| Palette { format, bytes }))
        .transpose()?;
    Ok(Image {
        id,
        size,
        format,
        source,
        levels,
        palette,
        key_mip: None,
        key_unavailable: false,
        retained_mips: None,
    })
}
