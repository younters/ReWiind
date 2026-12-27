#![cfg_attr(test, allow(clippy::unwrap_used))]

//! A GPU backend for the owned graphics stream. Hosts own the device, surfaces and scheduling.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
mod ahead;
mod blit;
#[cfg(not(target_arch = "wasm32"))]
mod early;
#[cfg(test)]
mod fast_tests;
mod formats;
mod general;
#[cfg(not(target_arch = "wasm32"))]
pub use early::EarlyReads;
#[cfg(target_arch = "wasm32")]
pub use general::PipelineMode;
mod geometry;
mod images;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod null_hashes;
mod owned;
mod pipeline;
mod presentation;
mod readback;
#[cfg(feature = "record-ops")]
pub mod record;
mod source;
#[cfg(not(target_arch = "wasm32"))]
pub mod texture_packs;
mod widescreen;

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    hash::{BuildHasher, Hasher},
    ops::Range,
    rc::Rc,
    time::Duration,
};

#[derive(Default, Clone)]
struct FastHasher(u64);

impl FastHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline(always)]
    fn mix(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FastHasher {
    #[inline(always)]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        // Long inputs (texture contents, uniform blocks) mix in four independent lanes, so the
        // CPU overlaps their multiplies instead of waiting on each in turn. The hashes only
        // pick candidates that are then compared byte for byte.
        let bytes = if bytes.len() >= 64 {
            let (blocks, rest) = bytes.as_chunks::<32>();
            let mut lanes = [self.0, 1, 2, 3];
            for block in blocks {
                for (lane, word) in lanes.iter_mut().zip(block.as_chunks::<8>().0) {
                    *lane = (lane.rotate_left(5) ^ u64::from_ne_bytes(*word)).wrapping_mul(Self::K);
                }
            }
            self.0 = lanes[0];
            for lane in &lanes[1..] {
                self.mix(*lane);
            }
            rest
        } else {
            bytes
        };
        let (chunks, rest) = bytes.as_chunks::<8>();
        for &chunk in chunks {
            self.mix(u64::from_ne_bytes(chunk));
        }
        let mut tail = 0u64;
        for (i, &b) in rest.iter().enumerate() {
            tail |= u64::from(b) << (i * 8);
        }
        if !rest.is_empty() {
            self.mix(tail);
        }
    }

    #[inline(always)]
    fn write_u8(&mut self, i: u8) {
        self.mix(u64::from(i));
    }

    #[inline(always)]
    fn write_u16(&mut self, i: u16) {
        self.mix(u64::from(i));
    }

    #[inline(always)]
    fn write_u32(&mut self, i: u32) {
        self.mix(u64::from(i));
    }

    #[inline(always)]
    fn write_u64(&mut self, i: u64) {
        self.mix(i);
    }

    #[inline(always)]
    fn write_usize(&mut self, i: usize) {
        self.mix(i as u64);
    }
}

#[derive(Default, Clone)]
struct FastBuildHasher;

impl BuildHasher for FastBuildHasher {
    type Hasher = FastHasher;

    #[inline(always)]
    fn build_hasher(&self) -> FastHasher {
        FastHasher(0)
    }
}

pub(crate) type FastMap<K, V> = HashMap<K, V, FastBuildHasher>;

use blit::Target;
use images::{Contents, Sampling};
use owned::ImageView;
pub use owned::OwnedTexture;
use pipeline::{DrawState, Plan};
use alchemii_gfx::{
    self as gfx, Backend, DepthState, Entry, List, PassDesc, Ring, Roles, TextureDesc,
};
use alchemii_render::{Command, Draw, Frame, HEIGHT, WIDTH, WindowField};
use alchemii_shader::{
    EfbOutput, Key, UNIFORM_SIZE, destination_alpha, lod_biases, replacement_maps, uniforms,
};
use alchemii_transform::FastPass;

pub use owned::retire_dropped_textures;
pub use presentation::{
    PreparedImage, PresentationOptions, PresentationStatistics, WindowImage, sample_counts,
};

pub use alchemii_gfx;
pub use readback::EfbSnapshot;

pub use widescreen::{WidescreenHud, WidescreenStatistics};

/// Settles with the innermost error scope's message, or `None` when it caught nothing.
pub(crate) async fn pop_error_scope<B: Backend>(gfx: &B) -> Option<String> {
    let state: Rc<RefCell<(Option<gfx::Settlement>, Option<std::task::Waker>)>> = Rc::default();
    let settled = Rc::clone(&state);
    gfx.pop_error_scope(Box::new(move |settlement| {
        let waker = {
            let mut state = settled.borrow_mut();
            state.0 = Some(settlement);
            state.1.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }));
    let settlement = std::future::poll_fn(|cx| {
        if state.borrow().0.is_none() && B::KIND.blocking_wait {
            // Native back ends settle scopes while polled.
            gfx.poll(false);
        }
        let mut state = state.borrow_mut();
        match state.0.take() {
            Some(settlement) => std::task::Poll::Ready(settlement),
            None => {
                state.1 = Some(cx.waker().clone());
                if B::KIND.blocking_wait {
                    cx.waker().wake_by_ref();
                }
                std::task::Poll::Pending
            }
        }
    })
    .await;
    (settlement.status != gfx::Status::Ok).then_some(settlement.message)
}
/// Draw records (draws after merging adjacent ranges of one state) in one render pass.
const MAX_BATCH: usize = 4096;
// Binding IDs keep views of old render targets alive independently of the
// decoded-image LRU. Limit that working set before it spills into the web
// worker's spare pool. The estimate includes six bytes per texel.
const BINDING_BYTES: u64 = if cfg!(target_arch = "wasm32") {
    16 * 1024 * 1024
} else {
    64 * 1024 * 1024
};
/// Deferred native submissions go to the GPU once a renderer's queued vertex, index and uniform
/// bytes reach this many, so the queued lists stay small.
#[cfg(not(target_arch = "wasm32"))]
const MAX_DEFERRED_UPLOAD: u64 = 16 * 1024 * 1024;
/// The most pipeline states kept for a later run.
const DESCRIPTIONS: usize = 512;
// The uniform blocks a batch remembers for reuse.
const UNIFORM_BLOCKS: usize = 1024;
type Diagnostic = Box<dyn FnMut(&str)>;
type ShaderKey = (Key, EfbOutput, (u8, u8));

#[derive(Debug, Default, Clone, Copy)]
pub struct Statistics {
    pub draws: u64,
    /// Visible draw commands using the 04d general path, before batching.
    pub general_draws: u64,
    /// Changes of state that had to wait for their own pipeline because the general one was
    /// not ready either.
    pub general_misses: u64,
    /// Fields put together from the scaled copies their lines come from.
    pub joined_fields: u64,
    /// Fields shown at the console's resolution from the pixels in RAM: no scaled copy has them.
    pub unscaled_fields: u64,
    pub shaders: u64,
    /// Pipelines compiled when a draw needed them.
    pub pipelines: u64,
    /// Pipelines taken from the background compiler.
    pub pipelines_ahead: u64,
    pub longest_compile: Duration,
    pub approximated_logic: bool,
    /// Queue submissions of the rendering stream, and the command buffers they carried.
    pub submits: u64,
    pub command_buffers: u64,
    /// Waits for the GPU at the end of fields whose pixels are not read.
    pub field_waits: FieldWaits,
    /// Uniform blocks written to batches, and draw states that reused an identical block
    /// already in their batch instead of the one just before them.
    pub uniform_blocks: u64,
    pub uniform_reuses: u64,
    /// The render passes the batches became, and what they carried.
    pub flushes: Flushes,
    /// The CPU vertex transform's paths and setup.
    pub transform: alchemii_transform::Statistics,
    /// Draws that kept the clip rectangle of the draw before: their BP and XF registers were
    /// unchanged.
    pub draw_reuses: u64,
    /// EFB copies read back before the machine asked for them.
    #[cfg(not(target_arch = "wasm32"))]
    pub early_reads: EarlyReads,
}

/// Batches flushed into render passes (one pass and command buffer each), by what ended
/// them, with the draws and upload bytes they carried. Empty flushes are not counted.
#[derive(Debug, Default, Clone, Copy)]
pub struct Flushes {
    /// The batch reached `MAX_BATCH` draw records.
    pub draw_limit: u64,
    /// The batch's vertex and index bytes reached their limit.
    pub upload_limit: u64,
    /// The bound images reached their byte budget.
    pub image_limit: u64,
    /// An EFB copy followed.
    pub copy: u64,
    /// An EFB read-back needed the pixels so far.
    pub readback: u64,
    pub reset: u64,
    /// Any other cause: window images, widescreen replays, renderer setting changes.
    pub other: u64,
    /// Clears and direct EFB writes drawn in their place among the batches' draws, and the
    /// render passes that drew only those (no draws followed them before the pass ended).
    /// Neither is counted above.
    pub fills: u64,
    pub fill_passes: u64,
    /// Draws appended to flushed batches, the draw records they became after merging
    /// adjacent ranges, and the distinct draw states they used.
    pub draws: u64,
    pub records: u64,
    pub states: u64,
    /// The most draws and the most draw records in one batch.
    pub largest_draws: u64,
    pub largest_records: u64,
    /// Vertices appended to batches, the zero bytes that started draws of another vertex
    /// layout at a whole vertex of their own, and draws that planned a new state but produced
    /// no vertices (culled or clipped away).
    pub vertices: u64,
    pub padding_bytes: u64,
    pub empty_plans: u64,
    /// Of those, draws whose plan was never built: the fast transform's position pass found
    /// nothing to draw first.
    pub deferred_empty_plans: u64,
    /// Bytes written to the GPU upload buffers.
    pub vertex_bytes: u64,
    pub index_bytes: u64,
    pub uniform_bytes: u64,
    /// Deferred batches submitted early because their uploads reached `MAX_DEFERRED_UPLOAD`.
    pub upload_submits: u64,
    /// Bound images dropped after a flush because there were too many, or too many bytes.
    pub binding_drops: u64,
    pub binding_byte_drops: u64,
    /// Bind groups created, and images bound anew (each looks up its decoded contents).
    pub bind_groups: u64,
    pub image_binds: u64,
    /// Mapped uploads are no longer made (always zero): batches whose vertices and
    /// indices were written straight into a mapped buffer, batches that went through the
    /// staging copies because no mapped buffer was free or large enough, and the mapped buffers
    /// created.
    pub mapped_uploads: u64,
    pub mapped_misses: u64,
    pub mapped_buffers: u64,
}

/// What made the renderer flush its batch, for [`Flushes`].
#[derive(Clone, Copy)]
enum FlushCause {
    DrawLimit,
    UploadLimit,
    ImageLimit,
    Copy,
    Readback,
    Reset,
    Other,
}

/// How native fields that are never read back waited for the GPU (`--no-frame-pixels`).
#[derive(Debug, Default, Clone, Copy)]
pub struct FieldWaits {
    /// Fields finished this way.
    pub fields: u64,
    /// Time spent in those waits, including the end-of-field submission.
    pub time: Duration,
    /// Non-blocking device polls made while waiting.
    pub polls: u64,
    /// Waits that polling did not finish and that fell through to a blocking wait.
    pub blocked: u64,
    /// Field ends one field behind the GPU ([`Renderer::lag_unread_fields`]) marked by the
    /// field's own last submission, and those that needed an empty submission because the
    /// field submitted nothing since the field before.
    pub own_marks: u64,
    pub empty_marks: u64,
}

#[derive(Clone, Copy)]
pub struct Options {
    pub scale: u32,
    pub efb_readbacks: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            scale: 1,
            efb_readbacks: true,
        }
    }
}

pub use blit::Presenter;

/// The CPU-path vertices and indices the renderer packs for `draw` when it starts a batch
/// (no wide-screen mapping, no anisotropy): the plan's vertex stride, the vertex bytes in that
/// layout, and the index bytes. For checking that draws reaching the renderer by different
/// routes give it the same vertices.
pub fn cpu_vertices(draw: &Draw) -> (usize, Vec<u8>, Vec<u8>) {
    let layout = Plan::new(draw, 1, 0, pipeline::Logic::default()).layout;
    let (mut vertices, mut indices) = (Vec::new(), Vec::new());
    geometry::append_cached(
        draw,
        &mut Default::default(),
        &mut vertices,
        &mut indices,
        layout,
        geometry::use_indices(draw, false),
    );
    (layout.stride(), vertices, indices)
}

pub struct Picture<B: Backend> {
    pub frame: Frame,
    texture: OwnedTexture<B>,
    presentation: Option<presentation::WindowPicture<B>>,
    #[cfg(feature = "record-ops")]
    pub(crate) record_id: u64,
}

impl<B: Backend> Clone for Picture<B> {
    fn clone(&self) -> Self {
        Self {
            frame: self.frame.clone(),
            texture: self.texture.clone(),
            presentation: self.presentation.clone(),
            #[cfg(feature = "record-ops")]
            record_id: self.record_id,
        }
    }
}

/// Textures for the host display. The original GPU picture remains a single guest field.
pub struct DisplayPicture<B: Backend> {
    top: OwnedTexture<B>,
    bottom: Option<OwnedTexture<B>>,
}

impl<B: Backend> Clone for DisplayPicture<B> {
    fn clone(&self) -> Self {
        Self {
            top: self.top.clone(),
            bottom: self.bottom.clone(),
        }
    }
}

pub use readback::DisplayRead;

/// The largest picture the pointer calibration can observe (spec 03c-pointer-auto §3).
const OBSERVED_PIXELS: usize = 430_000;

/// The whole number of pixels to average, each way, for a picture small enough to observe.
fn observed_reduction([width, height]: [usize; 2]) -> Option<usize> {
    (1..=8).find(|&n| {
        width.is_multiple_of(n)
            && height.is_multiple_of(n)
            && (width / n) * (height / n) <= OBSERVED_PIXELS
    })
}

impl<B: Backend> DisplayPicture<B> {
    /// A progressive picture from packed RGB rows: the software renderer's field, shown by
    /// the desktop window through the same presenter as the GPU renderer's.
    pub fn from_rgb(gfx: &B, size: [u32; 2], rgb: &[u8]) -> Self {
        let top = images::texture(gfx, size, 1, Roles::COPY_DEST | Roles::SAMPLED);
        let rgba: Vec<u8> = rgb
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|&[r, g, b]| [r, g, b, 255])
            .collect();
        images::write(gfx, &top, 0, size, &rgba);
        Self { top, bottom: None }
    }

    pub fn size(&self) -> [usize; 2] {
        [
            self.top.width() as usize,
            self.top.height() as usize * if self.bottom.is_some() { 2 } else { 1 },
        ]
    }

    /// Fits the actual assembled source to a physical output surface.
    pub fn viewport(
        &self,
        output: [u32; 2],
        wide: bool,
        fit: alchemii_render::display::Fit,
    ) -> [f32; 4] {
        alchemii_render::display::fit(
            output,
            if wide { [16, 9] } else { [4, 3] },
            self.size()[1] as u32,
            fit,
        )
        .map(|v| v as f32)
    }

    /// Copies only the displayed texture(s). Mapping completes asynchronously. A picture drawn
    /// at a higher scale is read at the size [`observed_size`](Self::observed_size) gives.
    pub fn observe(&self) -> Option<DisplayRead<B>> {
        readback::DisplayRead::new(self, observed_reduction(self.size())?)
    }

    /// The size [`observe`](Self::observe) reads the picture at.
    pub fn observed_size(&self) -> [usize; 2] {
        let size = self.size();
        size.map(|v| v / observed_reduction(size).unwrap_or(1))
    }

    /// The top field's texture, and the bottom field's when the picture is woven.
    pub fn textures(&self) -> (&OwnedTexture<B>, Option<&OwnedTexture<B>>) {
        (&self.top, self.bottom.as_ref())
    }
}

impl<B: Backend> Picture<B> {
    /// Assembles the latest display picture. An interlaced field needs a matching partner.
    pub fn for_display(&self, previous: Option<&Self>) -> Option<DisplayPicture<B>> {
        let texture = self.display_texture();
        if !self.frame.interlaced {
            return Some(DisplayPicture {
                top: texture.clone(),
                bottom: None,
            });
        }
        let previous = previous.filter(|previous| {
            self.frame.compatible_field(&previous.frame)
                && self.window_size() == previous.window_size()
                && self.is_widened() == previous.is_widened()
                && self.has_enhanced_image() == previous.has_enhanced_image()
        })?;
        let other = previous.display_texture();
        let (top, bottom) = if self.frame.even {
            (other, texture)
        } else {
            (texture, other)
        };
        Some(DisplayPicture {
            top: top.clone(),
            bottom: Some(bottom.clone()),
        })
    }

    fn display_texture(&self) -> &OwnedTexture<B> {
        self.presentation
            .as_ref()
            .map_or(&self.texture, presentation::WindowPicture::texture)
    }

    pub fn use_reference_image(&mut self) {
        self.presentation = None;
    }

    pub fn has_enhanced_image(&self) -> bool {
        matches!(
            self.presentation,
            Some(
                presentation::WindowPicture::Enhanced(_) | presentation::WindowPicture::Widened(_)
            )
        )
    }

    /// Indicates whether the window image uses the synthetic 16:9 geometry of 04c §2.3.
    pub fn is_widened(&self) -> bool {
        matches!(
            self.presentation,
            Some(presentation::WindowPicture::Widened(_))
        )
    }

    pub fn size(&self) -> [u32; 2] {
        [self.texture.width(), self.texture.height()]
    }

    /// Returns the window image size in host pixels before fitting it to the surface.
    pub fn window_size(&self) -> [u32; 2] {
        self.presentation.as_ref().map_or_else(
            || self.size(),
            |image| [image.texture().width(), image.texture().height()],
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Binding {
    image: u64,
    sampler: Sampling,
    replacement: u64,
}

struct BoundImage<B: Backend> {
    view: ImageView<B>,
    retained: bool,
}

struct ReplacementView<B: Backend> {
    id: u64,
    view: ImageView<B>,
    bytes: u64,
}

impl<B: Backend> Clone for ReplacementView<B> {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            view: self.view.clone(),
            bytes: self.bytes,
        }
    }
}

type ReplacementViews<B> = [Option<ReplacementView<B>>; 8];

struct ImageConfig {
    anisotropy: u8,
    samples: u32,
    width: u32,
    replacements: bool,
}

struct EfbWrite {
    pe: [u16; 5],
    address: u32,
    value: u32,
}

struct BatchDraw {
    elements: Range<u32>,
    indexed: bool,
    scissor: [u32; 4],
    state: usize,
}

struct BatchState {
    layout: geometry::Layout,
    uniform_offset: u32,
    bindings: [Binding; 8],
    pipelines: DrawPipelines,
}

struct DrawPipelines {
    general: bool,
    main: gfx::Pipeline,
    alpha: Option<gfx::Pipeline>,
    early: Option<gfx::Pipeline>,
    /// The depth test and write of the main, alpha and early pipelines.
    depth: [DepthState; 3],
    /// When none of them tests or writes depth (there is no early pipeline then): the main and
    /// alpha pipelines' descriptions, for a render pass without the depth buffer.
    depthless_plan: Option<(pipeline::Pipeline, Option<pipeline::Pipeline>)>,
    /// Those pipelines compiled, once a batch that uses no depth needs them.
    depthless: Option<(gfx::Pipeline, Option<gfx::Pipeline>)>,
}

thread_local! {
    /// Lists queued in batches and not yet submitted, on this thread. Released objects are let
    /// go only while there are none ([`owned::destroy_retired`]).
    static BATCHED_LISTS: Cell<usize> = const { Cell::new(0) };
}

/// Batches and draws small enough to look at every vertex for the area of their pass.
const MAX_BOUNDED_DRAWS: usize = 64;
const MAX_BOUNDED_ELEMENTS: usize = 64;

/// Work collected for one field's submission. A renderer and the window images that sample
/// its copies share one batch, so their work reaches the GPU in the order it was recorded,
/// as immediate submission would send it.
#[derive(Default)]
struct Batch {
    /// Finished work: on native back ends one list, which each piece of any renderer's work
    /// takes, extends and puts back; in the browser a list for each piece.
    lists: Vec<List>,
    /// Cleared lists, kept for their ring memory.
    spare: Vec<List>,
    /// Submissions of this batch so far, and the lists they carried.
    submits: u64,
    command_buffers: u64,
    /// The serial of the latest submission of this batch not yet taken as a field's end.
    last: Option<gfx::Serial>,
}

/// The list a renderer records into. Each finished piece of work is submitted at once, or queued in a batch submitted at the end of the field.
pub(crate) struct Submission<B: Backend> {
    gfx: B,
    list: List,
    pending: Option<Rc<RefCell<Batch>>>,
    /// `list` is the batch's, taken for a piece of work that is not finished.
    taken: bool,
    /// Vertex, index and uniform bytes this renderer queued in the batch since it was last
    /// submitted.
    queued_bytes: u64,
    submits: u64,
    command_buffers: u64,
    /// The serial of the latest immediate submission not yet taken as a field's end.
    last: Option<gfx::Serial>,
}

impl<B: Backend> Submission<B> {
    fn new(gfx: B) -> Self {
        Self {
            gfx,
            list: List::new(),
            pending: None,
            taken: false,
            queued_bytes: 0,
            submits: 0,
            command_buffers: 0,
            last: None,
        }
    }

    fn defer(&mut self) {
        self.pending.get_or_insert_with(Rc::default);
    }

    /// The list for a piece of work, which [`Self::push`] ends. Renderers sharing a batch record
    /// one after the other, never inside each other's pieces.
    pub(crate) fn list(&mut self) -> &mut List {
        if let Some(batch) = &self.pending
            && !self.taken
        {
            let mut batch = batch.borrow_mut();
            let last = if cfg!(target_arch = "wasm32") {
                None
            } else {
                batch.lists.pop()
            };
            self.list = last.unwrap_or_else(|| {
                BATCHED_LISTS.set(BATCHED_LISTS.get() + 1);
                batch.spare.pop().unwrap_or_default()
            });
            self.taken = true;
        }
        &mut self.list
    }

    /// Ends a piece of work recorded into [`Self::list`]: submits it, or leaves it in the batch.
    pub(crate) fn push(&mut self) {
        if let Some(batch) = &self.pending {
            if std::mem::take(&mut self.taken) {
                let mut batch = batch.borrow_mut();
                debug_assert!(
                    cfg!(target_arch = "wasm32") || batch.lists.is_empty(),
                    "two renderers recorded at once"
                );
                batch.lists.push(std::mem::take(&mut self.list));
            }
        } else {
            self.submits += 1;
            self.command_buffers += 1;
            self.last = Some(self.gfx.submit(&self.list));
            self.list.clear();
            if BATCHED_LISTS.get() == 0 {
                owned::destroy_retired(&self.gfx);
            }
        }
    }

    /// Submits the shared batch, including the work other renderers added to it.
    fn finish(&mut self) {
        debug_assert!(!self.taken, "submitted inside a piece of work");
        self.queued_bytes = 0;
        if let Some(batch) = &self.pending {
            let mut batch = batch.borrow_mut();
            if !batch.lists.is_empty() {
                let lists = std::mem::take(&mut batch.lists);
                batch.submits += 1;
                batch.command_buffers += lists.len() as u64;
                BATCHED_LISTS.set(BATCHED_LISTS.get() - lists.len());
                for mut list in lists {
                    batch.last = Some(self.gfx.submit(&list));
                    list.clear();
                    batch.spare.push(list);
                }
            }
        }
        if BATCHED_LISTS.get() == 0 {
            owned::destroy_retired(&self.gfx);
        }
    }

    /// The latest submission of this renderer's lists since the last call, batched (by any
    /// renderer sharing the batch) or immediate. Everything recorded before it reaches the GPU
    /// with it.
    #[cfg(not(target_arch = "wasm32"))]
    fn take_submitted(&mut self) -> Option<gfx::Serial> {
        let own = self.last.take();
        let batched = self
            .pending
            .as_ref()
            .and_then(|batch| batch.borrow_mut().last.take());
        batched.or(own)
    }

    /// Submissions and lists, immediate and batched.
    fn counts(&self) -> (u64, u64) {
        let (submits, command_buffers) = self.pending.as_ref().map_or((0, 0), |batch| {
            let batch = batch.borrow();
            (batch.submits, batch.command_buffers)
        });
        (
            self.submits + submits,
            self.command_buffers + command_buffers,
        )
    }
}

impl<B: Backend> Drop for Submission<B> {
    fn drop(&mut self) {
        // A dropped renderer discards its unsubmitted work; a shared batch keeps what it queued.
        if self.taken {
            BATCHED_LISTS.set(BATCHED_LISTS.get() - 1);
        }
        if let Some(batch) = &self.pending
            && Rc::strong_count(batch) == 1
        {
            let lists = std::mem::take(&mut batch.borrow_mut().lists);
            BATCHED_LISTS.set(BATCHED_LISTS.get() - lists.len());
        }
    }
}

pub struct Renderer<B: Backend> {
    gfx: B,
    submission: Submission<B>,
    options: Options,
    presentation: Option<Box<Renderer<B>>>,
    presentation_clears: Option<Vec<alchemii_render::Clear>>,
    widescreen: Option<Box<widescreen::Widescreen<B>>>,
    #[cfg(not(target_arch = "wasm32"))]
    texture_assets: Option<Box<texture_packs::Assets<B>>>,
    #[cfg(not(target_arch = "wasm32"))]
    field_lag: Option<readback::FieldLag>,
    // Native deferred submission: the batch also goes to the GPU at each presentation and
    // before a host surface shows a presented target.
    #[cfg(not(target_arch = "wasm32"))]
    batch_fields: bool,
    // Strips, fans and quads share vertices through indices even when their texture sampling
    // depends on gradients ([`Self::share_gradient_vertices`]).
    share_gradient_vertices: bool,
    // Triangle draws take the fast CPU transform ([`Self::set_fast_transform`]).
    fast_transform: bool,
    // Draws keep what the draw before worked out from unchanged registers, and fast draws
    // plan their pipelines only once something is left to draw ([`Self::set_draw_reuse`]).
    reuse_draws: bool,
    // The last draw's clip rectangle, with the XF-register and BP stamps and fast-transform
    // choice it came from.
    clip_rect: Option<([u64; 2], bool, [u32; 4])>,
    anisotropy: u8,
    msaa_valid: bool,
    formats: formats::Formats,
    /// Whether the back end applies logic operations to the pixels' bits.
    exact_logic: bool,
    reduced_msaa: [bool; 9],
    colour: OwnedTexture<B>,
    depth: OwnedTexture<B>,
    general: Option<general::General>,
    pipelines: FastMap<pipeline::Pipeline, gfx::Pipeline>,
    /// Pipelines that ignore depth, compiled for render passes without the depth buffer.
    depthless_pipelines: FastMap<pipeline::Pipeline, gfx::Pipeline>,
    /// The states whose pipelines this renderer compiled itself, for the shell to keep.
    descriptions: Vec<Vec<u32>>,
    #[cfg(not(target_arch = "wasm32"))]
    ahead: Option<ahead::Ahead>,
    shaders: FastMap<ShaderKey, gfx::Shader>,
    images: FastMap<u64, BoundImage<B>>,
    replacements: Option<FastMap<u64, ImageView<B>>>,
    image_bytes: u64,
    decoded: Contents<owned::ImageView<B>>,
    samplers: FastMap<Sampling, gfx::Sampler>,
    vertices: Vec<u8>,
    indices: Vec<u8>,
    uniforms: Vec<u8>,
    // The offsets of this batch's uniform blocks, by a hash of their bytes.
    uniform_blocks: FastMap<u64, usize>,
    uniform_stride: usize,
    draws: Vec<BatchDraw>,
    // Clears and direct EFB writes, each with the number of draw records before it: the pass
    // draws them in their place among the draws.
    fills: Vec<(usize, blit::Fill)>,
    batch_draw_count: usize,
    batch_states: Vec<BatchState>,
    last_state: Option<DrawState>,
    transform: alchemii_transform::TransformCache,
    stats: Statistics,
    clock: Option<Box<dyn Fn() -> Duration>>,
    diagnostic: Option<Diagnostic>,
    fog_range_reported: bool,
    blit: blit::Blitter<B>,
    pending_read: Option<readback::EfbRead<B>>,
    ready_read: Option<EfbSnapshot>,
    #[cfg(target_arch = "wasm32")]
    capture_buffer: Option<readback::Transfer<B>>,
    #[cfg(target_arch = "wasm32")]
    // The renderer owns fixed-size EFB textures. Completed transfers can serve both a guest
    // peek and a stale depth snapshot.
    efb_buffers: Option<readback::EfbRead<B>>,
    copy_reads: HashMap<alchemii_render::Range, readback::CopyRead<B>>,
    #[cfg(not(target_arch = "wasm32"))]
    early: early::Guess<readback::CopyRead<B>>,
    #[cfg(feature = "record-ops")]
    record: std::sync::Mutex<Option<Box<record::Log>>>,
}

impl<B: Backend> Drop for Renderer<B> {
    fn drop(&mut self) {
        // It may be compiling from one of the shaders let go here.
        #[cfg(not(target_arch = "wasm32"))]
        self.stop_compiling();
        let gfx = self.gfx.clone();
        let pipelines: Vec<_> = self
            .pipelines
            .drain()
            .chain(self.depthless_pipelines.drain())
            .map(|(_, pipeline)| pipeline)
            .collect();
        let samplers: Vec<_> = self.samplers.drain().map(|(_, sampler)| sampler).collect();
        let shaders: Vec<_> = self.shaders.drain().map(|(_, shader)| shader).collect();
        let general = self.general.take();
        owned::retire(Box::new(move || {
            for pipeline in pipelines {
                gfx.release_pipeline(pipeline);
            }
            for sampler in samplers {
                gfx.release_sampler(sampler);
            }
            for shader in shaders {
                gfx.destroy_shader(shader);
            }
            if let Some(general) = general {
                for (_, pipeline) in general.variants {
                    gfx.release_pipeline(pipeline);
                }
                if let Some(module) = general.module {
                    gfx.destroy_shader(module);
                }
            }
        }));
    }
}

impl<B: Backend> Renderer<B> {
    pub fn new(gfx: B, options: Options) -> Result<Self, String> {
        let renderer = Self::new_image(
            gfx,
            options,
            ImageConfig {
                anisotropy: 1,
                samples: 1,
                width: WIDTH.saturating_mul(options.scale),
                replacements: false,
            },
        )?;
        #[cfg(feature = "record-ops")]
        {
            *renderer.record.lock().expect("op log") =
                record::Log::open(options.scale, options.efb_readbacks);
        }
        Ok(renderer)
    }

    fn new_image(gfx: B, options: Options, config: ImageConfig) -> Result<Self, String> {
        let ImageConfig {
            anisotropy,
            samples,
            width,
            replacements,
        } = config;
        if !(1..=4).contains(&options.scale) {
            return Err("GPU scale must be between 1 and 4".into());
        }
        let size = [width, HEIGHT * options.scale];
        if size[0].max(size[1]) > gfx.limit(gfx::Limit::MaxTextureSize) {
            return Err("GPU texture limit is too small for the selected EFB scale".into());
        }
        let colour = OwnedTexture::new(
            &gfx,
            TextureDesc {
                samples,
                ..TextureDesc::new(
                    size[0],
                    size[1],
                    if samples == 1 {
                        Roles::TARGET | Roles::SAMPLED | Roles::COPY_SOURCE | Roles::ZEROED
                    } else {
                        Roles::TARGET | Roles::SAMPLED | Roles::ZEROED
                    },
                )
            },
        );
        let depth = OwnedTexture::new(
            &gfx,
            TextureDesc {
                samples,
                format: gfx::Format::Depth32f,
                ..TextureDesc::new(
                    size[0],
                    size[1],
                    if samples == 1 {
                        Roles::TARGET | Roles::COPY_SOURCE | Roles::SAMPLED | Roles::ZEROED
                    } else {
                        Roles::TARGET | Roles::ZEROED
                    },
                )
            },
        );
        let zero = images::texture(&gfx, [1, 1], 1, Roles::SAMPLED);
        let mut images = FastMap::default();
        images.insert(
            0,
            BoundImage {
                view: zero.view(),
                retained: false,
            },
        );
        let uniform_stride =
            UNIFORM_SIZE.next_multiple_of(gfx.limit(gfx::Limit::UniformAlignment) as usize);
        let exact_logic = gfx.caps().logic_op;
        let blit = blit::Blitter::new(&gfx, samples, width != WIDTH * options.scale);

        let default_sampling = Sampling::default();
        let mut samplers = FastMap::default();
        samplers.insert(default_sampling, default_sampling.sampler(&gfx));
        let minification = default_sampling.minification();
        samplers.insert(minification, minification.sampler(&gfx));

        Ok(Self {
            submission: Submission::new(gfx.clone()),
            gfx,
            options,
            presentation: None,
            presentation_clears: None,
            widescreen: None,
            #[cfg(not(target_arch = "wasm32"))]
            texture_assets: None,
            #[cfg(not(target_arch = "wasm32"))]
            field_lag: None,
            #[cfg(not(target_arch = "wasm32"))]
            batch_fields: false,
            share_gradient_vertices: false,
            fast_transform: false,
            reuse_draws: true,
            clip_rect: None,
            anisotropy,
            msaa_valid: true,
            formats: formats::Formats::default(),
            exact_logic,
            reduced_msaa: [false; 9],
            colour,
            depth,
            general: None,
            pipelines: FastMap::default(),
            depthless_pipelines: FastMap::default(),
            descriptions: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            ahead: None,
            shaders: FastMap::default(),
            images,
            replacements: replacements.then(FastMap::default),
            image_bytes: 0,
            decoded: Contents::new(),
            samplers,
            vertices: Vec::new(),
            indices: Vec::new(),
            uniforms: Vec::new(),
            uniform_blocks: FastMap::default(),
            uniform_stride,
            draws: Vec::new(),
            fills: Vec::new(),
            batch_draw_count: 0,
            batch_states: Vec::new(),
            last_state: None,
            transform: alchemii_transform::TransformCache::default(),
            stats: Statistics::default(),
            clock: None,
            diagnostic: None,
            fog_range_reported: false,
            blit,
            pending_read: None,
            ready_read: None,
            #[cfg(target_arch = "wasm32")]
            capture_buffer: None,
            #[cfg(target_arch = "wasm32")]
            efb_buffers: None,
            copy_reads: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            early: early::Guess::default(),
            #[cfg(feature = "record-ops")]
            record: std::sync::Mutex::new(None),
        })
    }

    /// The back end this renderer records for.
    pub fn backend(&self) -> &B {
        &self.gfx
    }

    #[cfg(target_arch = "wasm32")]
    pub fn defer_submissions(&mut self) {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.setting("defer_submissions", serde_json::Value::Null);
        }
        self.submission.defer();
    }

    #[cfg(target_arch = "wasm32")]
    pub fn submit_field(&mut self) {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.setting("submit_field", serde_json::Value::Null);
        }
        self.submission.finish();
        // The worker's other renderers submit as they record, so nothing is left unsubmitted.
        owned::destroy_retired(&self.gfx);
    }

    /// Collects a field's work and submits it together: at each presentation, before every
    /// read-back, before a host surface shows a presented target, and when a renderer's
    /// uploads reach `MAX_DEFERRED_UPLOAD`. On native back ends the work is one command
    /// buffer. A back end limits the submissions in flight, so with a submission per pass,
    /// recording waited for the GPU many times a field.
    /// Queue writes then run ahead of the whole batch, so the upload rings keep each draw
    /// batch in its own slice, and every texture written through the queue is a new one.
    /// The window image and synthetic widescreen renderers, now and later, join the same
    /// batch: their work samples this renderer's copies and stays in recording order.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn batch_field_submissions(&mut self) {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.setting("batch_field_submissions", serde_json::Value::Null);
        }
        self.submission.defer();
        self.batch_fields = true;
        if let Some(image) = self.presentation.as_deref_mut() {
            image.join_batch(&self.submission);
        }
        if let Some(wide) = self.widescreen.as_deref_mut() {
            for image in wide.images_mut() {
                image.join_batch(&self.submission);
            }
        }
    }

    /// Lets strips, fans and quads share their vertices through indices even when their texture
    /// sampling depends on gradients. Only for a backend whose texture gradients at an edge
    /// do not depend on whether its triangles share vertices: on Metal they can, and these
    /// draws keep independent vertices there. The window image and synthetic widescreen
    /// renderers, now and later, do the same.
    pub fn share_gradient_vertices(&mut self) {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.setting("share_gradient_vertices", serde_json::Value::Null);
        }
        self.share_gradient_vertices = true;
        if let Some(image) = self.presentation.as_deref_mut() {
            image.share_gradient_vertices();
        }
        if let Some(wide) = self.widescreen.as_deref_mut() {
            for image in wide.images_mut() {
                image.share_gradient_vertices();
            }
        }
    }

    /// Selects the fast CPU vertex transform for triangle draws:
    /// each vertex's position transformed straight to its device position, the triangles
    /// outside a clip plane or culled dropped before anything else is worked out, the clipping
    /// of the rest left to the GPU, positions not snapped to sixteenths of a pixel, and only the
    /// colours and coordinates the draw's shaders read worked out
    /// ([`alchemii_transform::TransformCache::emit_fast`]). Off, every draw keeps the exact
    /// transform. The window image and synthetic widescreen renderers, now and later, do the
    /// same; widescreen-mapped draws keep the exact transform.
    pub fn set_fast_transform(&mut self, enabled: bool) {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.setting("set_fast_transform", enabled.into());
        }
        if self.fast_transform == enabled {
            return;
        }
        self.fast_transform = enabled;
        if let Some(image) = self.presentation.as_deref_mut() {
            image.set_fast_transform(enabled);
        }
        if let Some(wide) = self.widescreen.as_deref_mut() {
            for image in wide.images_mut() {
                image.set_fast_transform(enabled);
            }
        }
    }

    /// Whether draws keep what the draw before worked out from registers that have not changed
    /// since (the clip rectangle, the transform's matrices and projection) and plan their
    /// pipelines only once the fast transform finds something to draw. On by default; off,
    /// every draw works everything out afresh, in the order it used to, for tests that compare
    /// the two.
    pub fn set_draw_reuse(&mut self, enabled: bool) {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.setting("set_draw_reuse", enabled.into());
        }
        self.reuse_draws = enabled;
        self.clip_rect = None;
        self.transform.set_setup_reuse(enabled);
        if let Some(image) = self.presentation.as_deref_mut() {
            image.set_draw_reuse(enabled);
        }
        if let Some(wide) = self.widescreen.as_deref_mut() {
            for image in wide.images_mut() {
                image.set_draw_reuse(enabled);
            }
        }
    }

    /// Adds this window image's command buffers to `owner`'s batch, if it has one.
    #[cfg(not(target_arch = "wasm32"))]
    fn join_batch(&mut self, owner: &Submission<B>) {
        if let Some(batch) = &owner.pending {
            self.submission.pending = Some(Rc::clone(batch));
            self.batch_fields = true;
        }
    }

    /// Sends a batched field to the GPU before anything outside the batch must see it.
    fn submit_batch(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if self.batch_fields {
            self.submission.finish();
        }
    }

    pub fn set_clock(&mut self, clock: impl Fn() -> Duration + 'static) {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.setting("set_clock", serde_json::Value::Null);
        }
        self.clock = Some(Box::new(clock));
    }

    pub fn set_diagnostic(&mut self, diagnostic: impl FnMut(&str) + 'static) {
        self.diagnostic = Some(Box::new(diagnostic));
    }

    /// Counts queue submissions of every renderer sharing this one's batch.
    pub fn statistics(&self) -> Statistics {
        let (submits, command_buffers) = self.submission.counts();
        Statistics {
            submits,
            command_buffers,
            transform: self.transform.statistics(),
            #[cfg(not(target_arch = "wasm32"))]
            early_reads: self.early.stats,
            ..self.stats
        }
    }

    pub fn push(&mut self, command: Command) -> Option<Picture<B>> {
        self.push_for_window(command, WindowField::default())
    }

    /// Submits a command with optional host scanout metadata (04c §2.1–2.3).
    pub fn push_for_window(
        &mut self,
        #[allow(unused_mut)] mut command: Command,
        field: WindowField,
    ) -> Option<Picture<B>> {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.push(&mut command, field);
        }
        #[allow(unused_mut)]
        let mut picture = self.push_for_window_unrecorded(command, field);
        #[cfg(feature = "record-ops")]
        if let (Some(log), Some(picture)) = (
            self.record.lock().expect("op log").as_deref_mut(),
            &mut picture,
        ) {
            picture.record_id = log.picture();
        }
        picture
    }

    fn push_for_window_unrecorded(
        &mut self,
        command: Command,
        field: WindowField,
    ) -> Option<Picture<B>> {
        match command {
            Command::LiveCopyGenerations(generations) => {
                if let Some(wide) = &mut self.widescreen {
                    wide.retain_live_producers(generations);
                }
            }
            Command::Reset => {
                self.presentation_clears = None;
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(assets) = &mut self.texture_assets {
                    assets.reset();
                }
                if let Some(wide) = &mut self.widescreen {
                    wide.reset();
                }
                if let Some(image) = &mut self.presentation {
                    image.push(Command::Reset);
                }
                self.flush_for(FlushCause::Reset);
                self.drop_texture_bindings();
                self.decoded.clear();
                self.pending_read = None;
                #[cfg(target_arch = "wasm32")]
                {
                    self.efb_buffers = None;
                }
                self.ready_read = None;
                self.copy_reads.clear();
                #[cfg(not(target_arch = "wasm32"))]
                self.early.clear();
                self.blit.reset(
                    &mut self.submission,
                    blit::Target {
                        colour: self.colour.id,
                        depth: self.depth.id,
                        scale: self.options.scale,
                    },
                );
                self.msaa_valid = true;
                self.formats = formats::Formats::default();
            }
            Command::Draw(draw) => self.draw(&draw),
            Command::Copy(copy) => {
                // A batch of fills alone stays queued for the next render pass when none of
                // them changes what the copy reads: the depth or the colour, within the copy's
                // rectangle and its rows of filter taps above and below.
                let reads_depth = copy.state.bp(0x43) & 7 == 3;
                let alchemii_render::Rect {
                    x,
                    y,
                    width,
                    height,
                } = copy.rect;
                let s = self.options.scale;
                let footprint = [x * s, y.saturating_sub(1) * s, width * s, (height + 2) * s];
                if self.draws.is_empty()
                    && self
                        .fills
                        .iter()
                        .all(|(_, fill)| fill.spares(reads_depth, footprint))
                {
                    self.last_state = None;
                } else {
                    self.flush_for(FlushCause::Copy);
                }
                self.blit.copy(
                    &mut self.submission,
                    Target {
                        colour: self.colour.id,
                        depth: self.depth.id,
                        scale: self.options.scale,
                    },
                    &copy,
                    copy.pending_ram,
                );
                #[cfg(not(target_arch = "wasm32"))]
                self.read_early(&copy);
                self.copy_presentation(&copy);
                self.copy_widescreen(&copy);
            }
            Command::ReleaseCopy(range) => {
                self.copy_reads.remove(&range);
                self.blit.release_copy(range);
            }
            Command::Clear(clear) => {
                if let Some(clears) = &mut self.presentation_clears
                    && clear.format != 3
                    && clear.colour_mask
                    && clear.alpha_mask
                    && clear.depth.is_some()
                {
                    let covers = |outer: alchemii_render::Rect, inner: alchemii_render::Rect| {
                        outer.x <= inner.x
                            && outer.y <= inner.y
                            && outer.x + outer.width >= inner.x + inner.width
                            && outer.y + outer.height >= inner.y + inner.height
                    };
                    clears.retain(|previous| !covers(clear.rect, previous.rect));
                    if !clears
                        .iter()
                        .any(|previous| covers(previous.rect, clear.rect))
                    {
                        clears.push(clear);
                    }
                }
                if clear.colour_mask && clear.format != 3 {
                    self.formats
                        .wrote(clear.rect, formats::word_format(clear.format));
                }
                if let Some(wide) = &mut self.widescreen {
                    wide.clear(clear);
                }
                if let Some(image) = &mut self.presentation {
                    image.push(Command::Clear(clear));
                }
                if self.depth.sample_count() > 1
                    && clear.rect.x == 0
                    && clear.rect.y == 0
                    && clear.rect.width >= WIDTH
                    && clear.rect.height >= HEIGHT
                    && clear.format != 3
                    && clear.colour_mask
                    && clear.alpha_mask
                    && clear.depth.is_some()
                {
                    self.msaa_valid = true;
                }
                let fill = self.blit.clear(
                    self.depth.sample_count(),
                    self.options.scale,
                    clear,
                    gfx::CompareFunction::Always,
                );
                self.queue_fill(fill);
            }
            Command::Write {
                state,
                pe,
                address,
                value,
            } => {
                if let Some(image) = &mut self.presentation {
                    image.write(state.bp(0x43) & 7, EfbWrite { pe, address, value });
                }
                self.write(state.bp(0x43) & 7, EfbWrite { pe, address, value });
                if let Some(wide) = &mut self.widescreen {
                    wide.poke();
                }
            }
            Command::Present(present) => {
                // The picture comes from EFB copies, which flushed the draws before them, so
                // the draws since stay in the batch and share the next field's render pass.
                let picture = self.picture(present, field);
                // The picture's textures go to the GPU before a host thread presents them.
                self.submit_batch();
                return Some(picture);
            }
        }
        None
    }

    fn write(&mut self, format: u32, write: EfbWrite) {
        let fill = self
            .blit
            .write(self.depth.sample_count(), self.options.scale, format, write);
        self.queue_fill(fill);
    }

    /// Adds a clear or direct EFB write to the batch after the draws so far. The pass that
    /// draws them draws it in its place, so it changes the EFB exactly as a render pass of its
    /// own between them would.
    fn queue_fill(&mut self, fill: Option<blit::Fill>) {
        let Some(fill) = fill else { return };
        if self.draws.len() + self.fills.len() >= MAX_BATCH {
            self.flush_for(FlushCause::DrawLimit);
        }
        self.stats.flushes.fills += 1;
        self.fills.push((self.draws.len(), fill));
    }

    /// Presents into the whole of `target`.
    pub fn present_to(&mut self, picture: &Picture<B>, target: &OwnedTexture<B>) {
        let viewport = [0., 0., target.width() as f32, target.height() as f32];
        self.present_in(picture, target.id, target.format(), viewport);
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.present_to(picture.record_id, target);
        }
    }

    /// Queues host display work alongside the commands that produced the field textures.
    /// A batched field is submitted with it, before the caller presents the target.
    /// `viewport` is `[x, y, width, height]` in target pixels, the whole target included.
    pub fn present_display(
        &mut self,
        picture: &DisplayPicture<B>,
        target: gfx::Texture,
        format: gfx::Format,
        viewport: [f32; 4],
    ) {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.unsupported("present_display");
        }
        self.blit
            .presenter
            .display(self.submission.list(), picture, target, format, viewport);
        self.submission.push();
        self.submit_batch();
    }

    /// Presents into `viewport` (`[x, y, width, height]` in target pixels), clearing the
    /// rest of the target to black.
    pub fn present_in(
        &mut self,
        picture: &Picture<B>,
        target: gfx::Texture,
        format: gfx::Format,
        viewport: [f32; 4],
    ) {
        self.blit.present(
            &mut self.submission,
            picture
                .presentation
                .as_ref()
                .map_or(&picture.texture, |image| image.texture()),
            target,
            format,
            viewport,
        );
        self.submit_batch();
    }

    /// Offscreen capture may wait for the GPU.
    pub fn capture(&self, picture: Picture<B>) -> Result<Frame, String> {
        #[cfg(feature = "record-ops")]
        let id = picture.record_id;
        let result = readback::capture(picture, readback::CaptureWait::Block);
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.capture(record::CAPTURE, id, &result);
        }
        result
    }

    /// Captures a native offscreen frame, polling for the readback before blocking.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn capture_polled(&self, picture: Picture<B>) -> Result<Frame, String> {
        #[cfg(feature = "record-ops")]
        let id = picture.record_id;
        let result = readback::capture(picture, readback::CaptureWait::Poll);
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.capture(record::CAPTURE, id, &result);
        }
        result
    }

    /// Finishes a native offscreen field for runs that never look at the pixels. Keeps the
    /// field's numbers and size; its `rgb` is empty.
    ///
    /// By default the field waits until the GPU has finished it. After
    /// [`Self::lag_unread_fields`] it waits only for the field before it.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn finish_without_pixels(&mut self, picture: Picture<B>) -> Frame {
        #[cfg(feature = "record-ops")]
        let id = picture.record_id;
        let frame = self.finish_without_pixels_unrecorded(picture);
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.capture(record::FINISH_WITHOUT_PIXELS, id, &Ok(frame.clone()));
        }
        frame
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn finish_without_pixels_unrecorded(&mut self, picture: Picture<B>) -> Frame {
        let waits = &mut self.stats.field_waits;
        match &mut self.field_lag {
            Some(lag) => {
                let submitted = self.submission.take_submitted();
                lag.finish(submitted, picture, waits)
            }
            None => readback::finish_without_pixels(picture, waits),
        }
    }

    /// Lets [`Self::finish_without_pixels`] return while the GPU still renders the field,
    /// waiting instead for the field before it. The GPU then works on one field while the
    /// caller encodes the next. Call [`Self::finish_unread_fields`] before the device goes away.
    /// Reads of GPU results wait for their own submissions, which come after every field.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn lag_unread_fields(&mut self) {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.setting("lag_unread_fields", serde_json::Value::Null);
        }
        self.field_lag.get_or_insert_with(Default::default);
    }

    /// Waits until the GPU has finished every field passed to [`Self::finish_without_pixels`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn finish_unread_fields(&mut self) {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.setting("finish_unread_fields", serde_json::Value::Null);
        }
        if let Some(lag) = &mut self.field_lag {
            lag.drain(&self.gfx, &mut self.stats.field_waits);
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub async fn capture_async(&mut self, picture: Picture<B>) -> Result<Frame, String> {
        readback::capture_async(picture, &mut self.capture_buffer).await
    }

    #[cfg(target_arch = "wasm32")]
    pub async fn read_efb_now(&mut self) -> Result<EfbSnapshot, String> {
        self.flush_for(FlushCause::Readback);
        self.submission.finish();
        readback::EfbRead::exact(
            &self.colour,
            &self.depth,
            self.options.scale,
            &mut self.efb_buffers,
        )
        .await
    }

    #[cfg(target_arch = "wasm32")]
    pub async fn read_copy_now(
        &mut self,
        range: alchemii_render::Range,
    ) -> Result<alchemii_render::CopyPixels, String> {
        self.submission.finish();
        if let Some(read) = self.copy_reads.remove(&range)
            && let Ok(pixels) = read.exact().await
        {
            return Ok(pixels);
        }
        // The machine makes room for new RAM copies by reading the oldest
        // pending generation first. During a burst, include its successors in
        // the same submission. ReleaseCopy and Reset invalidate the snapshots
        // before another generation can reuse the range. Never advance the guest or
        // queue another display field while waiting for a read.
        let scale = self.options.scale;
        let mut pending = self.blit.pending_copies();
        if self.copy_reads.len() < 7
            && let Some(first) = pending.next()
            && first.0 == range
            && [first.1.width(), first.1.height()] == first.2.map(|n| n * scale)
        {
            let others = pending
                .take(7 - self.copy_reads.len())
                .filter(|(key, texture, size)| {
                    !self.copy_reads.contains_key(key)
                        && [texture.width(), texture.height()] == size.map(|n| n * scale)
                        && texture.width().next_multiple_of(64) * texture.height() <= 256 * 1024
                });
            let mut batch =
                readback::CopyRead::batch(&self.gfx, std::iter::once(first).chain(others), scale)
                    .await?
                    .into_iter();
            let (_, requested) = batch
                .next()
                .ok_or("missing requested copy in GPU readback batch")?;
            self.copy_reads.extend(batch);
            return requested.exact().await;
        }
        let (texture, size) = self
            .blit
            .retained_copy(range, true)
            .ok_or_else(|| format!("GPU copy at {:#010x} is unavailable", range.address))?;
        if [texture.width(), texture.height()] != size.map(|n| n * self.options.scale) {
            return Err("GPU copy was clipped by the texture size limit".into());
        }
        readback::CopyRead::batch(&self.gfx, std::iter::once((range, texture, size)), scale)
            .await?
            .pop()
            .ok_or("missing GPU readback")?
            .1
            .exact()
            .await
    }

    /// Enqueue a snapshot if the previous request has finished.
    pub fn request_readback(&mut self) -> bool {
        self.flush_for(FlushCause::Readback);
        self.submission.finish();
        self.poll_readback();
        if self.pending_read.is_some() {
            return false;
        }
        #[cfg(target_arch = "wasm32")]
        if let Some(mut read) = self.efb_buffers.take() {
            read.submit(&self.colour, &self.depth);
            self.pending_read = Some(read);
            return true;
        }
        self.pending_read = Some(readback::EfbRead::new(&self.colour, &self.depth));
        true
    }

    pub fn poll_readback(&mut self) {
        if let Some(pending) = &mut self.pending_read {
            self.gfx.poll(false);
            if let Some(snapshot) = pending.completed(self.options.scale) {
                if snapshot.is_some() {
                    self.ready_read = snapshot;
                    #[cfg(target_arch = "wasm32")]
                    {
                        self.efb_buffers = self.pending_read.take();
                    }
                }
                self.pending_read = None;
            }
        }
    }

    /// Read the EFB as every command so far left it, waiting for the GPU. Native shells only.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn read_efb_wait(&mut self) -> Option<EfbSnapshot> {
        let snapshot = self.read_efb_wait_unrecorded();
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.efb(record::READ_EFB, snapshot.as_ref().map(EfbSnapshot::raw));
        }
        snapshot
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn read_efb_wait_unrecorded(&mut self) -> Option<EfbSnapshot> {
        self.flush_for(FlushCause::Readback);
        self.submission.finish();
        let mut read = readback::EfbRead::new(&self.colour, &self.depth);
        let scale = self.options.scale;
        readback::wait_for(&self.gfx, || read.completed(scale)).flatten()
    }

    /// Read a retained copy back, waiting for the GPU. Native shells only.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn read_copy_wait(
        &mut self,
        range: alchemii_render::Range,
    ) -> Option<alchemii_render::CopyPixels> {
        let pixels = self.read_copy_wait_unrecorded(range);
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.copy(range, pixels.as_ref());
        }
        pixels
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn read_copy_wait_unrecorded(
        &mut self,
        range: alchemii_render::Range,
    ) -> Option<alchemii_render::CopyPixels> {
        self.submission.finish();
        let (texture, size) = self.blit.retained_copy(range, true)?;
        if [texture.width(), texture.height()] != size.map(|n| n * self.options.scale) {
            return None;
        }
        let read = self
            .early
            .asked(range)
            .unwrap_or_else(|| readback::CopyRead::new(texture, size, self.options.scale));
        readback::wait_for(&self.gfx, || read.completed()).flatten()
    }

    /// Submits the read of a new copy with it when the machine has been asking for the copies
    /// before it.
    #[cfg(not(target_arch = "wasm32"))]
    fn read_early(&mut self, copy: &alchemii_render::Copy) {
        let Some(range) = copy.range else { return };
        if !self.early.copied(range) {
            return;
        }
        self.submission.finish();
        if let Some((texture, size)) = self.blit.retained_copy(range, true)
            && [texture.width(), texture.height()] == size.map(|n| n * self.options.scale)
        {
            let read = readback::CopyRead::new(texture, size, self.options.scale);
            self.early.started(range, read);
        }
    }

    pub fn take_readback(&mut self) -> Option<EfbSnapshot> {
        self.poll_readback();
        let snapshot = self.ready_read.take();
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.efb(
                record::TAKE_READBACK,
                snapshot.as_ref().map(EfbSnapshot::raw),
            );
        }
        snapshot
    }

    pub fn request_copy(&mut self, range: alchemii_render::Range) {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.range(record::REQUEST_COPY, range);
        }
        self.submission.finish();
        let include_frames = cfg!(target_arch = "wasm32");
        if self.copy_reads.len() < 8
            && let Some((texture, size)) = self.blit.retained_copy(range, include_frames)
            && texture.width() == size[0] * self.options.scale
            && texture.height() == size[1] * self.options.scale
        {
            self.copy_reads
                .entry(range)
                .or_insert_with(|| readback::CopyRead::new(texture, size, self.options.scale));
        }
    }

    pub fn take_copies(&mut self) -> Vec<(alchemii_render::Range, alchemii_render::CopyPixels)> {
        let ready = self.take_copies_unrecorded();
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.copies(&ready);
        }
        ready
    }

    fn take_copies_unrecorded(
        &mut self,
    ) -> Vec<(alchemii_render::Range, alchemii_render::CopyPixels)> {
        let mut ready = Vec::new();
        if !self.copy_reads.is_empty() {
            self.gfx.poll(false);
            self.copy_reads
                .retain(|range, read| match read.completed() {
                    None => true,
                    Some(result) => {
                        if let Some(result) = result {
                            ready.push((*range, result));
                        }
                        false
                    }
                });
        }
        ready
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn uses_retained_copy(&self, image: &alchemii_render::Image) -> bool {
        self.images.get(&image.id).map_or_else(
            || self.blit.samples_copy(image, self.options.scale),
            |bound| bound.retained,
        )
    }

    pub fn draw(&mut self, draw: &Draw) {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.draw(draw, None);
        }
        #[cfg(not(target_arch = "wasm32"))]
        let replacements = self.texture_assets.take().map(|mut assets| {
            let replacements = assets.observe(self, draw);
            self.texture_assets = Some(assets);
            replacements
        });
        #[cfg(target_arch = "wasm32")]
        let replacements: Option<ReplacementViews<B>> = None;
        self.draw_image(draw, None, None, None);
        if self.presentation.is_none() && self.widescreen.is_none() {
            return;
        }
        let guest = presentation::GuestTextures::Live {
            copies: &self.blit,
            views: &self.images,
        };
        if let Some(image) = &mut self.presentation {
            image.draw_image(draw, Some(&guest), replacements.as_ref(), None);
        }
        if let Some(wide) = &mut self.widescreen {
            wide.draw(draw, &guest, replacements);
        }
    }

    /// Draw the draws that `counts` divides the vertices of `draw` into, which share everything
    /// else, as [`Self::draw`] would one by one. Returns false, having drawn nothing, when they
    /// have to be drawn that way.
    pub fn draw_run(&mut self, draw: &Draw, counts: &[u16]) -> bool {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.draw(draw, Some(counts));
        }
        let drawn = self.draw_run_unrecorded(draw, counts);
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.json(record::EXPECT_JSON, &serde_json::json!({ "drawn": drawn }));
        }
        drawn
    }

    fn draw_run_unrecorded(&mut self, draw: &Draw, counts: &[u16]) -> bool {
        self.merges_runs(draw.primitive) && self.draw_shared(draw, counts, None, None, None)
    }

    /// Whether [`Self::draw_run`] may draw runs of `primitive` with the settings as they are.
    pub fn merges_runs(&self, primitive: alchemii_gx::Primitive) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if self.texture_assets.is_some() {
            return false;
        }
        self.fast_transform
            && self.reuse_draws
            && self.presentation.is_none()
            && self.widescreen.is_none()
            && geometry::fast_primitive(primitive)
    }

    fn draw_image(
        &mut self,
        draw: &Draw,
        guest_textures: Option<&presentation::GuestTextures<'_, B>>,
        replacements: Option<&ReplacementViews<B>>,
        wide: Option<widescreen::Mapping>,
    ) {
        self.draw_shared(draw, &[], guest_textures, replacements, wide);
    }

    /// A draw, or with `counts` a run of them. Returns false if a run has to be drawn one by
    /// one; nothing is drawn then.
    fn draw_shared(
        &mut self,
        draw: &Draw,
        counts: &[u16],
        guest_textures: Option<&presentation::GuestTextures<'_, B>>,
        replacements: Option<&ReplacementViews<B>>,
        wide: Option<widescreen::Mapping>,
    ) -> bool {
        let draws = counts.len().max(1) as u64;
        self.stats.draws += draws;
        let scale = self.options.scale;
        // The fast CPU transform leaves clipping to the GPU, which clips to the EFB rather than
        // to the GX viewport, so the draw's scissor keeps it inside the viewport too.
        let fast =
            self.fast_transform && wide.is_none() && geometry::fast_primitive(draw.primitive);
        let [x, y, width, height] = match wide {
            Some(wide) => wide.scissor(geometry::scissor(&draw.state), &draw.state, scale),
            None => {
                // The rectangle comes from the BP scissor and the XF viewport alone.
                let versions = draw.state.bank_versions();
                let key = [versions[5], versions[6]];
                match self.clip_rect {
                    Some((stamps, was_fast, rect))
                        if self.reuse_draws && stamps == key && was_fast == fast =>
                    {
                        self.stats.draw_reuses += 1;
                        rect
                    }
                    _ => {
                        let scissor = geometry::scissor(&draw.state);
                        let rect = [
                            scissor.x * scale,
                            scissor.y * scale,
                            scissor.width * scale,
                            scissor.height * scale,
                        ];
                        let rect = if fast {
                            geometry::within_viewport(rect, &draw.state, scale)
                        } else {
                            rect
                        };
                        self.clip_rect = Some((key, fast, rect));
                        rect
                    }
                }
            }
        };
        if width == 0 || height == 0 {
            return true;
        }
        // Merged draws cost nothing more to record, so the limit counts draw records.
        if self.draws.len() + self.fills.len() >= MAX_BATCH {
            self.flush_for(FlushCause::DrawLimit);
        } else if self.vertices.len() + self.indices.len() > 32 * 1024 * 1024 {
            self.flush_for(FlushCause::UploadLimit);
        }
        let mode = draw.state.bp(0x41);
        let bitwise = formats::bitwise_logic(mode).is_some();
        let changes_state = bitwise
            || !self
                .last_state
                .as_ref()
                .is_some_and(|state| state.matches(draw))
            || self.batch_states.last().is_some_and(|state| {
                replacements.is_some_and(|views| {
                    state.bindings.iter().zip(views).any(|(binding, view)| {
                        binding.replacement != view.as_ref().map_or(0, |view| view.id)
                    })
                })
            });
        // The fast transform's position pass needs no vertex layout, so it runs first: a draw
        // it leaves nothing of (a culled or clipped-away one) neither plans its pipelines nor
        // pads the vertices.
        let pass = (fast && self.reuse_draws)
            .then(|| geometry::begin_fast_run(draw, counts, &mut self.transform));
        if !counts.is_empty() && pass == Some(FastPass::Exact) {
            self.stats.draws -= draws;
            return false;
        }
        if let Some(FastPass::Done(_)) = pass {
            if changes_state {
                self.stats.flushes.empty_plans += 1;
                self.stats.flushes.deferred_empty_plans += 1;
            }
            return true;
        }
        // A draw that changes state plans its pipelines before its vertices are packed: the
        // plan chooses the vertex layout.
        let plan = changes_state.then(|| {
            let mut plan = self.plan(draw, bitwise);
            self.select_pipeline(&mut plan, draw);
            plan
        });
        let layout = plan.as_ref().map_or_else(
            || {
                self.batch_states
                    .last()
                    .expect("a draw matching the last state has that state in the batch")
                    .layout
            },
            |plan| plan.layout,
        );
        let stride = layout.stride();
        let unaligned = self.vertices.len();
        let first_vertex = geometry::align(&mut self.vertices, stride);
        let padding = (self.vertices.len() - unaligned) as u64;
        let first_index = self.indices.len();
        let shared_vertices = geometry::use_indices(draw, self.share_gradient_vertices);
        if let Some(pass) = pass {
            geometry::finish_fast(
                draw,
                pass,
                &mut self.transform,
                &mut self.vertices,
                &mut self.indices,
                layout,
                shared_vertices,
            );
        } else if fast {
            geometry::append_fast(
                draw,
                &mut self.transform,
                &mut self.vertices,
                &mut self.indices,
                layout,
                shared_vertices,
            );
        } else if let Some(wide) = wide {
            geometry::append_mapped_cached(
                draw,
                &mut self.transform,
                &mut self.vertices,
                &mut self.indices,
                Some((
                    wide.viewport(&draw.state),
                    self.colour.width() as f32 / scale as f32,
                )),
                layout,
                shared_vertices,
            );
        } else {
            geometry::append_cached(
                draw,
                &mut self.transform,
                &mut self.vertices,
                &mut self.indices,
                layout,
                shared_vertices,
            );
        }
        let end_vertex = geometry::vertex_count(&self.vertices, stride);
        if end_vertex == first_vertex {
            // An empty draw leaves no padding, the same whether or not its plan was deferred.
            self.vertices.truncate(unaligned);
            if plan.is_some() {
                self.stats.flushes.empty_plans += 1;
            }
            return true;
        }
        self.stats.flushes.padding_bytes += padding;
        self.stats.flushes.vertices += u64::from(end_vertex - first_vertex);
        let indexed = self.indices.len() != first_index;
        let elements = if indexed {
            (first_index / size_of::<u32>()) as u32..(self.indices.len() / size_of::<u32>()) as u32
        } else {
            first_vertex..end_vertex
        };
        if let Some(plan) = plan {
            let batch_state = self.prepare_draw(draw, guest_textures, replacements, plan);
            self.batch_states.push(batch_state);
            self.last_state.get_or_insert_default().update(draw);
        }
        let state = self.batch_states.len() - 1;
        let scissor = [x, y, width, height];
        let pipelines = &self.batch_states[state].pipelines;
        self.stats.general_draws += u64::from(pipelines.general);
        // Single-pass triangle lists can keep their original primitive order in one range.
        if pipelines.early.is_none()
            && pipelines.alpha.is_none()
            && self
                .fills
                .last()
                .is_none_or(|&(before, _)| before != self.draws.len())
            && let Some(previous) = self.draws.last_mut()
            && previous.state == state
            && previous.scissor == scissor
            && previous.indexed == indexed
            && previous.elements.end == elements.start
        {
            previous.elements.end = elements.end;
        } else {
            self.draws.push(BatchDraw {
                elements,
                indexed,
                scissor,
                state,
            });
        }
        self.batch_draw_count += draws as usize;
        if self.image_bytes > BINDING_BYTES {
            self.flush_for(FlushCause::ImageLimit);
        }
        true
    }

    /// The draw's pipelines, given the pixels it finds. Notes the format it leaves them in.
    fn plan(&mut self, draw: &Draw, bitwise: bool) -> Plan {
        let control = draw.state.bp(0x43);
        let format = formats::word_format(control);
        let mut repack = false;
        if bitwise {
            repack = format.is_some()
                && self
                    .formats
                    .under(draw)
                    .is_some_and(|stored| format != Some(stored));
        } else if formats::writes_colour(draw.state.bp(0x41)) && control & 7 != 3 {
            self.formats.wrote(geometry::scissor(&draw.state), format);
        }
        let logic = pipeline::Logic {
            exact: self.exact_logic,
            repack,
        };
        Plan::new(draw, self.anisotropy, self.anisotropic_maps(draw), logic)
    }

    /// The draw's texture maps that are filtered anisotropically.
    fn anisotropic_maps(&self, draw: &Draw) -> u8 {
        if self.anisotropy > 1 {
            mipmapped_linear(draw)
        } else {
            0
        }
    }

    fn prepare_draw(
        &mut self,
        draw: &Draw,
        guest_textures: Option<&presentation::GuestTextures<'_, B>>,
        replacements: Option<&ReplacementViews<B>>,
        plan: Plan,
    ) -> BatchState {
        let bp = |index| draw.state.bp(index);
        let mut sizes = [[1; 2]; 8];
        let mut replaced = 0;
        let bindings = std::array::from_fn(|map| {
            let mut binding = Binding {
                image: 0,
                sampler: Sampling::default(),
                replacement: 0,
            };
            if let Some(image) = &draw.images[map] {
                let unit = (map / 4 * 32 + map % 4) as u8;
                sizes[map] = image.size;
                binding.sampler = Sampling::new(bp(0x80 + unit), bp(0x84 + unit));
                binding.image = image.id;
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.images.entry(binding.image)
                {
                    let retained = match guest_textures {
                        Some(guest) => guest.retained(map, image),
                        None => self.blit.sample_texture(
                            &mut self.submission,
                            image,
                            self.options.scale,
                        ),
                    };
                    let from_copy = retained.is_some();
                    let view = retained
                        .or_else(|| guest_textures.and_then(|guest| guest.uploaded(image.id)));
                    let view = view.unwrap_or_else(|| {
                        self.decoded
                            .resolve(image, |image| images::upload(&self.gfx, image))
                    });
                    entry.insert(BoundImage {
                        view,
                        retained: from_copy,
                    });
                    self.stats.flushes.image_binds += 1;
                    self.image_bytes += u64::from(image.size[0]) * u64::from(image.size[1]) * 6;
                }
                if let Some(replacement) = replacements.and_then(|views| views[map].as_ref())
                    && let Some(replacements) = &mut self.replacements
                {
                    binding.replacement = replacement.id;
                    replaced |= 1 << map;
                    replacements.entry(replacement.id).or_insert_with(|| {
                        self.image_bytes += replacement.bytes;
                        replacement.view.clone()
                    });
                }
            }
            for sampling in [binding.sampler, binding.sampler.minification()] {
                self.samplers
                    .entry(sampling)
                    .or_insert_with(|| sampling.sampler(&self.gfx));
            }
            binding
        });
        let mut block = [0; alchemii_shader::GENERAL_SIZE];
        let bytes: &mut [u8; UNIFORM_SIZE] = (&mut block[..UNIFORM_SIZE])
            .try_into()
            .expect("uniform prefix");
        uniforms(
            &bp,
            draw.colours,
            draw.constants,
            sizes,
            self.options.scale as f32,
            bytes,
        );
        destination_alpha(bytes, bp(0x42) as u8);
        if replaced != 0 {
            replacement_maps(bytes, replaced);
        }
        lod_biases(
            bytes,
            std::array::from_fn(|map| {
                let unit = (map / 4 * 32 + map % 4) as u8;
                (bp(0x80 + unit) >> 9) as i8 >> 1
            }),
        );
        let bytes = if plan.general {
            alchemii_shader::general_program(
                plan.main.shader().0,
                plan.main.shader().1,
                &mut block,
            );
            block.as_slice()
        } else {
            &block[..UNIFORM_SIZE]
        };
        // A pipeline or texture binding can change without changing the uniform bytes.
        let previous = self
            .batch_states
            .last()
            .map(|state| state.uniform_offset as usize);
        let offset = if let Some(offset) = previous
            && self.uniforms[offset..offset + bytes.len()] == *bytes
        {
            offset
        } else {
            // States often return to one used earlier in the batch.
            let key = FastBuildHasher.hash_one(bytes);
            match self.uniform_blocks.get(&key) {
                Some(&offset) if self.uniforms[offset..offset + bytes.len()] == *bytes => {
                    self.stats.uniform_reuses += 1;
                    offset
                }
                _ => {
                    let offset = self.uniforms.len();
                    self.uniforms.extend_from_slice(bytes);
                    self.uniforms.resize(offset + self.uniform_stride, 0);
                    self.stats.uniform_blocks += 1;
                    if self.uniform_blocks.len() < UNIFORM_BLOCKS {
                        self.uniform_blocks.insert(key, offset);
                    }
                    offset
                }
            }
        };

        if bp(0xec) & 1 != 0 && !self.fog_range_reported {
            self.fog_range_reported = true;
            if let Some(log) = &mut self.diagnostic {
                log("graphics: fog range adjustment ignored");
            }
        }
        if plan.bitwise_logic && bp(0x41) & 24 != 0 {
            self.msaa_valid = false;
        }
        if plan.approximated_logic && !self.stats.approximated_logic {
            self.stats.approximated_logic = true;
            if let Some(log) = &mut self.diagnostic {
                log("graphics: bitwise logic operation approximated with GPU blending");
            }
        }
        let plan_repacks = plan.repack();
        let depthless = plan.ignores_depth();
        let before = self.stats.pipelines;
        let mut compile = |pipeline: &pipeline::Pipeline, pass| match plan.compiled[pass as usize] {
            Some(compiled) => compiled,
            None => self.for_pass(pipeline, true, plan.general, pass),
        };
        let depth = [Some(&plan.main), plan.alpha.as_ref(), plan.early.as_ref()].map(|pipeline| {
            pipeline.map_or_else(DepthState::default, pipeline::Pipeline::depth_state)
        });
        let pipelines = DrawPipelines {
            depth,
            general: plan.general,
            main: compile(&plan.main, pipeline::Pass::Main),
            alpha: plan
                .alpha
                .as_ref()
                .map(|pipeline| compile(pipeline, pipeline::Pass::Alpha)),
            early: plan
                .early
                .as_ref()
                .map(|pipeline| compile(pipeline, pipeline::Pass::Early)),
            depthless_plan: depthless.then_some((plan.main, plan.alpha)),
            depthless: None,
        };
        if self.stats.pipelines != before
            && (self.anisotropy == 1 || cfg!(not(target_arch = "wasm32")))
            && self.descriptions.len() < DESCRIPTIONS
        {
            self.descriptions.push(Plan::description(
                draw,
                mipmapped_linear(draw),
                plan_repacks,
            ));
        }
        BatchState {
            layout: plan.layout,
            uniform_offset: offset as u32,
            bindings,
            pipelines,
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn take_pipeline_description(&mut self) -> Option<Vec<u32>> {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.unsupported("take_pipeline_description");
        }
        self.descriptions.pop()
    }

    /// The states of draws whose pipelines were compiled when they were needed, since the last
    /// call, for [`Self::compile_ahead`] of a later run.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn take_pipeline_descriptions(&mut self) -> Vec<Vec<u32>> {
        let mut taken = std::mem::take(&mut self.descriptions);
        for image in self.window_images() {
            taken.append(&mut image.descriptions);
        }
        taken
    }

    /// The renderers of the window's own images: other sampling, geometry or textures than the
    /// machine's.
    #[cfg(not(target_arch = "wasm32"))]
    fn window_images(&mut self) -> impl Iterator<Item = &mut Self> {
        self.presentation.iter_mut().map(Box::as_mut).chain(
            self.widescreen
                .iter_mut()
                .flat_map(|wide| wide.images_mut()),
        )
    }

    /// Compiles the pipelines of these states on a thread of their own, in this order. Call
    /// once the renderer is configured; descriptions of another version are left out.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn compile_ahead(&mut self, descriptions: &[Vec<u32>])
    where
        B: Send,
    {
        for image in self.window_images() {
            image.compile_ahead(descriptions);
        }
        let mut seen = std::collections::HashSet::new();
        let mut jobs = Vec::new();
        for plan in descriptions
            .iter()
            .take(DESCRIPTIONS)
            .filter_map(|words| Plan::from_description(words, self.anisotropy, self.exact_logic))
        {
            let depthless = plan.ignores_depth();
            for pipeline in std::iter::once(plan.main)
                .chain(plan.alpha)
                .chain(plan.early)
            {
                for depth_buffer in [true, false] {
                    let job = (pipeline.clone(), depth_buffer);
                    if (depth_buffer || depthless) && seen.insert(job.clone()) {
                        jobs.push(job);
                    }
                }
            }
        }
        if !jobs.is_empty() {
            self.compiler().list(jobs);
        }
    }

    /// The background compiler, started when first asked for.
    #[cfg(not(target_arch = "wasm32"))]
    fn compiler(&mut self) -> &ahead::Ahead
    where
        B: Send,
    {
        let target = ahead::Target {
            samples: self.depth.sample_count(),
            replacements: self.replacements.is_some(),
        };
        self.ahead
            .get_or_insert_with(|| ahead::Ahead::start(&self.gfx, target))
    }

    /// Ends the background compiler and lets go of what it made and nobody took.
    #[cfg(not(target_arch = "wasm32"))]
    fn stop_compiling(&mut self) -> Option<ahead::Ahead> {
        let mut ahead = self.ahead.take()?;
        ahead.stop();
        for made in ahead.finished() {
            self.take_made(made);
        }
        if let Some(shader) = ahead.general_shader() {
            self.gfx.destroy_shader(shader);
        }
        Some(ahead)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn take_made(&mut self, made: ahead::Made) {
        let made = match made {
            ahead::Made::Exact(made) => made,
            ahead::Made::General(fixed, pipeline) => {
                if let Some(general) = &mut self.general {
                    general.variants.insert(fixed, pipeline);
                }
                return;
            }
        };
        self.stats.pipelines_ahead += 1;
        self.shaders.entry(made.key).or_insert(made.shader);
        let (pipeline, depth_buffer) = made.job;
        if depth_buffer {
            &mut self.pipelines
        } else {
            &mut self.depthless_pipelines
        }
        .insert(pipeline, made.pipeline);
    }

    /// Takes everything the background compiler has finished.
    #[cfg(not(target_arch = "wasm32"))]
    fn take_finished(&mut self) {
        if let Some(ahead) = self.ahead.take() {
            for made in ahead.finished() {
                self.take_made(made);
            }
            self.ahead = Some(ahead);
        }
    }

    /// Takes what the background compiler has finished and, when it is at this pipeline or
    /// already past it, the pipeline itself.
    #[cfg(not(target_arch = "wasm32"))]
    fn compiled_ahead(
        &mut self,
        pipeline: &pipeline::Pipeline,
        depth_buffer: bool,
    ) -> Option<gfx::Pipeline> {
        let ahead = self.ahead.take()?;
        let job = (pipeline.clone(), depth_buffer);
        let coming = matches!(ahead.need(&job), ahead::Missing::Coming);
        for made in ahead.finished() {
            self.take_made(made);
        }
        let compiled = if depth_buffer {
            &self.pipelines
        } else {
            &self.depthless_pipelines
        };
        let mut found = compiled.get(pipeline).copied();
        while found.is_none()
            && coming
            && let Some(made) = ahead.next()
        {
            if let ahead::Made::Exact(made) = &made
                && made.job == job
            {
                found = Some(made.pipeline);
            }
            self.take_made(made);
        }
        self.ahead = Some(ahead);
        found
    }

    #[cfg(target_arch = "wasm32")]
    pub fn warm_pipeline(&mut self, words: &[u32]) {
        if self.anisotropy != 1 || self.pipelines.len() + self.depthless_pipelines.len() > 1024 {
            return;
        }
        let Some(plan) = Plan::from_description(words, 1, self.exact_logic) else {
            return;
        };
        if self.replay(&plan) {
            return;
        }
        let depthless = plan.ignores_depth();
        for pipeline in std::iter::once(&plan.main)
            .chain(&plan.alpha)
            .chain(&plan.early)
        {
            self.compile(pipeline, true);
            if depthless {
                self.compile(pipeline, false);
            }
        }
    }

    /// The render pipeline for `pipeline`, compiled for a render pass with the depth buffer or,
    /// when `depth_buffer` is false, without it.
    fn compile(&mut self, pipeline: &pipeline::Pipeline, depth_buffer: bool) -> gfx::Pipeline {
        let compiled = if depth_buffer {
            &self.pipelines
        } else {
            &self.depthless_pipelines
        };
        if let Some(&compiled) = compiled.get(pipeline) {
            return compiled;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(compiled) = self.compiled_ahead(pipeline, depth_buffer) {
            return compiled;
        }
        let compiled = {
            let now = self.clock.as_deref().map(|clock| clock());
            let (key, output, aniso) = pipeline.shader();
            let module = *self
                .shaders
                .entry((key.clone(), output, aniso))
                .or_insert_with(|| {
                    self.stats.shaders += 1;
                    pipeline.module(
                        &self.gfx,
                        self.depth.sample_count() > 1,
                        self.replacements.is_some(),
                    )
                });
            let compiled = pipeline.compile(
                &self.gfx,
                module,
                self.depth.sample_count(),
                depth_buffer,
                self.replacements.is_some(),
            );
            self.stats.pipelines += 1;
            if let (Some(clock), Some(now)) = (&self.clock, now) {
                self.stats.longest_compile =
                    self.stats.longest_compile.max(clock().saturating_sub(now));
            }
            compiled
        };
        if depth_buffer {
            &mut self.pipelines
        } else {
            &mut self.depthless_pipelines
        }
        .insert(pipeline.clone(), compiled);
        compiled
    }

    /// Whether the batch's render pass needs the depth buffer: one of its draw states or fills
    /// tests or writes depth. When all the required pipelines are available, a pass that
    /// does neither can omit depth entirely.
    fn batch_uses_depth(&mut self) -> bool {
        if self
            .batch_states
            .iter()
            .any(|state| state.pipelines.depthless_plan.is_none())
            || self.fills.iter().any(|(_, fill)| fill.uses_depth())
        {
            return true;
        }
        if !self.depthless_ready() {
            return true;
        }
        let mut states = std::mem::take(&mut self.batch_states);
        for state in &mut states {
            let pipelines = &mut state.pipelines;
            if let (None, Some((main, alpha))) = (&pipelines.depthless, &pipelines.depthless_plan) {
                let mut compile = |pipeline: &pipeline::Pipeline, pass| {
                    self.for_pass(pipeline, false, pipelines.general, pass)
                };
                pipelines.depthless = Some((
                    compile(main, pipeline::Pass::Main),
                    alpha
                        .as_ref()
                        .map(|alpha| compile(alpha, pipeline::Pass::Alpha)),
                ));
            }
        }
        self.batch_states = states;
        false
    }

    fn drop_texture_bindings(&mut self) {
        self.images.retain(|&id, _| id == 0);
        self.image_bytes = 0;
        if let Some(replacements) = &mut self.replacements {
            replacements.clear();
        }
    }

    pub fn flush(&mut self) {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.packet(record::FLUSH, &[]);
        }
        self.flush_for(FlushCause::Other);
    }

    fn flush_for(&mut self, cause: FlushCause) {
        self.last_state = None;
        if self.draws.is_empty() {
            if !self.fills.is_empty() {
                self.stats.flushes.fill_passes += 1;
                let depth = self.batch_uses_depth();
                self.begin_efb_pass(depth);
                let list = self.submission.list();
                for (_, fill) in self.fills.drain(..) {
                    fill.draw(list, depth);
                }
                list.end_pass();
                self.submission.push();
            }
            return;
        }
        let flushes = &mut self.stats.flushes;
        *match cause {
            FlushCause::DrawLimit => &mut flushes.draw_limit,
            FlushCause::UploadLimit => &mut flushes.upload_limit,
            FlushCause::ImageLimit => &mut flushes.image_limit,
            FlushCause::Copy => &mut flushes.copy,
            FlushCause::Readback => &mut flushes.readback,
            FlushCause::Reset => &mut flushes.reset,
            FlushCause::Other => &mut flushes.other,
        } += 1;
        let (draws, records) = (self.batch_draw_count as u64, self.draws.len() as u64);
        flushes.draws += draws;
        flushes.records += records;
        flushes.states += self.batch_states.len() as u64;
        flushes.largest_draws = flushes.largest_draws.max(draws);
        flushes.largest_records = flushes.largest_records.max(records);
        let vertex_bytes = batch_bytes(self.vertices.len());
        let index_bytes = batch_bytes(self.indices.len());
        let uniform_bytes = batch_bytes(self.uniforms.len());
        let depth_buffer = self.batch_uses_depth();
        #[cfg(not(target_arch = "wasm32"))]
        if self.batch_fields {
            let bytes = u64::from(vertex_bytes) + u64::from(index_bytes) + u64::from(uniform_bytes);
            if self.submission.queued_bytes + bytes > MAX_DEFERRED_UPLOAD {
                self.stats.flushes.upload_submits += 1;
                self.submission.finish();
            }
            self.submission.queued_bytes += bytes;
        }
        let gfx = &self.gfx;
        let list = self.submission.list();
        let vertices = gfx.reserve(list, Ring::Vertex, vertex_bytes, 4);
        gfx.span_mut(list, vertices).copy_from_slice(&self.vertices);
        let indices = (index_bytes != 0).then(|| {
            let span = gfx.reserve(list, Ring::Index, index_bytes, 4);
            gfx.span_mut(list, span).copy_from_slice(&self.indices);
            span
        });
        let alignment = gfx.limit(gfx::Limit::UniformAlignment);
        let uniforms = gfx.reserve(list, Ring::Uniform, uniform_bytes, alignment);
        gfx.span_mut(list, uniforms).copy_from_slice(&self.uniforms);
        let uniform_block = if self.general.is_some() {
            alchemii_shader::GENERAL_SIZE
        } else {
            UNIFORM_SIZE
        } as u32;
        let flushes = &mut self.stats.flushes;
        flushes.vertex_bytes += u64::from(vertex_bytes);
        flushes.index_bytes += u64::from(index_bytes);
        flushes.uniform_bytes += u64::from(uniform_bytes);
        let area = self.begin_efb_pass(depth_buffer);
        let list = self.submission.list();
        list.geometry(vertices, vertex_bytes, indices, index_bytes);
        let mut scissor = None;
        let mut bound_state = None;
        let mut fills = self.fills.drain(..).peekable();
        for (index, draw) in self.draws.iter().enumerate() {
            // A fill sets its own pipeline, bindings and scissor.
            while let Some((_, fill)) = fills.next_if(|&(before, _)| before == index) {
                fill.draw(list, depth_buffer);
                scissor = None;
                bound_state = None;
            }
            let state = &self.batch_states[draw.state];
            let (main, alpha, early) = match state.pipelines.depthless {
                Some((main, alpha)) if !depth_buffer => (main, alpha, None),
                _ => (
                    state.pipelines.main,
                    state.pipelines.alpha,
                    state.pipelines.early,
                ),
            };
            if scissor != Some(draw.scissor) {
                let [x, y, width, height] = draw.scissor;
                let whole = gfx::Rect {
                    x,
                    y,
                    width,
                    height,
                };
                // Nothing may draw outside the pass's area, whatever the GPU's rounding.
                list.scissor(whole.intersection(area));
                scissor = Some(draw.scissor);
            }
            let changed_state = bound_state != Some(draw.state);
            if changed_state {
                self.stats.flushes.bind_groups += 1;
                let mut entries = [Entry::params(0); gfx::MAX_ENTRIES];
                entries[0] = Entry::uniform(0, uniforms.chunk, uniform_block);
                for (i, binding) in state.bindings.iter().enumerate() {
                    let map = i as u32;
                    entries[1 + i] = self.images[&binding.image].view.entry(1 + map);
                    entries[9 + i] = Entry::sampler(9 + map, self.samplers[&binding.sampler]);
                    entries[17 + i] =
                        Entry::sampler(25 + map, self.samplers[&binding.sampler.minification()]);
                    if let Some(replacements) = &self.replacements {
                        let view = if binding.replacement != 0 {
                            &replacements[&binding.replacement]
                        } else {
                            &self.images[&0].view
                        };
                        entries[25 + i] = view.entry(17 + map);
                    }
                }
                let count = if self.replacements.is_some() { 33 } else { 25 };
                list.bind(&entries[..count]);
                list.uniforms(uniforms.offset + state.uniform_offset);
                bound_state = Some(draw.state);
            }
            let count = draw.elements.end - draw.elements.start;
            if alpha.is_some() || early.is_some() {
                let mut passes = Vec::with_capacity(3);
                for (pipeline, depth) in [Some(main), alpha, early]
                    .into_iter()
                    .zip(state.pipelines.depth)
                {
                    if let Some(pipeline) = pipeline {
                        passes.push((pipeline, depth));
                    }
                }
                list.draw_split(draw.elements.start, count / 3 * 3, draw.indexed, &passes);
            } else {
                if changed_state {
                    list.pipeline(main, state.pipelines.depth[0]);
                }
                list.draw(draw.elements.start, count, draw.indexed);
            }
        }
        for (_, fill) in fills {
            fill.draw(list, depth_buffer);
        }
        list.end_pass();
        self.submission.push();
        self.draws.clear();
        self.batch_draw_count = 0;
        self.batch_states.clear();
        self.vertices.clear();
        self.indices.clear();
        self.uniforms.clear();
        self.uniform_blocks.clear();
        // Keep packet-ID lifetimes for retained EFB views. Decoded contents have their own LRU
        // and remain reusable even when this set of packet IDs expires.
        if self.images.len() > 256 {
            self.stats.flushes.binding_drops += 1;
            self.drop_texture_bindings();
        } else if self.image_bytes > BINDING_BYTES {
            self.stats.flushes.binding_byte_drops += 1;
            self.drop_texture_bindings();
        }
        if self.pipelines.len() + self.depthless_pipelines.len() > 2048 {
            // Its shaders are among those destroyed here.
            #[cfg(not(target_arch = "wasm32"))]
            let compiling = self.stop_compiling();
            let gfx = &self.gfx;
            for (_, pipeline) in self
                .pipelines
                .drain()
                .chain(self.depthless_pipelines.drain())
            {
                gfx.release_pipeline(pipeline);
            }
            for (_, shader) in self.shaders.drain() {
                gfx.destroy_shader(shader);
            }
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(compiling) = compiling {
                self.ahead = Some(compiling.restart());
            }
        }
        if self.samplers.len() > 512 {
            let gfx = &self.gfx;
            self.samplers.retain(|sampling, sampler| {
                let keep = *sampling == Sampling::default();
                if !keep {
                    gfx.release_sampler(*sampler);
                }
                keep
            });
        }
    }

    /// The part of `scissor` a draw of a few triangles can touch, from its vertices. Tiled GPUs
    /// load and store every tile of a pass's area, and full-screen effects often draw one
    /// quad over a quarter of the picture.
    fn bounds(&self, draw: &BatchDraw, scissor: gfx::Rect) -> gfx::Rect {
        let elements = draw.elements.start as usize..draw.elements.end as usize;
        if elements.len() > MAX_BOUNDED_ELEMENTS {
            return scissor;
        }
        let stride = self.batch_states[draw.state].layout.stride();
        let word = |bytes: &[u8], at: usize| {
            <[u8; 4]>::try_from(&bytes[at..at + 4]).expect("four bytes of a batch")
        };
        let positions = elements.map(|element| {
            let vertex = if draw.indexed {
                u32::from_ne_bytes(word(&self.indices, element * 4)) as usize
            } else {
                element
            };
            [0, 4, 12].map(|at| f32::from_ne_bytes(word(&self.vertices, vertex * stride + at)))
        });
        let size = [self.colour.width(), self.colour.height()];
        geometry::touched(scissor, size, positions)
    }

    /// Starts the EFB pass of the pending draws and fills, over the part of the EFB they can
    /// change. Returns that part.
    fn begin_efb_pass(&mut self, depth: bool) -> gfx::Rect {
        let few = self.draws.len() <= MAX_BOUNDED_DRAWS;
        let draws = self.draws.iter().map(|draw| {
            let [x, y, width, height] = draw.scissor;
            let scissor = gfx::Rect {
                x,
                y,
                width,
                height,
            };
            if few {
                self.bounds(draw, scissor)
            } else {
                scissor
            }
        });
        let fills = self.fills.iter().map(|(_, fill)| fill.rect());
        let area = draws
            .chain(fills)
            .fold(gfx::Rect::default(), gfx::Rect::union);
        let depth = if depth {
            self.depth.id
        } else {
            gfx::Texture::NONE
        };
        self.submission.list().pass(PassDesc {
            area,
            ..PassDesc::load(self.colour.id, depth)
        });
        area
    }
}

/// A batch's byte count as a ring reservation. The renderer flushes long before 4 GiB.
/// The draw's texture maps with linear filtering between mips: those anisotropic filtering
/// applies to when it is on.
fn mipmapped_linear(draw: &Draw) -> u8 {
    draw.images
        .iter()
        .enumerate()
        .fold(0, |mask, (map, image)| {
            let unit = (map / 4 * 32 + map % 4) as u8;
            let filter = draw.state.bp(0x80 + unit) >> 5 & 7;
            mask | u8::from(image.is_some() && matches!(filter, 4..=6)) << map
        })
}

fn batch_bytes(bytes: usize) -> u32 {
    u32::try_from(bytes).expect("GX batch larger than 4 GiB")
}

// Lets the shared test modules name this crate as their integration tests do.
#[cfg(test)]
extern crate self as alchemii_gpu;
#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod gpu_test;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "../tests/worker/mod.rs"]
mod worker_tests;
