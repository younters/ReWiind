//! The GPU-free back end. It runs nothing, completes each submission at once, fills read
//! slots with zeros, and hashes every list in a canonical form: ids renumbered in order of
//! first use, ring spans replaced by the bytes they hold, and the uniform bytes each draw
//! sees. Two lists that ask the GPU for the same work hash the same, whatever ids and ring
//! offsets the renderer happened to use.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use sha2::{Digest, Sha256};

use crate::{
    Backend, Caps, EntryKind, ErrorFilter, Fill, Format, Id, Ids, Kind, Language, Limit, List,
    Pipeline, PipelineDesc, ReadSlot, ReadState, Record, Rect, Ring, Sampler, SamplerDesc, Serial,
    Settled, Settlement, Shader, ShaderCode, Start, Status, Texture, TextureDesc, Waiter,
};

#[derive(Debug, Default)]
struct Slot {
    size: u32,
    state: Option<ReadState>,
    bytes: Vec<u8>,
}

/// A handle; clones share one state.
#[derive(Clone, Debug, Default)]
pub struct Null(Rc<RefCell<State>>);

#[derive(Debug, Default)]
pub struct State {
    textures: Ids<Texture>,
    samplers: Ids<Sampler>,
    pipelines: Ids<Pipeline>,
    shaders: Ids<Shader>,
    read_ids: Ids<ReadSlot>,
    slots: Vec<Slot>,
    submitted: Serial,
    /// The canonical hash of the last submitted list.
    pub last_hash: u64,
    /// A hash over every list submitted so far.
    pub running_hash: u64,
}

impl Null {
    pub fn new() -> Self {
        Self::default()
    }

    /// The canonical hash of the last submitted list.
    pub fn last_hash(&self) -> u64 {
        self.0.borrow().last_hash
    }

    /// A hash over every list submitted so far.
    pub fn running_hash(&self) -> u64 {
        self.0.borrow().running_hash
    }
}

impl State {
    fn slot(&self, id: ReadSlot) -> &Slot {
        assert!(self.read_ids.valid(id), "gfx: unknown read slot");
        &self.slots[id.index() as usize]
    }

    fn slot_mut(&mut self, id: ReadSlot) -> &mut Slot {
        assert!(self.read_ids.valid(id), "gfx: unknown read slot");
        &mut self.slots[id.index() as usize]
    }
}

fn settle_ok(settled: Settled, value: u32) {
    settled(Settlement {
        status: Status::Ok,
        value,
        message: String::new(),
    });
}

impl Backend for Null {
    const KIND: Kind = Kind {
        language: Language::Wgsl,
        blocking_wait: true,
        mapped_rings: false,
        background_compile: false,
        presenter_thread: false,
    };

    fn caps(&self) -> Caps {
        Caps::default()
    }

    fn limit(&self, which: Limit) -> u32 {
        match which {
            Limit::MaxTextureSize => 8192,
            Limit::UniformAlignment => 256,
        }
    }

    fn create_texture(&self, _: &TextureDesc) -> Texture {
        self.0.borrow_mut().textures.alloc()
    }

    fn release_texture(&self, id: Texture, _: bool) {
        if !id.is_none() {
            self.0.borrow_mut().textures.release(id);
        }
    }

    fn surface_format(&self) -> Option<Format> {
        Some(Format::Bgra8)
    }

    fn acquire_surface(&self) -> Texture {
        self.0.borrow_mut().textures.alloc()
    }

    fn release_surface(&self, id: Texture) {
        self.0.borrow_mut().textures.release(id);
    }

    fn create_sampler(&self, _: &SamplerDesc) -> Sampler {
        self.0.borrow_mut().samplers.alloc()
    }

    fn release_sampler(&self, id: Sampler) {
        if !id.is_none() {
            self.0.borrow_mut().samplers.release(id);
        }
    }

    fn create_shader(&self, _: ShaderCode<'_>) -> Shader {
        self.0.borrow_mut().shaders.alloc()
    }

    fn destroy_shader(&self, id: Shader) {
        if !id.is_none() {
            self.0.borrow_mut().shaders.release(id);
        }
    }

    fn create_pipeline(&self, _: &PipelineDesc) -> Pipeline {
        self.0.borrow_mut().pipelines.alloc()
    }

    fn create_pipeline_async(&self, desc: &PipelineDesc, settled: Settled) {
        let id = self.create_pipeline(desc);
        settle_ok(settled, id.word());
    }

    fn release_pipeline(&self, id: Pipeline) {
        if !id.is_none() {
            self.0.borrow_mut().pipelines.release(id);
        }
    }

    fn push_error_scope(&self, _: ErrorFilter) {}

    fn pop_error_scope(&self, settled: Settled) {
        settle_ok(settled, 0);
    }

    fn on_submitted_work_done(&self, settled: Settled) {
        settle_ok(settled, 0);
    }

    fn release_deferred(&self) {}

    fn create_read_slot(&self, size: u32) -> ReadSlot {
        let mut state = self.0.borrow_mut();
        let id = state.read_ids.alloc();
        let index = id.index() as usize;
        if state.slots.len() <= index {
            state.slots.resize_with(index + 1, Slot::default);
        }
        state.slots[index] = Slot {
            size,
            state: Some(ReadState::Idle),
            bytes: Vec::new(),
        };
        id
    }

    fn destroy_read_slot(&self, id: ReadSlot) {
        let mut state = self.0.borrow_mut();
        *state.slot_mut(id) = Slot::default();
        state.read_ids.release(id);
    }

    fn read_size(&self, id: ReadSlot) -> u32 {
        self.0.borrow().slot(id).size
    }

    fn read_state(&self, id: ReadSlot) -> ReadState {
        self.0.borrow().slot(id).state.unwrap_or(ReadState::Idle)
    }

    fn read_with<R>(&self, id: ReadSlot, f: impl FnOnce(&[u8]) -> R) -> R {
        f(&self.0.borrow().slot(id).bytes)
    }

    fn take_read(&self, id: ReadSlot) -> Vec<u8> {
        let mut state = self.0.borrow_mut();
        let slot = state.slot_mut(id);
        slot.state = Some(ReadState::Idle);
        std::mem::take(&mut slot.bytes)
    }

    fn on_read(&self, _: ReadSlot, waiter: Waiter) {
        waiter();
    }

    fn submit(&self, list: &List) -> Serial {
        let mut state = self.0.borrow_mut();
        state.submitted += 1;
        state.last_hash = hash(list);
        let mut running = Sha256::new();
        running.update(state.running_hash.to_le_bytes());
        running.update(state.last_hash.to_le_bytes());
        state.running_hash = first_word(&running.finalize());
        for record in list.reader() {
            if let Record::Read(read) = record {
                let slot = state.slot_mut(read.slot);
                slot.bytes = vec![0; slot.size as usize];
                slot.state = Some(ReadState::Ready);
            }
        }
        state.submitted
    }

    fn completed(&self) -> Serial {
        self.0.borrow().submitted
    }

    fn poll(&self, _: bool) {}

    fn wait(&self, serial: Serial) {
        assert!(
            serial <= self.0.borrow().submitted,
            "gfx wait for a serial never submitted"
        );
    }
}

fn first_word(digest: &[u8]) -> u64 {
    u64::from_le_bytes(digest[..8].try_into().expect("a SHA-256 digest"))
}

/// Renumbers ids of one kind in order of first use within a list.
#[derive(Default)]
struct Renumber(HashMap<u32, u32>);

impl Renumber {
    fn get(&mut self, word: u32) -> u32 {
        if word == 0 {
            return 0;
        }
        let next = self.0.len() as u32 + 1;
        *self.0.entry(word).or_insert(next)
    }
}

fn words(h: &mut Sha256, values: &[u32]) {
    for value in values {
        h.update(value.to_le_bytes());
    }
}

/// The canonical hash of `list`, reading its host spans.
pub fn hash(list: &List) -> u64 {
    let mut h = Sha256::new();
    let (mut textures, mut pipelines, mut samplers, mut slots) = Default::default();
    let (textures, pipelines, samplers, slots): (
        &mut Renumber,
        &mut Renumber,
        &mut Renumber,
        &mut Renumber,
    ) = (&mut textures, &mut pipelines, &mut samplers, &mut slots);
    let mut uniform: Option<(u32, u32)> = None;
    let mut uniform_offset = 0;
    let host = &list.host;
    let mut area = Rect::default();
    for record in list.reader() {
        // Nothing may draw outside a pass's area. It changes no pixel, so it is not hashed.
        match record {
            Record::Pass(p) => area = p.area,
            Record::Scissor(r) | Record::Fill(Fill { rect: r, .. }) => assert!(
                area.is_empty() || area.union(r) == area,
                "gfx: {r:?} is outside the pass's area {area:?}"
            ),
            _ => {}
        }
        // The opcode is the record's position in the word stream's header.
        h.update([record_op(&record)]);
        match record {
            Record::Texture(t) => {
                let d = t.desc;
                words(
                    &mut h,
                    &[
                        textures.get(t.id.0),
                        d.width,
                        d.height,
                        d.levels,
                        d.samples,
                        d.format as u32,
                        d.roles.0 & 31,
                    ],
                );
            }
            Record::Destroy(id) => words(&mut h, &[textures.get(id.0)]),
            Record::Upload(u) => {
                let r = u.rect;
                words(
                    &mut h,
                    &[
                        textures.get(u.texture.0),
                        u.level,
                        r.x,
                        r.y,
                        r.width,
                        r.height,
                        u.bytes_per_row,
                    ],
                );
                let length = u64::from(u.bytes_per_row) * u64::from(r.height.saturating_sub(1))
                    + u64::from(r.width) * 4;
                h.update(host.range(Ring::Upload, u.chunk, u.offset, length));
            }
            Record::Pass(p) => {
                let clear = if p.colour_start == Start::Clear {
                    p.clear_colour
                } else {
                    [0.0; 4]
                };
                let depth = if p.depth_start == Start::Clear {
                    p.clear_depth
                } else {
                    0.0
                };
                words(
                    &mut h,
                    &[
                        textures.get(p.colour.0),
                        p.colour_mip,
                        textures.get(p.depth.0),
                        p.colour_start as u32,
                        p.colour_end as u32,
                        p.depth_start as u32,
                        p.depth_end as u32,
                        depth.to_bits(),
                    ],
                );
                for value in clear {
                    h.update(value.to_bits().to_le_bytes());
                }
            }
            Record::EndPass => {}
            Record::Pipeline(id, depth) => words(&mut h, &[pipelines.get(id.0), depth.word()]),
            Record::Bind { count, entries } => {
                uniform = None;
                for e in &entries[..count as usize] {
                    let id = match e.kind {
                        EntryKind::Texture => textures.get(e.id),
                        EntryKind::Sampler => samplers.get(e.id),
                        EntryKind::Uniform => {
                            uniform = Some((e.a, e.b));
                            0
                        }
                        EntryKind::Params => panic!("gfx: params entry in a bind record"),
                    };
                    // A uniform entry's chunk is where the renderer happened to write.
                    let a = if e.kind == EntryKind::Uniform { 0 } else { e.a };
                    words(&mut h, &[e.binding, e.kind as u32, id, a, e.b]);
                }
            }
            Record::Uniforms(offset) => uniform_offset = offset,
            Record::Geometry(g) => {
                words(
                    &mut h,
                    &[g.vertex_size, g.index_size, u32::from(g.index_chunk != 0)],
                );
                h.update(host.range(
                    Ring::Vertex,
                    g.vertex_chunk,
                    g.vertex_offset,
                    g.vertex_size.into(),
                ));
                if g.index_chunk != 0 {
                    h.update(host.range(
                        Ring::Index,
                        g.index_chunk - 1,
                        g.index_offset,
                        g.index_size.into(),
                    ));
                }
            }
            Record::Scissor(s) => words(&mut h, &[s.x, s.y, s.width, s.height]),
            Record::Viewport(v) => words(&mut h, &v.map(f32::to_bits)),
            Record::Draw(d) => {
                words(&mut h, &[d.first, d.count, u32::from(d.indexed)]);
                if let Some((chunk, size)) = uniform {
                    h.update(host.range(Ring::Uniform, chunk, uniform_offset, size.into()));
                }
            }
            Record::DrawSplit(d) => {
                words(&mut h, &[d.first, d.count, u32::from(d.indexed), d.passes]);
                for i in 0..d.passes as usize {
                    words(
                        &mut h,
                        &[pipelines.get(d.pipelines[i].0), d.depth[i].word()],
                    );
                }
                if let Some((chunk, size)) = uniform {
                    h.update(host.range(Ring::Uniform, chunk, uniform_offset, size.into()));
                }
            }
            Record::CopyTexture {
                source,
                source_mip,
                dest,
                dest_mip,
                width,
                height,
            } => words(
                &mut h,
                &[
                    textures.get(source.0),
                    source_mip,
                    textures.get(dest.0),
                    dest_mip,
                    width,
                    height,
                ],
            ),
            Record::Read(r) => words(
                &mut h,
                &[
                    textures.get(r.texture.0),
                    r.mip,
                    r.aspect as u32,
                    r.rect.x,
                    r.rect.y,
                    r.rect.width,
                    r.rect.height,
                    slots.get(r.slot.0),
                    r.offset,
                    r.bytes_per_row,
                ],
            ),
            Record::Fill(f) => {
                let r = f.rect;
                words(
                    &mut h,
                    &[
                        r.x,
                        r.y,
                        r.width,
                        r.height,
                        pipelines.get(f.pipeline.0),
                        f.depth.word(),
                    ],
                );
                words(&mut h, &f.params);
            }
            Record::Blit(b) => {
                let v = b.viewport.unwrap_or_default();
                words(
                    &mut h,
                    &[
                        textures.get(b.target.0),
                        b.target_mip,
                        pipelines.get(b.pipeline.0),
                        u32::from(b.viewport.is_some()),
                    ],
                );
                words(&mut h, &v.map(f32::to_bits));
                for e in &b.entries[..b.entry_count as usize] {
                    let id = match e.kind {
                        EntryKind::Texture => textures.get(e.id),
                        EntryKind::Sampler => samplers.get(e.id),
                        EntryKind::Uniform | EntryKind::Params => 0,
                    };
                    words(&mut h, &[e.binding, e.kind as u32, id, e.a, e.b]);
                }
                words(&mut h, &b.params[..b.params_count as usize]);
            }
            Record::Copy(c) => {
                words(
                    &mut h,
                    &[
                        textures.get(c.dest.0),
                        textures.get(c.colour.0),
                        textures.get(c.depth.0),
                        pipelines.get(c.pipeline.0),
                    ],
                );
                words(&mut h, &c.params);
            }
            Record::Present(p) => {
                words(
                    &mut h,
                    &[
                        textures.get(p.target.0),
                        pipelines.get(p.pipeline.0),
                        samplers.get(p.sampler.0),
                        textures.get(p.top.0),
                        textures.get(p.bottom.0),
                    ],
                );
                words(&mut h, &p.viewport.map(f32::to_bits));
            }
        }
    }
    first_word(&h.finalize())
}

fn record_op(record: &Record) -> u8 {
    match record {
        Record::Texture(_) => 1,
        Record::Destroy(_) => 2,
        Record::Upload(_) => 3,
        Record::Pass(_) => 4,
        Record::EndPass => 5,
        Record::Pipeline(..) => 6,
        Record::Bind { .. } => 7,
        Record::Uniforms(_) => 8,
        Record::Geometry(_) => 9,
        Record::Scissor(_) => 10,
        Record::Viewport(_) => 11,
        Record::Draw(_) => 12,
        Record::DrawSplit(_) => 13,
        Record::CopyTexture { .. } => 14,
        Record::Read(_) => 15,
        Record::Fill(_) => 16,
        Record::Blit(_) => 17,
        Record::Copy(_) => 18,
        Record::Present(_) => 19,
    }
}
