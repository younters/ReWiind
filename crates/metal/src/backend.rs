//! The Metal command-list executor for the reference profile (`zig/gfx/metal/backend.zig`
//! and the id half of `zig/gfx/metal/objects.zig`).
//!
//! Objects are made by calls and named by `gfx` ids; lists are executed into one unretained
//! command buffer per submission, signalled with its serial on the shared event. A list that
//! ends in a `present` record hands its picture to the presenter thread.
//!
//! Ring memory: `gfx::List` keeps no back-end handle, so a list's spans live in its host rings
//! and are copied once into shared Metal chunks at submission (one copy per chunk written).
//! Everything else follows the Zig executor.

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use objc2::rc::Retained;
use objc2_metal::{MTLCommandBuffer as _, MTLCommandBufferStatus};
use alchemii_gfx::{
    self as gfx, Aspect, Backend, Caps, Entry, EntryKind, ErrorFilter, Id, Ids, Kind, Language,
    Limit, List, PassDesc, PipelineDesc, ReadState, Record, Ring, SamplerDesc, Serial, Settled,
    Settlement, ShaderCode, Status, TextureDesc, Waiter,
};

use crate::archive::Archive;
use crate::device::{
    self, Device, Error, Format, MAX_TEXTURE_SIZE, READ_ROW_ALIGNMENT, UNIFORM_ALIGNMENT,
};
use crate::encoder::{
    self, ColourAttachment, DepthAttachment, Encoder, SAMPLER_SLOTS, Start, TEXTURE_SLOTS,
};
use crate::library::{self, Library};
use crate::pipeline::{
    self, BlendComponent, Compilation, DepthState, DepthStates, MtlDepthState, MtlPipeline,
    PipelineSpec, VertexLayout,
};
use crate::presenter::{Handoff, Layer, Presentation, Presenter};
use crate::queue::{CommandBuffer, Queue};
use crate::read::ReadSlot;
use crate::rings::{MtlBuffer, RINGS, Rings};
use crate::texture::{
    self, MtlSampler, MtlTexture, Rect, SamplerSpec, Spares, Texture, TextureSpec,
};

/// How the executor is set up.
pub struct Options {
    /// The canvas the presentation viewport is given in.
    pub size: (u32, u32),
    /// Fields that may be in flight before `submit` waits (3 by default).
    pub frames_in_flight: u8,
    /// Take depth compare and write from each draw record instead of the pipeline. Off in
    /// the reference profile, which bakes them into every pipeline.
    pub separate_depth_state: bool,
    /// A binary archive file, opt-in.
    pub archive_path: Option<PathBuf>,
    /// The window's layer; replay leaves it `None` and reads offscreen targets.
    pub layer: Option<Layer>,
    /// Without a layer: draw presentations into exported IOSurfaces handed to this sink
    /// (docs/rune-gui-rust.md) instead of offscreen targets read back.
    pub export: Option<Arc<dyn crate::export::Sink>>,
}

impl Options {
    pub fn new(width: u32, height: u32) -> Self {
        Options {
            size: (width, height),
            frames_in_flight: 3,
            separate_depth_state: false,
            archive_path: None,
            layer: None,
            export: None,
        }
    }
}

struct Surface {
    width: u32,
    height: u32,
    presentation: Option<Arc<Presentation>>,
}

enum Release {
    Texture(gfx::Texture),
    Sampler(gfx::Sampler),
    Pipeline(gfx::Pipeline),
}

/// An error scope. Command buffers submitted while it is open belong to it.
struct Scope {
    filter: ErrorFilter,
    first: Option<Serial>,
    last: Serial,
    message: Option<String>,
}

/// A callback registered on some thread (see [`register`]).
type Token = u64;

type SharedScope = Arc<Mutex<Scope>>;

fn lock_scope(scope: &SharedScope) -> MutexGuard<'_, Scope> {
    scope.lock().expect("Metal error scope lock")
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// The gfx callbacks registered on this thread. They need not be `Send`, so each runs on
    /// the thread that registered it, at that thread's next poll.
    static CALLBACKS: RefCell<HashMap<Token, Settled>> = RefCell::new(HashMap::new());
}

fn register(settled: Settled) -> Token {
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    CALLBACKS.with_borrow_mut(|callbacks| callbacks.insert(token, settled));
    token
}

fn settled_ok() -> Settlement {
    Settlement {
        status: Status::Ok,
        value: 0,
        message: String::new(),
    }
}

enum Completion {
    Settled(Token),
    Read(gfx::ReadSlot, Token),
    Scope(SharedScope, Token),
}

struct Job {
    serial: Serial,
    completion: Completion,
}

/// One list's ring chunks after the copy into Metal memory: buffer, base offset, length.
type Staged = [Vec<Option<(Retained<MtlBuffer>, u32, u32)>>; RINGS];

fn staged_get(
    staged: &Staged,
    ring: Ring,
    chunk: u32,
    offset: u32,
    size: u64,
) -> (&Retained<MtlBuffer>, u32) {
    let entry = staged[ring as usize]
        .get(chunk as usize)
        .and_then(Option::as_ref);
    let (buffer, base, len) = entry.expect("Metal list references an unknown ring chunk");
    assert!(
        device::fits(u64::from(*len), u64::from(offset), size),
        "Metal list references unreserved ring bytes"
    );
    (buffer, base + offset)
}

/// The executor's state, behind the shared [`Metal`] handle.
struct State {
    device: Device,
    queue: RefCell<Queue>,
    rings: Rings,
    texture_ids: Ids<gfx::Texture>,
    textures: Vec<Option<Texture>>,
    surfaces: Vec<Option<Surface>>,
    spares: Spares,
    sampler_ids: Ids<gfx::Sampler>,
    samplers: Vec<Option<Retained<MtlSampler>>>,
    shader_ids: Ids<gfx::Shader>,
    shaders: Vec<Option<Retained<Library>>>,
    pipeline_ids: Ids<gfx::Pipeline>,
    pipelines: Vec<Option<pipeline::Pipeline>>,
    read_ids: Ids<gfx::ReadSlot>,
    slots: Vec<Option<ReadSlot>>,
    releases: Vec<Release>,
    compiles: Vec<(Compilation, Token)>,
    jobs: Vec<Job>,
    scopes: Vec<SharedScope>,
    live_scopes: Vec<SharedScope>,
    /// Settled callbacks for their threads to run; `None` drops one without running it.
    ready: Vec<(Token, Option<Settlement>)>,
    depth_states: DepthStates,
    separate_depth_state: bool,
    archive: Option<Archive>,
    presenter: Option<Presenter>,
    /// The last submission's presentation, sent by the handle once it lets go of the lock.
    handoff: Option<Handoff>,
    /// Read the next presentation's drawable back too.
    capture_next: bool,
    /// Clears of textures the list being encoded reads before anything wrote them.
    early: Option<Retained<CommandBuffer>>,
    frames: VecDeque<Serial>,
    frame_limit: u8,
    canvas: (u32, u32),
    /// The most fields in flight at once, and how often `submit` waited for one.
    pub peak_in_flight: usize,
    pub throttle_waits: usize,
}

fn slot_for<T>(table: &mut Vec<Option<T>>, index: u32) -> &mut Option<T> {
    let index = index as usize;
    if index >= table.len() {
        table.resize_with(index + 1, || None);
    }
    &mut table[index]
}

fn get<'a, T, I: Id>(ids: &Ids<I>, table: &'a [Option<T>], id: I) -> &'a T {
    assert!(ids.valid(id), "unknown Metal object id");
    table
        .get(id.index() as usize)
        .and_then(Option::as_ref)
        .expect("Metal id has no object")
}

fn get_mut<'a, T, I: Id>(ids: &Ids<I>, table: &'a mut [Option<T>], id: I) -> &'a mut T {
    assert!(ids.valid(id), "unknown Metal object id");
    table
        .get_mut(id.index() as usize)
        .and_then(Option::as_mut)
        .expect("Metal id has no object")
}

fn format(format: gfx::Format) -> Format {
    match format {
        gfx::Format::Rgba8 => Format::Rgba8,
        gfx::Format::Bgra8 => Format::Bgra8,
        gfx::Format::Depth32f => Format::Depth32f,
        gfx::Format::Rgba8Srgb => Format::Rgba8Srgb,
    }
}

fn spec(desc: &TextureDesc) -> TextureSpec {
    TextureSpec {
        width: desc.width,
        height: desc.height,
        levels: desc.levels,
        samples: desc.samples,
        format: format(desc.format),
        sampled: desc.roles.contains(gfx::Roles::SAMPLED),
        target: desc.roles.contains(gfx::Roles::TARGET),
        roles: desc.roles.0,
    }
}

fn rect(r: gfx::Rect) -> Rect {
    Rect {
        x: r.x,
        y: r.y,
        width: r.width,
        height: r.height,
    }
}

fn depth_state(d: gfx::DepthState) -> DepthState {
    DepthState {
        compare: pipeline::webgpu_compare(d.compare as u32).expect("compare"),
        write: d.write,
    }
}

fn status_of(filter: ErrorFilter) -> Status {
    match filter {
        ErrorFilter::Validation => Status::Validation,
        ErrorFilter::OutOfMemory => Status::OutOfMemory,
        ErrorFilter::Internal => Status::Internal,
    }
}

fn filter_of(error: &Error) -> (ErrorFilter, &str) {
    match error {
        Error::Validation(m) => (ErrorFilter::Validation, m),
        Error::OutOfMemory(m) => (ErrorFilter::OutOfMemory, m),
        Error::Internal(m) => (ErrorFilter::Internal, m),
    }
}

fn bytes_in_rows(rect: gfx::Rect, pitch: u32) -> u64 {
    let right = u64::from(rect.width) * 4;
    assert!(
        right <= u64::from(pitch) && pitch.is_multiple_of(4),
        "invalid Metal copy row pitch"
    );
    if rect.width == 0 || rect.height == 0 {
        return 0;
    }
    u64::from(rect.height - 1) * u64::from(pitch) + right
}

impl State {
    pub fn new(device: Device, options: Options) -> Result<State, Error> {
        let (width, height) = options.size;
        if options.frames_in_flight == 0 {
            return Err(Error::Validation("invalid fields in flight".into()));
        }
        if width == 0 || height == 0 || width > MAX_TEXTURE_SIZE || height > MAX_TEXTURE_SIZE {
            return Err(Error::Validation("invalid surface size".into()));
        }
        let queue = Queue::new(&device)?;
        let presenter = Presenter::new(
            &device,
            queue.event(),
            options.layer,
            options.export,
            options.frames_in_flight,
        );
        let archive = options
            .archive_path
            .as_deref()
            .and_then(|path| Archive::open(&device, path));
        Ok(State {
            device,
            queue: RefCell::new(queue),
            rings: Rings::default(),
            texture_ids: Ids::default(),
            textures: Vec::new(),
            surfaces: Vec::new(),
            spares: Spares::default(),
            sampler_ids: Ids::default(),
            samplers: Vec::new(),
            shader_ids: Ids::default(),
            shaders: Vec::new(),
            pipeline_ids: Ids::default(),
            pipelines: Vec::new(),
            read_ids: Ids::default(),
            slots: Vec::new(),
            releases: Vec::new(),
            compiles: Vec::new(),
            jobs: Vec::new(),
            scopes: Vec::new(),
            live_scopes: Vec::new(),
            ready: Vec::new(),
            depth_states: DepthStates::default(),
            separate_depth_state: options.separate_depth_state,
            archive,
            presenter: Some(presenter),
            handoff: None,
            capture_next: false,
            frames: VecDeque::new(),
            frame_limit: options.frames_in_flight,
            canvas: options.size,
            peak_in_flight: 0,
            throttle_waits: 0,
            early: None,
        })
    }

    /// The canvas size for later presentations (the window owner resizes the layer).
    pub fn set_canvas(&mut self, width: u32, height: u32) {
        self.canvas = (width, height);
    }

    /// The offscreen target of a presented surface: BGRA rows and their pitch. Waits for
    /// the presentation.
    pub fn surface_pixels(&mut self, id: gfx::Texture) -> Result<(Vec<u8>, u32), Error> {
        let presentation = self
            .surface(id)
            .presentation
            .clone()
            .ok_or_else(|| Error::Internal("no presentation".into()))?;
        let mut queue = self.queue.borrow_mut();
        queue.wait(presentation.serial);
        presentation.pixels(queue.failed(presentation.serial))
    }

    /// Command buffer failures seen so far that no error scope caught.
    fn report(&mut self, error: Error) {
        let (filter, message) = filter_of(&error);
        if let Some(scope) = self
            .scopes
            .iter()
            .rev()
            .find(|s| lock_scope(s).filter == filter)
        {
            let mut scope = lock_scope(scope);
            if scope.message.is_none() {
                scope.message = Some(message.to_string());
            }
            return;
        }
        eprintln!("{error}");
    }

    fn surface(&self, id: gfx::Texture) -> &Surface {
        assert!(self.texture_ids.valid(id), "invalid Metal surface id");
        self.surfaces
            .get(id.index() as usize)
            .and_then(Option::as_ref)
            .expect("Metal texture id is not a surface")
    }

    fn make_texture(&mut self, id: gfx::Texture, desc: &TextureDesc) -> Result<(), Error> {
        assert!(self.texture_ids.valid(id), "invalid Metal texture id");
        assert!(
            slot_for(&mut self.textures, id.index()).is_none(),
            "Metal texture id already initialized"
        );
        let spec = spec(desc);
        let done = self.queue.get_mut().completed();
        let mut texture = match self.spares.take(&spec, done) {
            Some(texture) => texture,
            None => Texture::new(&self.device, spec)?,
        };
        texture.unwritten = u32::MAX >> (32 - spec.levels);
        *slot_for(&mut self.textures, id.index()) = Some(texture);
        Ok(())
    }

    /// Before a use that keeps or reads what `id` holds, other than in the mips just written:
    /// clears the mips nothing has written, ahead of the list being encoded.
    fn settle(&mut self, id: gfx::Texture) {
        let texture = get_mut(&self.texture_ids, &mut self.textures, id);
        let levels = std::mem::take(&mut texture.unwritten);
        if levels != 0 {
            let command = self
                .early
                .get_or_insert_with(|| self.queue.get_mut().command_buffer());
            encoder::clear(
                &mut Encoder::new(command.clone()),
                &texture.object,
                levels,
                texture.spec.format.is_depth(),
                |level| texture.extent(level),
            );
        }
    }

    /// Commits the clears `settle` recorded for the submission `serial`, ahead of its own
    /// command buffer.
    fn commit_early(&mut self, serial: Serial) {
        if let Some(command) = self.early.take() {
            let queue = self.queue.get_mut();
            command.commit();
            let work = std::mem::replace(&mut queue.work, ("clear", 1));
            queue.track(command, serial, None);
            queue.work = work;
        }
    }

    fn drop_texture(&mut self, id: gfx::Texture, serial: Serial) {
        assert!(self.texture_ids.valid(id), "unknown Metal object id");
        let texture = self.textures[id.index() as usize]
            .take()
            .expect("Metal id has no object");
        self.texture_ids.release(id);
        self.spares.put(texture, serial, self.queue.get_mut());
    }

    fn view(&mut self, id: gfx::Texture, base: u32, count: u32) -> *const MtlTexture {
        if get(&self.texture_ids, &self.textures, id).unwritten != 0 {
            self.settle(id);
        }
        get_mut(&self.texture_ids, &mut self.textures, id).view(base, count)
    }

    fn pipeline_state(
        &mut self,
        id: gfx::Pipeline,
        depth: Option<gfx::DepthState>,
    ) -> (*const MtlPipeline, *const MtlDepthState) {
        let p = get(&self.pipeline_ids, &self.pipelines, id);
        let state: *const MtlPipeline = &*p.state;
        let baked = p
            .depth
            .as_deref()
            .map_or(std::ptr::null(), |d| d as *const MtlDepthState);
        match depth {
            Some(depth) if self.separate_depth_state && !baked.is_null() => (
                state,
                self.depth_states.get(&self.device, depth_state(depth)) as *const MtlDepthState,
            ),
            _ => (state, baked),
        }
    }

    fn set_pipeline(&mut self, e: &mut Encoder, id: gfx::Pipeline, depth: Option<gfx::DepthState>) {
        let (state, depth) = self.pipeline_state(id, depth);
        // SAFETY: both point into objects the tables (or the depth cache) keep alive for at
        // least this submission: releases are deferred and retired by serial.
        unsafe { e.set_pipeline(&*state, depth.as_ref()) };
    }

    /// Binds a record's textures, samplers and parameters; returns its uniform entry.
    fn bind(&mut self, e: &mut Encoder, entries: &[Entry], params: &[u32]) -> Option<Entry> {
        let mut textures = [std::ptr::null::<MtlTexture>(); TEXTURE_SLOTS];
        let mut samplers = [std::ptr::null::<MtlSampler>(); SAMPLER_SLOTS];
        let mut uniform = None;
        for entry in entries {
            match entry.kind {
                EntryKind::Texture => {
                    let index = pipeline::slots::texture(entry.binding)
                        .expect("invalid Metal texture slot");
                    textures[index] = self.view(gfx::Texture(entry.id), entry.a, entry.b);
                }
                EntryKind::Sampler => {
                    let index = pipeline::slots::sampler(entry.binding)
                        .expect("invalid Metal sampler slot");
                    samplers[index] =
                        &**get(&self.sampler_ids, &self.samplers, gfx::Sampler(entry.id));
                }
                EntryKind::Uniform => {
                    assert!(
                        entry.binding == 0 && uniform.is_none(),
                        "invalid Metal uniform binding"
                    );
                    uniform = Some(*entry);
                }
                EntryKind::Params => {
                    let index = pipeline::slots::buffer(entry.binding)
                        .expect("invalid Metal parameter slot");
                    e.params(index, params);
                }
            }
        }
        e.bindings(&textures, &samplers);
        uniform
    }

    #[allow(clippy::too_many_arguments)]
    fn blit_pass(
        &mut self,
        e: &mut Encoder,
        target: gfx::Texture,
        mip: u32,
        pipeline: gfx::Pipeline,
        entries: &[Entry],
        params: &[u32],
        viewport: Option<[f32; 4]>,
    ) {
        let texture = get_mut(&self.texture_ids, &mut self.textures, target);
        texture.written(mip);
        let colour = ColourAttachment {
            texture: &texture.object,
            level: mip,
            start: Start::Clear,
            clear: [0.0, 0.0, 0.0, 1.0],
        };
        assert!(
            e.begin(Some(colour), None, texture.extent(mip)),
            "Metal could not create a utility pass"
        );
        if let Some([x, y, w, h]) = viewport {
            e.viewport([x, y, w, h, 0.0, 1.0]);
        }
        self.set_pipeline(e, pipeline, None);
        self.bind(e, entries, params);
        e.draw(0, 3, false);
        e.end();
    }

    /// A present into an ordinary texture: the picture at the viewport over black, then the
    /// list's overlay over the whole target (the presenter thread's draws, inline).
    fn present_into(&mut self, e: &mut Encoder, p: &gfx::Present, overlay: Option<gfx::Overlay>) {
        let (entries, used) = p.bindings();
        self.blit_pass(
            e,
            p.target,
            0,
            p.pipeline,
            &entries[..used],
            p.params.as_slice().as_flattened(),
            Some(p.viewport),
        );
        if let Some(overlay) = overlay {
            self.begin_pass(e, &PassDesc::load(p.target, gfx::Texture::NONE));
            self.set_pipeline(e, overlay.pipeline, None);
            self.bind(
                e,
                &[
                    Entry::texture(0, overlay.texture, 0, 0),
                    Entry::sampler(1, p.sampler),
                ],
                &[],
            );
            e.draw(0, 3, false);
            e.end();
        }
    }

    fn begin_pass(&mut self, e: &mut Encoder, p: &PassDesc) {
        let start = |s: gfx::Start| match s {
            gfx::Start::Load => Start::Load,
            gfx::Start::Clear => Start::Clear,
            gfx::Start::Discard => Start::Discard,
        };
        // A pass that keeps what an attachment nothing has written holds starts from zero.
        let mut p = *p;
        if !p.colour.is_none()
            && get_mut(&self.texture_ids, &mut self.textures, p.colour).written(p.colour_mip)
            && p.colour_start == gfx::Start::Load
        {
            p.colour_start = gfx::Start::Clear;
            p.clear_colour = [0.0; 4];
            p.area = gfx::Rect::default();
        }
        if !p.depth.is_none()
            && get_mut(&self.texture_ids, &mut self.textures, p.depth).written(0)
            && p.depth_start == gfx::Start::Load
        {
            p.depth_start = gfx::Start::Clear;
            p.clear_depth = 0.0;
            p.area = gfx::Rect::default();
        }
        let colour =
            (!p.colour.is_none()).then(|| get(&self.texture_ids, &self.textures, p.colour));
        let depth = (!p.depth.is_none()).then(|| get(&self.texture_ids, &self.textures, p.depth));
        let size = match (colour, depth) {
            (Some(c), _) => c.extent(p.colour_mip),
            (None, Some(d)) => d.extent(0),
            (None, None) => panic!("Metal render pass has no attachments"),
        };
        let colour = colour.map(|c| ColourAttachment {
            texture: &c.object,
            level: p.colour_mip,
            start: start(p.colour_start),
            clear: p.clear_colour,
        });
        let depth = depth.map(|d| DepthAttachment {
            texture: &d.object,
            level: 0,
            start: start(p.depth_start),
            clear: p.clear_depth,
        });
        assert!(
            e.begin_area(colour, depth, size, rect(p.area)),
            "Metal could not begin render pass"
        );
    }

    /// Copies the list's written host ring chunks into shared Metal chunks for `serial`.
    fn stage(&mut self, list: &List, serial: Serial) -> Staged {
        let mut staged: Staged = Default::default();
        let mut reservation = self.rings.open();
        let queue = self.queue.get_mut();
        for ring in Ring::ALL {
            for chunk in 0..list.host.chunks(ring) {
                let bytes = list.host.written(ring, chunk);
                if bytes.is_empty() {
                    staged[ring as usize].push(None);
                    continue;
                }
                let span = self.rings.reserve(
                    &self.device,
                    queue,
                    &mut reservation,
                    ring as usize,
                    bytes.len() as u32,
                    256,
                );
                // SAFETY: the span is `bytes.len()` writable bytes of a chunk no GPU work uses
                // (its last serial completed, or it is new).
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), span.ptr.as_ptr(), bytes.len())
                };
                let buffer = self.rings.get(
                    &reservation,
                    ring as usize,
                    span.chunk,
                    span.offset,
                    bytes.len() as u64,
                );
                staged[ring as usize].push(Some((
                    buffer.object.clone(),
                    span.offset,
                    bytes.len() as u32,
                )));
            }
        }
        self.rings.retire(&mut reservation, serial);
        self.rings.release(reservation);
        staged
    }

    fn frame(&mut self, serial: Serial) {
        let done = self.queue.get_mut().completed();
        while self.frames.front().is_some_and(|&s| s <= done) {
            self.frames.pop_front();
        }
        if self.frames.len() == usize::from(self.frame_limit) {
            self.throttle_waits += 1;
            let oldest = self.frames.pop_front().expect("a field in flight");
            self.queue.get_mut().wait(oldest);
        }
        self.frames.push_back(serial);
        self.peak_in_flight = self.peak_in_flight.max(self.frames.len());
    }

    fn take_queue_errors(&mut self) {
        for (serial, error) in self.queue.get_mut().take_errors() {
            let (filter, message) = filter_of(&error);
            let scope = self.live_scopes.iter().rev().find(|s| {
                let s = lock_scope(s);
                s.filter == filter
                    && s.first.is_some_and(|first| first <= serial)
                    && serial <= s.last
            });
            match scope {
                Some(scope) => {
                    let mut scope = lock_scope(scope);
                    if scope.message.is_none() {
                        scope.message = Some(message.to_string());
                    }
                }
                None => eprintln!("{error}"),
            }
        }
    }

    fn mark_scopes(&mut self, serial: Serial) {
        for scope in &self.scopes {
            let mut scope = lock_scope(scope);
            scope.first.get_or_insert(serial);
            scope.last = serial;
        }
    }

    fn read_slot(&self, id: gfx::ReadSlot) -> &ReadSlot {
        get(&self.read_ids, &self.slots, id)
    }

    fn release_all(&mut self) {
        for release in std::mem::take(&mut self.releases) {
            let serial = self.queue.get_mut().submitted;
            match release {
                Release::Texture(id) => self.drop_texture(id, serial),
                Release::Sampler(id) => {
                    assert!(self.sampler_ids.valid(id), "unknown Metal object id");
                    let sampler = self.samplers[id.index() as usize]
                        .take()
                        .expect("Metal id has no object");
                    self.sampler_ids.release(id);
                    self.queue.get_mut().retire(sampler, serial);
                }
                Release::Pipeline(id) => {
                    assert!(self.pipeline_ids.valid(id), "unknown Metal object id");
                    let p = self.pipelines[id.index() as usize]
                        .take()
                        .expect("Metal id has no object");
                    self.pipeline_ids.release(id);
                    self.queue.get_mut().retire(p, serial);
                }
            }
        }
    }

    fn library(&self, desc: &PipelineDesc) -> Result<Retained<Library>, Error> {
        if desc.shader.is_none() || !self.shader_ids.valid(desc.shader) {
            return Err(Error::Validation("invalid Metal pipeline shader".into()));
        }
        Ok(get::<Retained<_>, _>(&self.shader_ids, &self.shaders, desc.shader).clone())
    }

    fn pipeline_spec<'a>(
        library: &'a Library,
        desc: &'a PipelineDesc,
        constants: &'a [(&'a str, f64)],
        attributes: &'a [pipeline::VertexAttribute],
    ) -> PipelineSpec<'a> {
        let component = |c: gfx::BlendComponent| BlendComponent {
            src: pipeline::webgpu_blend_factor(c.src_factor as u32).expect("blend factor"),
            dst: pipeline::webgpu_blend_factor(c.dst_factor as u32).expect("blend factor"),
            op: pipeline::webgpu_blend_operation(c.operation as u32).expect("blend operation"),
        };
        PipelineSpec {
            library,
            vertex_entry: &desc.vertex_entry,
            fragment_entry: &desc.fragment_entry,
            constants,
            format: format(desc.format),
            write_mask: pipeline::webgpu_write_mask(desc.write_mask),
            samples: desc.samples,
            depth: desc.depth.map(depth_state),
            blend: desc.blend.map(|b| pipeline::Blend {
                color: component(b.color),
                alpha: component(b.alpha),
            }),
            vertex: desc.vertex.as_ref().map(|v| VertexLayout {
                stride: v.stride,
                attributes,
            }),
        }
    }

    fn prepare(
        device: &Device,
        library: &Library,
        desc: &PipelineDesc,
        archive: Option<&Archive>,
    ) -> Result<pipeline::Prepared, Error> {
        let constants: Vec<(&str, f64)> = desc
            .constants
            .iter()
            .map(|(n, v)| (n.as_str(), *v))
            .collect();
        let attributes: Vec<pipeline::VertexAttribute> = desc
            .vertex
            .iter()
            .flat_map(|v| &v.attributes)
            .map(|a| pipeline::VertexAttribute {
                format: pipeline::webgpu_vertex_format(a.format as u32).expect("vertex format"),
                offset: a.offset,
                location: a.location,
            })
            .collect();
        let spec = Self::pipeline_spec(library, desc, &constants, &attributes);
        pipeline::prepare(device, &spec, archive)
    }

    fn add_pipeline(&mut self, p: pipeline::Pipeline) -> gfx::Pipeline {
        let id = self.pipeline_ids.alloc();
        *slot_for(&mut self.pipelines, id.index()) = Some(p);
        id
    }

    fn execute(
        &mut self,
        list: &List,
        serial: Serial,
        staged: &Staged,
        e: &mut Encoder,
    ) -> (Option<gfx::Present>, bool) {
        let mut present = None;
        let mut prefix = false;
        let mut uniform: Option<Entry> = None;
        let mut offset = 0u32;
        for record in list.reader() {
            assert!(
                present.is_none(),
                "Metal present must be the last record of a list"
            );
            if !matches!(record, Record::Present(_)) {
                prefix = true;
            }
            match record {
                Record::Texture(t) => {
                    if let Err(error) = self.make_texture(t.id, &t.desc) {
                        panic!("Metal texture record failed: {error}");
                    }
                }
                Record::Destroy(id) => self.drop_texture(id, serial),
                Record::Upload(u) => {
                    let target = get_mut(&self.texture_ids, &mut self.textures, u.texture);
                    target.check(u.level, rect(u.rect));
                    let length = bytes_in_rows(u.rect, u.bytes_per_row);
                    if length != 0 {
                        if (u.rect.width, u.rect.height) == target.extent(u.level) {
                            target.written(u.level);
                        } else {
                            self.settle(u.texture);
                        }
                        let target = get(&self.texture_ids, &self.textures, u.texture);
                        let (buffer, at) =
                            staged_get(staged, Ring::Upload, u.chunk, u.offset, length);
                        encoder::upload(
                            e,
                            buffer,
                            at,
                            u.bytes_per_row,
                            &target.object,
                            u.level,
                            rect(u.rect),
                        );
                    }
                }
                Record::Pass(p) => {
                    uniform = None;
                    offset = 0;
                    self.begin_pass(e, &p);
                }
                Record::EndPass => e.end(),
                Record::Pipeline(id, depth) => self.set_pipeline(e, id, Some(depth)),
                Record::Bind { count, entries } => {
                    uniform = self.bind(e, &entries[..count as usize], &[])
                }
                Record::Uniforms(o) => offset = o,
                Record::Geometry(g) => {
                    let (vertex, at) = staged_get(
                        staged,
                        Ring::Vertex,
                        g.vertex_chunk,
                        g.vertex_offset,
                        u64::from(g.vertex_size),
                    );
                    e.vertex(vertex, at);
                    if g.index_chunk != 0 {
                        let (index, at) = staged_get(
                            staged,
                            Ring::Index,
                            g.index_chunk - 1,
                            g.index_offset,
                            u64::from(g.index_size),
                        );
                        e.indices(Some((index.clone(), at, g.index_size / 4)));
                    } else {
                        e.indices(None);
                    }
                }
                Record::Scissor(r) => e.scissor(rect(r)),
                Record::Viewport(v) => e.viewport(v),
                Record::Draw(d) => {
                    Self::apply_uniform(e, staged, uniform, offset);
                    e.draw(d.first, d.count, d.indexed);
                }
                Record::DrawSplit(d) => {
                    Self::apply_uniform(e, staged, uniform, offset);
                    assert!(
                        d.count.checked_add(d.first).is_some() && d.count % 3 == 0,
                        "invalid Metal split draw"
                    );
                    let passes = d.passes as usize;
                    let states: Vec<_> = (0..passes)
                        .map(|i| self.pipeline_state(d.pipelines[i], Some(d.depth[i])))
                        .collect();
                    for triangle in 0..d.count / 3 {
                        let first = d.first + triangle * 3;
                        for &(state, depth) in &states {
                            // SAFETY: as in `set_pipeline`.
                            unsafe { e.set_pipeline(&*state, depth.as_ref()) };
                            e.draw(first, 3, d.indexed);
                        }
                    }
                }
                Record::CopyTexture {
                    source,
                    source_mip,
                    dest,
                    dest_mip,
                    width,
                    height,
                } => {
                    let r = Rect {
                        x: 0,
                        y: 0,
                        width,
                        height,
                    };
                    let s = get(&self.texture_ids, &self.textures, source);
                    let d = get(&self.texture_ids, &self.textures, dest);
                    s.check(source_mip, r);
                    d.check(dest_mip, r);
                    if width != 0 && height != 0 {
                        let whole = (width, height) == d.extent(dest_mip);
                        self.settle(source);
                        if whole {
                            get_mut(&self.texture_ids, &mut self.textures, dest).written(dest_mip);
                        } else {
                            self.settle(dest);
                        }
                        let s = get(&self.texture_ids, &self.textures, source);
                        let d = get(&self.texture_ids, &self.textures, dest);
                        encoder::copy_texture(e, &s.object, source_mip, &d.object, dest_mip, r);
                    }
                }
                Record::Read(rd) => {
                    self.settle(rd.texture);
                    let source = get(&self.texture_ids, &self.textures, rd.texture);
                    source.check(rd.mip, rect(rd.rect));
                    let depth = source.spec.format.is_depth();
                    assert!(
                        (rd.aspect == Aspect::Depth) == depth && source.spec.samples == 1,
                        "Metal read aspect or sample count is invalid"
                    );
                    let length = bytes_in_rows(rd.rect, rd.bytes_per_row);
                    let done = self.queue.get_mut().done;
                    let slot = get_mut(&self.read_ids, &mut self.slots, rd.slot);
                    assert!(
                        rd.offset <= slot.size() && length <= u64::from(slot.size() - rd.offset),
                        "Metal read exceeds read slot"
                    );
                    slot.begin(serial, done);
                    let source = &get(&self.texture_ids, &self.textures, rd.texture).object;
                    if let Some(buffer) = self.read_slot(rd.slot).buffer()
                        && length != 0
                    {
                        encoder::read(
                            e,
                            source,
                            rd.mip,
                            rect(rd.rect),
                            &buffer.object,
                            rd.offset,
                            rd.bytes_per_row,
                        );
                    }
                }
                Record::Fill(f) => {
                    e.scissor(rect(f.rect));
                    self.set_pipeline(e, f.pipeline, None);
                    e.params(0, &f.params);
                    e.draw(0, 3, false);
                    e.forget_pipeline();
                }
                Record::Blit(b) => {
                    let entries = &b.entries[..b.entry_count as usize];
                    let params = &b.params[..b.params_count as usize];
                    self.blit_pass(
                        e,
                        b.target,
                        b.target_mip,
                        b.pipeline,
                        entries,
                        params,
                        b.viewport,
                    );
                }
                Record::Copy(c) => {
                    let entries = [
                        Entry::texture(0, c.colour, 0, 0),
                        Entry::texture(1, c.depth, 0, 0),
                        Entry::params(2),
                    ];
                    self.blit_pass(e, c.dest, 0, c.pipeline, &entries, &c.params, None);
                }
                // A window surface is drawn by the presenter thread; any other target (a test's,
                // an offscreen picture) is drawn here, as on the other back ends.
                Record::Present(p)
                    if self
                        .surfaces
                        .get(p.target.index() as usize)
                        .is_some_and(Option::is_some) =>
                {
                    present = Some(p);
                }
                Record::Present(p) => {
                    prefix = true;
                    self.present_into(e, &p, list.overlay);
                }
            }
        }
        assert!(!e.in_pass(), "Metal list leaves render pass open");
        e.finish_blit();
        (present, prefix)
    }

    fn apply_uniform(e: &mut Encoder, staged: &Staged, uniform: Option<Entry>, offset: u32) {
        if let Some(u) = uniform {
            let (buffer, at) = staged_get(staged, Ring::Uniform, u.a, offset, u64::from(u.b));
            e.uniform(buffer, at);
        }
    }
}

/// What a list does, by its costliest record, and its render passes, for [`crate::timing`].
fn work_of(list: &List) -> (&'static str, u32) {
    let mut work = (0, "other");
    let mut passes = 0;
    for record in list.reader() {
        let (rank, name, pass) = match record {
            Record::Draw(_) | Record::DrawSplit(_) => (9, "draws", 0),
            Record::Copy(_) => (8, "efb-copy", 1),
            Record::Fill(_) => (7, "fills", 0),
            Record::Blit(_) => (6, "blit", 1),
            Record::Read(_) => (5, "read", 0),
            Record::Upload(_) => (4, "upload", 0),
            Record::CopyTexture { .. } => (3, "copy-texture", 0),
            Record::Present(_) => (2, "present", 1),
            Record::Pass(_) => (1, "pass", 1),
            _ => (0, "other", 0),
        };
        passes += pass;
        if rank > work.0 {
            work = (rank, name);
        }
    }
    (work.1, passes)
}

/// The `gfx::Backend` calls, on the state.
impl State {
    fn caps(&self) -> Caps {
        let c = self.device.caps();
        Caps {
            separate_depth_state: self.separate_depth_state,
            framebuffer_fetch: c.apple,
            logic_op: c.apple,
            raster_order_groups: c.raster_order_groups,
            dual_source_blend: c.apple || c.mac2,
            early_fragment_tests: true,
            depthless_passes: false,
            frames_in_flight: self.frame_limit,
            uniform_alignment: UNIFORM_ALIGNMENT as u16,
            copy_row_alignment: READ_ROW_ALIGNMENT as u16,
            max_texture_size: c.max_texture_size,
            tiled: c.apple,
            pipeline_cache: self.archive.is_some(),
            sample_counts: c.sample_counts,
            ..Caps::default()
        }
    }

    fn limit(&self, which: Limit) -> u32 {
        match which {
            Limit::MaxTextureSize => MAX_TEXTURE_SIZE,
            Limit::UniformAlignment => UNIFORM_ALIGNMENT,
        }
    }

    fn create_texture(&mut self, desc: &TextureDesc) -> gfx::Texture {
        objc2::rc::autoreleasepool(|_| {
            let id = self.texture_ids.alloc();
            if let Err(error) = self.make_texture(id, desc) {
                self.texture_ids.release(id);
                self.report(error);
                return gfx::Texture::NONE;
            }
            id
        })
    }

    fn release_texture(&mut self, id: gfx::Texture, _destroy: bool) {
        if !id.is_none() {
            self.releases.push(Release::Texture(id));
        }
    }

    fn surface_format(&self) -> Option<gfx::Format> {
        (self.canvas.0 != 0).then_some(gfx::Format::Bgra8)
    }

    /// A presentation request; the target is made on the presenter thread.
    fn acquire_surface(&mut self) -> gfx::Texture {
        let id = self.texture_ids.alloc();
        *slot_for(&mut self.surfaces, id.index()) = Some(Surface {
            width: self.canvas.0,
            height: self.canvas.1,
            presentation: None,
        });
        id
    }

    fn release_surface(&mut self, id: gfx::Texture) {
        let surface = self.surfaces[id.index() as usize]
            .take()
            .expect("Metal texture id is not a surface");
        self.texture_ids.release(id);
        if let Some(presentation) = surface.presentation {
            let serial = presentation.serial;
            self.queue.get_mut().retire(presentation, serial);
        }
    }

    fn create_sampler(&mut self, desc: &SamplerDesc) -> gfx::Sampler {
        if desc.max_anisotropy > 1 {
            self.report(Error::Validation(
                "unsupported Metal sampler descriptor".into(),
            ));
            return gfx::Sampler::NONE;
        }
        let spec = SamplerSpec {
            address_u: texture::address_mode(desc.address_u as u32),
            address_v: texture::address_mode(desc.address_v as u32),
            mag: texture::filter(desc.mag as u32),
            min: texture::filter(desc.min as u32),
            mip: texture::mip_filter(desc.mipmap as u32),
            lod_min: desc.lod_min,
            lod_max: desc.lod_max,
        };
        match texture::sampler(&self.device, &spec) {
            Ok(sampler) => {
                let id = self.sampler_ids.alloc();
                *slot_for(&mut self.samplers, id.index()) = Some(sampler);
                id
            }
            Err(error) => {
                self.report(error);
                gfx::Sampler::NONE
            }
        }
    }

    fn release_sampler(&mut self, id: gfx::Sampler) {
        if !id.is_none() {
            self.releases.push(Release::Sampler(id));
        }
    }

    fn add_shader(&mut self, compiled: Result<Retained<Library>, Error>) -> gfx::Shader {
        match compiled {
            Ok(library) => {
                let id = self.shader_ids.alloc();
                *slot_for(&mut self.shaders, id.index()) = Some(library);
                id
            }
            Err(error) => {
                self.report(error);
                gfx::Shader::NONE
            }
        }
    }

    fn destroy_shader(&mut self, id: gfx::Shader) {
        if id.is_none() {
            return;
        }
        assert!(self.shader_ids.valid(id), "unknown Metal object id");
        self.shaders[id.index() as usize] = None;
        self.shader_ids.release(id);
    }

    fn finish_pipeline(&mut self, compiled: Result<pipeline::Pipeline, Error>) -> gfx::Pipeline {
        match compiled {
            Ok(p) => self.add_pipeline(p),
            Err(error) => {
                self.report(error);
                gfx::Pipeline::NONE
            }
        }
    }

    fn create_pipeline_async(&mut self, desc: &PipelineDesc, settled: Token) {
        let prepared = objc2::rc::autoreleasepool(|_| {
            Self::prepare(
                &self.device,
                &*self.library(desc)?,
                desc,
                self.archive.as_ref(),
            )
        });
        match prepared {
            Ok(prepared) => {
                let compilation = Compilation::start(&self.device, prepared);
                self.compiles.push((compilation, settled));
            }
            Err(error) => {
                // As in WebGPU, an asynchronous failure reaches its callback, outside scopes.
                eprintln!("{error}");
                let settlement = Settlement {
                    status: Status::Failed,
                    value: 0,
                    message: error.to_string(),
                };
                self.ready.push((settled, Some(settlement)));
            }
        }
    }

    fn release_pipeline(&mut self, id: gfx::Pipeline) {
        if !id.is_none() {
            self.releases.push(Release::Pipeline(id));
        }
    }

    fn push_error_scope(&mut self, filter: ErrorFilter) {
        let scope = Arc::new(Mutex::new(Scope {
            filter,
            first: None,
            last: 0,
            message: None,
        }));
        self.scopes.push(scope.clone());
        self.live_scopes.push(scope);
    }

    fn pop_error_scope(&mut self, settled: Token) {
        self.queue.get_mut().reap(0);
        let scope = self.scopes.pop().expect("Metal error scope stack is empty");
        let serial = lock_scope(&scope).last;
        self.jobs.push(Job {
            serial,
            completion: Completion::Scope(scope, settled),
        });
    }

    fn on_submitted_work_done(&mut self, settled: Token) {
        let serial = self.queue.get_mut().submitted;
        self.jobs.push(Job {
            serial,
            completion: Completion::Settled(settled),
        });
    }

    fn release_deferred(&mut self) {
        self.release_all();
    }

    fn create_read_slot(&mut self, size: u32) -> gfx::ReadSlot {
        let id = self.read_ids.alloc();
        let (slot, error) = ReadSlot::new(&self.device, size);
        if let Some(error) = error {
            self.report(error);
        }
        *slot_for(&mut self.slots, id.index()) = Some(slot);
        id
    }

    fn destroy_read_slot(&mut self, id: gfx::ReadSlot) {
        if id.is_none() {
            return;
        }
        assert!(self.read_ids.valid(id), "invalid Metal read slot id");
        let slot = self.slots[id.index() as usize]
            .take()
            .expect("Metal read slot has no buffer");
        self.read_ids.release(id);
        slot.retire(self.queue.get_mut());
    }

    fn read_size(&self, id: gfx::ReadSlot) -> u32 {
        self.read_slot(id).size()
    }

    fn read_state(&self, id: gfx::ReadSlot) -> ReadState {
        match self.read_slot(id).state(&mut self.queue.borrow_mut()) {
            crate::read::ReadState::Idle => ReadState::Idle,
            crate::read::ReadState::Pending => ReadState::Pending,
            crate::read::ReadState::Ready => ReadState::Ready,
            crate::read::ReadState::Failed => ReadState::Failed,
        }
    }

    fn read_with<R>(&self, id: gfx::ReadSlot, f: impl FnOnce(&[u8]) -> R) -> R {
        f(self.read_bytes(id))
    }

    fn read_bytes(&self, id: gfx::ReadSlot) -> &[u8] {
        self.read_slot(id).bytes(&mut self.queue.borrow_mut())
    }

    fn take_read(&mut self, id: gfx::ReadSlot) -> Vec<u8> {
        let bytes = self.read_bytes(id).to_vec();
        get_mut(&self.read_ids, &mut self.slots, id).reset();
        bytes
    }

    fn on_read(&mut self, id: gfx::ReadSlot, waiter: Token) {
        if self.read_state(id) != ReadState::Pending {
            self.ready.push((waiter, Some(settled_ok())));
            return;
        }
        let serial = self.read_slot(id).serial();
        self.jobs.push(Job {
            serial,
            completion: Completion::Read(id, waiter),
        });
    }

    fn submit(&mut self, list: &List) -> Serial {
        objc2::rc::autoreleasepool(|_| {
            self.queue.get_mut().reap(0);
            let serial = self.queue.get_mut().next_serial();
            self.mark_scopes(serial);
            let staged = self.stage(list, serial);
            let command = self.queue.get_mut().command_buffer();
            let mut e = Encoder::new(command.clone());
            let (present, prefix) = self.execute(list, serial, &staged, &mut e);
            drop(e);
            if crate::timing::enabled() {
                self.queue.get_mut().work = work_of(list);
            }
            // The staged chunks' buffers stay alive with the rings; the copies are retired too.
            self.queue.get_mut().retire(staged, serial);
            self.commit_early(serial);
            let Some(p) = present else {
                self.queue.get_mut().commit(command, serial);
                return serial;
            };
            self.frame(serial);
            let presentation_command = if prefix {
                let queue = self.queue.get_mut();
                command.commit();
                queue.track(command, serial, None);
                queue.work = ("present", 1);
                queue.command_buffer()
            } else {
                command
            };
            let pipeline = get(&self.pipeline_ids, &self.pipelines, p.pipeline)
                .state
                .clone();
            let sampler = get(&self.sampler_ids, &self.samplers, p.sampler).clone();
            for shown in [p.top, p.bottom]
                .into_iter()
                .chain(list.overlay.map(|o| o.texture))
            {
                if !shown.is_none() {
                    self.settle(shown);
                }
            }
            self.commit_early(serial);
            let top = get(&self.texture_ids, &self.textures, p.top).object.clone();
            let bottom = (!p.bottom.is_none()).then(|| {
                get(&self.texture_ids, &self.textures, p.bottom)
                    .object
                    .clone()
            });
            let overlay = list.overlay.map(|o| {
                (
                    get(&self.texture_ids, &self.textures, o.texture)
                        .object
                        .clone(),
                    get(&self.pipeline_ids, &self.pipelines, o.pipeline)
                        .state
                        .clone(),
                )
            });
            let surface = self.surface(p.target);
            assert!(
                surface.presentation.is_none(),
                "Metal surface already submitted"
            );
            let canvas = (surface.width, surface.height);
            let presentation = Presentation::new(
                serial,
                presentation_command,
                canvas,
                p.viewport,
                p.params,
                pipeline,
                sampler,
                top,
                bottom,
                overlay,
                std::mem::take(&mut self.capture_next),
            );
            self.queue.get_mut().track(
                presentation.command(),
                serial,
                Some(presentation.commit.clone()),
            );
            self.surfaces[p.target.index() as usize]
                .as_mut()
                .expect("surface")
                .presentation = Some(presentation.clone());
            self.handoff = Some(
                self.presenter
                    .as_ref()
                    .expect("presenter")
                    .submit(presentation),
            );
            serial
        })
    }

    fn completed(&mut self) -> Serial {
        self.queue.get_mut().completed()
    }

    fn poll(&mut self, block: bool) {
        objc2::rc::autoreleasepool(|_| {
            let mut index = 0;
            while index < self.compiles.len() {
                if !self.compiles[index].0.ready(block) {
                    index += 1;
                    continue;
                }
                let (compilation, settled) = self.compiles.remove(index);
                match compilation.finish(&self.device, self.archive.as_mut()) {
                    Ok(p) => {
                        let id = self.add_pipeline(p);
                        let settlement = Settlement {
                            value: id.word(),
                            ..settled_ok()
                        };
                        self.ready.push((settled, Some(settlement)));
                    }
                    Err(error) => {
                        eprintln!("{error}");
                        let settlement = Settlement {
                            status: Status::Failed,
                            value: 0,
                            message: error.to_string(),
                        };
                        self.ready.push((settled, Some(settlement)));
                    }
                }
            }
            let mut index = 0;
            while index < self.jobs.len() {
                let serial = self.jobs[index].serial;
                self.queue.get_mut().reap(if block { serial } else { 0 });
                self.take_queue_errors();
                if serial > self.queue.get_mut().done {
                    index += 1;
                    continue;
                }
                let job = self.jobs.remove(index);
                let failed = job.serial != 0 && self.queue.get_mut().failed(job.serial);
                match job.completion {
                    Completion::Settled(settled) => {
                        let settlement = Settlement {
                            status: if failed { Status::Failed } else { Status::Ok },
                            ..settled_ok()
                        };
                        self.ready.push((settled, Some(settlement)));
                    }
                    Completion::Read(id, waiter) => {
                        let valid = self.read_ids.valid(id);
                        self.ready.push((waiter, valid.then(settled_ok)));
                    }
                    Completion::Scope(scope, settled) => {
                        self.live_scopes.retain(|s| !Arc::ptr_eq(s, &scope));
                        let scope = lock_scope(&scope);
                        let settlement = match &scope.message {
                            Some(message) => Settlement {
                                status: status_of(scope.filter),
                                value: message.len() as u32,
                                message: message.clone(),
                            },
                            None => Settlement {
                                status: Status::Ok,
                                value: 0,
                                message: String::new(),
                            },
                        };
                        self.ready.push((settled, Some(settlement)));
                    }
                }
            }
            let queue = self.queue.get_mut();
            queue.reap(0);
            let done = queue.done;
            self.take_queue_errors();
            self.rings.trim(done);
        })
    }

    fn wait(&mut self, serial: Serial) {
        self.queue.get_mut().wait(serial);
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.presenter.take();
        self.poll(true);
        let queue = self.queue.get_mut();
        let submitted = queue.submitted;
        queue.reap(submitted);
        let serial = queue.submitted;
        self.release_all();
        let queue = self.queue.get_mut();
        self.spares.clear(queue, serial);
    }
}

// SAFETY: the state is only reached through the handle's mutex. Metal devices, queues,
// resources and pipeline states may be used from any thread; command buffers and encoders
// live within one locked call (presentations are handed to the presenter thread whole).
unsafe impl Send for State {}

/// A handle to one Metal executor. Clones share it, across threads too: callbacks run on the
/// thread that registered them, at its next `poll` or `wait`.
#[derive(Clone)]
pub struct Metal(Arc<Mutex<State>>);

impl Metal {
    pub fn new(device: Device, options: Options) -> Result<Metal, Error> {
        Ok(Metal(Arc::new(Mutex::new(State::new(device, options)?))))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().expect("Metal state lock")
    }

    /// Runs this thread's settled callbacks, outside the lock.
    fn run_ready(&self) {
        let mut due = Vec::new();
        {
            let mut state = self.lock();
            CALLBACKS.with_borrow_mut(|callbacks| {
                state.ready.retain_mut(|(token, settlement)| {
                    let Some(settled) = callbacks.remove(token) else {
                        return true;
                    };
                    if let Some(settlement) = settlement.take() {
                        due.push((settled, settlement));
                    }
                    false
                });
            });
        }
        for (settled, settlement) in due {
            settled(settlement);
        }
    }

    pub fn device(&self) -> Device {
        self.lock().device.clone()
    }

    /// The canvas size for later presentations (the window owner resizes the layer).
    pub fn set_canvas(&self, width: u32, height: u32) {
        self.lock().set_canvas(width, height);
    }

    /// The offscreen target of a presented surface: BGRA rows and their pitch. Waits for
    /// the presentation.
    /// The presented surface's BGRA rows and their pitch: the offscreen target, or a
    /// drawable captured with [`Self::capture_next_present`]. Waits for the presentation.
    pub fn surface_pixels(&self, id: gfx::Texture) -> Result<(Vec<u8>, u32), Error> {
        self.lock().surface_pixels(id)
    }

    /// Reads the next presentation's drawable back as well, for [`Self::surface_pixels`].
    /// The window's layer must not be framebuffer-only.
    pub fn capture_next_present(&self) {
        self.lock().capture_next = true;
    }

    /// GPU duration of a pending offscreen submission, for pass timing. Call
    /// immediately after submit, before polling or waiting can retire the timestamps.
    pub fn submission_gpu_seconds(&self, serial: Serial) -> Option<f64> {
        self.lock().queue.borrow().submission_gpu_seconds(serial)
    }

    /// The most fields in flight at once, and how often `submit` waited for one.
    pub fn throttle(&self) -> (usize, usize) {
        let state = self.lock();
        (state.peak_in_flight, state.throttle_waits)
    }
}

impl Backend for Metal {
    const KIND: Kind = Kind {
        language: Language::Msl,
        blocking_wait: true,
        mapped_rings: false,
        background_compile: true,
        presenter_thread: true,
    };

    fn caps(&self) -> Caps {
        self.lock().caps()
    }

    fn limit(&self, which: Limit) -> u32 {
        self.lock().limit(which)
    }

    fn create_texture(&self, desc: &TextureDesc) -> gfx::Texture {
        self.lock().create_texture(desc)
    }

    fn release_texture(&self, id: gfx::Texture, destroy: bool) {
        self.lock().release_texture(id, destroy);
    }

    fn surface_format(&self) -> Option<gfx::Format> {
        self.lock().surface_format()
    }

    fn acquire_surface(&self) -> gfx::Texture {
        self.lock().acquire_surface()
    }

    fn release_surface(&self, id: gfx::Texture) {
        self.lock().release_surface(id);
    }

    fn create_sampler(&self, desc: &SamplerDesc) -> gfx::Sampler {
        self.lock().create_sampler(desc)
    }

    fn release_sampler(&self, id: gfx::Sampler) {
        self.lock().release_sampler(id);
    }

    fn create_shader(&self, code: ShaderCode<'_>) -> gfx::Shader {
        // Compiled outside the lock, so another thread's draws go on meanwhile.
        let compiled = match code {
            ShaderCode::Text(source) => {
                let device = self.device();
                objc2::rc::autoreleasepool(|_| library::compile(&device, source))
            }
            _ => Err(Error::Validation("Metal takes MSL source".into())),
        };
        self.lock().add_shader(compiled)
    }

    fn destroy_shader(&self, id: gfx::Shader) {
        self.lock().destroy_shader(id);
    }

    fn create_pipeline(&self, desc: &PipelineDesc) -> gfx::Pipeline {
        objc2::rc::autoreleasepool(|_| {
            let (device, library, archived) = {
                let state = self.lock();
                (
                    state.device.clone(),
                    state.library(desc),
                    state.archive.is_some(),
                )
            };
            let compiled = library.and_then(|library| {
                if archived {
                    // The archive is written under the lock.
                    let mut state = self.lock();
                    let prepared = State::prepare(&device, &library, desc, state.archive.as_ref())?;
                    pipeline::compile(&device, prepared, state.archive.as_mut())
                } else {
                    // Outside the lock, as for shaders.
                    let prepared = State::prepare(&device, &library, desc, None)?;
                    pipeline::compile(&device, prepared, None)
                }
            });
            self.lock().finish_pipeline(compiled)
        })
    }

    fn create_pipeline_async(&self, desc: &PipelineDesc, settled: Settled) {
        self.lock().create_pipeline_async(desc, register(settled));
    }

    fn release_pipeline(&self, id: gfx::Pipeline) {
        self.lock().release_pipeline(id);
    }

    fn push_error_scope(&self, filter: ErrorFilter) {
        self.lock().push_error_scope(filter);
    }

    fn pop_error_scope(&self, settled: Settled) {
        self.lock().pop_error_scope(register(settled));
    }

    fn on_submitted_work_done(&self, settled: Settled) {
        self.lock().on_submitted_work_done(register(settled));
    }

    fn release_deferred(&self) {
        self.lock().release_deferred();
    }

    fn create_read_slot(&self, size: u32) -> gfx::ReadSlot {
        self.lock().create_read_slot(size)
    }

    fn destroy_read_slot(&self, id: gfx::ReadSlot) {
        self.lock().destroy_read_slot(id);
    }

    fn read_size(&self, id: gfx::ReadSlot) -> u32 {
        self.lock().read_size(id)
    }

    fn read_state(&self, id: gfx::ReadSlot) -> ReadState {
        self.lock().read_state(id)
    }

    fn read_with<R>(&self, id: gfx::ReadSlot, f: impl FnOnce(&[u8]) -> R) -> R {
        self.lock().read_with(id, f)
    }

    fn take_read(&self, id: gfx::ReadSlot) -> Vec<u8> {
        self.lock().take_read(id)
    }

    fn on_read(&self, id: gfx::ReadSlot, waiter: Waiter) {
        self.lock()
            .on_read(id, register(Box::new(move |_| waiter())));
        self.run_ready();
    }

    fn submit(&self, list: &List) -> Serial {
        let (serial, handoff) = {
            let mut state = self.lock();
            let serial = state.submit(list);
            (serial, state.handoff.take())
        };
        if let Some(handoff) = handoff {
            handoff.send();
        }
        serial
    }

    fn completed(&self) -> Serial {
        self.lock().completed()
    }

    fn poll(&self, block: bool) {
        if block {
            // Reads without a waiter are no jobs, so waiting for the jobs is not enough.
            let submitted = self.lock().queue.borrow().submitted;
            self.wait(submitted);
        }
        self.lock().poll(block);
        self.run_ready();
    }

    fn wait(&self, serial: Serial) {
        // Block outside the lock, so the presenter and other threads can still submit.
        let blocker = self.lock().queue.borrow().blocker(serial);
        if let Some((command, commit)) = blocker {
            if let Some(commit) = commit
                && command.status().0 < MTLCommandBufferStatus::Committed.0
            {
                commit.wait();
            }
            // SAFETY: the buffer is committed (checked above for handed-over buffers).
            unsafe { command.waitUntilCompleted() };
        }
        self.lock().wait(serial);
        self.run_ready();
    }
}
