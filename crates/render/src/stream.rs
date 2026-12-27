//! Versioned, sequential recording with deduplicated draw inputs.
//!
//! Field records carry either the original binary RGB payload or a binary YUYV snapshot.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, BufRead, Read, Write},
    sync::Arc,
};

use alchemii_gx::{DirectLayoutCache, DirectVertices, Primitive, State, Vertex, VertexBatch};
use serde::{Deserialize, Serialize};

use crate::{Command, Draw, Image, Palette, Present, Range, yuyv_len};

mod packed;

pub const HEADER: &[u8] = b"alchemii-render 1\n";
const MAX_RECORD: u64 = 32 * 1024 * 1024;
const IMAGE_CONTENT_ENTRIES: usize = 2048;

#[derive(Serialize, Deserialize)]
enum Record {
    Reset,
    State(State),
    Image(Arc<Image>),
    Draw {
        state: usize,
        primitive: Primitive,
        vertices: Vec<Vertex>,
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: [Option<u64>; 8],
    },
    Present(Present),
    Command(Command),
    PresentYuyv(Present),
    /// A field whose pixels only the reader's retained copy has.
    PresentRetained(Present),
    PackedState,
    /// Changes relative to the most recent register definition in the worker stream.
    PackedStateDelta {
        words: usize,
    },
    /// Host-only copy generations for the worker; the public format has no equivalent.
    LiveCopyGenerations(Vec<u64>),
    PackedDraw {
        state: usize,
        primitive: Primitive,
        vertex_count: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layout: Option<packed::VertexLayout>,
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: [Option<u64>; 8],
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        copy_dependencies: Vec<u64>,
    },
    PackedImage {
        id: u64,
        size: [u32; 2],
        format: u32,
        source: Option<Range>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retained_mips: Option<Box<[Range]>>,
        level_sizes: Vec<usize>,
        palette: Option<(u32, usize)>,
    },
    PackedImageReference {
        id: u64,
        from: u64,
        source: Option<Range>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retained_mips: Option<Box<[Range]>>,
    },
}

#[derive(Serialize)]
enum Borrowed<'a> {
    Command(&'a Command),
    Present(&'a Present),
    PresentYuyv(&'a Present),
    PresentRetained(&'a Present),
}

#[derive(Clone, PartialEq, Eq)]
struct StateKey {
    hashes: [u64; 7],
    state: State,
}

impl Hash for StateKey {
    fn hash<H: Hasher>(&self, hasher: &mut H) {
        self.hashes.hash(hasher);
        self.state.bp(0xfe).hash(hasher);
    }
}

#[derive(Default, Clone)]
struct FastU64Hasher(u64);

impl Hasher for FastU64Hasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        let x = i.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.0 = x ^ (x >> 32);
    }
}

#[derive(Default, Clone)]
struct FastU64BuildHasher;

impl std::hash::BuildHasher for FastU64BuildHasher {
    type Hasher = FastU64Hasher;

    #[inline]
    fn build_hasher(&self) -> FastU64Hasher {
        FastU64Hasher(0)
    }
}

type FastU64Map<V> = HashMap<u64, V, FastU64BuildHasher>;
type FastU64Set = HashSet<u64, FastU64BuildHasher>;

pub struct Writer<W> {
    inner: W,
    states: HashMap<StateKey, usize>,
    last_state: Option<(StateKey, usize)>,
    worker_words: Vec<u32>,
    worker_bank_versions: [u64; 7],
    worker_quarter_versions: [[u64; 4]; 7],
    worker_has_state: bool,
    draw_cache: packed::DrawCache,
    last_draw_image_ids: [Option<u64>; 8],
    has_last_draw_images: bool,
    state_delta: packed::StateDelta,
    images: FastU64Set,
    image_contents: FastU64Map<Arc<Image>>,
    image_bytes: usize,
    /// The number of the first run the reader still keeps, how many it keeps, and their size.
    first_run: u64,
    runs: u32,
    run_bytes: usize,
    packed: bool,
}

/// The size of the vertices of the runs a reader keeps before it forgets them all.
const KEPT_RUN_BYTES: usize = 32 * 1024 * 1024;

impl<W: Write> Writer<W> {
    pub fn new(mut inner: W) -> io::Result<Self> {
        inner.write_all(HEADER)?;
        Ok(Self::with_format(inner, false))
    }

    /// Internal format for the graphics worker. Bulk draw data follows its metadata as binary.
    pub fn for_worker(inner: W) -> Self {
        Self::with_format(inner, true)
    }

    fn with_format(inner: W, packed: bool) -> Self {
        Self {
            inner,
            states: HashMap::new(),
            last_state: None,
            worker_words: if packed {
                vec![0; State::REGISTER_SNAPSHOT_WORDS]
            } else {
                Vec::new()
            },
            worker_bank_versions: [0; 7],
            worker_quarter_versions: [[0; 4]; 7],
            worker_has_state: false,
            draw_cache: packed::DrawCache::default(),
            last_draw_image_ids: [None; 8],
            has_last_draw_images: false,
            state_delta: packed::StateDelta::default(),
            images: FastU64Set::default(),
            image_contents: FastU64Map::default(),
            image_bytes: 0,
            first_run: 0,
            runs: 0,
            run_bytes: 0,
            packed,
        }
    }

    pub fn push(&mut self, command: &mut Command) -> io::Result<()> {
        match command {
            Command::LiveCopyGenerations(_) if !self.packed => Ok(()),
            Command::LiveCopyGenerations(generations) => {
                self.record(&Record::LiveCopyGenerations(std::mem::take(generations)))
            }
            Command::Reset => {
                self.states.clear();
                self.last_state = None;
                self.worker_has_state = false;
                self.worker_bank_versions = [0; 7];
                self.worker_quarter_versions = [[0; 4]; 7];
                self.draw_cache.reset();
                self.has_last_draw_images = false;
                self.images.clear();
                self.image_contents.clear();
                self.image_bytes = 0;
                if self.packed {
                    self.forget_runs()?;
                }
                self.record(&Record::Command(Command::Reset))
            }
            Command::Draw(draw) => {
                let state = self.draw_resources(&draw.state, &draw.images)?;
                let vertices = &draw.vertices;
                let primitive = draw.primitive;
                let colours = draw.colours;
                let constants = draw.constants;
                if self.packed {
                    return self.write_worker_draw(draw, state, vertices, None);
                }
                let images = self.last_draw_image_ids;
                self.record(&Record::Draw {
                    state,
                    primitive,
                    vertices: vertices.clone(),
                    colours,
                    constants,
                    images,
                })
            }
            Command::Copy(copy) if self.packed => {
                self.sync_worker_state(&copy.state)?;
                packed::write_copy(&mut self.inner, copy)
            }
            Command::Present(present) => {
                if let Some(yuyv) = present.yuyv.take() {
                    let result = match recorded_yuyv_len(present) {
                        Ok(bytes) if bytes == yuyv.len() => self
                            .record(&Borrowed::PresentYuyv(present))
                            .and_then(|()| self.inner.write_all(&yuyv)),
                        _ => Err(invalid("invalid YUYV field payload")),
                    };
                    present.yuyv = Some(yuyv);
                    return result;
                }
                if present.frame.rgb.is_empty() {
                    return self.record(&Borrowed::PresentRetained(present));
                }
                let rgb = std::mem::take(&mut present.frame.rgb);
                let result = self
                    .record(&Borrowed::Present(present))
                    .and_then(|()| self.inner.write_all(&rgb));
                present.frame.rgb = rgb;
                result
            }
            command => self.record(&Borrowed::Command(command)),
        }
    }

    pub fn push_worker_draw(&mut self, draw: &Draw<VertexBatch>) -> io::Result<()> {
        self.push_worker_draw_parts(
            &draw.state,
            draw.primitive,
            &draw.vertices,
            draw.colours,
            draw.constants,
            &draw.images,
            &draw.copy_dependencies,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_worker_draw_parts(
        &mut self,
        state: &State,
        primitive: Primitive,
        vertices: &VertexBatch,
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: &[Option<Arc<Image>>; 8],
        copy_dependencies: &[u64],
    ) -> io::Result<()> {
        if !self.packed {
            return Err(invalid("worker draw on a recording stream"));
        }
        let state = self.draw_resources(state, images)?;
        match vertices {
            VertexBatch::Direct(vertices) => self.write_worker_draw_parts(
                state,
                primitive,
                &colours,
                &constants,
                copy_dependencies,
                &[],
                Some(vertices.fifo()),
            ),
            VertexBatch::Decoded(vertices) => self.write_worker_draw_parts(
                state,
                primitive,
                &colours,
                &constants,
                copy_dependencies,
                vertices,
                None,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_worker_direct_draw(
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
    ) -> io::Result<()> {
        if !self.packed {
            return Err(invalid("worker draw on a recording stream"));
        }
        let state = self.draw_resources(state, images)?;
        self.write_worker_draw_parts(
            state,
            primitive,
            &colours,
            &constants,
            copy_dependencies,
            &[],
            Some((format, count, bytes)),
        )
    }

    /// Draws that share everything but their vertices, as one record. The reader takes it
    /// apart into the draws that `push_worker_direct_draw` would have sent one by one.
    #[allow(clippy::too_many_arguments)]
    pub fn push_worker_direct_run(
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
    ) -> io::Result<()> {
        self.write_run(
            packed::TAG_FIFO_RUN,
            state,
            primitive,
            format,
            counts,
            bytes,
            colours,
            constants,
            images,
            copy_dependencies,
        )
    }

    /// Like [`Self::push_worker_direct_run`], for a run the reader keeps. Returns its number
    /// for [`Self::push_worker_kept_run`].
    #[allow(clippy::too_many_arguments)]
    pub fn push_worker_new_run(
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
    ) -> io::Result<u64> {
        // Each run also has its counts and an entry in a table.
        let size = bytes.len() + size_of_val(counts) + 64;
        if self.run_bytes + size > KEPT_RUN_BYTES {
            self.forget_runs()?;
        }
        self.write_run(
            packed::TAG_NEW_RUN,
            state,
            primitive,
            format,
            counts,
            bytes,
            colours,
            constants,
            images,
            copy_dependencies,
        )?;
        self.run_bytes += size;
        self.runs += 1;
        Ok(self.first_run + u64::from(self.runs) - 1)
    }

    /// The kept run `run`, of `vertices` vertices of `format`, with other state. Returns false
    /// if the reader no longer keeps it; then nothing is drawn.
    #[allow(clippy::too_many_arguments)]
    pub fn push_worker_kept_run(
        &mut self,
        state: &State,
        primitive: Primitive,
        format: u8,
        vertices: usize,
        run: u64,
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: &[Option<Arc<Image>>; 8],
        copy_dependencies: &[u64],
    ) -> io::Result<bool> {
        let Some(index) = run
            .checked_sub(self.first_run)
            .and_then(|index| u32::try_from(index).ok())
            .filter(|&index| index < self.runs)
        else {
            return Ok(false);
        };
        let state = self.draw_resources(state, images)?;
        packed::DrawHeader::write_compact_parts(
            &mut self.inner,
            packed::TAG_KEPT_RUN,
            state,
            primitive,
            vertices,
            None,
            &colours,
            &constants,
            &self.last_draw_image_ids,
            copy_dependencies,
            Some((format, index)),
            &mut self.draw_cache,
        )?;
        Ok(true)
    }

    fn forget_runs(&mut self) -> io::Result<()> {
        self.first_run += u64::from(self.runs);
        self.runs = 0;
        self.run_bytes = 0;
        self.inner.write_all(&[packed::TAG_FORGET_RUNS])
    }

    #[allow(clippy::too_many_arguments)]
    fn write_run(
        &mut self,
        tag: u8,
        state: &State,
        primitive: Primitive,
        format: u8,
        counts: &[u16],
        bytes: &[u8],
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: &[Option<Arc<Image>>; 8],
        copy_dependencies: &[u64],
    ) -> io::Result<()> {
        if !self.packed {
            return Err(invalid("worker draw on a recording stream"));
        }
        let draws = u16::try_from(counts.len()).map_err(|_| invalid("oversized draw run"))?;
        let length =
            u32::try_from(bytes.len()).map_err(|_| invalid("oversized direct vertex FIFO"))?;
        let state = self.draw_resources(state, images)?;
        packed::DrawHeader::write_compact_parts(
            &mut self.inner,
            tag,
            state,
            primitive,
            counts.iter().copied().map(usize::from).sum(),
            None,
            &colours,
            &constants,
            &self.last_draw_image_ids,
            copy_dependencies,
            Some((format, length)),
            &mut self.draw_cache,
        )?;
        self.inner.write_all(&draws.to_le_bytes())?;
        let mut buffer = [[0; 2]; 64];
        for counts in counts.chunks(buffer.len()) {
            for (bytes, count) in buffer.iter_mut().zip(counts) {
                *bytes = count.to_le_bytes();
            }
            self.inner
                .write_all(buffer[..counts.len()].as_flattened())?;
        }
        self.inner.write_all(bytes)
    }

    fn write_worker_draw<V>(
        &mut self,
        draw: &Draw<V>,
        state: usize,
        vertices: &[Vertex],
        direct: Option<&DirectVertices>,
    ) -> io::Result<()> {
        self.write_worker_draw_parts(
            state,
            draw.primitive,
            &draw.colours,
            &draw.constants,
            &draw.copy_dependencies,
            vertices,
            direct.map(DirectVertices::fifo),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn write_worker_draw_parts(
        &mut self,
        state: usize,
        primitive: Primitive,
        colours: &[[i32; 4]; 4],
        constants: &[[u8; 4]; 4],
        copy_dependencies: &[u64],
        vertices: &[Vertex],
        fifo: Option<(u8, usize, &[u8])>,
    ) -> io::Result<()> {
        let (tag, vertex_count, layout, fifo_meta) = if let Some((format, count, bytes)) = fifo {
            let length =
                u32::try_from(bytes.len()).map_err(|_| invalid("oversized direct vertex FIFO"))?;
            (packed::TAG_FIFO_DRAW, count, None, Some((format, length)))
        } else {
            (
                packed::TAG_DRAW_BINARY,
                vertices.len(),
                packed::VertexLayout::compact(vertices),
                None,
            )
        };
        packed::DrawHeader::write_compact_parts(
            &mut self.inner,
            tag,
            state,
            primitive,
            vertex_count,
            layout,
            colours,
            constants,
            &self.last_draw_image_ids,
            copy_dependencies,
            fifo_meta,
            &mut self.draw_cache,
        )?;
        if let Some((_, _, bytes)) = fifo {
            self.inner.write_all(bytes)
        } else {
            packed::write_vertices(&mut self.inner, vertices, layout)
        }
    }

    fn draw_resources(
        &mut self,
        state: &State,
        images: &[Option<Arc<Image>>; 8],
    ) -> io::Result<usize> {
        if (!self.packed && self.states.len() >= 2048) || self.image_bytes > 64 * 1024 * 1024 {
            self.record(&Record::Reset)?;
            self.states.clear();
            self.last_state = None;
            self.worker_has_state = false;
            self.worker_bank_versions = [0; 7];
            self.worker_quarter_versions = [[0; 4]; 7];
            self.draw_cache.reset();
            self.has_last_draw_images = false;
            self.images.clear();
            self.image_contents.clear();
            self.image_bytes = 0;
        }
        let state = self.intern_state(state)?;
        let mut changed = !self.has_last_draw_images;
        for (slot, image) in self.last_draw_image_ids.iter_mut().zip(images.iter()) {
            let id = image.as_ref().map(|image| image.id);
            if id != *slot {
                *slot = id;
                changed = true;
            }
        }
        if changed {
            for image in images.iter().flatten() {
                if self.images.insert(image.id) {
                    self.image_bytes += self.write_image(image)?;
                }
            }
            self.has_last_draw_images = true;
        }
        Ok(state)
    }

    pub fn inner_mut(&mut self) -> &mut W {
        &mut self.inner
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }

    fn record(&mut self, record: &impl Serialize) -> io::Result<()> {
        serde_json::to_writer(&mut self.inner, record)?;
        self.inner.write_all(b"\n")
    }

    fn intern_state(&mut self, state: &State) -> io::Result<usize> {
        if self.packed {
            return self.sync_worker_state(state);
        }
        if let Some((previous, id)) = &self.last_state
            && &previous.state == state
        {
            return Ok(*id);
        }
        let previous = self
            .last_state
            .as_ref()
            .map(|(key, _)| (&key.state, &key.hashes));
        let key = StateKey {
            hashes: state.register_bank_hashes(self.states.hasher(), previous),
            state: state.clone(),
        };
        let id = if let Some(&id) = self.states.get(&key) {
            id
        } else {
            let id = self.states.len();
            self.record(&Record::State(state.clone()))?;
            self.states.insert(key.clone(), id);
            id
        };
        self.last_state = Some((key, id));
        Ok(id)
    }

    /// Stream register changes to the graphics worker without holding any `Arc` clones
    /// against the live GX decoder state, hashing banks, or interning old snapshots.
    fn sync_worker_state(&mut self, state: &State) -> io::Result<usize> {
        if self.worker_has_state {
            if state.bank_versions() == self.worker_bank_versions
                && state.bp_mask() == self.worker_words[State::REGISTER_SNAPSHOT_WORDS - 1]
            {
                return Ok(0);
            }
        } else {
            self.inner.write_all(&[packed::TAG_STATE_FULL])?;
            packed::write_state(&mut self.inner, state)?;
            let mut offset = 0;
            for bank in state.register_banks() {
                let end = offset + bank.len();
                self.worker_words[offset..end].copy_from_slice(bank);
                offset = end;
            }
            self.worker_bank_versions = state.bank_versions();
            self.worker_quarter_versions = *state.quarter_versions();
            self.worker_has_state = true;
            return Ok(0);
        }
        match self.state_delta.encode_against_shadow(
            state,
            &mut self.worker_words,
            &mut self.worker_bank_versions,
            &mut self.worker_quarter_versions,
        )? {
            Some(0) => {}
            Some(words) => {
                self.state_delta.write_binary(&mut self.inner, words)?;
            }
            None => {
                self.inner.write_all(&[packed::TAG_STATE_FULL])?;
                packed::write_state(&mut self.inner, state)?;
            }
        }
        Ok(0)
    }

    fn write_image(&mut self, image: &Arc<Image>) -> io::Result<usize> {
        let level_bytes: usize = image.levels.iter().map(Vec::len).sum();
        if !self.packed {
            self.record(&Record::Image(Arc::clone(image)))?;
            return Ok(level_bytes);
        }
        let hash = image_content_sample(image);
        if let Some(previous) = self.image_contents.get(&hash)
            && previous.same_contents(image)
        {
            self.record(&Record::PackedImageReference {
                id: image.id,
                from: previous.id,
                source: image.source,
                retained_mips: image.retained_mips.clone(),
            })?;
            // The new ID shares immutable levels but keeps them alive and owns its
            // palette. Charge the full size to keep the reader's reset budget bounded.
            return Ok(level_bytes);
        }
        self.record(&Record::PackedImage {
            id: image.id,
            size: image.size,
            format: image.format,
            source: image.source,
            retained_mips: image.retained_mips.clone(),
            level_sizes: image.levels.iter().map(Vec::len).collect(),
            palette: image.palette.as_ref().map(|p| (p.format, p.bytes.len())),
        })?;
        for level in image.levels.iter() {
            self.inner.write_all(level)?;
        }
        if let Some(palette) = &image.palette {
            self.inner.write_all(&palette.bytes)?;
        }
        if self.image_contents.len() >= IMAGE_CONTENT_ENTRIES {
            self.image_contents.clear();
        }
        self.image_contents.insert(hash, Arc::clone(image));
        Ok(level_bytes)
    }
}

/// The vertex counts of a run's draws and their vertices' bytes.
type KeptRun = (Box<[u16]>, Box<[u8]>);

pub struct Reader<R> {
    inner: R,
    states: Vec<State>,
    images: FastU64Map<Arc<Image>>,
    line: Vec<u8>,
    vertices: Vec<Vertex>,
    fifo: Vec<u8>,
    run: Vec<u16>,
    /// The counts and vertices of the runs kept, by number.
    kept_runs: Vec<KeptRun>,
    /// The draws of a run that `read` has still to return.
    run_draws: VecDeque<Draw>,
    layouts: DirectLayoutCache,
    draw_cache: packed::DrawCache,
    state_delta: packed::StateDelta,
    resolved_image_ids: [Option<u64>; 8],
    resolved_draw_valid: bool,
    packed_draw: Option<Draw>,
    packed: bool,
}

impl<R: BufRead> Reader<R> {
    pub fn new(mut inner: R) -> io::Result<Self> {
        let mut header = [0; HEADER.len()];
        inner.read_exact(&mut header)?;
        if header != HEADER {
            return Err(invalid("unknown render stream format"));
        }
        Ok(Self::with_format(inner, false))
    }

    pub fn for_worker(inner: R) -> Self {
        Self::with_format(inner, true)
    }

    fn with_format(inner: R, packed: bool) -> Self {
        Self {
            inner,
            states: Vec::new(),
            images: FastU64Map::default(),
            line: Vec::new(),
            vertices: Vec::new(),
            fifo: Vec::new(),
            run: Vec::new(),
            kept_runs: Vec::new(),
            run_draws: VecDeque::new(),
            layouts: DirectLayoutCache::default(),
            draw_cache: packed::DrawCache::default(),
            state_delta: packed::StateDelta::default(),
            resolved_image_ids: [None; 8],
            resolved_draw_valid: false,
            packed_draw: None,
            packed,
        }
    }

    fn reset_draw_cache(&mut self) {
        self.states.clear();
        self.images.clear();
        self.draw_cache.reset();
        self.resolved_image_ids = [None; 8];
        self.resolved_draw_valid = false;
        if let Some(draw) = &mut self.packed_draw {
            draw.images = std::array::from_fn(|_| None);
            draw.vertices.clear();
            draw.copy_dependencies.clear();
        }
        self.packed_draw = None;
    }

    fn set_packed_state(&mut self, state: State) {
        if self.states.is_empty() {
            if let Some(draw) = &mut self.packed_draw {
                draw.state = state;
            } else {
                self.packed_draw = Some(Draw {
                    state,
                    primitive: Primitive::Triangles,
                    vertices: std::mem::take(&mut self.vertices),
                    colours: [[0; 4]; 4],
                    constants: [[0; 4]; 4],
                    images: std::array::from_fn(|_| None),
                    copy_dependencies: Vec::new(),
                });
                self.resolved_draw_valid = false;
            }
        } else {
            self.states[0] = state;
        }
    }

    #[inline(always)]
    fn first_state(&self) -> Option<&State> {
        if self.states.is_empty() {
            self.packed_draw.as_ref().map(|draw| &draw.state)
        } else {
            self.states.first()
        }
    }

    #[inline(always)]
    fn state_at(&self, index: usize) -> Option<&State> {
        if index == 0 && self.states.is_empty() {
            self.packed_draw.as_ref().map(|draw| &draw.state)
        } else {
            self.states.get(index)
        }
    }

    pub fn inner_mut(&mut self) -> &mut R {
        &mut self.inner
    }

    pub fn recycle_vertices(&mut self, mut vertices: Vec<Vertex>) {
        if vertices.capacity() > self.vertices.capacity() {
            vertices.clear();
            self.vertices = vertices;
        }
    }

    /// Read the next non-draw command, passing every preceding draw directly to `on_draw`
    /// without cloning `State`, boxing `Draw`, or re-resolving unchanged image snapshots.
    pub fn read_with_draw(
        &mut self,
        mut on_draw: impl FnMut(&Draw),
    ) -> io::Result<Option<Command>> {
        self.read_with_runs(|draw, counts| {
            if counts.is_empty() {
                on_draw(draw);
            }
            counts.is_empty()
        })
    }

    /// Like [`Self::read_with_draw`], but first offers each run of draws as one, with the
    /// vertices of them all and how many each has. If `on_draw` returns false for it, having
    /// drawn nothing, its draws follow one by one. Those come without counts, and what
    /// `on_draw` returns for them does not matter.
    pub fn read_with_runs(
        &mut self,
        mut on_draw: impl FnMut(&Draw, &[u16]) -> bool,
    ) -> io::Result<Option<Command>> {
        loop {
            while let Some(draw) = self.run_draws.pop_front() {
                on_draw(&draw, &[]);
            }
            if self.packed {
                let buf = self.inner.fill_buf()?;
                if buf.is_empty() {
                    return Ok(None);
                }
                match buf[0] {
                    packed::TAG_FIFO_DRAW => {
                        self.inner.consume(1);
                        self.visit_compact_draw(true, &mut on_draw)?;
                        continue;
                    }
                    tag @ (packed::TAG_FIFO_RUN | packed::TAG_NEW_RUN | packed::TAG_KEPT_RUN) => {
                        self.inner.consume(1);
                        self.visit_run(tag, &mut on_draw)?;
                        continue;
                    }
                    packed::TAG_FORGET_RUNS => {
                        self.inner.consume(1);
                        self.kept_runs.clear();
                        continue;
                    }
                    packed::TAG_STATE_DELTA => {
                        self.inner.consume(1);
                        let state = if self.states.is_empty() {
                            self.packed_draw.as_mut().map(|draw| &mut draw.state)
                        } else {
                            self.states.last_mut()
                        }
                        .ok_or_else(|| invalid("missing delta base"))?;
                        self.state_delta
                            .read_binary_into_mut(&mut self.inner, state)?;
                        continue;
                    }
                    packed::TAG_DRAW_BINARY => {
                        self.inner.consume(1);
                        self.visit_compact_draw(false, &mut on_draw)?;
                        continue;
                    }
                    packed::TAG_COPY => {
                        self.inner.consume(1);
                        let state = self
                            .first_state()
                            .ok_or_else(|| invalid("missing packed copy state"))?
                            .clone();
                        return Ok(Some(Command::Copy(Box::new(packed::read_copy(
                            &mut self.inner,
                            state,
                        )?))));
                    }
                    packed::TAG_STATE_FULL => {
                        self.inner.consume(1);
                        let state = packed::read_state(&mut self.inner)?;
                        self.set_packed_state(state);
                        continue;
                    }
                    _ => {}
                }
            }
            // Any fallback path through `read()` can update `self.draw_cache`
            // without touching `self.packed_draw`, so resync on the next compact draw.
            self.resolved_draw_valid = false;
            match self.read()? {
                Some(Command::Draw(draw)) => {
                    on_draw(&draw, &[]);
                    self.recycle_vertices(draw.vertices);
                }
                other => return Ok(other),
            }
        }
    }

    pub fn read(&mut self) -> io::Result<Option<Command>> {
        loop {
            if let Some(draw) = self.run_draws.pop_front() {
                return Ok(Some(Command::Draw(Box::new(draw))));
            }
            if self.packed {
                let buf = self.inner.fill_buf()?;
                if buf.is_empty() {
                    return Ok(None);
                }
                match buf[0] {
                    packed::TAG_FIFO_DRAW => {
                        self.inner.consume(1);
                        let (header, copy_dependencies) = packed::DrawHeader::read_compact(
                            &mut self.inner,
                            &mut self.draw_cache,
                        )?;
                        return self.packed_draw(header, copy_dependencies, true);
                    }
                    packed::TAG_FORGET_RUNS => {
                        self.inner.consume(1);
                        self.kept_runs.clear();
                        continue;
                    }
                    tag @ (packed::TAG_FIFO_RUN | packed::TAG_NEW_RUN | packed::TAG_KEPT_RUN) => {
                        self.inner.consume(1);
                        let mut draws = std::mem::take(&mut self.run_draws);
                        self.resolved_draw_valid = false;
                        let visited = self.visit_run(tag, &mut |draw, counts| {
                            if counts.is_empty() {
                                draws.push_back(draw.clone());
                            }
                            counts.is_empty()
                        });
                        self.resolved_draw_valid = false;
                        self.run_draws = draws;
                        visited?;
                        continue;
                    }
                    packed::TAG_STATE_DELTA => {
                        self.inner.consume(1);
                        let state = if self.states.is_empty() {
                            self.packed_draw.as_mut().map(|draw| &mut draw.state)
                        } else {
                            self.states.last_mut()
                        }
                        .ok_or_else(|| invalid("missing delta base"))?;
                        self.state_delta
                            .read_binary_into_mut(&mut self.inner, state)?;
                        continue;
                    }
                    packed::TAG_DRAW_BINARY => {
                        self.inner.consume(1);
                        let (header, copy_dependencies) = packed::DrawHeader::read_compact(
                            &mut self.inner,
                            &mut self.draw_cache,
                        )?;
                        return self.packed_draw(header, copy_dependencies, false);
                    }
                    packed::TAG_COPY => {
                        self.inner.consume(1);
                        let state = self
                            .first_state()
                            .ok_or_else(|| invalid("missing packed copy state"))?
                            .clone();
                        return Ok(Some(Command::Copy(Box::new(packed::read_copy(
                            &mut self.inner,
                            state,
                        )?))));
                    }
                    packed::TAG_STATE_FULL => {
                        self.inner.consume(1);
                        let state = packed::read_state(&mut self.inner)?;
                        self.set_packed_state(state);
                        continue;
                    }
                    _ => {}
                }
            }
            self.line.clear();
            let mut reader = (&mut self.inner).take(MAX_RECORD);
            if reader.read_until(b'\n', &mut self.line)? == 0 {
                return Ok(None);
            }
            if self.line.last() != Some(&b'\n') {
                return Err(invalid("incomplete or oversized render record"));
            }
            if self.packed {
                if self.line == packed::STATE_DELTA_MARKER {
                    let state = if self.states.is_empty() {
                        self.packed_draw.as_mut().map(|draw| &mut draw.state)
                    } else {
                        self.states.last_mut()
                    }
                    .ok_or_else(|| invalid("missing delta base"))?;
                    self.state_delta
                        .read_binary_into_mut(&mut self.inner, state)?;
                    continue;
                }
                if self.line == packed::STATE_FULL_MARKER {
                    let state = packed::read_state(&mut self.inner)?;
                    self.set_packed_state(state);
                    continue;
                }
                if self.line == packed::COPY_MARKER {
                    let state = self
                        .first_state()
                        .ok_or_else(|| invalid("missing packed copy state"))?
                        .clone();
                    return Ok(Some(Command::Copy(Box::new(packed::read_copy(
                        &mut self.inner,
                        state,
                    )?))));
                }
                let fifo = self.line == packed::FIFO_HEADER_MARKER;
                if fifo || self.line == packed::DRAW_HEADER_MARKER {
                    let (header, copy_dependencies) = packed::DrawHeader::read(&mut self.inner)?;
                    return self.packed_draw(header, copy_dependencies, fifo);
                }
            }
            match serde_json::from_slice(&self.line)? {
                Record::Reset => {
                    self.reset_draw_cache();
                }
                Record::State(state) if state.valid_state() => self.states.push(state),
                Record::PackedState if self.packed => {
                    let state = packed::read_state(&mut self.inner)?;
                    self.set_packed_state(state);
                }
                Record::PackedStateDelta { words } if self.packed => {
                    let state = if self.states.is_empty() {
                        self.packed_draw.as_mut().map(|draw| &mut draw.state)
                    } else {
                        self.states.last_mut()
                    }
                    .ok_or_else(|| invalid("missing delta base"))?;
                    self.state_delta
                        .read_into_mut(&mut self.inner, state, words)?;
                }
                Record::Image(image) if valid_image(&image) => {
                    self.images.insert(image.id, image);
                }
                Record::PackedImage {
                    id,
                    size,
                    format,
                    source,
                    level_sizes,
                    retained_mips,
                    palette,
                } if self.packed => {
                    let mut image = packed::read_image(
                        &mut self.inner,
                        id,
                        size,
                        format,
                        source,
                        level_sizes,
                        palette,
                    )?;
                    image.retained_mips = retained_mips;
                    self.images.insert(id, Arc::new(image));
                }
                Record::PackedImageReference {
                    id,
                    from,
                    source,
                    retained_mips,
                } if self.packed => {
                    if id == 0 || id == from {
                        return Err(invalid("invalid image reference"));
                    }
                    let original = self
                        .images
                        .get(&from)
                        .ok_or_else(|| invalid("missing image reference"))?;
                    let image = Image {
                        id,
                        source,
                        size: original.size,
                        format: original.format,
                        levels: Arc::clone(&original.levels),
                        palette: original.palette.as_ref().map(|palette| Palette {
                            format: palette.format,
                            bytes: palette.bytes.clone(),
                        }),
                        key_mip: None,
                        key_unavailable: false,
                        retained_mips,
                    };
                    self.images.insert(id, Arc::new(image));
                }
                Record::Draw {
                    state,
                    primitive,
                    vertices,
                    colours,
                    constants,
                    images,
                } => return self.draw(state, primitive, vertices, colours, constants, images),
                Record::PackedDraw {
                    state,
                    primitive,
                    vertex_count,
                    layout,
                    colours,
                    constants,
                    images,
                    copy_dependencies,
                } if self.packed => {
                    let header = packed::DrawHeader {
                        state,
                        primitive,
                        vertex_count,
                        layout,
                        colours,
                        constants,
                        images,
                    };
                    return self.packed_draw(header, copy_dependencies, false);
                }
                Record::LiveCopyGenerations(generations) if self.packed => {
                    return Ok(Some(Command::LiveCopyGenerations(generations)));
                }
                Record::Present(mut present) => {
                    if !valid_field(&present) {
                        return Err(invalid("invalid recorded RGB field"));
                    }
                    let frame = &mut present.frame;
                    frame.rgb.resize(frame.width * frame.height * 3, 0);
                    self.inner.read_exact(&mut frame.rgb)?;
                    return Ok(Some(Command::Present(present)));
                }
                Record::PresentRetained(present) => {
                    if !valid_field(&present) || !present.frame.rgb.is_empty() {
                        return Err(invalid("invalid recorded retained field"));
                    }
                    return Ok(Some(Command::Present(present)));
                }
                Record::PresentYuyv(mut present) => {
                    let mut yuyv = vec![0; recorded_yuyv_len(&present)?];
                    self.inner.read_exact(&mut yuyv)?;
                    present.yuyv = Some(yuyv);
                    return Ok(Some(Command::Present(present)));
                }
                Record::Command(command) => {
                    let valid = match &command {
                        Command::Reset => {
                            self.reset_draw_cache();
                            true
                        }
                        Command::Copy(copy) => {
                            copy.state.valid_state()
                                && (1..=1024).contains(&copy.rect.width)
                                && (1..=1024).contains(&copy.rect.height)
                                && copy.rect.x <= 1023
                                && copy.rect.y <= 1023
                        }
                        Command::ReleaseCopy(_) => true,
                        Command::Clear(clear) => clear.depth.is_none_or(|depth| depth <= 0xffffff),
                        Command::Write { state, .. } => state.valid_state(),
                        _ => false,
                    };
                    if valid {
                        return Ok(Some(command));
                    }
                    return Err(invalid("invalid embedded render command"));
                }
                _ => return Err(invalid("invalid render resource")),
            }
        }
    }

    fn packed_draw(
        &mut self,
        header: packed::DrawHeader,
        copy_dependencies: Vec<u64>,
        fifo: bool,
    ) -> io::Result<Option<Command>> {
        let vertices = if fifo {
            self.read_fifo_vertices(&header)?
        } else {
            packed::read_vertices(
                &mut self.inner,
                header.vertex_count,
                header.layout,
                std::mem::take(&mut self.vertices),
            )?
        };
        let mut command = self.draw(
            header.state,
            header.primitive,
            vertices,
            header.colours,
            header.constants,
            header.images,
        )?;
        if let Some(Command::Draw(draw)) = &mut command {
            draw.copy_dependencies = copy_dependencies;
        }
        Ok(command)
    }

    fn visit_compact_draw(
        &mut self,
        fifo: bool,
        on_draw: &mut impl FnMut(&Draw, &[u16]) -> bool,
    ) -> io::Result<()> {
        if self.states.is_empty() && self.packed_draw.is_some() {
            let meta = self.read_shared_draw()?;
            let draw = self.packed_draw.as_mut().expect("checked above");
            if fifo {
                let (format, length) = read_fifo_meta(&mut self.inner, meta.layout)?;
                let valid = with_bytes(&mut self.inner, &mut self.fifo, length, |bytes| {
                    self.layouts.decode_fifo(
                        &draw.state,
                        format,
                        meta.vertex_count,
                        bytes,
                        &mut draw.vertices,
                    )
                })?;
                if !valid {
                    return Err(invalid("invalid direct vertex FIFO"));
                }
            } else {
                draw.vertices.clear();
                let vertices = std::mem::take(&mut draw.vertices);
                draw.vertices = packed::read_vertices(
                    &mut self.inner,
                    meta.vertex_count,
                    meta.layout,
                    vertices,
                )?;
            }
            on_draw(draw, &[]);
            return Ok(());
        }
        let (header, copy_dependencies) =
            packed::DrawHeader::read_compact(&mut self.inner, &mut self.draw_cache)?;
        if let Some(Command::Draw(draw)) = self.packed_draw(header, copy_dependencies, fifo)? {
            on_draw(&draw, &[]);
            self.recycle_vertices(draw.vertices);
        }
        Ok(())
    }

    /// Pass a run, whose record has `tag`, to `on_draw` as [`Self::read_with_runs`] describes.
    fn visit_run(
        &mut self,
        tag: u8,
        on_draw: &mut impl FnMut(&Draw, &[u16]) -> bool,
    ) -> io::Result<()> {
        if !self.states.is_empty() || self.packed_draw.is_none() {
            return Err(invalid("draw run without a packed state"));
        }
        let meta = self.read_shared_draw()?;
        let draw = self.packed_draw.as_mut().expect("checked above");
        let (format, length) = read_fifo_meta(&mut self.inner, meta.layout)?;
        let mut visit = |counts: &[u16], bytes: &[u8]| {
            let all = run_vertices(counts);
            // As many as one draw can have are decoded at once.
            if counts.len() > 1 && all <= usize::from(u16::MAX) {
                if !self
                    .layouts
                    .decode_fifo(&draw.state, format, all, bytes, &mut draw.vertices)
                {
                    return false;
                }
                if on_draw(draw, counts) {
                    return true;
                }
            }
            alchemii_gx::split_run(counts, bytes).all(|(count, bytes)| {
                let valid =
                    self.layouts
                        .decode_fifo(&draw.state, format, count, bytes, &mut draw.vertices);
                if valid {
                    on_draw(draw, &[]);
                }
                valid
            })
        };
        let drawn = |valid: bool| {
            valid
                .then_some(())
                .ok_or_else(|| invalid("invalid direct vertex FIFO"))
        };
        if tag == packed::TAG_KEPT_RUN {
            let (counts, bytes) = self
                .kept_runs
                .get(length)
                .filter(|(counts, _)| run_vertices(counts) == meta.vertex_count)
                .ok_or_else(|| invalid("unknown kept run"))?;
            return drawn(visit(counts, bytes));
        }
        let mut draws = [0; 2];
        self.inner.read_exact(&mut draws)?;
        self.run.clear();
        for _ in 0..u16::from_le_bytes(draws) {
            let mut count = [0; 2];
            self.inner.read_exact(&mut count)?;
            self.run.push(u16::from_le_bytes(count));
        }
        let vertices = run_vertices(&self.run);
        if vertices != meta.vertex_count || vertices == 0 || !length.is_multiple_of(vertices) {
            return Err(invalid("invalid draw run"));
        }
        drawn(with_bytes(
            &mut self.inner,
            &mut self.fifo,
            length,
            |bytes| {
                if tag == packed::TAG_NEW_RUN {
                    self.kept_runs
                        .push((self.run.as_slice().into(), bytes.into()));
                }
                visit(&self.run, bytes)
            },
        )?)
    }

    /// Read a compact header into `packed_draw`: everything but the vertices.
    fn read_shared_draw(&mut self) -> io::Result<packed::CompactDrawMeta> {
        let draw = self
            .packed_draw
            .as_mut()
            .ok_or_else(|| invalid("missing draw state"))?;
        let meta = packed::DrawHeader::read_compact_meta(
            &mut self.inner,
            &mut self.draw_cache,
            &mut draw.copy_dependencies,
        )?;
        if meta.state != 0 {
            return Err(invalid("missing draw state"));
        }
        if !self.resolved_draw_valid || meta.flags & packed::COMPACT_HAS_COLOURS != 0 {
            draw.colours = self.draw_cache.colours;
        }
        if !self.resolved_draw_valid || meta.flags & packed::COMPACT_HAS_CONSTANTS != 0 {
            draw.constants = self.draw_cache.constants;
        }
        if !self.resolved_draw_valid || meta.flags & packed::COMPACT_HAS_IMAGES != 0 {
            for slot in 0..8 {
                let id = self.draw_cache.images[slot];
                if !self.resolved_draw_valid || self.resolved_image_ids[slot] != id {
                    draw.images[slot] = match id {
                        Some(id) => Some(Arc::clone(
                            self.images
                                .get(&id)
                                .ok_or_else(|| invalid("missing draw image"))?,
                        )),
                        None => None,
                    };
                    self.resolved_image_ids[slot] = id;
                }
            }
        }
        self.resolved_draw_valid = true;
        draw.primitive = meta.primitive;
        Ok(meta)
    }

    fn decode_fifo_into_vertices(&mut self, header: &packed::DrawHeader) -> io::Result<()> {
        let (format, length) = read_fifo_meta(&mut self.inner, header.layout)?;
        let state = if header.state == 0 && self.states.is_empty() {
            self.packed_draw.as_ref().map(|draw| &draw.state)
        } else {
            self.states.get(header.state)
        }
        .ok_or_else(|| invalid("missing draw state"))?;
        let valid = with_bytes(&mut self.inner, &mut self.fifo, length, |bytes| {
            self.layouts.decode_fifo(
                state,
                format,
                header.vertex_count,
                bytes,
                &mut self.vertices,
            )
        })?;
        if !valid {
            return Err(invalid("invalid direct vertex FIFO"));
        }
        Ok(())
    }

    fn read_fifo_vertices(&mut self, header: &packed::DrawHeader) -> io::Result<Vec<Vertex>> {
        self.decode_fifo_into_vertices(header)?;
        Ok(std::mem::take(&mut self.vertices))
    }

    fn draw(
        &self,
        state: usize,
        primitive: Primitive,
        vertices: Vec<Vertex>,
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: [Option<u64>; 8],
    ) -> io::Result<Option<Command>> {
        let state = self
            .state_at(state)
            .ok_or_else(|| invalid("missing draw state"))?
            .clone();
        let mut snapshots = std::array::from_fn(|_| None);
        for (slot, id) in snapshots.iter_mut().zip(images) {
            if let Some(id) = id {
                *slot = Some(Arc::clone(
                    self.images
                        .get(&id)
                        .ok_or_else(|| invalid("missing draw image"))?,
                ));
            }
        }
        Ok(Some(Command::Draw(Box::new(Draw {
            state,
            primitive,
            vertices,
            colours,
            constants,
            images: snapshots,
            copy_dependencies: Vec::new(),
        }))))
    }
}

fn image_content_sample(image: &Image) -> u64 {
    let mut hash = DefaultHasher::new();
    image.size.hash(&mut hash);
    image.format.hash(&mut hash);
    image.levels.len().hash(&mut hash);
    let mut sample = |bytes: &[u8]| {
        bytes.len().hash(&mut hash);
        // The table uses equality to confirm the complete byte sequence.
        for chunk in bytes.chunks((bytes.len() / 16).max(8)) {
            hash.write(&chunk[..chunk.len().min(8)]);
        }
    };
    for level in image.levels.iter() {
        sample(level);
    }
    if let Some((format, bytes)) = image.palette_contents() {
        sample(bytes);
        format.hash(&mut hash);
    }
    hash.finish()
}

fn run_vertices(counts: &[u16]) -> usize {
    counts.iter().copied().map(usize::from).sum()
}

/// The format and length in bytes of a direct draw's vertices.
fn read_fifo_meta(
    input: &mut impl Read,
    layout: Option<packed::VertexLayout>,
) -> io::Result<(u8, usize)> {
    let mut meta = [0; 5];
    input.read_exact(&mut meta)?;
    let [format, a, b, c, d] = meta;
    let length = u32::from_le_bytes([a, b, c, d]) as usize;
    if length > MAX_RECORD as usize || layout.is_some() {
        return Err(invalid("invalid direct vertex FIFO length or layout"));
    }
    Ok((format, length))
}

/// Read `length` bytes for `read`, copying them to `spare` only when they are not all buffered.
fn with_bytes<T>(
    input: &mut impl BufRead,
    spare: &mut Vec<u8>,
    length: usize,
    read: impl FnOnce(&[u8]) -> T,
) -> io::Result<T> {
    if let Some(bytes) = input.fill_buf()?.get(..length) {
        let result = read(bytes);
        input.consume(length);
        return Ok(result);
    }
    spare.resize(length, 0);
    input.read_exact(spare)?;
    Ok(read(spare))
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn valid_field(present: &Present) -> bool {
    let frame = &present.frame;
    (1..=2032).contains(&frame.width)
        && (1..=1023).contains(&frame.height)
        && present.yuyv.is_none()
        && (present.bands.is_empty()
            || (present.bands.len() <= frame.height
                && present.bands.iter().all(|band| {
                    band.first < 1024 && band.step < 1024 && (1..1024).contains(&band.lines)
                })
                && present
                    .bands
                    .iter()
                    .map(|band| band.lines as usize)
                    .sum::<usize>()
                    == frame.height))
}

fn recorded_yuyv_len(present: &Present) -> io::Result<usize> {
    if !valid_field(present) || !present.frame.rgb.is_empty() || present.stride > 255 * 32 {
        return Err(invalid("invalid recorded YUYV field"));
    }
    yuyv_len(
        present.frame.width,
        present.frame.height,
        present.stride as usize,
    )
    .ok_or_else(|| invalid("invalid recorded YUYV field layout"))
}

fn valid_image(image: &Image) -> bool {
    valid_image_layout(image.id, image.size, image.format, image.levels.len())
}

fn valid_image_layout(id: u64, [w, h]: [u32; 2], format: u32, levels: usize) -> bool {
    (1..=1024).contains(&w)
        && (1..=1024).contains(&h)
        && id != 0
        && (1..=w.max(h).ilog2() as usize + 1).contains(&levels)
        && matches!(format, 0..=6 | 8..=10 | 14)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Palette;

    #[test]
    fn worker_decodes_direct_fifo_across_small_reader_buffers() {
        let mut words = [0; State::REGISTER_SNAPSHOT_WORDS];
        words[0x50] = 1 << 9; // Direct position.
        words[0x70] = 1 | (4 << 1); // Three binary32 components.
        let state = State::from_register_words(&words).unwrap();
        let draw = Draw {
            state: state.clone(),
            primitive: Primitive::Points,
            vertices: Vec::<Vertex>::new(),
            colours: [[0; 4]; 4],
            constants: [[0; 4]; 4],
            images: Default::default(),
            copy_dependencies: vec![7, u64::MAX],
        };
        let mut writer = Writer::for_worker(Vec::new());
        let id = writer.intern_state(&state).unwrap();
        let bytes = [-0.0f32, 4.0, 1.25].map(f32::to_be_bytes);
        let mut buffer = std::mem::take(writer.inner_mut());
        packed::DrawHeader {
            state: id,
            primitive: draw.primitive,
            vertex_count: 1,
            layout: None,
            colours: draw.colours,
            constants: draw.constants,
            images: [None; 8],
        }
        .write(
            &mut buffer,
            packed::FIFO_HEADER_MARKER,
            &draw.copy_dependencies,
        )
        .unwrap();
        buffer.push(0);
        buffer.extend_from_slice(&12u32.to_le_bytes());
        buffer.extend_from_slice(bytes.as_flattened());
        let mut reader = Reader::for_worker(io::BufReader::with_capacity(5, buffer.as_slice()));
        let Some(Command::Draw(draw)) = reader.read().unwrap() else {
            panic!("expected direct FIFO draw");
        };
        assert_eq!(
            draw.vertices[0].position.map(f32::to_bits),
            bytes.map(u32::from_be_bytes)
        );
        assert_eq!(draw.copy_dependencies, [7, u64::MAX]);
        assert!(reader.read().unwrap().is_none());
    }

    #[test]
    fn worker_draw_runs_read_back_as_separate_draws() {
        let mut words = [0; State::REGISTER_SNAPSHOT_WORDS];
        words[0x50] = 1 << 9; // Direct position.
        words[0x70] = 1 | (4 << 1); // Three binary32 components.
        let state = State::from_register_words(&words).unwrap();
        let image = Arc::new(Image {
            id: 5,
            size: [1, 1],
            format: 6,
            source: None,
            levels: vec![vec![1, 2, 3, 4]].into(),
            palette: None,
            key_mip: Default::default(),
            key_unavailable: Default::default(),
            retained_mips: Default::default(),
        });
        let mut images: [Option<Arc<Image>>; 8] = Default::default();
        images[2] = Some(image);
        let bytes: Vec<u8> = (0..18).flat_map(|n| (n as f32).to_be_bytes()).collect();
        let counts = [1, 3, 2];
        let write = |runs: bool| {
            let mut writer = Writer::for_worker(Vec::new());
            // The second time nothing but the vertices is new.
            for dependencies in [&[7, u64::MAX][..], &[], &[]] {
                let colours = [[-3; 4]; 4];
                let constants = [[9; 4]; 4];
                if runs {
                    writer
                        .push_worker_direct_run(
                            &state,
                            Primitive::TriangleStrip,
                            0,
                            &counts,
                            &bytes,
                            colours,
                            constants,
                            &images,
                            dependencies,
                        )
                        .unwrap();
                    continue;
                }
                for (count, bytes) in alchemii_gx::split_run(&counts, &bytes) {
                    writer
                        .push_worker_direct_draw(
                            &state,
                            Primitive::TriangleStrip,
                            0,
                            count,
                            bytes,
                            colours,
                            constants,
                            &images,
                            dependencies,
                        )
                        .unwrap();
                }
            }
            std::mem::take(writer.inner_mut())
        };
        let separate = write(false);
        let run = write(true);
        assert!(run.len() < separate.len());
        let show = |draw: &Draw| serde_json::to_string(draw).unwrap();
        let visit = |stream: &[u8], capacity| {
            let mut draws = Vec::new();
            let mut reader = Reader::for_worker(io::BufReader::with_capacity(capacity, stream));
            let end = reader.read_with_draw(|draw| {
                draws.push((show(draw), draw.copy_dependencies.clone()));
            });
            assert!(end.unwrap().is_none());
            draws
        };
        let expected = visit(&separate, 4096);
        assert_eq!(expected.len(), 9);
        assert_eq!(visit(&run, 4096), expected);
        assert_eq!(visit(&run, 5), expected);

        // One by one, and changing over in the middle of a run.
        let mut reader = Reader::for_worker(run.as_slice());
        let mut draws = Vec::new();
        for _ in 0..4 {
            let Some(Command::Draw(draw)) = reader.read().unwrap() else {
                panic!("expected a draw");
            };
            draws.push((show(&draw), draw.copy_dependencies));
        }
        let end = reader.read_with_draw(|draw| {
            draws.push((show(draw), draw.copy_dependencies.clone()));
        });
        assert!(end.unwrap().is_none());
        assert_eq!(draws, expected);

        // Whole runs first, after that at the head of the stream, with the first one taken.
        let mut offered = Vec::new();
        let mut separate = Vec::new();
        let mut reader = Reader::for_worker(io::BufReader::with_capacity(5, run.as_slice()));
        let end = reader.read_with_runs(|draw, counts| {
            if counts.is_empty() {
                separate.push((show(draw), draw.copy_dependencies.clone()));
                return true;
            }
            offered.push((
                counts.to_vec(),
                draw.vertices.iter().map(|v| v.position).collect::<Vec<_>>(),
            ));
            offered.len() % 2 == 1
        });
        assert!(end.unwrap().is_none());
        let positions = (0..6)
            .map(|n| [0, 1, 2].map(|at| (3 * n + at) as f32))
            .collect();
        assert_eq!(offered, vec![(counts.to_vec(), positions); 2]);
        assert_eq!(separate, [&expected[..3], &expected[6..]].concat());

        // Counts that do not add up to the vertices in the header.
        let at = run.len() - bytes.len() - 2;
        let mut broken = run;
        broken[at] += 1;
        let mut reader = Reader::for_worker(broken.as_slice());
        assert!(reader.read_with_draw(|_| {}).is_err());
    }

    #[test]
    fn kept_worker_runs_read_back_until_they_are_forgotten() {
        let mut words = [0; State::REGISTER_SNAPSHOT_WORDS];
        words[0x50] = 1 << 9; // Direct position.
        words[0x70] = 1 | (4 << 1); // Three binary32 components.
        let state = State::from_register_words(&words).unwrap();
        words[State::REGISTER_SNAPSHOT_WORDS - 257 + 0x40] = 1; // BP register 0x40.
        let other = State::from_register_words(&words).unwrap();
        let images: [Option<Arc<Image>>; 8] = Default::default();
        let bytes = |first: usize, vertices: usize| -> Vec<u8> {
            (first..first + 3 * vertices)
                .flat_map(|n| (n as f32).to_be_bytes())
                .collect()
        };
        const COLOURS: [[i32; 4]; 4] = [[-3; 4]; 4];
        let new = |writer: &mut Writer<Vec<u8>>, state: &State, counts: &[u16], bytes: &[u8]| {
            let strip = Primitive::TriangleStrip;
            writer
                .push_worker_new_run(
                    state,
                    strip,
                    0,
                    counts,
                    bytes,
                    COLOURS,
                    [[9; 4]; 4],
                    &images,
                    &[],
                )
                .unwrap()
        };
        let again = |writer: &mut Writer<Vec<u8>>, state: &State, vertices: usize, run: u64| {
            let strip = Primitive::TriangleStrip;
            writer
                .push_worker_kept_run(
                    state,
                    strip,
                    0,
                    vertices,
                    run,
                    COLOURS,
                    [[1; 4]; 4],
                    &images,
                    &[4],
                )
                .unwrap()
        };
        let read = |reader: &mut Reader<io::BufReader<io::Cursor<Vec<u8>>>>, bytes: Vec<u8>| {
            *reader.inner_mut() = io::BufReader::with_capacity(5, io::Cursor::new(bytes));
            let mut draws = Vec::new();
            let end = reader.read_with_draw(|draw| {
                let at: Vec<f32> = draw.vertices.iter().map(|v| v.position[0]).collect();
                draws.push((draw.state.bp(0x40), draw.constants[0][0], at));
            });
            end.map(|end| {
                assert!(end.is_none());
                draws
            })
        };
        let mut reader = Reader::for_worker(io::BufReader::new(io::Cursor::new(Vec::new())));
        let mut writer = Writer::for_worker(Vec::new());
        let a = new(&mut writer, &state, &[1, 2], &bytes(0, 3));
        let b = new(&mut writer, &state, &[1], &bytes(100, 1));
        assert!(again(&mut writer, &other, 3, a));
        let draws = read(&mut reader, std::mem::take(writer.inner_mut())).unwrap();
        assert_eq!(
            draws,
            [
                (0, 9, vec![0.0]),
                (0, 9, vec![3.0, 6.0]),
                (0, 9, vec![100.0]),
                (1, 1, vec![0.0]),
                (1, 1, vec![3.0, 6.0]),
            ]
        );
        // In a later packet.
        assert!(again(&mut writer, &state, 1, b));
        assert!(!again(&mut writer, &state, 1, b + 1));
        let draws = read(&mut reader, std::mem::take(writer.inner_mut())).unwrap();
        assert_eq!(draws, [(0, 1, vec![100.0])]);

        // Runs of 8 MiB, of which the reader keeps three.
        let large = vec![0; 12 * (8 << 20) / 12];
        let counts = [1000; 1];
        let large = &large[..large.len() / 12_000 * 12_000];
        let counts = counts.repeat(large.len() / 12_000);
        let first = new(&mut writer, &state, &counts, large);
        for _ in 0..2 {
            new(&mut writer, &state, &counts, large);
        }
        assert!(again(&mut writer, &state, 3, a));
        let fourth = new(&mut writer, &state, &counts, large);
        assert!(!again(&mut writer, &state, 3, a));
        assert!(!again(&mut writer, &state, counts.len() * 1000, first));
        assert!(again(&mut writer, &state, counts.len() * 1000, fourth));
        let draws = read(&mut reader, std::mem::take(writer.inner_mut())).unwrap();
        assert_eq!(draws.len(), 2 + 5 * counts.len());
        assert_eq!(reader.kept_runs.len(), 1);

        // A run that is not there, or has another number of vertices.
        assert!(again(&mut writer, &state, 1, fourth));
        assert!(read(&mut reader, std::mem::take(writer.inner_mut())).is_err());
        writer.push(&mut Command::Reset).unwrap();
        assert!(!again(&mut writer, &state, counts.len() * 1000, fourth));
    }

    #[test]
    fn worker_image_references_count_toward_the_reset_budget() {
        // Snapshots with new ids but unchanged pixels (a texture rewritten in RAM with the
        // same data) used to cost the reader a full copy each and never reset its table.
        let image = |id: u64| {
            Arc::new(Image {
                id,
                size: [512, 512],
                format: 6,
                source: None,
                levels: vec![vec![5; 512 * 512 * 4]].into(),
                palette: None,
                key_mip: None,
                key_unavailable: false,
                retained_mips: None,
            })
        };
        let mut writer = Writer::for_worker(Vec::new());
        for id in 1..=80 {
            writer
                .push(&mut Command::Draw(Box::new(Draw {
                    state: State::from_register_words(&[0; State::REGISTER_SNAPSHOT_WORDS])
                        .unwrap(),
                    primitive: Primitive::Points,
                    vertices: vec![Vertex::default()],
                    colours: [[0; 4]; 4],
                    constants: [[0; 4]; 4],
                    images: std::array::from_fn(|slot| (slot == 0).then(|| image(id))),
                    copy_dependencies: Vec::new(),
                })))
                .unwrap();
        }
        let mut reader = Reader::for_worker(writer.inner_mut().as_slice());
        let (mut draws, mut most_images) = (0, 0);
        while let Some(command) = reader.read().unwrap() {
            if let Command::Draw(draw) = command {
                draws += 1;
                assert_eq!(draw.images[0].as_ref().unwrap().id, draws);
            }
            most_images = most_images.max(reader.images.len());
        }
        assert_eq!(draws, 80);
        assert!(most_images <= 65, "reader held {most_images} images");
    }

    #[test]
    fn worker_image_references_preserve_distinct_mip_generations() {
        let mut writer = Writer::for_worker(Vec::new());
        let levels: Arc<[Vec<u8>]> = vec![vec![42; 128], vec![42; 32]].into();
        let sources = |id: u64| {
            Box::new([
                Range {
                    address: 4096,
                    bytes: 128,
                    generation: id * 2,
                },
                Range {
                    address: 4224,
                    bytes: 32,
                    generation: id * 2 + 1,
                },
            ])
        };
        for id in 1..=2 {
            let ranges = sources(id);
            let image = Arc::new(Image {
                id,
                size: [8, 8],
                format: 5,
                source: Some(ranges[0]),
                levels: levels.clone(),
                retained_mips: Some(ranges),
                palette: None,
                key_mip: None,
                key_unavailable: false,
            });
            writer
                .push(&mut Command::Draw(Box::new(Draw {
                    state: State::from_register_words(&[0; State::REGISTER_SNAPSHOT_WORDS])
                        .unwrap(),
                    primitive: Primitive::Points,
                    vertices: vec![Vertex::default()],
                    colours: [[0; 4]; 4],
                    constants: [[0; 4]; 4],
                    images: std::array::from_fn(|slot| (slot == 0).then(|| image.clone())),
                    copy_dependencies: Vec::new(),
                })))
                .unwrap();
        }
        let mut reader = Reader::for_worker(writer.inner_mut().as_slice());
        for id in 1..=2 {
            let Some(Command::Draw(draw)) = reader.read().unwrap() else {
                panic!("expected worker draw");
            };
            let image = draw.images[0].as_ref().unwrap();
            assert_eq!(image.retained_mips.as_deref().unwrap(), &*sources(id));
        }
    }

    #[test]
    fn worker_image_references_keep_source_generations_and_confirm_pixel_bytes() {
        let make_image = |id: u64, changed: bool| {
            let mut pixels = vec![3; 512];
            if changed {
                pixels[9] = 4;
            }
            Arc::new(Image {
                id,
                size: [32, 32],
                format: 8,
                source: Some(Range {
                    address: id as u32 * 1024,
                    bytes: 512,
                    generation: id + 17,
                }),
                levels: vec![pixels].into(),
                palette: Some(Palette {
                    format: 0,
                    bytes: vec![1; 32],
                }),
                key_mip: None,
                key_unavailable: false,
                retained_mips: None,
            })
        };
        let first = make_image(1, false);
        let identical = make_image(2, false);
        let changed = make_image(3, true);
        let after_reset = make_image(4, false);
        assert_eq!(image_content_sample(&first), image_content_sample(&changed));
        let draw = |image: &Arc<Image>| {
            Command::Draw(Box::new(Draw {
                state: State::from_register_words(&[0; State::REGISTER_SNAPSHOT_WORDS]).unwrap(),
                primitive: Primitive::Points,
                vertices: vec![Vertex::default()],
                colours: [[0; 4]; 4],
                constants: [[0; 4]; 4],
                images: std::array::from_fn(|slot| (slot == 3).then(|| Arc::clone(image))),
                copy_dependencies: vec![image.source.unwrap().generation],
            }))
        };
        let mut writer = Writer::for_worker(Vec::new());
        for image in [&first, &identical, &changed] {
            writer.push(&mut draw(image)).unwrap();
        }
        writer.push(&mut Command::Reset).unwrap();
        writer.push(&mut draw(&after_reset)).unwrap();
        let bytes = writer.inner_mut().as_slice();
        let marker = b"\"PackedImageReference\":";
        assert_eq!(
            bytes.windows(marker.len()).filter(|b| *b == marker).count(),
            1
        );
        let mut reader = Reader::for_worker(bytes);
        for expected in [&first, &identical, &changed, &after_reset] {
            if expected.id == 4 {
                assert!(matches!(reader.read().unwrap(), Some(Command::Reset)));
            }
            let Some(Command::Draw(draw)) = reader.read().unwrap() else {
                panic!("expected worker draw");
            };
            let actual = draw.images[3].as_ref().unwrap();
            assert_eq!(actual.id, expected.id);
            assert_eq!(actual.source, expected.source);
            assert!(actual.same_contents(expected));
            assert_eq!(
                draw.copy_dependencies,
                [expected.source.unwrap().generation]
            );
        }
        assert!(reader.read().unwrap().is_none());
    }

    #[test]
    fn worker_vertex_layout_preserves_signed_zero_and_nan_payloads() {
        let mut sparse = Vertex::default();
        sparse.normals[0][2] = -0.0;
        sparse.textures[1][0] = f32::from_bits(0x7fc1_2345);
        let mut full = sparse;
        full.normals[2][2] = -0.0;
        full.textures[7][1] = f32::from_bits(0x7fc5_4321);
        let draw = |vertex| {
            Command::Draw(Box::new(Draw {
                state: State::from_register_words(&[0; State::REGISTER_SNAPSHOT_WORDS]).unwrap(),
                primitive: Primitive::Points,
                vertices: vec![vertex; 2],
                colours: [[0; 4]; 4],
                constants: [[0; 4]; 4],
                images: Default::default(),
                copy_dependencies: vec![12],
            }))
        };
        let mut writer = Writer::for_worker(Vec::new());
        writer.push(&mut draw(sparse)).unwrap();
        let Command::Draw(dense) = draw(full) else {
            unreachable!("the fixture creates a draw");
        };
        let state = writer.intern_state(&dense.state).unwrap();
        writer
            .record(&Record::PackedDraw {
                state,
                primitive: dense.primitive,
                vertex_count: dense.vertices.len(),
                layout: None,
                colours: dense.colours,
                constants: dense.constants,
                images: Default::default(),
                copy_dependencies: dense.copy_dependencies.clone(),
            })
            .unwrap();
        packed::write_vertices(writer.inner_mut(), &dense.vertices, None).unwrap();
        let bytes = writer.inner_mut().as_slice();
        let offset = bytes
            .iter()
            .position(|&b| b == packed::TAG_DRAW_BINARY)
            .unwrap();
        let mut cache = packed::DrawCache::default();
        let (header, dependencies) =
            packed::DrawHeader::read_compact(&mut &bytes[offset + 1..], &mut cache).unwrap();
        assert_eq!(serde_json::to_value(header.layout).unwrap(), 5);
        assert_eq!(dependencies, [12]);

        let mut reader = Reader::for_worker(bytes);
        for expected in [sparse, full] {
            let Some(Command::Draw(draw)) = reader.read().unwrap() else {
                panic!("expected worker draw");
            };
            assert_eq!(draw.vertices.len(), 2);
            assert_eq!(draw.copy_dependencies, [12]);
            for vertex in draw.vertices {
                assert_eq!(
                    vertex.normals.map(|axis| axis.map(f32::to_bits)),
                    expected.normals.map(|axis| axis.map(f32::to_bits))
                );
                assert_eq!(
                    vertex.textures.map(|st| st.map(f32::to_bits)),
                    expected.textures.map(|st| st.map(f32::to_bits))
                );
            }
        }
        assert!(reader.read().unwrap().is_none());
    }

    #[test]
    fn worker_state_deltas_follow_emitted_definitions_and_reset() {
        let first = State::from_register_words(&[0; State::REGISTER_SNAPSHOT_WORDS]).unwrap();
        let first_again = State::from_register_words(&[0; State::REGISTER_SNAPSHOT_WORDS]).unwrap();
        let second = first
            .with_register_changes(&[(0, 12), (500, 19), (State::REGISTER_SNAPSHOT_WORDS - 1, 3)])
            .unwrap();
        let third = first.with_register_changes(&[(501, 29)]).unwrap();
        let dense = State::from_register_words(&[42; State::REGISTER_SNAPSHOT_WORDS]).unwrap();
        let draw = |state: &State| {
            Command::Draw(Box::new(Draw {
                state: state.clone(),
                primitive: Primitive::Points,
                vertices: vec![Vertex::default()],
                colours: [[0; 4]; 4],
                constants: [[0; 4]; 4],
                images: Default::default(),
                copy_dependencies: Vec::new(),
            }))
        };
        let mut writer = Writer::for_worker(Vec::new());
        writer.push(&mut draw(&first)).unwrap();
        let first_batch_len = writer.inner_mut().len();
        for state in [&second, &first_again, &third, &dense] {
            writer.push(&mut draw(state)).unwrap();
        }
        writer.push(&mut Command::Reset).unwrap();
        writer.push(&mut draw(&third)).unwrap();
        let bytes = writer.inner_mut().as_slice();
        assert_eq!(bytes[0], packed::TAG_STATE_FULL);
        let (first_batch, second_batch) = bytes.split_at(first_batch_len);
        let mut reader = Reader::for_worker(first_batch);
        let Some(Command::Draw(draw)) = reader.read().unwrap() else {
            panic!("expected draw in the first worker batch");
        };
        assert_eq!(draw.state, first);
        assert!(reader.read().unwrap().is_none());
        *reader.inner_mut() = second_batch;
        for expected in [&second, &first, &third, &dense] {
            let Some(Command::Draw(draw)) = reader.read().unwrap() else {
                panic!("expected draw");
            };
            assert_eq!(&draw.state, expected);
        }
        assert!(matches!(reader.read().unwrap(), Some(Command::Reset)));
        let Some(Command::Draw(draw)) = reader.read().unwrap() else {
            panic!("expected draw after reset");
        };
        assert_eq!(draw.state, third);
        assert!(reader.read().unwrap().is_none());
    }

    #[test]
    fn worker_state_deltas_reject_invalid_bases_lengths_and_indices() {
        let state = State::from_register_words(&[0; State::REGISTER_SNAPSHOT_WORDS]).unwrap();
        let header = b"{\"PackedStateDelta\":{\"words\":1}}\n";
        let mut reader = Reader::for_worker(header.as_slice());
        assert_eq!(
            reader.read().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        let mut scratch = packed::StateDelta::default();
        assert_eq!(
            scratch
                .read(&mut [].as_slice(), &state, 1)
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
        for (bytes, words) in [([0; 12], usize::MAX), ([0; 12], 2), ([255; 12], 1)] {
            assert_eq!(
                scratch
                    .read(&mut bytes.as_slice(), &state, words)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
        let mut bytes = u16::try_from(State::REGISTER_SNAPSHOT_WORDS - 1)
            .unwrap()
            .to_le_bytes()
            .to_vec();
        bytes.extend(u32::MAX.to_le_bytes());
        assert_eq!(
            scratch
                .read(&mut bytes.as_slice(), &state, 1)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn worker_draws_round_trip_and_reuse_images() {
        let vertex = Vertex {
            position_matrix: 3,
            texture_matrices: [1, 2, 3, 4, 5, 6, 7, 8],
            position: [-0.0, f32::from_bits(0x7fc0_0001), 12.5],
            normals: [[0.125, 0.25, 0.5], [1.0, 2.0, 3.0], [4.0, 5.0, 6.0]],
            colours: [[0, 9, 4, 255], [20, 0, 17, 2]],
            textures: std::array::from_fn(|i| [i as f32, -(i as f32)]),
        };
        let image = Arc::new(Image {
            id: 1,
            size: [8, 8],
            format: 8,
            source: Some(Range {
                address: 0x100,
                bytes: 32,
                generation: 2,
            }),
            levels: vec![vec![b'\n'; 32], vec![0; 32]].into(),
            palette: Some(Palette {
                format: 1,
                bytes: vec![0xff, b'\n'],
            }),
            key_mip: None,
            key_unavailable: false,
            retained_mips: None,
        });
        let mut command = Command::Draw(Box::new(Draw {
            state: State::from_register_words(&std::array::from_fn(|i| i as u32 * 0x1023))
                .expect("valid register snapshot"),
            primitive: Primitive::Triangles,
            vertices: vec![vertex],
            colours: [[-10; 4]; 4],
            constants: [[90; 4]; 4],
            images: std::array::from_fn(|i| (i == 2).then(|| Arc::clone(&image))),
            copy_dependencies: Vec::new(),
        }));
        let mut batch = Vec::new();
        let mut writer = Writer::for_worker(&mut batch);
        writer.push(&mut command).expect("first draw");
        writer.push(&mut command).expect("second draw");
        let mut reader = Reader::for_worker(batch.as_slice());
        let mut next = || match reader.read().expect("valid record") {
            Some(Command::Draw(draw)) => draw,
            other => panic!("expected draw, got {other:?}"),
        };
        let first = next();
        let second = next();
        // Vertex's recording form compares floating-point encodings, including NaN payloads.
        let expected = serde_json::to_value(&command).expect("expected draw");
        assert_eq!(
            serde_json::to_value(Command::Draw(second)).expect("decoded draw"),
            expected,
        );
        assert_eq!(first.vertices[0].position[1].to_bits(), 0x7fc0_0001);
        assert!(reader.read().expect("end of batch").is_none());
        let mut truncated = Reader::for_worker(&batch[..batch.len() - 1]);
        assert!(truncated.read().expect("complete first draw").is_some());
        assert_eq!(
            truncated.read().expect_err("short vertex").kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn read_with_draw_matches_read_across_deltas_images_and_resets() {
        let mut first_words = [0u32; State::REGISTER_SNAPSHOT_WORDS];
        first_words[0] = 0x11;
        let mut second_words = first_words;
        second_words[12] = 0x22;
        let state_a = State::from_register_words(&first_words).unwrap();
        let state_b = State::from_register_words(&second_words).unwrap();
        let image_a = Arc::new(Image {
            id: 7,
            size: [4, 4],
            format: 4,
            source: None,
            levels: vec![vec![1; 32]].into(),
            palette: None,
            key_mip: None,
            key_unavailable: false,
            retained_mips: None,
        });
        let image_b = Arc::new(Image {
            id: 8,
            size: [4, 4],
            format: 4,
            source: None,
            levels: vec![vec![2; 32]].into(),
            palette: None,
            key_mip: None,
            key_unavailable: false,
            retained_mips: None,
        });
        let v1 = Vertex {
            position: [1.0, 2.0, 3.0],
            ..Vertex::default()
        };
        let v2 = Vertex {
            position: [4.0, 5.0, 6.0],
            ..Vertex::default()
        };
        let mut batch = Vec::new();
        let mut writer = Writer::for_worker(&mut batch);
        let images_a = std::array::from_fn(|i| (i == 0).then(|| Arc::clone(&image_a)));
        let images_b = std::array::from_fn(|i| (i == 1).then(|| Arc::clone(&image_b)));
        writer
            .push_worker_draw_parts(
                &state_a,
                Primitive::Triangles,
                &VertexBatch::Decoded(vec![v1]),
                [[1; 4]; 4],
                [[2; 4]; 4],
                &images_a,
                &[10, 20],
            )
            .unwrap();
        // Second draw: unchanged state, unchanged colours/constants/images, empty deps (fast 3-byte header).
        writer
            .push_worker_draw_parts(
                &state_a,
                Primitive::TriangleStrip,
                &VertexBatch::Decoded(vec![v2]),
                [[1; 4]; 4],
                [[2; 4]; 4],
                &images_a,
                &[],
            )
            .unwrap();
        // Third draw: delta state + changed image (emits PackedImage!) + changed colours.
        writer
            .push_worker_draw_parts(
                &state_b,
                Primitive::Quads,
                &VertexBatch::Decoded(vec![v1, v2]),
                [[3; 4]; 4],
                [[4; 4]; 4],
                &images_b,
                &[30],
            )
            .unwrap();
        // Fourth draw: immediately reuses image_b + colours/constants after PackedImage
        // (regression test: fallback `read()` for PackedImage must not desync packed_draw).
        writer
            .push_worker_draw_parts(
                &state_b,
                Primitive::Triangles,
                &VertexBatch::Decoded(vec![v2]),
                [[3; 4]; 4],
                [[4; 4]; 4],
                &images_b,
                &[],
            )
            .unwrap();
        writer.push(&mut Command::Reset).unwrap();
        writer
            .push_worker_draw_parts(
                &state_a,
                Primitive::Triangles,
                &VertexBatch::Decoded(vec![v2]),
                [[5; 4]; 4],
                [[6; 4]; 4],
                &images_a,
                &[],
            )
            .unwrap();

        let mut via_read = Vec::new();
        let mut reader = Reader::for_worker(batch.as_slice());
        while let Some(cmd) = reader.read().unwrap() {
            via_read.push(serde_json::to_value(&cmd).unwrap());
        }

        let mut via_visit = Vec::new();
        let mut reader = Reader::for_worker(batch.as_slice());
        while let Some(cmd) = reader
            .read_with_draw(|draw| {
                via_visit
                    .push(serde_json::to_value(Command::Draw(Box::new(draw.clone()))).unwrap());
            })
            .unwrap()
        {
            via_visit.push(serde_json::to_value(&cmd).unwrap());
        }
        assert_eq!(via_visit, via_read);
    }
}
