//! One submission's records as `u32` words: a header (`op | operand_words << 8`) and the
//! operands. JavaScript can walk the words with a `Uint32Array`, native back ends with a
//! `match`. The word layout equals `zig/gfx/gfx.zig` on `origin/zig/port`.

use crate::{
    Aspect, DepthState, End, Entry, EntryKind, Format, Id, MAX_BLIT_ENTRIES, MAX_ENTRIES,
    MAX_PARAMS, PassDesc, Pipeline, ReadSlot, Rect, Ring, Roles, Sampler, Span, Start, Texture,
    TextureDesc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
enum Op {
    Texture = 1,
    Destroy = 2,
    Upload = 3,
    Pass = 4,
    EndPass = 5,
    Pipeline = 6,
    Bind = 7,
    Uniforms = 8,
    Geometry = 9,
    Scissor = 10,
    Viewport = 11,
    Draw = 12,
    DrawSplit = 13,
    CopyTexture = 14,
    Read = 15,
    Fill = 16,
    Blit = 17,
    Copy = 18,
    Present = 19,
}

impl Op {
    fn from_byte(byte: u8) -> Option<Self> {
        use Op::*;
        const OPS: [Op; 19] = [
            Texture,
            Destroy,
            Upload,
            Pass,
            EndPass,
            Pipeline,
            Bind,
            Uniforms,
            Geometry,
            Scissor,
            Viewport,
            Draw,
            DrawSplit,
            CopyTexture,
            Read,
            Fill,
            Blit,
            Copy,
            Present,
        ];
        OPS.get(usize::from(byte).checked_sub(1)?).copied()
    }

    /// The operand count of each record with a fixed size, or `None` when it varies.
    fn fixed_operands(self) -> Option<usize> {
        Some(match self {
            Op::Texture => 7,
            Op::Destroy => 1,
            Op::Upload => 9,
            Op::Pass => 20,
            Op::EndPass => 0,
            Op::Pipeline => 2,
            Op::Uniforms => 1,
            Op::Geometry => 6,
            Op::Scissor => 4,
            Op::Viewport => 6,
            Op::Draw => 3,
            Op::CopyTexture => 6,
            Op::Read => 10,
            Op::Fill => 14,
            Op::Copy => 4 + MAX_PARAMS,
            Op::Bind | Op::DrawSplit | Op::Blit | Op::Present => return None,
        })
    }
}

/// A list's rings in host memory, for back ends that copy at submission (the browser's
/// WebGPU) or never read them (`null`). Clearing the list empties them.
#[derive(Debug, Default)]
pub struct HostRings {
    rings: [HostRing; 4],
}

#[derive(Debug, Default)]
struct HostRing {
    chunks: Vec<Vec<u8>>,
    used: Vec<u32>,
    current: usize,
}

impl HostRings {
    pub const CHUNK_SIZE: u32 = 4 << 20;
    /// A chunk's first capacity; it doubles as the list reserves more.
    const FIRST_CHUNK: u64 = 64 << 10;

    pub fn reserve(&mut self, ring: Ring, size: u32, alignment: u32) -> Span {
        assert!(
            size <= u32::MAX - Self::CHUNK_SIZE,
            "gfx ring reservation too large"
        );
        let r = &mut self.rings[ring as usize];
        loop {
            if r.current == r.chunks.len() {
                r.chunks.push(Vec::new());
                r.used.push(0);
            }
            let offset = u64::from(r.used[r.current]).next_multiple_of(u64::from(alignment.max(1)));
            let end = offset + u64::from(size);
            let chunk = &mut r.chunks[r.current];
            // A chunk grows in place up to CHUNK_SIZE (spans name chunk and offset, so they
            // stay valid), so a list holds about the memory it used. Every list of a deferred
            // batch keeps its own rings, and a full chunk per ring per list ran to gigabytes.
            // A reservation larger than CHUNK_SIZE gets a chunk of its own.
            let limit = if offset == 0 {
                u64::from(Self::CHUNK_SIZE.max(size.next_multiple_of(4)))
            } else {
                u64::from(Self::CHUNK_SIZE)
            };
            if end > chunk.len() as u64 && end <= limit {
                let grown = end.next_power_of_two().max(Self::FIRST_CHUNK).min(limit);
                chunk.resize(grown as usize, 0);
            }
            if end <= chunk.len() as u64 {
                let offset = offset as u32;
                r.used[r.current] = offset + size;
                return Span {
                    ring,
                    chunk: r.current as u32,
                    offset,
                    len: size,
                };
            }
            r.current += 1;
        }
    }

    /// The written part of a chunk.
    pub fn written(&self, ring: Ring, chunk: u32) -> &[u8] {
        let r = &self.rings[ring as usize];
        match r.chunks.get(chunk as usize) {
            Some(bytes) => &bytes[..r.used[chunk as usize] as usize],
            None => &[],
        }
    }

    /// `size` bytes at `offset` of a chunk. A list naming memory it never reserved is a bug.
    pub fn range(&self, ring: Ring, chunk: u32, offset: u32, size: u64) -> &[u8] {
        let bytes = self.written(ring, chunk);
        let end = u64::from(offset) + size;
        assert!(
            end <= bytes.len() as u64,
            "gfx list names ring memory it did not reserve"
        );
        &bytes[offset as usize..end as usize]
    }

    pub fn span_mut(&mut self, span: Span) -> &mut [u8] {
        let chunk = &mut self.rings[span.ring as usize].chunks[span.chunk as usize];
        &mut chunk[span.offset as usize..(span.offset + span.len) as usize]
    }

    pub fn chunks(&self, ring: Ring) -> u32 {
        self.rings[ring as usize].chunks.len() as u32
    }

    pub fn reset(&mut self) {
        for r in &mut self.rings {
            r.used.fill(0);
            r.current = 0;
        }
    }
}

/// An upload's source: rows `bytes_per_row` apart in the upload ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Upload {
    pub texture: Texture,
    pub level: u32,
    pub rect: Rect,
    pub chunk: u32,
    pub offset: u32,
    pub bytes_per_row: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureRecord {
    pub id: Texture,
    pub desc: TextureDesc,
}

/// Starts a batch. Index chunk 0 means no indices; otherwise it is the chunk plus one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub vertex_chunk: u32,
    pub vertex_offset: u32,
    pub vertex_size: u32,
    pub index_chunk: u32,
    pub index_offset: u32,
    pub index_size: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Draw {
    pub first: u32,
    pub count: u32,
    pub indexed: bool,
}

/// One triangle at a time, each with every pipeline in order, so a later pipeline of a
/// triangle sees the earlier ones' results (the alpha and early depth passes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrawSplit {
    pub first: u32,
    pub count: u32,
    pub indexed: bool,
    pub passes: u32,
    pub pipelines: [Pipeline; 3],
    pub depth: [DepthState; 3],
}

/// Copies a region of a single-sample texture into a read slot, `bytes_per_row` apart from
/// `offset`. The slot's bytes are ready once the submission completes. Depth is read only
/// as a whole mip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Read {
    pub texture: Texture,
    pub mip: u32,
    pub aspect: Aspect,
    pub rect: Rect,
    pub slot: ReadSlot,
    pub offset: u32,
    pub bytes_per_row: u32,
}

/// A clear or direct EFB write drawn inside the EFB pass: the pipeline over the scissor
/// rectangle, reading `params` (colour and depth) at binding 0. It leaves its pipeline,
/// bindings and scissor set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fill {
    pub rect: Rect,
    pub pipeline: Pipeline,
    pub depth: DepthState,
    pub params: [u32; 8],
}

/// A full-target triangle in a pass of its own that clears the target to opaque black
/// first: widescreen, field and crop blits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Blit {
    pub target: Texture,
    pub target_mip: u32,
    pub pipeline: Pipeline,
    pub viewport: Option<[f32; 4]>,
    pub entry_count: u32,
    pub entries: [Entry; MAX_BLIT_ENTRIES],
    pub params_count: u32,
    pub params: [u32; MAX_PARAMS],
}

impl Blit {
    pub fn new(target: Texture, pipeline: Pipeline, entries: &[Entry], params: &[u32]) -> Self {
        assert!(entries.len() <= MAX_BLIT_ENTRIES && params.len() <= MAX_PARAMS);
        let mut blit = Self {
            target,
            target_mip: 0,
            pipeline,
            viewport: None,
            entry_count: entries.len() as u32,
            entries: [Entry::params(0); MAX_BLIT_ENTRIES],
            params_count: params.len() as u32,
            params: [0; MAX_PARAMS],
        };
        blit.entries[..entries.len()].copy_from_slice(entries);
        blit.params[..params.len()].copy_from_slice(params);
        blit
    }
}

/// An EFB copy: a blit reading the EFB colour (0) and depth (1), with parameters at 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Copy {
    pub dest: Texture,
    pub colour: Texture,
    pub depth: Texture,
    pub pipeline: Pipeline,
    pub params: [u32; MAX_PARAMS],
}

/// The picture drawn into the canvas texture (browser), its top field at 0, the sampler at
/// 1 and, for a woven picture, its bottom field at 2.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Present {
    pub target: Texture,
    pub pipeline: Pipeline,
    pub sampler: Sampler,
    pub viewport: [f32; 4],
    pub top: Texture,
    pub bottom: Texture,
    /// Final-picture shader parameters at binding 2, used with an assembled source. A
    /// nonzero fourth word asks the Metal presenter to upscale the source to the viewport
    /// with MetalFX before drawing it (the Spatial filter); other back ends ignore it.
    pub params: Option<[u32; 4]>,
}

impl Present {
    pub fn bindings(&self) -> ([Entry; 3], usize) {
        let third = if self.params.is_some() {
            debug_assert!(self.bottom.is_none());
            Entry::params(2)
        } else {
            Entry::texture(2, self.bottom, 0, 0)
        };
        (
            [
                Entry::texture(0, self.top, 0, 0),
                Entry::sampler(1, self.sampler),
                third,
            ],
            if self.params.is_some() || !self.bottom.is_none() {
                3
            } else {
                2
            },
        )
    }
}

/// A decoded record. A bind record carries its entries inline; records are transient.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Record {
    Texture(TextureRecord),
    Destroy(Texture),
    Upload(Upload),
    Pass(PassDesc),
    EndPass,
    Pipeline(Pipeline, DepthState),
    Bind {
        count: u32,
        entries: [Entry; MAX_ENTRIES],
    },
    Uniforms(u32),
    Geometry(Geometry),
    Scissor(Rect),
    Viewport([f32; 6]),
    Draw(Draw),
    DrawSplit(DrawSplit),
    CopyTexture {
        source: Texture,
        source_mip: u32,
        dest: Texture,
        dest_mip: u32,
        width: u32,
        height: u32,
    },
    Read(Read),
    Fill(Fill),
    Blit(Blit),
    Copy(Copy),
    Present(Present),
}

/// Native-only presentation attachment, consumed in the same submission (the desktop
/// overlay drawn over the picture).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Overlay {
    pub texture: Texture,
    pub pipeline: Pipeline,
}

/// One submission: the records and the host memory its spans live in. Back ends with
/// mapped rings keep spans in their own memory and may attach `backing`, which runs when
/// the list is cleared or dropped, so abandoned reservations return to the back end.
#[derive(Default)]
pub struct List {
    pub words: Vec<u32>,
    pub host: HostRings,
    pub overlay: Option<Overlay>,
    pub backing: Option<Box<dyn FnOnce() + Send>>,
}

impl std::fmt::Debug for List {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("List")
            .field("words", &self.words.len())
            .field("overlay", &self.overlay)
            .field("backing", &self.backing.is_some())
            .finish()
    }
}

impl Drop for List {
    fn drop(&mut self) {
        self.release_backing();
    }
}

impl List {
    pub fn new() -> Self {
        Self::default()
    }

    /// Empties the list and frees its spans.
    pub fn clear(&mut self) {
        self.overlay = None;
        self.release_backing();
        self.words.clear();
        self.host.reset();
    }

    fn release_backing(&mut self) {
        if let Some(release) = self.backing.take() {
            release();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    fn put(&mut self, op: Op, operands: &[u32]) {
        self.words.reserve(operands.len() + 1);
        self.words.push(op as u32 | (operands.len() as u32) << 8);
        self.words.extend_from_slice(operands);
    }

    pub fn texture(&mut self, id: Texture, desc: TextureDesc) {
        self.put(
            Op::Texture,
            &[
                id.word(),
                desc.width,
                desc.height,
                desc.levels,
                desc.samples,
                desc.format as u32,
                desc.roles.0,
            ],
        );
    }

    pub fn destroy(&mut self, id: Texture) {
        self.put(Op::Destroy, &[id.word()]);
    }

    /// Copies `span` (rows `bytes_per_row` apart, four bytes a texel) into a texture region.
    pub fn upload(&mut self, id: Texture, level: u32, rect: Rect, span: Span, bytes_per_row: u32) {
        let needed = u64::from(bytes_per_row) * u64::from(rect.height.saturating_sub(1))
            + u64::from(rect.width) * 4;
        assert!(
            span.ring == Ring::Upload
                && rect.width != 0
                && rect.height != 0
                && bytes_per_row >= rect.width * 4
                && u64::from(span.len) >= needed,
            "gfx upload does not fit its span"
        );
        self.put(
            Op::Upload,
            &[
                id.word(),
                level,
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                span.chunk,
                span.offset,
                bytes_per_row,
            ],
        );
    }

    pub fn pass(&mut self, desc: PassDesc) {
        let c = desc.clear_colour.map(f64::to_bits);
        self.put(
            Op::Pass,
            &[
                desc.colour.word(),
                desc.colour_mip,
                desc.depth.word(),
                desc.colour_start as u32,
                desc.colour_end as u32,
                desc.depth_start as u32,
                desc.depth_end as u32,
                c[0] as u32,
                (c[0] >> 32) as u32,
                c[1] as u32,
                (c[1] >> 32) as u32,
                c[2] as u32,
                (c[2] >> 32) as u32,
                c[3] as u32,
                (c[3] >> 32) as u32,
                desc.clear_depth.to_bits(),
                desc.area.x,
                desc.area.y,
                desc.area.width,
                desc.area.height,
            ],
        );
    }

    pub fn end_pass(&mut self) {
        self.put(Op::EndPass, &[]);
    }

    pub fn pipeline(&mut self, id: Pipeline, depth: DepthState) {
        self.put(Op::Pipeline, &[id.word(), depth.word()]);
    }

    pub fn bind(&mut self, entries: &[Entry]) {
        assert!(
            entries.len() <= MAX_ENTRIES,
            "gfx bind record has too many entries"
        );
        let mut words = [0; MAX_ENTRIES * 5];
        for (slot, entry) in words.as_chunks_mut::<5>().0.iter_mut().zip(entries) {
            slot.copy_from_slice(&entry_words(entry));
        }
        self.put(Op::Bind, &words[..entries.len() * 5]);
    }

    /// The dynamic offset of the bound uniform entry, from the start of its chunk.
    pub fn uniforms(&mut self, offset: u32) {
        self.put(Op::Uniforms, &[offset]);
    }

    pub fn geometry(
        &mut self,
        vertices: Span,
        vertex_size: u32,
        indices: Option<Span>,
        index_size: u32,
    ) {
        assert!(
            vertices.ring == Ring::Vertex,
            "gfx geometry vertices are not in the vertex ring"
        );
        let (index_chunk, index_offset) = match indices {
            Some(span) => {
                assert!(
                    span.ring == Ring::Index,
                    "gfx geometry indices are not in the index ring"
                );
                (span.chunk + 1, span.offset)
            }
            None => (0, 0),
        };
        self.put(
            Op::Geometry,
            &[
                vertices.chunk,
                vertices.offset,
                vertex_size,
                index_chunk,
                index_offset,
                index_size,
            ],
        );
    }

    pub fn scissor(&mut self, rect: Rect) {
        self.put(Op::Scissor, &[rect.x, rect.y, rect.width, rect.height]);
    }

    pub fn viewport(&mut self, viewport: [f32; 6]) {
        self.put(Op::Viewport, &viewport.map(f32::to_bits));
    }

    pub fn draw(&mut self, first: u32, count: u32, indexed: bool) {
        self.put(Op::Draw, &[first, count, u32::from(indexed)]);
    }

    pub fn draw_split(
        &mut self,
        first: u32,
        count: u32,
        indexed: bool,
        passes: &[(Pipeline, DepthState)],
    ) {
        assert!(
            (1..=3).contains(&passes.len())
                && count.is_multiple_of(3)
                && first.checked_add(count).is_some(),
            "gfx draw_split out of range"
        );
        let mut words = [0; 10];
        words[..4].copy_from_slice(&[first, count, u32::from(indexed), passes.len() as u32]);
        for (i, (pipeline, depth)) in passes.iter().enumerate() {
            words[4 + i * 2] = pipeline.word();
            words[5 + i * 2] = depth.word();
        }
        self.put(Op::DrawSplit, &words[..4 + passes.len() * 2]);
    }

    pub fn copy_texture(
        &mut self,
        source: Texture,
        source_mip: u32,
        dest: Texture,
        dest_mip: u32,
        width: u32,
        height: u32,
    ) {
        self.put(
            Op::CopyTexture,
            &[
                source.word(),
                source_mip,
                dest.word(),
                dest_mip,
                width,
                height,
            ],
        );
    }

    pub fn read(&mut self, read: Read) {
        let r = read.rect;
        self.put(
            Op::Read,
            &[
                read.texture.word(),
                read.mip,
                read.aspect as u32,
                r.x,
                r.y,
                r.width,
                r.height,
                read.slot.word(),
                read.offset,
                read.bytes_per_row,
            ],
        );
    }

    pub fn fill(&mut self, fill: Fill) {
        let r = fill.rect;
        let mut words = [0; 14];
        words[..6].copy_from_slice(&[
            r.x,
            r.y,
            r.width,
            r.height,
            fill.pipeline.word(),
            fill.depth.word(),
        ]);
        words[6..].copy_from_slice(&fill.params);
        self.put(Op::Fill, &words);
    }

    pub fn blit(&mut self, blit: &Blit) {
        let (entries, params) = (blit.entry_count as usize, blit.params_count as usize);
        assert!(
            entries <= MAX_BLIT_ENTRIES && params <= MAX_PARAMS,
            "gfx blit record out of range"
        );
        let v = blit.viewport.unwrap_or_default();
        let mut words = Vec::with_capacity(10 + entries * 5 + params);
        words.extend_from_slice(&[
            blit.target.word(),
            blit.target_mip,
            blit.pipeline.word(),
            u32::from(blit.viewport.is_some()),
            v[0].to_bits(),
            v[1].to_bits(),
            v[2].to_bits(),
            v[3].to_bits(),
            entries as u32,
        ]);
        for entry in &blit.entries[..entries] {
            words.extend_from_slice(&entry_words(entry));
        }
        words.push(params as u32);
        words.extend_from_slice(&blit.params[..params]);
        self.put(Op::Blit, &words);
    }

    pub fn copy(&mut self, copy: &Copy) {
        let mut words = [0; 4 + MAX_PARAMS];
        words[..4].copy_from_slice(&[
            copy.dest.word(),
            copy.colour.word(),
            copy.depth.word(),
            copy.pipeline.word(),
        ]);
        words[4..].copy_from_slice(&copy.params);
        self.put(Op::Copy, &words);
    }

    pub fn present(&mut self, present: &Present) {
        let v = present.viewport.map(f32::to_bits);
        let mut words = [0; 13];
        words[..9].copy_from_slice(&[
            present.target.word(),
            present.pipeline.word(),
            present.sampler.word(),
            v[0],
            v[1],
            v[2],
            v[3],
            present.top.word(),
            present.bottom.word(),
        ]);
        if let Some(params) = present.params {
            words[9..].copy_from_slice(&params);
            self.put(Op::Present, &words);
        } else {
            self.put(Op::Present, &words[..9]);
        }
    }

    pub fn reader(&self) -> Reader<'_> {
        Reader {
            words: &self.words,
            at: 0,
        }
    }
}

fn entry_words(entry: &Entry) -> [u32; 5] {
    [entry.binding, entry.kind as u32, entry.id, entry.a, entry.b]
}

fn entry_at(w: &[u32]) -> Entry {
    let kind = match w[1] {
        0 => EntryKind::Texture,
        1 => EntryKind::Sampler,
        2 => EntryKind::Uniform,
        3 => EntryKind::Params,
        _ => panic!("malformed gfx list"),
    };
    Entry {
        binding: w[0],
        kind,
        id: w[2],
        a: w[3],
        b: w[4],
    }
}

/// The operand count of a variable record at `w`, if consistent.
fn variable_operands_ok(op: Op, w: &[u32]) -> bool {
    let count = w.len();
    match op {
        Op::Present => count == 9 || (count == 13 && w[8] == Texture::NONE.word()),
        Op::Bind => count.is_multiple_of(5) && count / 5 <= MAX_ENTRIES,
        Op::DrawSplit => count >= 6 && (1..=3).contains(&w[3]) && count == 4 + 2 * w[3] as usize,
        Op::Blit => {
            if count < 10 || w[8] as usize > MAX_BLIT_ENTRIES {
                return false;
            }
            let params_at = 9 + 5 * w[8] as usize;
            count > params_at
                && w[params_at] as usize <= MAX_PARAMS
                && count == params_at + 1 + w[params_at] as usize
        }
        _ => false,
    }
}

/// Whether `words` is a well-formed list: known opcodes, operand counts that match each
/// record and stay inside the words. A list built with [`List`] always is; check one that
/// arrived from elsewhere before reading it.
pub fn validate(words: &[u32]) -> bool {
    let mut at = 0;
    while at < words.len() {
        let header = words[at];
        let Some(op) = Op::from_byte(header as u8) else {
            return false;
        };
        let count = (header >> 8) as usize;
        if count > words.len() - at - 1 {
            return false;
        }
        let w = &words[at + 1..at + 1 + count];
        let ok = match op.fixed_operands() {
            Some(fixed) => count == fixed,
            None => variable_operands_ok(op, w),
        };
        if !ok {
            return false;
        }
        at += 1 + count;
    }
    true
}

/// Walks a well-formed list (see [`validate`]); a malformed one stops the program rather
/// than being misread.
#[derive(Clone, Debug)]
pub struct Reader<'a> {
    pub words: &'a [u32],
    pub at: usize,
}

impl<'a> Reader<'a> {
    pub fn new(words: &'a [u32]) -> Self {
        Self { words, at: 0 }
    }
}

fn start(value: u32) -> Start {
    [Start::Load, Start::Clear, Start::Discard][value as usize]
}

fn end(value: u32) -> End {
    [End::Keep, End::Discard][value as usize]
}

fn f64_at(w: &[u32]) -> f64 {
    f64::from_bits(u64::from(w[0]) | u64::from(w[1]) << 32)
}

impl Iterator for Reader<'_> {
    type Item = Record;

    fn next(&mut self) -> Option<Record> {
        let header = *self.words.get(self.at)?;
        let count = (header >> 8) as usize;
        assert!(count < self.words.len() - self.at, "malformed gfx list");
        let w = &self.words[self.at + 1..self.at + 1 + count];
        self.at += 1 + count;
        let op = Op::from_byte(header as u8).expect("malformed gfx list");
        match op.fixed_operands() {
            Some(fixed) => assert_eq!(count, fixed, "malformed gfx list"),
            None => assert!(variable_operands_ok(op, w), "malformed gfx list"),
        }
        let texture = |at: usize| Texture(w[at]);
        let rect = |at: usize| Rect {
            x: w[at],
            y: w[at + 1],
            width: w[at + 2],
            height: w[at + 3],
        };
        Some(match op {
            Op::Texture => Record::Texture(TextureRecord {
                id: texture(0),
                desc: TextureDesc {
                    width: w[1],
                    height: w[2],
                    levels: w[3],
                    samples: w[4],
                    format: Format::from_word(w[5]).expect("malformed gfx list"),
                    roles: Roles(w[6]),
                },
            }),
            Op::Destroy => Record::Destroy(texture(0)),
            Op::Upload => Record::Upload(Upload {
                texture: texture(0),
                level: w[1],
                rect: rect(2),
                chunk: w[6],
                offset: w[7],
                bytes_per_row: w[8],
            }),
            Op::Pass => Record::Pass(PassDesc {
                colour: texture(0),
                colour_mip: w[1],
                depth: texture(2),
                colour_start: start(w[3]),
                colour_end: end(w[4]),
                depth_start: start(w[5]),
                depth_end: end(w[6]),
                clear_colour: [
                    f64_at(&w[7..9]),
                    f64_at(&w[9..11]),
                    f64_at(&w[11..13]),
                    f64_at(&w[13..15]),
                ],
                clear_depth: f32::from_bits(w[15]),
                area: rect(16),
            }),
            Op::EndPass => Record::EndPass,
            Op::Pipeline => Record::Pipeline(Pipeline(w[0]), DepthState::from_word(w[1])),
            Op::Bind => {
                let mut entries = [Entry::params(0); MAX_ENTRIES];
                for (slot, words) in entries.iter_mut().zip(w.as_chunks::<5>().0) {
                    *slot = entry_at(words);
                }
                Record::Bind {
                    count: (count / 5) as u32,
                    entries,
                }
            }
            Op::Uniforms => Record::Uniforms(w[0]),
            Op::Geometry => Record::Geometry(Geometry {
                vertex_chunk: w[0],
                vertex_offset: w[1],
                vertex_size: w[2],
                index_chunk: w[3],
                index_offset: w[4],
                index_size: w[5],
            }),
            Op::Scissor => Record::Scissor(rect(0)),
            Op::Viewport => Record::Viewport(std::array::from_fn(|i| f32::from_bits(w[i]))),
            Op::Draw => Record::Draw(Draw {
                first: w[0],
                count: w[1],
                indexed: w[2] != 0,
            }),
            Op::DrawSplit => {
                let mut split = DrawSplit {
                    first: w[0],
                    count: w[1],
                    indexed: w[2] != 0,
                    passes: w[3],
                    pipelines: [Pipeline::NONE; 3],
                    depth: [DepthState::default(); 3],
                };
                for i in 0..w[3] as usize {
                    split.pipelines[i] = Pipeline(w[4 + i * 2]);
                    split.depth[i] = DepthState::from_word(w[5 + i * 2]);
                }
                Record::DrawSplit(split)
            }
            Op::CopyTexture => Record::CopyTexture {
                source: texture(0),
                source_mip: w[1],
                dest: texture(2),
                dest_mip: w[3],
                width: w[4],
                height: w[5],
            },
            Op::Read => Record::Read(Read {
                texture: texture(0),
                mip: w[1],
                aspect: if w[2] == 0 {
                    Aspect::All
                } else {
                    Aspect::Depth
                },
                rect: rect(3),
                slot: ReadSlot(w[7]),
                offset: w[8],
                bytes_per_row: w[9],
            }),
            Op::Fill => Record::Fill(Fill {
                rect: rect(0),
                pipeline: Pipeline(w[4]),
                depth: DepthState::from_word(w[5]),
                params: std::array::from_fn(|i| w[6 + i]),
            }),
            Op::Blit => {
                let entries = w[8] as usize;
                let params_at = 9 + 5 * entries;
                let mut blit = Blit {
                    target: texture(0),
                    target_mip: w[1],
                    pipeline: Pipeline(w[2]),
                    viewport: (w[3] != 0)
                        .then(|| std::array::from_fn(|i| f32::from_bits(w[4 + i]))),
                    entry_count: entries as u32,
                    entries: [Entry::params(0); MAX_BLIT_ENTRIES],
                    params_count: w[params_at],
                    params: [0; MAX_PARAMS],
                };
                for (slot, words) in blit
                    .entries
                    .iter_mut()
                    .zip(w[9..params_at].as_chunks::<5>().0)
                {
                    *slot = entry_at(words);
                }
                let params = &w[params_at + 1..];
                blit.params[..params.len()].copy_from_slice(params);
                Record::Blit(blit)
            }
            Op::Copy => Record::Copy(Copy {
                dest: texture(0),
                colour: texture(1),
                depth: texture(2),
                pipeline: Pipeline(w[3]),
                params: std::array::from_fn(|i| w[4 + i]),
            }),
            Op::Present => Record::Present(Present {
                target: texture(0),
                pipeline: Pipeline(w[1]),
                sampler: Sampler(w[2]),
                viewport: std::array::from_fn(|i| f32::from_bits(w[3 + i])),
                top: texture(7),
                bottom: texture(8),
                params: w.get(9..).and_then(|words| words.try_into().ok()),
            }),
        })
    }
}
