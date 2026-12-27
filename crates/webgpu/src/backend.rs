//! [`WebGpu`]: the stream writer, the object tables and `submit`.

use std::{cell::RefCell, rc::Rc};

use alchemii_gfx::{
    Aspect, Backend, Caps, Entry, EntryKind, ErrorFilter, Format, Id, Ids, Kind, Language, Limit,
    List, Pipeline, PipelineDesc, PipelineKind, ReadSlot, ReadState, Record, Ring, Roles, Sampler,
    SamplerDesc, Serial, Settled, Settlement, Shader, ShaderCode, Start, Status, Texture,
    TextureDesc, Waiter,
};

use crate::new_token;

#[link(wasm_import_module = "webgpu")]
unsafe extern "C" {
    fn run(stream_ptr: u32, stream_words: u32) -> i32;
    #[link_name = "failureText"]
    fn failure_text(text_ptr: u32, capacity: u32) -> u32;
    fn limit(id: u32) -> u32;
    #[link_name = "canvasFormat"]
    fn canvas_format() -> i32;
    #[link_name = "lastFailure"]
    fn last_failure() -> i32;
    #[link_name = "onSubmittedWorkDone"]
    fn on_submitted_work_done(token: u32) -> i32;
}

/// The operations of the stream, mirrored by `run` in JavaScript.
#[derive(Clone, Copy)]
enum Op {
    Texture = 1,
    DestroyTexture = 2,
    DropTexture = 3,
    Surface = 4,
    Sampler = 5,
    DropSampler = 6,
    Shader = 7,
    DropShader = 8,
    Pipeline = 9,
    DropPipeline = 10,
    ReadSlot = 11,
    DropReadSlot = 12,
    PushScope = 13,
    PopScope = 14,
    WorkDone = 15,
    WriteTexture = 17,
    BeginPass = 18,
    EndPass = 19,
    SetPipeline = 20,
    Bind = 21,
    SetGroup = 22,
    VertexBuffer = 23,
    IndexBuffer = 24,
    Scissor = 25,
    Viewport = 26,
    Draw = 27,
    DrawIndexed = 28,
    DrawSplit = 29,
    CopyTexture = 30,
    Read = 31,
    Submit = 32,
    MapRead = 33,
    WriteListBuffer = 34,
}

/// The ring number `write_ring` and bind entries use for the parameter buffer.
const PARAMS_RING: u32 = 3;

// WebGPU's texture usage bits.
const USAGE_COPY_SRC: u32 = 1;
const USAGE_COPY_DST: u32 = 2;
const USAGE_TEXTURE_BINDING: u32 = 4;
const USAGE_RENDER_ATTACHMENT: u32 = 0x10;

// The ids `limit` takes.
const LIMIT_MAX_TEXTURE_DIMENSION_2D: u32 = 0;
const LIMIT_MIN_UNIFORM_BUFFER_OFFSET_ALIGNMENT: u32 = 1;

fn address<T>(pointer: *const T) -> u32 {
    pointer as usize as u32
}

fn stream_size(n: usize) -> u32 {
    u32::try_from(n).expect("WebGPU stream size exceeds u32")
}

fn params_bytes(count: usize) -> u32 {
    stream_size(count)
        .checked_mul(4)
        .expect("WebGPU parameters too large")
}

fn usage(roles: Roles) -> u32 {
    let mut bits = 0;
    for (role, bit) in [
        (Roles::TARGET, USAGE_RENDER_ATTACHMENT),
        (Roles::SAMPLED, USAGE_TEXTURE_BINDING),
        (Roles::COPY_SOURCE, USAGE_COPY_SRC),
        (Roles::COPY_DEST, USAGE_COPY_DST),
    ] {
        if roles.contains(role) {
            bits |= bit;
        }
    }
    bits
}

fn status_of(status: i32) -> Status {
    match status {
        0 => Status::Ok,
        1 => Status::Validation,
        2 => Status::OutOfMemory,
        3 => Status::Internal,
        _ => Status::Failed,
    }
}

fn settlement(status: i32, value: u32, message: String) -> Settlement {
    Settlement {
        status: status_of(status),
        value,
        message,
    }
}

fn slot_for<T: Default>(table: &mut Vec<T>, index: u32) -> &mut T {
    let index = index as usize;
    if table.len() <= index {
        table.resize_with(index + 1, T::default);
    }
    &mut table[index]
}

/// Pipelines with the same layout key share a bind group layout, so a group made for one
/// stays valid for the other.
#[derive(Clone, Copy, Default)]
struct PipelineEntry {
    layout: u32,
    ready: bool,
}

/// What a map callback shares with its slot. A slot destroyed while its map is pending
/// leaves the bytes to the callback, which keeps them alive until JavaScript has written.
struct Read {
    state: ReadState,
    bytes: Vec<u8>,
    mapping: bool,
    orphaned: bool,
    waiter: Option<Waiter>,
    serial: Serial,
}

impl Default for Read {
    fn default() -> Self {
        Self {
            state: ReadState::Idle,
            bytes: Vec::new(),
            mapping: false,
            orphaned: false,
            waiter: None,
            serial: 0,
        }
    }
}

#[derive(Default)]
struct Slot {
    size: u32,
    read: Option<Rc<RefCell<Read>>>,
}

enum Release {
    Texture(Texture),
    /// A render target kept for reuse instead of destroyed.
    Spare(Texture),
    Sampler(Sampler),
    Pipeline(Pipeline),
}

/// Render targets released and kept for reuse, as the wgpu worker's pool did: creating and
/// destroying about ten textures a field made Chrome show fields late. Only single-sample
/// RGBA8 targets that need not start zeroed qualify, because a reused one keeps its old
/// contents; the renderer draws every such target whole before reading it. Spares expire 24
/// deferred releases (about a field each) after they were let go.
#[derive(Default)]
struct Spares {
    entries: std::collections::VecDeque<(u64, TextureDesc, Texture)>,
    texels: u64,
    epoch: u64,
}

const SPARE_TEXELS: u64 = 4 << 20;
const SPARE_TEXTURES: usize = 288;
const SPARE_LARGEST: u64 = 512 << 10;
const SPARE_EPOCHS: u64 = 24;

fn texels(desc: &TextureDesc) -> u64 {
    (0..desc.levels)
        .map(|level| {
            u64::from((desc.width >> level).max(1)) * u64::from((desc.height >> level).max(1))
        })
        .sum()
}

fn spare_kind(desc: &TextureDesc) -> bool {
    desc.roles.contains(Roles::TARGET)
        && !desc.roles.contains(Roles::ZEROED)
        && desc.samples == 1
        && desc.format == Format::Rgba8
        && texels(desc) <= SPARE_LARGEST
}

/// The binding state kept between draws: the bind entries, the pipeline whose layout the
/// current group was made against, and whether a group is current.
struct DrawState {
    pipeline: Pipeline,
    entries: [Entry; alchemii_gfx::MAX_ENTRIES],
    entry_count: u32,
    uniform_offset: u32,
    has_group: bool,
    has_uniform: bool,
}

impl Default for DrawState {
    fn default() -> Self {
        Self {
            pipeline: Pipeline::NONE,
            entries: [Entry::params(0); alchemii_gfx::MAX_ENTRIES],
            entry_count: 0,
            uniform_offset: 0,
            has_group: false,
            has_uniform: false,
        }
    }
}

#[derive(Default)]
struct State {
    stream: Vec<u32>,
    /// Where the open record's header is, while its operands are appended.
    open_at: Option<usize>,
    texture_ids: Ids<Texture>,
    /// Whether each texture id names a texture JavaScript holds.
    textures: Vec<bool>,
    /// The description of each texture made from one, for the spare pool.
    texture_descs: Vec<Option<TextureDesc>>,
    spares: Spares,
    sampler_ids: Ids<Sampler>,
    shader_ids: Ids<Shader>,
    pipeline_ids: Ids<Pipeline>,
    pipelines: Vec<PipelineEntry>,
    slot_ids: Ids<ReadSlot>,
    slots: Vec<Slot>,
    releases: Vec<Release>,
    list_buffer_host: Vec<u8>,
    reads: Vec<ReadSlot>,
    max_texture_size: Option<u32>,
    uniform_alignment: Option<u32>,
    submitted: Serial,
    done: Serial,
    /// At most one queue completion is tracked for submissions without reads. A later
    /// submission updates the target for the next wait; it cannot extend the one queued.
    completion_target: Serial,
    watching: Option<Serial>,
}

impl State {
    fn begin(&mut self, op: Op) {
        assert!(
            self.open_at.is_none(),
            "gfx webgpu: stream record left open"
        );
        self.open_at = Some(self.stream.len());
        self.stream.push(op as u32);
    }

    fn word(&mut self, value: u32) {
        self.stream.push(value);
    }

    fn words(&mut self, values: &[u32]) {
        self.stream.extend_from_slice(values);
    }

    fn float(&mut self, value: f32) {
        self.word(value.to_bits());
    }

    fn double(&mut self, value: f64) {
        let bits = value.to_bits();
        self.words(&[bits as u32, (bits >> 32) as u32]);
    }

    /// A byte count, then the bytes, padded to whole words.
    fn text(&mut self, bytes: &[u8]) {
        self.word(stream_size(bytes.len()));
        for chunk in bytes.chunks(4) {
            let mut word = [0; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            self.word(u32::from_le_bytes(word));
        }
    }

    fn end(&mut self) {
        let at = self
            .open_at
            .take()
            .expect("gfx webgpu: no stream record open");
        let count = self.stream.len() - at - 1;
        assert!(count <= 0xff_ffff, "gfx webgpu: stream record too long");
        self.stream[at] |= (count as u32) << 8;
    }

    fn record(&mut self, op: Op, operands: &[u32]) {
        self.begin(op);
        self.words(operands);
        self.end();
    }

    fn check_texture(&self, id: Texture) {
        assert!(
            self.texture_ids.valid(id)
                && self
                    .textures
                    .get(id.index() as usize)
                    .copied()
                    .unwrap_or(false),
            "gfx: stale or unknown texture id"
        );
    }

    fn check_sampler(&self, id: Sampler) {
        assert!(
            self.sampler_ids.valid(id),
            "gfx: stale or unknown sampler id"
        );
    }

    fn pipeline_of(&self, id: Pipeline) -> PipelineEntry {
        assert!(
            self.pipeline_ids.valid(id),
            "gfx: stale or unknown pipeline id"
        );
        let entry = self.pipelines[id.index() as usize];
        assert!(entry.ready, "gfx: pipeline used before compilation settled");
        entry
    }

    fn slot(&self, id: ReadSlot) -> &Slot {
        assert!(self.slot_ids.valid(id), "gfx: stale or unknown read slot");
        &self.slots[id.index() as usize]
    }

    fn read(&self, id: ReadSlot) -> Rc<RefCell<Read>> {
        Rc::clone(self.slot(id).read.as_ref().expect("read slot state"))
    }

    fn texture_record(&mut self, id: Texture, desc: &TextureDesc) {
        *slot_for(&mut self.textures, id.index()) = true;
        *slot_for(&mut self.texture_descs, id.index()) = Some(*desc);
        self.record(
            Op::Texture,
            &[
                id.index(),
                desc.width,
                desc.height,
                desc.levels,
                desc.samples,
                desc.format as u32,
                usage(desc.roles),
            ],
        );
    }

    fn drop_texture(&mut self, id: Texture) {
        self.record(Op::DropTexture, &[id.index()]);
        self.textures[id.index() as usize] = false;
        if let Some(desc) = self.texture_descs.get_mut(id.index() as usize) {
            *desc = None;
        }
        self.texture_ids.release(id);
    }

    fn evict_spare(&mut self) {
        let (_, desc, id) = self.spares.entries.pop_front().expect("a spare texture");
        self.spares.texels -= texels(&desc);
        self.record(Op::DestroyTexture, &[id.index()]);
        self.drop_texture(id);
    }

    fn uniform_alignment(&mut self) -> u32 {
        *self.uniform_alignment.get_or_insert_with(|| {
            // SAFETY: an import taking and returning plain integers.
            let value = unsafe { limit(LIMIT_MIN_UNIFORM_BUFFER_OFFSET_ALIGNMENT) };
            assert!(
                value.is_power_of_two(),
                "gfx: invalid WebGPU uniform alignment"
            );
            value
        })
    }

    fn max_texture_size(&mut self) -> u32 {
        *self.max_texture_size.get_or_insert_with(|| {
            // SAFETY: an import taking and returning plain integers.
            let value = unsafe { limit(LIMIT_MAX_TEXTURE_DIMENSION_2D) };
            assert!(
                value != 0,
                "gfx: could not query WebGPU's maximum texture size"
            );
            value
        })
    }

    fn complete(&mut self, serial: Serial) {
        self.done = self.done.max(serial);
    }

    /// Writes everything the list reads from buffers with one queue write: first the
    /// parameter words of its fills, blits and copies, in record order at the uniform
    /// alignment, then each used vertex, index and uniform chunk at the next aligned base.
    /// The record names where each chunk landed, so the stream keeps naming chunks.
    fn write_list_buffer(&mut self, list: &List) {
        let alignment = self.uniform_alignment() as usize;
        let mut host = std::mem::take(&mut self.list_buffer_host);
        host.clear();
        for record in list.reader() {
            let words: &[u32] = match &record {
                Record::Fill(f) => &f.params,
                Record::Copy(c) => &c.params,
                Record::Blit(b) => &b.params[..b.params_count as usize],
                Record::Present(p) if p.params.is_some() => p.params.as_slice().as_flattened(),
                _ => continue,
            };
            host.resize(host.len().next_multiple_of(alignment), 0);
            for word in words {
                host.extend_from_slice(&word.to_le_bytes());
            }
        }
        let mut places: Vec<u32> = Vec::new();
        if !host.is_empty() {
            places.extend_from_slice(&[PARAMS_RING, 0, 0]);
        }
        for ring in [Ring::Vertex, Ring::Index, Ring::Uniform] {
            for chunk in 0..list.host.chunks(ring) {
                let bytes = list.host.written(ring, chunk);
                if bytes.is_empty() {
                    continue;
                }
                host.resize(host.len().next_multiple_of(alignment), 0);
                places.extend_from_slice(&[ring as u32, chunk, stream_size(host.len())]);
                host.extend_from_slice(bytes);
            }
        }
        if !host.is_empty() {
            host.resize(host.len().next_multiple_of(4), 0);
            self.begin(Op::WriteListBuffer);
            self.words(&[
                address(host.as_ptr()),
                stream_size(host.len()),
                stream_size(places.len() / 3),
            ]);
            self.words(&places);
            self.end();
        }
        // The stream names these bytes until it runs; they stay put until the next list.
        self.list_buffer_host = host;
    }

    fn check_chunk(list: &List, ring: Ring, chunk: u32) {
        assert!(
            !list.host.written(ring, chunk).is_empty(),
            "gfx list names ring memory it did not reserve"
        );
    }

    fn set_pipeline(&mut self, draw: &mut DrawState, id: Pipeline) {
        if draw.pipeline == id {
            return;
        }
        let next = self.pipeline_of(id);
        self.record(Op::SetPipeline, &[id.index()]);
        if draw.pipeline.is_none() || self.pipeline_of(draw.pipeline).layout != next.layout {
            draw.has_group = false;
        }
        draw.pipeline = id;
    }

    /// Makes the group of the current entries against the current pipeline when there is
    /// none.
    fn refresh_group(&mut self, list: &List, draw: &mut DrawState) {
        if draw.entry_count == 0 || draw.has_group {
            return;
        }
        let entries = &draw.entries[..draw.entry_count as usize];
        draw.has_uniform = entries.iter().any(|e| e.kind == EntryKind::Uniform);
        assert!(!draw.pipeline.is_none(), "gfx: draw without a pipeline");
        self.group(list, draw.pipeline, entries, 0, 0);
        draw.has_group = true;
    }

    /// Makes the group of the current entries when there is none, then sets it.
    fn bind_group(&mut self, list: &List, draw: &mut DrawState) {
        if draw.entry_count == 0 {
            return;
        }
        self.refresh_group(list, draw);
        self.record(
            Op::SetGroup,
            &[u32::from(draw.has_uniform), draw.uniform_offset],
        );
    }

    /// The per-triangle loop, expanded by JavaScript when every pass's pipeline shares the
    /// current layout, and here otherwise.
    fn draw_split(
        &mut self,
        list: &List,
        draw: &mut DrawState,
        first: u32,
        count: u32,
        indexed: bool,
        passes: &[Pipeline],
    ) {
        if count < 3 {
            return;
        }
        let layout = self.pipeline_of(passes[0]).layout;
        let shared = passes[1..]
            .iter()
            .all(|&p| self.pipeline_of(p).layout == layout);
        if !shared {
            for triangle in 0..count / 3 {
                for &pipeline in passes {
                    self.set_pipeline(draw, pipeline);
                    self.bind_group(list, draw);
                    let op = if indexed { Op::DrawIndexed } else { Op::Draw };
                    self.record(op, &[3, first + triangle * 3]);
                }
            }
            return;
        }
        // Bring the group up to date against the first pass's pipeline, as the first draw
        // of the loop would, then let JavaScript repeat set pipeline, set group and draw.
        self.set_pipeline(draw, passes[0]);
        self.refresh_group(list, draw);
        self.begin(Op::DrawSplit);
        self.words(&[
            first,
            count,
            u32::from(indexed),
            u32::from(draw.entry_count != 0),
            u32::from(draw.has_uniform),
            draw.uniform_offset,
            stream_size(passes.len()),
        ]);
        for pipeline in passes {
            self.word(pipeline.index());
        }
        self.end();
        draw.pipeline = passes[passes.len() - 1];
    }

    /// A `bind` record: a group of `entries` against `pipeline`'s layout, current until the
    /// next one. Each entry is five words: binding, kind, then
    /// - texture (0): the id's index, base mip, mip count (0 for all);
    /// - sampler (1): the id's index;
    /// - uniform (2): the uniform ring chunk, 0, size;
    /// - params (3): 0, then `params_offset` and `params_count` words as bytes, in the
    ///   parameter buffer.
    fn group(
        &mut self,
        list: &List,
        pipeline: Pipeline,
        entries: &[Entry],
        params_offset: u32,
        params_count: usize,
    ) {
        self.begin(Op::Bind);
        self.words(&[pipeline.index(), stream_size(entries.len())]);
        for e in entries {
            match e.kind {
                EntryKind::Texture => {
                    let id = Texture::from_word(e.id);
                    self.check_texture(id);
                    self.words(&[e.binding, 0, id.index(), e.a, e.b]);
                }
                EntryKind::Sampler => {
                    let id = Sampler::from_word(e.id);
                    self.check_sampler(id);
                    self.words(&[e.binding, 1, id.index(), 0, 0]);
                }
                EntryKind::Uniform => {
                    Self::check_chunk(list, Ring::Uniform, e.a);
                    self.words(&[e.binding, 2, e.a, 0, e.b]);
                }
                EntryKind::Params => {
                    self.words(&[e.binding, 3, 0, params_offset, params_bytes(params_count)])
                }
            }
        }
        self.end();
    }

    /// A full-target pass of its own, cleared to opaque black, drawing one triangle.
    #[allow(clippy::too_many_arguments)]
    fn blit_pass(
        &mut self,
        list: &List,
        target: Texture,
        mip: u32,
        id: Pipeline,
        entries: &[Entry],
        params_offset: u32,
        params_count: usize,
        viewport: Option<[f32; 4]>,
    ) {
        self.check_texture(target);
        self.pipeline_of(id);
        self.group(list, id, entries, params_offset, params_count);
        self.begin(Op::BeginPass);
        self.words(&[target.index(), mip, 0, 1, 0]);
        for c in [0.0, 0.0, 0.0, 1.0] {
            self.double(c);
        }
        self.float(0.0);
        self.end();
        if let Some(v) = viewport {
            self.begin(Op::Viewport);
            for value in [v[0], v[1], v[2], v[3], 0.0, 1.0] {
                self.float(value);
            }
            self.end();
        }
        self.record(Op::SetPipeline, &[id.index()]);
        self.record(Op::SetGroup, &[0, 0]);
        self.record(Op::Draw, &[3, 0]);
        self.record(Op::EndPass, &[]);
    }

    fn start_read(&mut self, id: ReadSlot) {
        let size = self.slot(id).size;
        let read = self.read(id);
        let token = {
            let mut state = read.borrow_mut();
            assert!(
                !state.mapping,
                "gfx: a read slot read twice before its first read settled"
            );
            state.bytes.resize(size as usize, 0);
            state.state = ReadState::Pending;
            state.waiter = None;
            state.mapping = true;
            state.serial = self.submitted;
            let shared = Rc::clone(&read);
            new_token(move |status, _| read_settled(&shared, status))
        };
        let pointer = address(read.borrow().bytes.as_ptr());
        self.record(Op::MapRead, &[id.index(), size, pointer, token]);
    }
}

fn next_params(at: &mut usize, alignment: u32, count: usize) -> u32 {
    let offset = at.next_multiple_of(alignment as usize);
    *at = offset + params_bytes(count) as usize;
    stream_size(offset)
}

/// The settlement of one read's map, which completes its serial.
fn read_settled(read: &Rc<RefCell<Read>>, status: i32) {
    let waiter = {
        let mut state = read.borrow_mut();
        state.mapping = false;
        let serial = state.serial;
        COMPLETIONS.with(|c| c.borrow_mut().push(serial));
        if state.orphaned {
            return;
        }
        state.state = if status == 0 {
            ReadState::Ready
        } else {
            ReadState::Failed
        };
        state.waiter.take()
    };
    if let Some(waiter) = waiter {
        waiter();
    }
}

thread_local! {
    /// Serials completed by map callbacks, which hold no handle to the state; taken at the
    /// next look at completion.
    static COMPLETIONS: RefCell<Vec<Serial>> = const { RefCell::new(Vec::new()) };
}

/// A handle to the browser's one WebGPU device; clones share it.
#[derive(Clone, Default)]
pub struct WebGpu(Rc<RefCell<State>>);

impl std::fmt::Debug for WebGpu {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebGpu").finish_non_exhaustive()
    }
}

impl WebGpu {
    /// The back end over the device `openWebgpu` opened in JavaScript.
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> std::cell::RefMut<'_, State> {
        let mut state = self.0.borrow_mut();
        for serial in COMPLETIONS.with(|c| std::mem::take(&mut *c.borrow_mut())) {
            state.complete(serial);
        }
        state
    }

    /// Runs what the stream holds. The state is not borrowed during the run, so a
    /// settlement JavaScript makes at once finds it free.
    fn flush(&self) {
        let stream = {
            let mut state = self.state();
            assert!(
                state.open_at.is_none(),
                "gfx webgpu: flush with a record open"
            );
            std::mem::take(&mut state.stream)
        };
        if stream.is_empty() {
            self.0.borrow_mut().stream = stream;
            return;
        }
        // SAFETY: the stream is live wasm memory of `stream.len()` words for the call.
        let status = unsafe { run(address(stream.as_ptr()), stream_size(stream.len())) };
        let mut stream = stream;
        stream.clear();
        {
            let mut state = self.0.borrow_mut();
            // Records made during the run (by a callback) come after it.
            stream.append(&mut state.stream);
            state.stream = stream;
        }
        if status < 0 {
            let reason = [0u8; 256];
            // SAFETY: `reason` is writable wasm memory of its length.
            let length = unsafe { failure_text(address(reason.as_ptr()), reason.len() as u32) };
            // SAFETY: an import returning a plain integer.
            let failure = unsafe { last_failure() };
            panic!(
                "gfx: WebGPU stream failed ({failure}): {}",
                String::from_utf8_lossy(&reason[..(length as usize).min(reason.len())])
            );
        }
    }

    fn work_done_token(&self, state: &mut State) -> u32 {
        state.watching = Some(state.completion_target);
        let handle = self.clone();
        new_token(move |status, _| handle.work_done(status))
    }

    fn work_done(&self, status: i32) {
        let mut state = self.state();
        let watched = state
            .watching
            .take()
            .expect("gfx: unexpected queue completion");
        state.complete(watched);
        if status != 0 || state.completion_target <= state.done {
            return;
        }
        // The later lists have already been sent. Arm a new wait without flushing other
        // records buffered since the last submission.
        let token = self.work_done_token(&mut state);
        drop(state);
        // SAFETY: an import taking and returning plain integers.
        if unsafe { on_submitted_work_done(token) } < 0 {
            panic!("gfx: could not register a queue completion");
        }
    }

    /// A pipeline record: the id's index, the token (0 for a synchronous compile), then
    /// the description.
    fn describe(state: &mut State, id: Pipeline, token: u32, desc: &PipelineDesc) {
        assert!(
            state.shader_ids.valid(desc.shader),
            "gfx: stale or unknown shader id"
        );
        let multisampled_source = desc.kind == PipelineKind::Copy
            && desc.bindings.iter().any(|b| {
                matches!(
                    b.ty,
                    alchemii_gfx::BindingType::Texture {
                        multisampled: true,
                        ..
                    }
                )
            });
        let depth = desc.depth.unwrap_or_default();
        let blend_words = desc.blend.map_or([0; 6], |blend| {
            [
                blend.color.operation as u32,
                blend.color.src_factor as u32,
                blend.color.dst_factor as u32,
                blend.alpha.operation as u32,
                blend.alpha.src_factor as u32,
                blend.alpha.dst_factor as u32,
            ]
        });
        let (stride, attributes) = desc
            .vertex
            .as_ref()
            .map_or((0, &[][..]), |v| (v.stride, &v.attributes[..]));
        state.begin(Op::Pipeline);
        state.words(&[
            id.index(),
            token,
            desc.kind as u32,
            u32::from(multisampled_source),
            desc.shader.index(),
            desc.format as u32,
            desc.write_mask,
            desc.samples,
            u32::from(desc.depth.is_some()),
            depth.compare as u32,
            u32::from(depth.write),
            u32::from(desc.blend.is_some()),
        ]);
        state.words(&blend_words);
        state.words(&[
            u32::from(desc.vertex.is_some()),
            stride,
            stream_size(attributes.len()),
        ]);
        for a in attributes {
            let format = match a.format {
                alchemii_gfx::VertexFormat::Float32x4 => 0,
                alchemii_gfx::VertexFormat::Float32x3 => 1,
                other => panic!("gfx webgpu: vertex format {other:?} is not drawn in the browser"),
            };
            state.words(&[format, a.offset, a.location]);
        }
        state.word(stream_size(desc.constants.len()));
        for (name, value) in &desc.constants {
            state.double(*value);
            state.text(name.as_bytes());
        }
        state.text(desc.vertex_entry.as_bytes());
        state.text(desc.fragment_entry.as_bytes());
        state.end();
        let layout = match desc.kind {
            PipelineKind::Gx => 1,
            PipelineKind::Fill => 2,
            PipelineKind::Copy => 3 + u32::from(multisampled_source),
            PipelineKind::Blit => 0x100 + id.index(),
        };
        *slot_for(&mut state.pipelines, id.index()) = PipelineEntry {
            layout,
            ready: token == 0,
        };
    }
}

impl Backend for WebGpu {
    const KIND: Kind = Kind {
        language: Language::Wgsl,
        blocking_wait: false,
        mapped_rings: false,
        background_compile: false,
        presenter_thread: false,
    };

    fn caps(&self) -> Caps {
        let mut state = self.state();
        Caps {
            uniform_alignment: u16::try_from(state.uniform_alignment())
                .expect("invalid uniform alignment"),
            max_texture_size: state.max_texture_size(),
            // rgba8unorm and depth32float guarantee 1 and 4 samples.
            sample_counts: 0b101,
            ..Caps::default()
        }
    }

    fn limit(&self, which: Limit) -> u32 {
        let mut state = self.state();
        match which {
            Limit::MaxTextureSize => state.max_texture_size(),
            Limit::UniformAlignment => state.uniform_alignment(),
        }
    }

    fn create_texture(&self, desc: &TextureDesc) -> Texture {
        let mut state = self.state();
        if spare_kind(desc)
            && let Some(at) = state.spares.entries.iter().position(|(_, d, _)| d == desc)
        {
            let (_, _, id) = state.spares.entries.remove(at).expect("a spare texture");
            state.spares.texels -= texels(desc);
            return id;
        }
        let id = state.texture_ids.alloc();
        state.texture_record(id, desc);
        id
    }

    fn release_texture(&self, id: Texture, destroy: bool) {
        if id.is_none() {
            return;
        }
        let mut state = self.state();
        state.check_texture(id);
        let spare = state
            .texture_descs
            .get(id.index() as usize)
            .copied()
            .flatten()
            .is_some_and(|desc| spare_kind(&desc));
        if destroy && spare {
            state.releases.push(Release::Spare(id));
            return;
        }
        if destroy {
            state.record(Op::DestroyTexture, &[id.index()]);
        }
        state.releases.push(Release::Texture(id));
    }

    fn surface_format(&self) -> Option<Format> {
        // SAFETY: an import returning a plain integer.
        match unsafe { canvas_format() } {
            0 => Some(Format::Rgba8),
            1 => Some(Format::Bgra8),
            _ => None,
        }
    }

    /// The canvas texture to present this field into. JavaScript takes it when the stream
    /// runs, in the same task as the list that presents into it.
    fn acquire_surface(&self) -> Texture {
        let mut state = self.state();
        let id = state.texture_ids.alloc();
        *slot_for(&mut state.textures, id.index()) = true;
        state.record(Op::Surface, &[id.index()]);
        id
    }

    fn release_surface(&self, id: Texture) {
        let mut state = self.state();
        state.check_texture(id);
        state.drop_texture(id);
    }

    fn create_sampler(&self, desc: &SamplerDesc) -> Sampler {
        let mut state = self.state();
        let id = state.sampler_ids.alloc();
        state.record(
            Op::Sampler,
            &[
                id.index(),
                desc.address_u as u32,
                desc.address_v as u32,
                desc.mag as u32,
                desc.min as u32,
                desc.mipmap as u32,
                desc.lod_min.to_bits(),
                desc.lod_max.to_bits(),
                u32::from(desc.max_anisotropy),
            ],
        );
        id
    }

    fn release_sampler(&self, id: Sampler) {
        if id.is_none() {
            return;
        }
        let mut state = self.state();
        state.check_sampler(id);
        state.releases.push(Release::Sampler(id));
    }

    fn create_shader(&self, code: ShaderCode<'_>) -> Shader {
        let ShaderCode::Text(source) = code else {
            panic!("gfx webgpu: shaders are WGSL text");
        };
        let mut state = self.state();
        let id = state.shader_ids.alloc();
        state.begin(Op::Shader);
        state.word(id.index());
        state.text(source.as_bytes());
        state.end();
        id
    }

    fn destroy_shader(&self, id: Shader) {
        if id.is_none() {
            return;
        }
        let mut state = self.state();
        assert!(
            state.shader_ids.valid(id),
            "gfx: stale or unknown shader id"
        );
        state.record(Op::DropShader, &[id.index()]);
        state.shader_ids.release(id);
    }

    fn create_pipeline(&self, desc: &PipelineDesc) -> Pipeline {
        let mut state = self.state();
        let id = state.pipeline_ids.alloc();
        Self::describe(&mut state, id, 0, desc);
        id
    }

    fn create_pipeline_async(&self, desc: &PipelineDesc, settled: Settled) {
        let handle = self.clone();
        let id = self.state().pipeline_ids.alloc();
        let token = new_token(move |status, _| {
            {
                let mut state = handle.state();
                if status != 0 {
                    // JavaScript never filled the slot; the id goes back unused.
                    state.pipelines[id.index() as usize] = PipelineEntry::default();
                    state.pipeline_ids.release(id);
                } else {
                    state.pipelines[id.index() as usize].ready = true;
                }
            }
            let value = if status == 0 { id.word() } else { 0 };
            settled(settlement(status, value, String::new()));
        });
        Self::describe(&mut self.state(), id, token, desc);
        self.flush();
    }

    fn release_pipeline(&self, id: Pipeline) {
        if id.is_none() {
            return;
        }
        let mut state = self.state();
        state.pipeline_of(id);
        state.releases.push(Release::Pipeline(id));
    }

    fn push_error_scope(&self, filter: ErrorFilter) {
        self.state().record(Op::PushScope, &[filter as u32]);
    }

    fn pop_error_scope(&self, settled: Settled) {
        // JavaScript writes the message here when the scope settles.
        let message: Rc<RefCell<Vec<u8>>> = Rc::new(RefCell::new(vec![0; 1024]));
        let pointer = address(message.borrow().as_ptr());
        let capacity = stream_size(message.borrow().len());
        let kept = Rc::clone(&message);
        let token = new_token(move |status, length| {
            let text = {
                let bytes = kept.borrow();
                String::from_utf8_lossy(&bytes[..(length as usize).min(bytes.len())]).into_owned()
            };
            let text = if status == 0 { String::new() } else { text };
            settled(settlement(status, 0, text));
        });
        self.state()
            .record(Op::PopScope, &[token, pointer, capacity]);
        self.flush();
    }

    fn on_submitted_work_done(&self, settled: Settled) {
        let token = new_token(move |status, _| settled(settlement(status, 0, String::new())));
        self.state().record(Op::WorkDone, &[token]);
        self.flush();
    }

    fn release_deferred(&self) {
        let mut state = self.state();
        state.spares.epoch += 1;
        while state
            .spares
            .entries
            .front()
            .is_some_and(|(when, _, _)| state.spares.epoch - when > SPARE_EPOCHS)
        {
            state.evict_spare();
        }
        for release in std::mem::take(&mut state.releases) {
            match release {
                Release::Texture(id) => state.drop_texture(id),
                Release::Spare(id) => {
                    let desc = state.texture_descs[id.index() as usize].expect("spare description");
                    let size = texels(&desc);
                    while state.spares.entries.len() >= SPARE_TEXTURES
                        || state.spares.texels + size > SPARE_TEXELS
                    {
                        state.evict_spare();
                    }
                    let epoch = state.spares.epoch;
                    state.spares.entries.push_back((epoch, desc, id));
                    state.spares.texels += size;
                }
                Release::Sampler(id) => {
                    state.record(Op::DropSampler, &[id.index()]);
                    state.sampler_ids.release(id);
                }
                Release::Pipeline(id) => {
                    state.record(Op::DropPipeline, &[id.index()]);
                    state.pipelines[id.index() as usize] = PipelineEntry::default();
                    state.pipeline_ids.release(id);
                }
            }
        }
    }

    /// A slot of `size` bytes that `read` records copy into. Its buffer is made in stream
    /// order, so the caller's error scope sees an allocation failure.
    fn create_read_slot(&self, size: u32) -> ReadSlot {
        let mut state = self.state();
        let id = state.slot_ids.alloc();
        *slot_for(&mut state.slots, id.index()) = Slot {
            size,
            read: Some(Rc::default()),
        };
        state.record(Op::ReadSlot, &[id.index(), size]);
        id
    }

    /// Destroying a slot aborts a pending read; its map callback keeps the bytes alive.
    fn destroy_read_slot(&self, id: ReadSlot) {
        let mut state = self.state();
        state.slot(id);
        state.record(Op::DropReadSlot, &[id.index()]);
        let read = state.read(id);
        read.borrow_mut().orphaned = true;
        read.borrow_mut().waiter = None;
        state.slots[id.index() as usize] = Slot::default();
        state.slot_ids.release(id);
    }

    fn read_size(&self, id: ReadSlot) -> u32 {
        self.state().slot(id).size
    }

    fn read_state(&self, id: ReadSlot) -> ReadState {
        self.state().read(id).borrow().state
    }

    fn read_with<R>(&self, id: ReadSlot, f: impl FnOnce(&[u8]) -> R) -> R {
        let read = self.state().read(id);
        let state = read.borrow();
        f(&state.bytes)
    }

    fn take_read(&self, id: ReadSlot) -> Vec<u8> {
        let read = self.state().read(id);
        let mut state = read.borrow_mut();
        std::mem::take(&mut state.bytes)
    }

    fn on_read(&self, id: ReadSlot, waiter: Waiter) {
        let read = self.state().read(id);
        let mut state = read.borrow_mut();
        if state.mapping {
            state.waiter = Some(waiter);
        } else {
            drop(state);
            waiter();
        }
    }

    /// Runs `list` and returns its serial. Uploads are queue writes: each one lands before
    /// the list's encoded commands, so a list must not upload into a texture its earlier
    /// records used (the renderer uploads only into new textures). Every `read` starts
    /// mapping after the submission, in record order.
    fn submit(&self, list: &List) -> Serial {
        assert!(list.backing.is_none(), "gfx list has foreign ring storage");
        let serial = {
            let mut state = self.state();
            state.submitted += 1;
            state.write_list_buffer(list);
            let alignment = state.uniform_alignment();
            let mut params_at = 0usize;
            let mut draw = DrawState::default();
            for record in list.reader() {
                match record {
                    Record::Texture(t) => {
                        assert!(
                            state.texture_ids.valid(t.id),
                            "gfx: texture record with an unallocated id"
                        );
                        state.texture_record(t.id, &t.desc);
                    }
                    Record::Destroy(id) => {
                        state.check_texture(id);
                        state.record(Op::DestroyTexture, &[id.index()]);
                        state.drop_texture(id);
                    }
                    Record::Upload(u) => {
                        state.check_texture(u.texture);
                        let length = u64::from(u.bytes_per_row)
                            * u64::from(u.rect.height.saturating_sub(1))
                            + u64::from(u.rect.width) * 4;
                        let bytes = list.host.range(Ring::Upload, u.chunk, u.offset, length);
                        state.record(
                            Op::WriteTexture,
                            &[
                                u.texture.index(),
                                u.level,
                                u.rect.x,
                                u.rect.y,
                                u.rect.width,
                                u.rect.height,
                                address(bytes.as_ptr()),
                                u.bytes_per_row,
                                stream_size(bytes.len()),
                            ],
                        );
                    }
                    Record::Pass(p) => {
                        draw = DrawState::default();
                        state.check_texture(p.colour);
                        if !p.depth.is_none() {
                            state.check_texture(p.depth);
                        }
                        state.begin(Op::BeginPass);
                        state.words(&[
                            p.colour.index(),
                            p.colour_mip,
                            if p.depth.is_none() {
                                0
                            } else {
                                p.depth.index()
                            },
                            u32::from(p.colour_start != Start::Load),
                            u32::from(p.depth_start != Start::Load),
                        ]);
                        for c in p.clear_colour {
                            state.double(c);
                        }
                        state.float(p.clear_depth);
                        state.end();
                    }
                    Record::EndPass => {
                        state.record(Op::EndPass, &[]);
                        draw = DrawState::default();
                    }
                    Record::Pipeline(id, _) => state.set_pipeline(&mut draw, id),
                    Record::Bind { count, entries } => {
                        draw.entries = entries;
                        draw.entry_count = count;
                        draw.has_group = false;
                    }
                    Record::Uniforms(offset) => draw.uniform_offset = offset,
                    Record::Geometry(g) => {
                        State::check_chunk(list, Ring::Vertex, g.vertex_chunk);
                        state.record(
                            Op::VertexBuffer,
                            &[g.vertex_chunk, g.vertex_offset, g.vertex_size],
                        );
                        if g.index_chunk != 0 {
                            State::check_chunk(list, Ring::Index, g.index_chunk - 1);
                            state.record(
                                Op::IndexBuffer,
                                &[g.index_chunk - 1, g.index_offset, g.index_size],
                            );
                        }
                    }
                    Record::Scissor(s) => {
                        state.record(Op::Scissor, &[s.x, s.y, s.width, s.height]);
                    }
                    Record::Viewport(v) => {
                        state.begin(Op::Viewport);
                        for value in v {
                            state.float(value);
                        }
                        state.end();
                    }
                    Record::Draw(d) => {
                        state.bind_group(list, &mut draw);
                        let op = if d.indexed { Op::DrawIndexed } else { Op::Draw };
                        state.record(op, &[d.count, d.first]);
                    }
                    Record::DrawSplit(d) => state.draw_split(
                        list,
                        &mut draw,
                        d.first,
                        d.count,
                        d.indexed,
                        &d.pipelines[..d.passes as usize],
                    ),
                    Record::CopyTexture {
                        source,
                        source_mip,
                        dest,
                        dest_mip,
                        width,
                        height,
                    } => {
                        state.check_texture(source);
                        state.check_texture(dest);
                        state.record(
                            Op::CopyTexture,
                            &[
                                source.index(),
                                source_mip,
                                dest.index(),
                                dest_mip,
                                width,
                                height,
                            ],
                        );
                    }
                    Record::Read(rd) => {
                        state.check_texture(rd.texture);
                        state.slot(rd.slot);
                        let aspect = match rd.aspect {
                            Aspect::All => 0,
                            Aspect::Depth => 1,
                        };
                        state.record(
                            Op::Read,
                            &[
                                rd.texture.index(),
                                rd.mip,
                                aspect,
                                rd.rect.x,
                                rd.rect.y,
                                rd.slot.index(),
                                rd.offset,
                                rd.bytes_per_row,
                                rd.rect.width,
                                rd.rect.height,
                            ],
                        );
                        state.reads.push(rd.slot);
                    }
                    Record::Fill(f) => {
                        let offset = next_params(&mut params_at, alignment, f.params.len());
                        state.record(
                            Op::Scissor,
                            &[f.rect.x, f.rect.y, f.rect.width, f.rect.height],
                        );
                        state.pipeline_of(f.pipeline);
                        state.record(Op::SetPipeline, &[f.pipeline.index()]);
                        state.group(
                            list,
                            f.pipeline,
                            &[Entry::params(0)],
                            offset,
                            f.params.len(),
                        );
                        state.record(Op::SetGroup, &[0, 0]);
                        state.record(Op::Draw, &[3, 0]);
                        // The fill leaves its own pipeline and bindings set.
                        draw.pipeline = Pipeline::NONE;
                        draw.has_group = false;
                    }
                    Record::Blit(b) => {
                        let count = b.params_count as usize;
                        let offset = if count != 0 {
                            next_params(&mut params_at, alignment, count)
                        } else {
                            0
                        };
                        state.blit_pass(
                            list,
                            b.target,
                            b.target_mip,
                            b.pipeline,
                            &b.entries[..b.entry_count as usize],
                            offset,
                            count,
                            b.viewport,
                        );
                    }
                    Record::Copy(c) => {
                        let offset = next_params(&mut params_at, alignment, c.params.len());
                        state.blit_pass(
                            list,
                            c.dest,
                            0,
                            c.pipeline,
                            &[
                                Entry::texture(0, c.colour, 0, 0),
                                Entry::texture(1, c.depth, 0, 0),
                                Entry::params(2),
                            ],
                            offset,
                            c.params.len(),
                            None,
                        );
                    }
                    Record::Present(p) => {
                        let (entries, used) = p.bindings();
                        let count = p.params.as_slice().as_flattened().len();
                        let offset = if count == 0 {
                            0
                        } else {
                            next_params(&mut params_at, alignment, count)
                        };
                        state.blit_pass(
                            list,
                            p.target,
                            0,
                            p.pipeline,
                            &entries[..used],
                            offset,
                            count,
                            Some(p.viewport),
                        );
                    }
                }
            }
            state.record(Op::Submit, &[]);
            let reads = std::mem::take(&mut state.reads);
            if reads.is_empty() {
                state.completion_target = state.submitted;
                if state.watching.is_none() {
                    let token = self.work_done_token(&mut state);
                    state.record(Op::WorkDone, &[token]);
                }
            } else {
                for &slot in &reads {
                    state.start_read(slot);
                }
            }
            let mut reads = reads;
            reads.clear();
            state.reads = reads;
            state.submitted
        };
        self.flush();
        serial
    }

    fn completed(&self) -> Serial {
        self.state().done
    }

    /// Callbacks come from the browser's event loop; there is nothing to poll.
    fn poll(&self, _block: bool) {
        let _ = self.state();
    }

    fn wait(&self, _serial: Serial) {
        panic!("the browser cannot wait");
    }
}
