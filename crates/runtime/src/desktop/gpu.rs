use std::{
    collections::{HashSet, VecDeque},
    fs::File,
    future::Future,
    io::BufReader,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender, SyncSender},
    },
    task::{Context, Poll, Wake, Waker},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use alchemii_gpu::{EfbSnapshot, Options, Renderer, alchemii_gfx};
use alchemii_gx::{DeltaStatistics, Primitive, RegisterMirror, ReturnedBanks, State, VertexBatch};
#[cfg(feature = "window-shell")]
use alchemii_render::WindowAspect;
use alchemii_render::{Command, CopyPixels, Draw, Image, Range, Sink, WindowField, stream::Reader};

use crate::{Frame, Machine, RenderMode, waits, waits::Phase};

#[cfg(feature = "window-shell")]
use super::presentation::{FieldTime, FramePacing, Pacer};
use super::{Arguments, field_timing, recording};

fn wait<T>(future: impl Future<Output = T>) -> T {
    struct ThreadWake(thread::Thread);

    impl Wake for ThreadWake {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }

    let mut future = std::pin::pin!(future);
    let waker = Waker::from(Arc::new(ThreadWake(thread::current())));
    let mut context = Context::from_waker(&waker);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(value) => return value,
            Poll::Pending => thread::park(),
        }
    }
}

/// The 4:3 picture inside a surface of `[width, height]` pixels: `[x, y, width, height]`.
#[cfg(all(feature = "window-shell", test))]
pub(super) fn letterbox(size: [u32; 2]) -> [f32; 4] {
    picture_bounds(size, false)
}

#[cfg(feature = "window-shell")]
pub(super) fn picture_bounds([width, height]: [u32; 2], wide: bool) -> [f32; 4] {
    let [x, y] = if wide { [16.0, 9.0] } else { [4.0, 3.0] };
    let (width, height) = (width.max(1) as f32, height.max(1) as f32);
    let picture = if width * y > height * x {
        [height * x / y, height]
    } else {
        [width, width * y / x]
    };
    [
        (width - picture[0]) / 2.0,
        (height - picture[1]) / 2.0,
        picture[0],
        picture[1],
    ]
}

/// Set to make the GPU back end refuse to start, as on a machine without Metal or Vulkan 1.3:
/// the window then shows the software renderer (spec 09 section 3).
/// Set (to anything but `0`), the GPU renderer refuses to start, as when its device or
/// pipelines fail: windows fall back to the software renderer presented through the back end
/// (spec 09 section 3) and headless GPU runs fail. For testing that path.
const GPU_UNAVAILABLE: &str = "ALCHEMII_GPU_UNAVAILABLE";

/// Set (to anything but `0`), the desktop window's back end refuses to start, as on a system
/// without a Metal device or a Vulkan 1.3 driver: the window does not open (spec 09 section
/// 3). For testing that error.
#[cfg(feature = "window-shell")]
const BACK_END_UNAVAILABLE: &str = "ALCHEMII_BACK_END_UNAVAILABLE";

fn set(variable: &str) -> bool {
    std::env::var_os(variable).is_some_and(|value| value != "0")
}

pub(super) fn gpu_refused() -> Result<(), String> {
    if set(GPU_UNAVAILABLE) {
        return Err(format!("the GPU renderer is disabled by {GPU_UNAVAILABLE}"));
    }
    Ok(())
}

/// What a window's back end failing to start reports: names what is missing, then the driver
/// or loader message. [`is_back_end_error`] recognises it.
#[cfg(feature = "window-shell")]
pub(super) fn back_end_error(error: impl std::fmt::Display) -> String {
    let needs = if vulkan_desktop() {
        "a Vulkan 1.3 driver"
    } else {
        "a Metal device"
    };
    format!("{BACK_END_PREFIX}{needs}: {error}")
}

#[cfg(feature = "window-shell")]
const BACK_END_PREFIX: &str = "the desktop window cannot open without ";

#[cfg(feature = "window-shell")]
pub(super) fn is_back_end_error(error: &str) -> bool {
    error.starts_with(BACK_END_PREFIX)
}

/// Fails as a missing back end would when [`BACK_END_UNAVAILABLE`] is set.
#[cfg(feature = "window-shell")]
pub(super) fn back_end_refused() -> Result<(), String> {
    if set(BACK_END_UNAVAILABLE) {
        return Err(back_end_error(format!(
            "disabled by {BACK_END_UNAVAILABLE}"
        )));
    }
    Ok(())
}

/// The platform's GPU back end: Metal on macOS (Vulkan through MoltenVK with
/// `ALCHEMII_DESKTOP_GFX=vulkan`, for development), Vulkan elsewhere.
pub(super) enum NativeGfx {
    #[cfg(target_os = "macos")]
    Metal(alchemii_metal::Metal),
    Vulkan(alchemii_vulkan::Vulkan),
}

/// Whether this run draws with Vulkan rather than the platform's default back end.
pub(super) fn vulkan_desktop() -> bool {
    let setting = std::env::var("ALCHEMII_DESKTOP_GFX").ok();
    !cfg!(target_os = "macos") || setting.as_deref() == Some("vulkan")
}

/// Opens the platform's back end without a window (headless runs and replays).
pub(super) fn native_gfx() -> Result<NativeGfx, String> {
    gpu_refused()?;
    #[cfg(target_os = "macos")]
    if !vulkan_desktop() {
        let device = alchemii_metal::Device::new().ok_or("no Metal device")?;
        return alchemii_metal::Metal::new(device, alchemii_metal::Options::new(1, 1))
            .map(NativeGfx::Metal)
            .map_err(|error| error.to_string());
    }
    let device = alchemii_vulkan::Device::new(&alchemii_vulkan::Options::for_build())
        .map_err(|error| format!("Vulkan: {error}"))?;
    Ok(NativeGfx::Vulkan(alchemii_vulkan::Vulkan::new(Arc::new(
        device,
    ))))
}

/// A Metal executor presenting into a new layer on `window`'s view. Frames in flight default
/// to the executor's three; `ALCHEMII_METAL_FRAMES_IN_FLIGHT` sets another count.
#[cfg(all(feature = "window-shell", target_os = "macos"))]
pub(super) fn metal_for_window(
    window: &winit::window::Window,
    [width, height]: [u32; 2],
) -> Result<(alchemii_metal::Metal, alchemii_metal::presenter::Layer), String> {
    use winit::raw_window_handle::HasWindowHandle;
    back_end_refused()?;
    let device = alchemii_metal::Device::new().ok_or_else(|| back_end_error("no Metal device"))?;
    let handle = window
        .window_handle()
        .map_err(|error| error.to_string())?
        .as_raw();
    // SAFETY: the window's view outlives the layer's use (the view retains the layer), and
    // windows are opened and handled on the main thread, where this runs.
    let layer = unsafe { alchemii_metal::presenter::Layer::from_window(handle, &device) }
        .map_err(|error| error.to_string())?;
    layer.set_contents_scale(window.scale_factor());
    let mut options = alchemii_metal::Options::new(width.max(1), height.max(1));
    if let Ok(setting) = std::env::var("ALCHEMII_METAL_FRAMES_IN_FLIGHT") {
        options.frames_in_flight = setting
            .parse()
            .ok()
            .filter(|frames| *frames > 0)
            .ok_or("invalid ALCHEMII_METAL_FRAMES_IN_FLIGHT")?;
    }
    options.layer = Some(layer.clone());
    let gfx = alchemii_metal::Metal::new(device, options).map_err(back_end_error)?;
    Ok((gfx, layer))
}

/// What the GUI may offer on the Metal executor: a layer switches vsync on and off.
#[cfg(all(feature = "window-shell", target_os = "macos"))]
pub(super) fn metal_capabilities(
    gfx: &alchemii_metal::Metal,
) -> alchemii_gui::display::Capabilities {
    let caps = alchemii_gfx::Backend::caps(gfx);
    let policy = alchemii_gui::display::Surface {
        vsync_on: true,
        vsync_off: true,
    };
    alchemii_gui::display::Capabilities {
        gpu: Some(alchemii_gui::display::Gpu {
            max_texture_size: caps.max_texture_size,
            samples: sample_counts(caps.sample_counts),
            anisotropy: true,
            surface: policy.clone(),
        }),
        software: policy,
        upscaler: alchemii_gui::display::Upscaler::MetalFx {
            available: alchemii_metal::metalfx::supported(&gfx.device()),
        },
    }
}

#[cfg(feature = "window-shell")]
pub(super) fn probe_display() -> Result<alchemii_gui::display::Capabilities, String> {
    back_end_refused()?;
    let mut capabilities = probe_back_end().map_err(back_end_error)?;
    // Only the GPU renderer refused: the software renderer still shows through the back end.
    if gpu_refused().is_err() {
        capabilities.gpu = None;
    }
    Ok(capabilities)
}

#[cfg(feature = "window-shell")]
fn probe_back_end() -> Result<alchemii_gui::display::Capabilities, String> {
    if vulkan_desktop() {
        return super::vulkan::probe();
    }
    #[cfg(target_os = "macos")]
    {
        let device = alchemii_metal::Device::new().ok_or("no Metal device")?;
        let gfx = alchemii_metal::Metal::new(device, alchemii_metal::Options::new(1, 1))
            .map_err(|error| error.to_string())?;
        Ok(metal_capabilities(&gfx))
    }
    #[cfg(not(target_os = "macos"))]
    unreachable!("Vulkan is the desktop back end off macOS")
}

#[cfg(feature = "window-shell")]
#[derive(Clone, Copy, PartialEq)]
pub(super) struct WindowOptions {
    pub image: alchemii_gpu::WindowImage,
    pub timing: super::presentation::Options,
    pub aspect: super::DisplayWidescreen,
    pub filter: alchemii_render::display::Options,
}

#[cfg(feature = "window-shell")]
impl WindowOptions {
    pub fn from_args(args: &Arguments) -> Self {
        Self {
            image: alchemii_gpu::WindowImage {
                scale: args.scale.unwrap_or(1),
                anisotropy: args.anisotropy.unwrap_or(1),
                msaa: args.msaa.unwrap_or(1),
                hud: (args.display_widescreen == super::DisplayWidescreen::Auto).then_some(
                    match args.settings.widescreen_hud {
                        super::WidescreenHud::Center => alchemii_gpu::WidescreenHud::Center,
                        super::WidescreenHud::Stretch => alchemii_gpu::WidescreenHud::Stretch,
                    },
                ),
            },
            timing: args.presentation,
            aspect: args.display_widescreen,
            filter: args.filter,
        }
    }
}

/// The sample counts a back end's `Caps::sample_counts` bit set names.
#[cfg(feature = "window-shell")]
pub(super) fn sample_counts(bits: u8) -> Vec<u32> {
    (0..8)
        .filter(|n| bits & (1 << n) != 0)
        .map(|n| 1 << n)
        .collect()
}

/// What a draw does when its own pipeline is not compiled yet.
#[derive(Clone, Copy)]
enum FirstVisits {
    /// Waits: runs whose pictures are compared.
    Wait,
    /// Draws with the general pipeline meanwhile: play in a window.
    General,
    /// Draws everything with the general pipeline, to compare its pictures.
    AlwaysGeneral,
}

impl FirstVisits {
    /// `ALCHEMII_FIRST_VISITS=wait|general|always-general` chooses for a measurement.
    fn of(play: bool) -> Result<Self, String> {
        const VARIABLE: &str = "ALCHEMII_FIRST_VISITS";
        match std::env::var(VARIABLE).as_deref() {
            Err(_) if play => Ok(Self::General),
            Err(_) | Ok("wait") => Ok(Self::Wait),
            Ok("general") => Ok(Self::General),
            Ok("always-general") => Ok(Self::AlwaysGeneral),
            Ok(other) => Err(format!("invalid {VARIABLE} {other:?}")),
        }
    }
}

fn instrument<B: alchemii_gfx::Backend>(renderer: &mut Renderer<B>) {
    let start = Instant::now();
    renderer.set_clock(move || start.elapsed());
    renderer.set_diagnostic(|line| eprintln!("{line}"));
}

/// Host statistics for `--stats`: GPU read-backs that guest reads waited for, the worker's
/// renderer counters, and how the worker decoded direct draws, as of the last field it finished.
#[derive(Default)]
pub struct ReadStatistics {
    pub efb_snapshots: AtomicU64,
    pub copy_reads: AtomicU64,
    pub fields: Mutex<FieldStatistics>,
    /// Direct-draw layouts found in the worker's cache, and layouts it built.
    pub layout_hits: AtomicU64,
    pub layout_misses: AtomicU64,
    /// Direct draws decoded into the worker's reused draw, and those whose vertices fit in
    /// storage it already had.
    pub scratch_draws: AtomicU64,
    pub scratch_reuses: AtomicU64,
    /// Register deltas the worker applied to its draw state, and register banks it copied
    /// because something else (a recording or a replayed draw) still shared them.
    pub applied_deltas: AtomicU64,
    pub worker_bank_copies: AtomicU64,
    /// The worker thread's Linux thread id, and its schedule as it finished, for its CPU time.
    pub worker_thread: AtomicU64,
    pub worker_schedule: Mutex<Option<schedule::Schedule>>,
}

impl ReadStatistics {
    fn publish_draws(&self, layouts: alchemii_gx::LayoutCacheStatistics, scratch: &DirectScratch) {
        self.layout_hits.store(layouts.hits, Ordering::Relaxed);
        self.layout_misses.store(layouts.misses, Ordering::Relaxed);
        self.scratch_draws.store(scratch.draws, Ordering::Relaxed);
        self.scratch_reuses.store(scratch.reuses, Ordering::Relaxed);
        self.applied_deltas
            .store(scratch.applied_deltas, Ordering::Relaxed);
        self.worker_bank_copies.store(
            alchemii_gx::BankStatistics::current().copies,
            Ordering::Relaxed,
        );
    }

    pub fn print_draws(&self) {
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        eprintln!(
            "gpu_layout_hits={} gpu_layout_misses={} gpu_scratch_draws={} gpu_scratch_reuses={}",
            load(&self.layout_hits),
            load(&self.layout_misses),
            load(&self.scratch_draws),
            load(&self.scratch_reuses),
        );
        eprintln!(
            "gpu_applied_deltas={} gpu_worker_bank_copies={}",
            load(&self.applied_deltas),
            load(&self.worker_bank_copies),
        );
        // The worker's own time, while it runs or as it finished: what the machine thread
        // waits on when the worker is the limit.
        let finished = *self
            .worker_schedule
            .lock()
            .expect("GPU worker schedule lock");
        let schedule = schedule::Schedule::of_thread(load(&self.worker_thread)).or(finished);
        if let Some(schedule) = schedule {
            eprintln!(
                "gpu_worker_cpu_ns={} gpu_worker_runnable_ns={} gpu_worker_slices={} \
                 gpu_worker_voluntary_switches={} gpu_worker_involuntary_switches={}",
                schedule.cpu_ns,
                schedule.runnable_ns,
                schedule.slices,
                schedule.voluntary,
                schedule.involuntary,
            );
        }
    }
}

#[derive(Default, Clone, Copy)]
pub struct FieldStatistics {
    /// Fields the worker finished.
    pub fields: u64,
    pub renderer: alchemii_gpu::Statistics,
}

impl FieldStatistics {
    /// The `--stats` lines for the worker's queue submissions, end-of-field GPU waits and
    /// uniform blocks.
    pub fn print(&self) {
        let Self { fields, renderer } = self;
        eprintln!(
            "gpu_fields={fields} gpu_submits={} gpu_command_buffers={}",
            renderer.submits, renderer.command_buffers
        );
        let waits = renderer.field_waits;
        eprintln!(
            "gpu_field_wait_count={} gpu_field_wait_ns={} gpu_field_wait_polls={} gpu_field_wait_blocked={}",
            waits.fields,
            waits.time.as_nanos(),
            waits.polls,
            waits.blocked
        );
        eprintln!(
            "gpu_field_own_marks={} gpu_field_empty_marks={}",
            waits.own_marks, waits.empty_marks
        );
        eprintln!(
            "gpu_uniform_blocks={} gpu_uniform_reuses={}",
            renderer.uniform_blocks, renderer.uniform_reuses
        );
        eprintln!(
            "gpu_pipelines={} gpu_pipelines_ahead={} gpu_general_draws={} gpu_general_misses={}",
            renderer.pipelines,
            renderer.pipelines_ahead,
            renderer.general_draws,
            renderer.general_misses,
        );
        eprintln!(
            "gpu_joined_fields={} gpu_unscaled_fields={}",
            renderer.joined_fields, renderer.unscaled_fields
        );
        let early = renderer.early_reads;
        eprintln!(
            "gpu_early_reads={} gpu_early_reads_used={} gpu_early_reads_wasted={} gpu_late_reads={}",
            early.started, early.used, early.wasted, early.late
        );
        let flushes = renderer.flushes;
        let passes = [
            flushes.draw_limit,
            flushes.upload_limit,
            flushes.image_limit,
            flushes.copy,
            flushes.readback,
            flushes.reset,
            flushes.other,
        ]
        .iter()
        .sum::<u64>();
        eprintln!(
            "gpu_flushes={passes} gpu_flush_draw_limit={} gpu_flush_upload_limit={} gpu_flush_image_limit={} gpu_flush_copy={} gpu_flush_readback={} gpu_flush_reset={} gpu_flush_other={} gpu_fills={} gpu_fill_passes={}",
            flushes.draw_limit,
            flushes.upload_limit,
            flushes.image_limit,
            flushes.copy,
            flushes.readback,
            flushes.reset,
            flushes.other,
            flushes.fills,
            flushes.fill_passes,
        );
        eprintln!(
            "gpu_batch_draws={} gpu_batch_records={} gpu_batch_states={} gpu_batch_largest_draws={} gpu_batch_largest_records={}",
            flushes.draws,
            flushes.records,
            flushes.states,
            flushes.largest_draws,
            flushes.largest_records,
        );
        eprintln!(
            "gpu_upload_vertex_bytes={} gpu_upload_index_bytes={} gpu_upload_uniform_bytes={} gpu_upload_limit_submits={}",
            flushes.vertex_bytes,
            flushes.index_bytes,
            flushes.uniform_bytes,
            flushes.upload_submits,
        );
        eprintln!(
            "gpu_vertices={} gpu_vertex_padding_bytes={} gpu_empty_plans={} gpu_deferred_empty_plans={} gpu_draw_reuses={}",
            flushes.vertices,
            flushes.padding_bytes,
            flushes.empty_plans,
            flushes.deferred_empty_plans,
            renderer.draw_reuses,
        );
        eprintln!(
            "gpu_binding_drops={} gpu_binding_byte_drops={} gpu_bind_groups={} gpu_image_binds={}",
            flushes.binding_drops,
            flushes.binding_byte_drops,
            flushes.bind_groups,
            flushes.image_binds,
        );
        eprintln!(
            "gpu_mapped_uploads={} gpu_mapped_misses={} gpu_mapped_buffers={}",
            flushes.mapped_uploads, flushes.mapped_misses, flushes.mapped_buffers,
        );
        for line in renderer.transform.lines() {
            eprintln!("{line}");
        }
        let transform = &renderer.transform;
        eprintln!(
            "gpu_fast_transform_draws={} gpu_fast_transform_vertices={} gpu_fast_transform_packed_vertices={} gpu_fast_transform_dropped_triangles={} gpu_fast_transform_fallback_draws={} gpu_fast_transform_fallback_vertices={} gpu_fast_transform_culled_draws={} gpu_fast_transform_exact_triangles={}",
            transform.fast_draws,
            transform.fast_vertices,
            transform.fast_packed_vertices,
            transform.fast_dropped_triangles,
            transform.fast_fallback_draws,
            transform.fast_fallback_vertices,
            transform.fast_culled_draws,
            transform.fast_exact_triangles,
        );
    }
}

/// Host statistics for `--stats`: how the guest thread packed draws for the worker.
#[derive(Default, Clone, Copy)]
pub struct SubmitStatistics {
    /// Direct and gathered draws whose bytes went into a chunk's shared buffer.
    pub direct_draws: u64,
    /// Of those, draws that reused the register state of the draw before them.
    pub shared_states: u64,
    /// Draws that sent the worker a whole register state: the first draw a sink sends.
    pub full_states: u64,
    /// Draws that sent only the register words changed since the draw before
    /// ([`RegisterMirror`]), the words they sent, and the 64-word quarters compared to find them.
    pub state_deltas: u64,
    pub delta_words: u64,
    pub delta_quarters: u64,
    /// Of those, draws that reused the textures and copy dependencies of the draw before them.
    pub shared_resources: u64,
    /// Chunks the worker handed back for reuse, and chunks made new.
    pub reused_chunks: u64,
    pub new_chunks: u64,
    /// Times the guest thread took the outbox lock: once per chunk sent and per hand-over
    /// to the worker handle, not per draw.
    pub outbox_locks: u64,
}

impl SubmitStatistics {
    pub fn print(&self) {
        let Self {
            direct_draws,
            shared_states,
            full_states,
            state_deltas,
            delta_words,
            delta_quarters,
            shared_resources,
            reused_chunks,
            new_chunks,
            outbox_locks,
        } = self;
        eprintln!(
            "gpu_direct_draws={direct_draws} gpu_shared_states={shared_states} gpu_shared_resources={shared_resources} gpu_reused_chunks={reused_chunks} gpu_new_chunks={new_chunks} gpu_outbox_locks={outbox_locks}"
        );
        eprintln!(
            "gpu_full_states={full_states} gpu_state_deltas={state_deltas} gpu_delta_words={delta_words} gpu_delta_quarters={delta_quarters}"
        );
    }
}

enum Work {
    // Commands in order: up to `CHUNK_COMMANDS`, or fewer before a presentation or a read.
    Render(Chunk, WindowField),
    ReadCopy(Range),
    ReadEfb,
    #[cfg(feature = "window-shell")]
    Resize([u32; 2]),
    #[cfg(feature = "window-shell")]
    Reset,
    #[cfg(feature = "window-shell")]
    PausePresentation,
    #[cfg(feature = "window-shell")]
    PrepareDisplay(WindowOptions, SyncSender<Result<(), String>>),
    #[cfg(feature = "window-shell")]
    CommitDisplay,
    Finish,
}

/// Sends display changes made while the game runs (the filter) to the graphics worker, which
/// owns the window's surface.
#[cfg(feature = "window-shell")]
#[derive(Clone)]
pub struct Overlay(SyncSender<Work>);

#[cfg(feature = "window-shell")]
impl Overlay {
    pub(super) fn prepare_display(&self, options: WindowOptions) -> Result<(), String> {
        let (ready, result) = mpsc::sync_channel(1);
        waits::send(
            &self.0,
            Work::PrepareDisplay(options, ready),
            Phase::GpuQueue,
        )
        .map_err(|_| "GPU worker stopped")?;
        waits::recv(&result, Phase::Gpu).map_err(|_| "GPU worker stopped".to_owned())?
    }
}

type SharedEfb = Arc<Mutex<Option<Arc<EfbSnapshot>>>>;

/// The number of submitted fields the guest can leave with the worker.
pub(super) const OUTSTANDING_FIELDS: u64 = 2;

struct Queued {
    presented: Arc<AtomicU64>,
    input: SyncSender<Work>,
    pending: Arc<Pending>,
    replies: Arc<Mutex<Receiver<Reply>>>,
    unavailable: HashSet<Range>,
    copy_pixel_budget: usize,
    max_copy_dimension: u32,
    texture_keys: bool,
    copy_dependencies: bool,
    efb: EfbReads,
    window_field: WindowField,
    fast_efb: Option<SharedEfb>,
    efb_peeked: Arc<AtomicBool>,
    last_fast_snapshot: Option<Arc<EfbSnapshot>>,
    statistics: Arc<ReadStatistics>,
    // The chunk the sink collects into between hand-overs, and the draws it has counted
    // since it last held the outbox lock.
    chunk: Option<Chunk>,
    counted: SubmitStatistics,
    // The registers the worker's draw state holds once it has drawn everything sent so far.
    // None until this sink's first direct draw, which sends a whole state.
    registers: Option<RegisterMirror>,
}

enum Reply {
    Copy(Option<CopyPixels>),
    Efb(Option<EfbSnapshot>),
}

/// Spec 05 section 8.3: an EFB read answers from a snapshot of the EFB as every command
/// before it left it. The snapshot is taken at the first read after a command that may change
/// the part read (colour or depth) and reused until the next one.
#[derive(Default)]
struct EfbReads {
    snapshot: Option<EfbSnapshot>,
    taken: bool,
    colour_changed: bool,
    depth_changed: bool,
}

impl EfbReads {
    fn submitted<V>(&mut self, command: &Command<V>) {
        match command {
            Command::Draw(draw) => self.drew(&draw.state),
            Command::Present(_) | Command::LiveCopyGenerations(_) | Command::ReleaseCopy(_) => {}
            Command::Reset | Command::Copy(_) | Command::Clear(_) | Command::Write { .. } => {
                self.colour_changed = true;
                self.depth_changed = true;
            }
        }
    }

    fn drew(&mut self, state: &State) {
        self.colour_changed = true;
        self.depth_changed |= state.bp(0x40) & 0x11 == 0x11;
    }

    fn current(&self, state: &State, address: u32) -> bool {
        // Format 3 reads depth bits as colour.
        let depth = address & (1 << 22) != 0 || state.bp(0x43) & 7 == 3;
        let colour = address & (1 << 22) == 0;
        self.taken && !(depth && self.depth_changed) && !(colour && self.colour_changed)
    }
}

/// Spec 05 section 9: coalesce potentially dirty commands into one readback per field.
#[derive(Default)]
struct DirtyField(bool);

impl DirtyField {
    fn before(&mut self, command: &Command, efb_peeked: &AtomicBool) -> bool {
        match command {
            Command::LiveCopyGenerations(_) => false,
            Command::Present(_) => {
                // Keep any changes made before the guest's first peek.
                efb_peeked.load(Ordering::Relaxed) && std::mem::take(&mut self.0)
            }
            Command::ReleaseCopy(_) => false,
            Command::Reset
            | Command::Draw(_)
            | Command::Copy(_)
            | Command::Clear(_)
            | Command::Write { .. } => {
                self.drew();
                false
            }
        }
    }

    fn drew(&mut self) {
        self.0 = true;
    }
}

// Commands go to the worker in chunks, so the two threads do not hand over every draw.
const CHUNK_COMMANDS: usize = 256;

/// A run of one or more direct or gathered draws that share everything but their vertices.
/// Its register changes, textures, vertex counts and vertex bytes are held by its chunk. The worker keeps one register state for these draws and brings it up to date
/// with each draw's `state` slot before drawing; a draw without one uses the state as the
/// draw before it left it. Consecutive draws share one copy of the textures while they stay
/// the same.
struct DirectDraw {
    state: Option<usize>,
    resources: usize,
    primitive: Primitive,
    format: u8,
    /// Where the chunk has the vertex count of each draw, and how many vertices they have.
    counts: std::ops::Range<usize>,
    vertices: usize,
    bytes: std::ops::Range<usize>,
    colours: [[i32; 4]; 4],
    constants: [[u8; 4]; 4],
}

/// The textures and EFB copy dependencies of a run of draws.
struct DrawResources {
    images: [Option<Arc<Image>>; 8],
    copy_dependencies: Vec<u64>,
}

enum Entry {
    Command(Command<VertexBatch>),
    Direct(DirectDraw),
}

/// How a direct draw brings the worker's register state up to date.
#[derive(Clone, Debug, PartialEq)]
enum StateSlot {
    /// Replace it with the chunk's state at this index.
    Whole(usize),
    /// Apply the chunk's register changes in this range.
    Changes(std::ops::Range<usize>),
}

/// Commands for the worker, in order. The worker hands each chunk back once it has drawn
/// it, so the guest thread reuses its buffers. The worker drops the whole states, keeping the
/// register banks only they held for the guest thread's next copies.
#[derive(Default)]
struct Chunk {
    entries: Vec<Entry>,
    // How many entries are not direct draws.
    commands: usize,
    states: Vec<State>,
    slots: Vec<StateSlot>,
    changes: Vec<(u16, u32)>,
    resources: Vec<DrawResources>,
    // The vertices of each direct draw, and their bytes.
    counts: Vec<u16>,
    bytes: Vec<u8>,
    // Boxed: chunks are reused, and the work channel's messages stay small.
    returned: Box<ReturnedBanks>,
}

impl Chunk {
    fn new() -> Self {
        Self {
            entries: Vec::with_capacity(CHUNK_COMMANDS),
            ..Self::default()
        }
    }

    /// Drop the states on the worker, which has just read their banks, rather than on the
    /// guest thread, where the banks have gone cold.
    fn release_states(&mut self) {
        for state in self.states.drain(..) {
            self.returned.take(state);
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        // The decoder's next copies of shared banks reuse the banks only these states held.
        self.returned.give_back();
        for state in self.states.drain(..) {
            state.recycle();
        }
        self.slots.clear();
        self.changes.clear();
        self.resources.clear();
        self.counts.clear();
        self.commands = 0;
        self.bytes.clear();
    }

    /// Whether it holds as many commands as go to the worker at once.
    fn full(&self) -> bool {
        self.commands + self.counts.len() >= CHUNK_COMMANDS
    }
}

impl DirectDraw {
    /// The draw as the renderer takes it, with its own copies of the shared parts.
    fn owned(
        &self,
        state: State,
        resources: &[DrawResources],
        vertices: Vec<alchemii_gx::Vertex>,
    ) -> Draw {
        let resources = &resources[self.resources];
        Draw {
            state,
            primitive: self.primitive,
            vertices,
            colours: self.colours,
            constants: self.constants,
            images: resources.images.clone(),
            copy_dependencies: resources.copy_dependencies.clone(),
        }
    }
}

// Past this many vertices the reused draw gives back its extra storage.
const SCRATCH_VERTICES: usize = 1 << 14;

/// The worker's one reusable draw for direct draws. Its register state is the worker's own,
/// updated in place by each draw's changes, so neither thread copies a register bank for a
/// draw. A chunk's shared textures are swapped into it while its draws use them and swapped
/// back before the chunk is returned, so the worker neither counts references nor allocates
/// for each draw.
#[derive(Default)]
struct DirectScratch {
    draw: Option<Draw>,
    // The chunk slot whose textures are in `draw`.
    resources: Option<usize>,
    draws: u64,
    reuses: u64,
    applied_deltas: u64,
}

impl DirectScratch {
    fn load(
        &mut self,
        states: &mut [State],
        slots: &[StateSlot],
        changes: &[(u16, u32)],
        resources: &mut [DrawResources],
        entry: &DirectDraw,
    ) -> &mut Draw {
        let slot = entry.state.map(|slot| &slots[slot]);
        // The first draw's copies only hold the places that the swaps below fill.
        let draw = self.draw.get_or_insert_with(|| {
            let Some(&StateSlot::Whole(index)) = slot else {
                panic!("the first direct draw sends a whole register state");
            };
            entry.owned(states[index].clone(), resources, Vec::new())
        });
        match slot {
            None => {}
            // The worker's previous state goes back with the chunk, whose banks the guest
            // thread reuses.
            Some(&StateSlot::Whole(index)) => std::mem::swap(&mut draw.state, &mut states[index]),
            Some(StateSlot::Changes(range)) => {
                assert!(draw.state.apply_register_delta(&changes[range.clone()]));
                self.applied_deltas += 1;
            }
        }
        if self.resources != Some(entry.resources) {
            if let Some(previous) = self.resources {
                swap_resources(draw, &mut resources[previous]);
            }
            swap_resources(draw, &mut resources[entry.resources]);
            self.resources = Some(entry.resources);
        }
        draw.primitive = entry.primitive;
        draw.colours = entry.colours;
        draw.constants = entry.constants;
        if draw.vertices.capacity() > SCRATCH_VERTICES {
            draw.vertices = Vec::new();
        }
        self.draws += entry.counts.len() as u64;
        if draw.vertices.capacity() >= entry.vertices {
            self.reuses += 1;
        }
        draw
    }

    /// Give the chunk back its textures. The draw keeps its register state for the next chunk.
    fn release(&mut self, resources: &mut [DrawResources]) {
        let Some(draw) = &mut self.draw else {
            return;
        };
        if let Some(slot) = self.resources.take() {
            swap_resources(draw, &mut resources[slot]);
        }
    }
}

fn swap_resources(draw: &mut Draw, resources: &mut DrawResources) {
    std::mem::swap(&mut draw.images, &mut resources.images);
    std::mem::swap(
        &mut draw.copy_dependencies,
        &mut resources.copy_dependencies,
    );
}

/// Work not yet given to the worker: messages the full channel refused, in order, and the
/// chunk of commands being collected while the guest thread has handed it over.
#[derive(Default)]
struct Outbox {
    queued: VecDeque<Work>,
    // Empty while the sink collects into its own chunk.
    chunk: Chunk,
    // Chunks the worker has finished with.
    spare: Option<Receiver<Chunk>>,
    statistics: SubmitStatistics,
    #[cfg(feature = "window-shell")]
    last_field: Option<(u64, u64)>,
}

#[derive(Default)]
struct Pending {
    outbox: Mutex<Outbox>,
    // Checked after each hardware operation. Only the producer and the drain change it,
    // both under the outbox lock.
    backpressure: AtomicBool,
}

impl Pending {
    fn take_all(&self) -> VecDeque<Work> {
        let mut outbox = self.outbox.lock().expect("GPU outbox lock");
        self.backpressure.store(false, Ordering::Relaxed);
        outbox.take_all()
    }
}

impl Outbox {
    /// Everything not yet sent, in order, including a partial chunk.
    fn take_all(&mut self) -> VecDeque<Work> {
        if !self.chunk.entries.is_empty() {
            let chunk = self.take_chunk();
            self.queued
                .push_back(Work::Render(chunk, WindowField::default()));
        }
        std::mem::take(&mut self.queued)
    }

    /// The chunk collected so far, replaced by one the worker handed back if there is one.
    fn take_chunk(&mut self) -> Chunk {
        let next = self.next_chunk();
        std::mem::replace(&mut self.chunk, next)
    }

    /// An empty chunk: one the worker handed back if there is one, else a new one.
    fn next_chunk(&mut self) -> Chunk {
        match self.spare.as_ref().map(Receiver::try_recv) {
            Some(Ok(mut chunk)) => {
                chunk.clear();
                self.statistics.reused_chunks += 1;
                chunk
            }
            _ => {
                self.statistics.new_chunks += 1;
                Chunk::new()
            }
        }
    }

    /// Add the draws the sink counted since it last held the lock.
    fn count(&mut self, counted: &mut SubmitStatistics) {
        add_counts(&mut self.statistics, &std::mem::take(counted));
        self.statistics.outbox_locks += 1;
    }
}

impl Queued {
    /// Hand every queued command to the worker, in order, waiting for room.
    fn drain(&mut self) -> bool {
        self.hand_over();
        let queued = self.pending.take_all();
        queued
            .into_iter()
            .all(|work| waits::send(&self.input, work, Phase::GpuQueue).is_ok())
    }

    fn chunk(&mut self) -> &mut Chunk {
        collecting(&mut self.chunk, &self.pending, &mut self.counted)
    }

    /// Put a partial chunk and the draws counted since the last lock where the worker
    /// handle's drain finds them, as if each command had gone to the outbox itself.
    fn hand_over(&mut self) {
        let chunk = self.chunk.take_if(|chunk| !chunk.entries.is_empty());
        if chunk.is_none() && self.counted.direct_draws == 0 {
            return;
        }
        let Ok(mut outbox) = self.pending.outbox.lock() else {
            return;
        };
        outbox.count(&mut self.counted);
        if let Some(chunk) = chunk {
            outbox.chunk = chunk;
        }
    }

    /// Send the chunk collected so far, or queue it behind earlier work the channel refused.
    /// `present` is the field a presentation at its end shows.
    fn send_chunk(&mut self, present: Option<(u64, u64)>) {
        let mut outbox = self.pending.outbox.lock().expect("GPU outbox lock");
        outbox.count(&mut self.counted);
        #[cfg(feature = "window-shell")]
        if present.is_some() {
            outbox.last_field = present;
        }
        let chunk = match self.chunk.take() {
            Some(chunk) => chunk,
            None => std::mem::take(&mut outbox.chunk),
        };
        self.chunk = Some(outbox.next_chunk());
        let work = Work::Render(
            chunk,
            if present.is_some() {
                self.window_field
            } else {
                WindowField::default()
            },
        );
        if !outbox.queued.is_empty() {
            outbox.queued.push_back(work);
        } else if let Err(mpsc::TrySendError::Full(work)) = self.input.try_send(work) {
            outbox.queued.push_back(work);
            self.pending.backpressure.store(true, Ordering::Relaxed);
        }
    }
}

fn add_counts(into: &mut SubmitStatistics, counted: &SubmitStatistics) {
    into.direct_draws += counted.direct_draws;
    into.shared_states += counted.shared_states;
    into.full_states += counted.full_states;
    into.state_deltas += counted.state_deltas;
    into.delta_words += counted.delta_words;
    into.delta_quarters += counted.delta_quarters;
    into.shared_resources += counted.shared_resources;
}

/// The chunk being collected. The sink keeps it between hand-overs, so a draw does not take
/// the outbox lock; after a hand-over it takes back whatever the outbox now holds.
fn collecting<'a>(
    chunk: &'a mut Option<Chunk>,
    pending: &Pending,
    counted: &mut SubmitStatistics,
) -> &'a mut Chunk {
    chunk.get_or_insert_with(|| {
        let mut outbox = pending.outbox.lock().expect("GPU outbox lock");
        outbox.count(counted);
        std::mem::take(&mut outbox.chunk)
    })
}

impl Drop for Queued {
    // A sink replaced or dropped leaves its commands for the worker handle to drain.
    fn drop(&mut self) {
        self.hand_over();
    }
}

impl Queued {
    /// Puts what a direct draw shares with the one before it into the chunk where it differs:
    /// the slot of its register changes, if any, and the index of its textures.
    fn draw_parts(
        &mut self,
        state: &State,
        images: &[Option<Arc<Image>>; 8],
        copy_dependencies: &[u64],
    ) -> (Option<usize>, usize) {
        if self.fast_efb.is_none() {
            self.efb.drew(state);
        }
        let chunk = collecting(&mut self.chunk, &self.pending, &mut self.counted);
        let counted = &mut self.counted;
        let slot = match &mut self.registers {
            Some(registers) if registers.same(state) => None,
            Some(registers) => {
                let start = chunk.changes.len();
                let mut deltas = DeltaStatistics::default();
                registers.record_changes(state, &mut chunk.changes, &mut deltas);
                counted.delta_quarters += deltas.quarters;
                // Words written back to what they were leave nothing to send.
                (deltas.deltas != 0).then(|| {
                    counted.state_deltas += 1;
                    counted.delta_words += deltas.words;
                    StateSlot::Changes(start..chunk.changes.len())
                })
            }
            None => {
                self.registers = Some(RegisterMirror::new(state));
                counted.full_states += 1;
                chunk.states.push(state.clone());
                Some(StateSlot::Whole(chunk.states.len() - 1))
            }
        };
        let state = slot.map(|slot| {
            chunk.slots.push(slot);
            chunk.slots.len() - 1
        });
        if state.is_none() {
            counted.shared_states += 1;
        }
        let same_resources = chunk.resources.last().is_some_and(|last| {
            last.copy_dependencies == copy_dependencies
                && last.images.iter().zip(images).all(|pair| match pair {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                })
        });
        if same_resources {
            counted.shared_resources += 1;
        } else {
            chunk.resources.push(DrawResources {
                images: images.clone(),
                copy_dependencies: copy_dependencies.to_vec(),
            });
        }
        (state, chunk.resources.len() - 1)
    }
}

impl Sink for Queued {
    fn submit(&mut self, command: Command) {
        self.submit_batch(command.map_vertices(|v, _| VertexBatch::Decoded(v)));
    }

    fn submit_batch(&mut self, command: Command<VertexBatch>) {
        let present = match &command {
            Command::Present(present) => Some((present.frame.time, present.frame.field_cycles)),
            _ => None,
        };
        if present.is_some() {
            self.presented.fetch_add(1, Ordering::Relaxed);
        }
        if self.fast_efb.is_none() {
            self.efb.submitted(&command);
        }
        // A presentation goes out at once; synchronous reads send the partial chunk themselves.
        let chunk = self.chunk();
        chunk.entries.push(Entry::Command(command));
        chunk.commands += 1;
        if present.is_some() || chunk.full() {
            self.send_chunk(present);
        }
    }

    fn borrows_direct_vertices(&self) -> bool {
        true
    }

    // The draw's bytes are copied into the chunk's buffer, its registers go as the words
    // changed since the draw before, and its textures are shared with the draw before it when
    // they are unchanged. The worker sees the same draws in the same order as when each draw
    // carried its own copies.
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
        let (state, resources) = self.draw_parts(state, images, copy_dependencies);
        self.counted.direct_draws += 1;
        let chunk = collecting(&mut self.chunk, &self.pending, &mut self.counted);
        let (start, first) = (chunk.bytes.len(), chunk.counts.len());
        chunk.bytes.extend_from_slice(bytes);
        chunk
            .counts
            .push(u16::try_from(count).expect("a draw command counts its vertices in 16 bits"));
        chunk.entries.push(Entry::Direct(DirectDraw {
            state,
            resources,
            primitive,
            format,
            counts: first..first + 1,
            vertices: count,
            bytes: start..chunk.bytes.len(),
            colours,
            constants,
        }));
        if chunk.full() {
            self.send_chunk(None);
        }
    }

    // One entry for as many of the draws as the chunk has room for: their shared parts are
    // compared and sent once, and their vertices copied in one piece.
    fn submit_direct_run(
        &mut self,
        state: &State,
        primitive: Primitive,
        format: u8,
        mut counts: &[u16],
        mut bytes: &[u8],
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: &[Option<Arc<Image>>; 8],
        copy_dependencies: &[u64],
    ) {
        let vertices = |counts: &[u16]| counts.iter().copied().map(usize::from).sum::<usize>();
        let size = bytes.len() / vertices(counts).max(1);
        while !counts.is_empty() {
            let (state, resources) = self.draw_parts(state, images, copy_dependencies);
            let chunk = collecting(&mut self.chunk, &self.pending, &mut self.counted);
            // A sent chunk is replaced at once, so there is room for one draw at least.
            let taken = chunk.commands + chunk.counts.len();
            let room = CHUNK_COMMANDS.saturating_sub(taken).max(1);
            let (now, later) = counts.split_at(room.min(counts.len()));
            let vertices = vertices(now);
            let (piece, rest) = bytes.split_at(vertices * size);
            let (start, first) = (chunk.bytes.len(), chunk.counts.len());
            chunk.bytes.extend_from_slice(piece);
            chunk.counts.extend_from_slice(now);
            chunk.entries.push(Entry::Direct(DirectDraw {
                state,
                resources,
                primitive,
                format,
                counts: first..chunk.counts.len(),
                vertices,
                bytes: start..chunk.bytes.len(),
                colours,
                constants,
            }));
            let full = chunk.full();
            let others = now.len() as u64 - 1;
            self.counted.direct_draws += others + 1;
            self.counted.shared_states += others;
            self.counted.shared_resources += others;
            if full {
                self.send_chunk(None);
            }
            (counts, bytes) = (later, rest);
        }
    }

    fn returning_to_host(&mut self) {
        self.hand_over();
    }

    fn window_field(&mut self, field: WindowField) {
        self.window_field = field;
    }

    fn needs_drain(&self) -> bool {
        self.pending.backpressure.load(Ordering::Relaxed)
    }

    fn samples_retained_textures(&self) -> bool {
        true
    }

    fn samples_retained_mips(&self) -> bool {
        !self.texture_keys
    }

    fn samples_cropped_retained_textures(&self, size: [u32; 2]) -> bool {
        !self.texture_keys && self.retains_overlapping_copies(size)
    }

    fn reads_frame_copies(&self) -> bool {
        true
    }

    fn retains_overlapping_copies(&self, size: [u32; 2]) -> bool {
        size.into_iter().all(|size| size <= self.max_copy_dimension)
    }

    fn presents_retained_frames(&self) -> bool {
        true
    }

    fn pending_copy_pixel_budget(&self) -> Option<usize> {
        Some(self.copy_pixel_budget)
    }

    fn release_copy(&mut self, range: Range) {
        self.submit(Command::ReleaseCopy(range));
    }

    fn tracks_copy_dependencies(&self) -> bool {
        self.copy_dependencies
    }

    fn captures_texture_keys(&self) -> bool {
        self.texture_keys
    }

    // The copy is read back at once, after every command before it, so the guest's first read
    // sees its bytes. A copy the worker cannot read back (no retained texture of that size)
    // stays unavailable; the guest then reads memory as it is.
    fn read_copy(&mut self, range: Range) -> Option<CopyPixels> {
        if self.unavailable.contains(&range) {
            return None;
        }
        self.statistics.copy_reads.fetch_add(1, Ordering::Relaxed);
        if !self.drain()
            || waits::send(&self.input, Work::ReadCopy(range), Phase::GpuQueue).is_err()
        {
            return None;
        }
        let pixels = match waits::recv(
            &self.replies.lock().expect("GPU reply lock"),
            Phase::GpuCopy,
        ) {
            Ok(Reply::Copy(pixels)) => pixels,
            _ => None,
        };
        if pixels.is_none() {
            if self.unavailable.len() >= 128 {
                self.unavailable.clear();
            }
            self.unavailable.insert(range);
        }
        pixels
    }

    fn read_efb(&mut self, state: &State, pe: &[u16; 5], address: u32) -> u32 {
        if let Some(shared) = &self.fast_efb {
            self.efb_peeked.store(true, Ordering::Relaxed);
            // If publication is in progress, keep using the last completed snapshot we saw.
            let latest = shared.try_lock().ok().map(|snapshot| snapshot.clone());
            if let Some(latest) = latest {
                self.last_fast_snapshot = latest;
            }
            return self.last_fast_snapshot.as_ref().map_or_else(
                || EfbSnapshot::clear_value(state, pe, address),
                |snapshot| snapshot.read(state, pe, address),
            );
        }
        if !self.efb.current(state, address) {
            self.statistics
                .efb_snapshots
                .fetch_add(1, Ordering::Relaxed);
            let snapshot = if self.drain()
                && waits::send(&self.input, Work::ReadEfb, Phase::GpuQueue).is_ok()
            {
                match waits::recv(&self.replies.lock().expect("GPU reply lock"), Phase::GpuEfb) {
                    Ok(Reply::Efb(snapshot)) => snapshot,
                    _ => None,
                }
            } else {
                None
            };
            self.efb = EfbReads {
                snapshot,
                taken: true,
                ..EfbReads::default()
            };
        }
        self.efb
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.read(state, pe, address))
            .unwrap_or_else(|| EfbSnapshot::clear_value(state, pe, address))
    }
}

#[cfg(feature = "window-shell")]
pub(super) struct Observation {
    pub time: f64,
    pub size: [usize; 2],
    pub rgb: Vec<u8>,
}

/// A display read-back on its way to the observer, from whichever back end drew the field.
#[cfg(feature = "window-shell")]
trait PendingRead: Send {
    fn completed(&self) -> Option<Result<Vec<u8>, String>>;
}

#[cfg(feature = "window-shell")]
impl<B: alchemii_gfx::Backend> PendingRead for alchemii_gpu::DisplayRead<B>
where
    alchemii_gpu::DisplayRead<B>: Send,
{
    fn completed(&self) -> Option<Result<Vec<u8>, String>> {
        alchemii_gpu::DisplayRead::completed(self)
    }
}

#[cfg(feature = "window-shell")]
pub(super) struct Observer {
    calibration: Arc<Mutex<super::pointer_calibration::Calibration>>,
    observing: Arc<AtomicBool>,
    output: SyncSender<Observation>,
    hz: u32,
    pending: Option<(f64, [usize; 2], Box<dyn PendingRead>)>,
}

#[cfg(feature = "window-shell")]
impl Observer {
    pub fn new(
        calibration: Arc<Mutex<super::pointer_calibration::Calibration>>,
        output: SyncSender<Observation>,
        hz: u32,
    ) -> Self {
        let observing = calibration.lock().expect("window state lock").observing();
        Self {
            calibration,
            observing,
            output,
            hz,
            pending: None,
        }
    }

    fn presented<B: alchemii_gfx::Backend>(
        &mut self,
        cycle: u64,
        picture: &alchemii_gpu::DisplayPicture<B>,
    ) where
        alchemii_gpu::DisplayRead<B>: Send,
    {
        // Between attempts this flag is all a presented picture costs.
        if !self.observing.load(Ordering::Relaxed) {
            self.pending = None;
            return;
        }
        let time = cycle as f64 / f64::from(self.hz);
        let size = picture.observed_size();
        let Ok(mut state) = self.calibration.try_lock() else {
            return;
        };
        state.picture_size(size);
        use super::pointer_calibration::Stage;
        if !matches!(state.view().stage, Stage::Probing | Stage::Marking) {
            self.pending = None;
            return;
        }
        let requested = state.wants_frame(time);
        drop(state);
        if let Some((time, size, read)) = &self.pending {
            let Some(result) = read.completed() else {
                return;
            };
            if let Ok(rgb) = result {
                let _ = self.output.try_send(Observation {
                    time: *time,
                    size: *size,
                    rgb,
                });
            }
            self.pending = None;
        }
        if requested {
            self.pending = picture
                .observe()
                .map(|read| (time, size, Box::new(read) as Box<dyn PendingRead>));
        }
    }
}

/// `ALCHEMII_PICTURE_SIZE=<n>`: logs the n-th presented picture's size as the renderer made
/// it, at the rendering scale and before the window's filter fits it to the window (the
/// upscaling gate, docs/rune-gui-rust.md). Counted like `ALCHEMII_METAL_CAPTURE`, whose capture
/// of the same present shows what the window drew from it.
#[cfg(feature = "window-shell")]
struct PictureSize {
    at: u64,
    shown: u64,
}

#[cfg(feature = "window-shell")]
impl PictureSize {
    fn requested() -> Option<Self> {
        let at = std::env::var("ALCHEMII_PICTURE_SIZE").ok()?.parse().ok()?;
        Some(Self { at, shown: 0 })
    }

    fn shown<B: alchemii_gfx::Backend>(&mut self, picture: &alchemii_gpu::DisplayPicture<B>) {
        self.shown += 1;
        if self.shown == self.at {
            let [width, height] = picture.size();
            eprintln!("picture {}: {width}x{height}", self.at);
        }
    }
}

/// A window surface the presenter thread draws fields into.
#[cfg(feature = "window-shell")]
pub(super) trait WindowSurface: Send + 'static {
    type Gfx: alchemii_gfx::Backend + Send;

    /// Draws the next frame with `blit`, which records the picture into the target and
    /// submits it (the interface texture argument is always `None`: menus are Rune's). False when
    /// the surface had no frame to draw this time.
    fn show(
        &mut self,
        gfx: &Self::Gfx,
        blit: impl FnOnce(
            alchemii_gfx::Texture,
            alchemii_gfx::Format,
            [u32; 2],
            Option<alchemii_gfx::Texture>,
        ),
    ) -> Result<bool, String>;

    fn resize(&mut self, gfx: &Self::Gfx, size: [u32; 2]);

    /// Whether the shell has taken the entire window for its own UI.
    fn covered(&self) -> bool {
        false
    }

    /// Delivers a redraw when paused, so no later game field is needed.
    fn flush_preview(&mut self, _gfx: &Self::Gfx) {}

    /// Told after a picture was presented: its size, and the rectangle it was fitted to.
    fn shown(&self, _picture: [usize; 2], _bounds: [f32; 4]) {}

    /// How many times larger the window is than the pictures drawn for it.
    fn enlarged(&self) -> f32 {
        1.0
    }

    /// Applies the vsync choice of `options`.
    fn policy(&mut self, gfx: &Self::Gfx, options: super::presentation::Options);
}

/// The window's Metal layer (`zig/gpu/native.zig`): the executor's presenter thread draws
/// the picture into the next drawable (the game-only window, which has no menus).
#[cfg(all(feature = "window-shell", target_os = "macos"))]
pub(super) struct MetalSurface {
    layer: alchemii_metal::presenter::Layer,
    size: [u32; 2],
    /// `ALCHEMII_METAL_CAPTURE=<file.png>@<n>`: the n-th presentation's drawable, read back.
    capture: Option<(std::path::PathBuf, u64)>,
    shown: u64,
}

#[cfg(all(feature = "window-shell", target_os = "macos"))]
impl MetalSurface {
    pub(super) fn new(
        _: &alchemii_metal::Metal,
        layer: alchemii_metal::presenter::Layer,
        size: [u32; 2],
    ) -> Self {
        layer.resize(size[0], size[1]);
        let capture = std::env::var("ALCHEMII_METAL_CAPTURE")
            .ok()
            .and_then(|value| {
                let (path, at) = value.rsplit_once('@')?;
                Some((path.into(), at.parse().ok()?))
            });
        if capture.is_some() {
            layer.set_framebuffer_only(false);
        }
        Self {
            layer,
            size,
            capture,
            shown: 0,
        }
    }
}

#[cfg(all(feature = "window-shell", target_os = "macos"))]
impl WindowSurface for MetalSurface {
    type Gfx = alchemii_metal::Metal;

    fn show(
        &mut self,
        gfx: &alchemii_metal::Metal,
        blit: impl FnOnce(
            alchemii_gfx::Texture,
            alchemii_gfx::Format,
            [u32; 2],
            Option<alchemii_gfx::Texture>,
        ),
    ) -> Result<bool, String> {
        let [width, height] = self.size;
        if width == 0 || height == 0 {
            return Ok(false);
        }
        gfx.set_canvas(width, height);
        let target = alchemii_gfx::Backend::acquire_surface(gfx);
        self.shown += 1;
        let capture = self
            .capture
            .as_ref()
            .filter(|(_, at)| *at == self.shown)
            .map(|(path, _)| path.clone());
        if capture.is_some() {
            gfx.capture_next_present();
        }
        blit(target, alchemii_gfx::Format::Bgra8, self.size, None);
        if let Some(path) = capture {
            capture_drawable(gfx, target, self.size, &path)?;
        }
        alchemii_gfx::Backend::release_surface(gfx, target);
        Ok(true)
    }

    fn resize(&mut self, _: &alchemii_metal::Metal, size: [u32; 2]) {
        if self.size != size {
            self.size = size;
            if size[0] != 0 && size[1] != 0 {
                self.layer.resize(size[0], size[1]);
            }
        }
    }

    fn policy(&mut self, _: &alchemii_metal::Metal, options: super::presentation::Options) {
        self.layer.set_vsync(options.vsync_on());
    }
}

/// Writes the drawable presented for `target` (`[width, height]` pixels, the layer's
/// drawable size) as a PNG.
#[cfg(all(feature = "window-shell", target_os = "macos"))]
fn capture_drawable(
    gfx: &alchemii_metal::Metal,
    target: alchemii_gfx::Texture,
    [width, height]: [u32; 2],
    path: &Path,
) -> Result<(), String> {
    let (bgra, pitch) = gfx
        .surface_pixels(target)
        .map_err(|error| format!("window capture: {error}"))?;
    let (width, height, pitch) = (width as usize, height as usize, pitch as usize);
    if pitch < width * 4 || bgra.len() < pitch * height {
        return Err("window capture: the drawable is not the layer's size".into());
    }
    let mut rgb = Vec::with_capacity(width * height * 3);
    for row in bgra.chunks_exact(pitch).take(height) {
        for pixel in row[..width * 4].as_chunks::<4>().0 {
            rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
    }
    std::fs::write(path, super::capture::png(width, height, &rgb))
        .map_err(|error| format!("window capture {}: {error}", path.display()))?;
    eprintln!("window capture: {} ({width}x{height})", path.display());
    Ok(())
}

/// The Rune shell's target (docs/rune-gui-rust.md, "Frames"): the presenter draws into the
/// executor's exported IOSurfaces at the game area's size, with the same picture bounds as a
/// drawable, and the shell samples them. The shell draws its own menus and its
/// display link paces its window.
#[cfg(all(feature = "window-shell", target_os = "macos"))]
pub(super) struct ExportSurface {
    link: Arc<super::host::HostLink>,
    size: [u32; 2],
    /// `ALCHEMII_METAL_CAPTURE=<file.png>@<n>`, as for the layer.
    capture: Option<(std::path::PathBuf, u64)>,
    shown: u64,
}

#[cfg(all(feature = "window-shell", target_os = "macos"))]
pub(super) fn metal_for_host(
    link: Arc<super::host::HostLink>,
    size: [u32; 2],
) -> Result<(alchemii_metal::Metal, ExportSurface), String> {
    back_end_refused()?;
    let device = alchemii_metal::Device::new().ok_or_else(|| back_end_error("no Metal device"))?;
    let mut options = alchemii_metal::Options::new(size[0].max(1), size[1].max(1));
    options.export = Some(Arc::new(LinkSink(link.clone())));
    let gfx = alchemii_metal::Metal::new(device, options).map_err(back_end_error)?;
    let capture = std::env::var("ALCHEMII_METAL_CAPTURE")
        .ok()
        .and_then(|value| {
            let (path, at) = value.rsplit_once('@')?;
            Some((path.into(), at.parse().ok()?))
        });
    Ok((
        gfx,
        ExportSurface {
            link,
            size,
            capture,
            shown: 0,
        },
    ))
}

#[cfg(all(feature = "window-shell", target_os = "macos"))]
impl WindowSurface for ExportSurface {
    type Gfx = alchemii_metal::Metal;

    fn shown(&self, picture: [usize; 2], bounds: [f32; 4]) {
        self.link.set_shown(picture, bounds);
    }

    fn show(
        &mut self,
        gfx: &alchemii_metal::Metal,
        blit: impl FnOnce(
            alchemii_gfx::Texture,
            alchemii_gfx::Format,
            [u32; 2],
            Option<alchemii_gfx::Texture>,
        ),
    ) -> Result<bool, String> {
        let [width, height] = self.size;
        if width == 0 || height == 0 {
            return Ok(false);
        }
        gfx.set_canvas(width, height);
        let target = alchemii_gfx::Backend::acquire_surface(gfx);
        self.shown += 1;
        let capture = self
            .capture
            .as_ref()
            .filter(|(_, at)| *at == self.shown)
            .map(|(path, _)| path.clone());
        if capture.is_some() {
            gfx.capture_next_present();
        }
        blit(target, alchemii_gfx::Format::Bgra8, self.size, None);
        if let Some(path) = capture {
            capture_drawable(gfx, target, self.size, &path)?;
        }
        alchemii_gfx::Backend::release_surface(gfx, target);
        Ok(true)
    }

    fn resize(&mut self, _: &alchemii_metal::Metal, size: [u32; 2]) {
        self.size = size;
    }

    fn policy(&mut self, _: &alchemii_metal::Metal, _: super::presentation::Options) {}
}

/// The Rune shell's target on Vulkan (docs/rune-gui-rust.md, "Frames", byte path): the
/// presenter draws into an offscreen BGRA8 surface texture at the game area's size, exactly
/// as for a swapchain, and copies it into one of a ring of read slots. It never waits for that
/// copy: each show hands the shell the newest finished copy, so the picture is one field late.
#[cfg(feature = "window-shell")]
pub(super) struct ByteSurface {
    link: Arc<super::host::HostLink>,
    size: [u32; 2],
    /// The read slots, all made for `slot_size`.
    slots: Vec<alchemii_gfx::ReadSlot>,
    slot_size: [u32; 2],
    /// Copies in flight, oldest first: slot index, size and pitch.
    pending: std::collections::VecDeque<(usize, [u32; 2], u32)>,
    /// Pictures shown, to look at free memory now and then.
    #[cfg(target_os = "linux")]
    shows: u32,
    /// When they last shrank in play. They stay small for a while, since each change is seen.
    #[cfg(target_os = "linux")]
    shrank: Option<Instant>,
    /// Little memory is free: pictures have half the window's size, and the shell enlarges them.
    small: bool,
}

/// Smaller pictures than this never shrink.
#[cfg(all(feature = "window-shell", target_os = "linux"))]
const LARGE_PICTURE: u64 = 16 << 20;
#[cfg(all(feature = "window-shell", target_os = "linux"))]
const SMALL_FOR: Duration = Duration::from_secs(60);

/// The most read slots: one being written, one or two waiting for the shell. Each holds a whole
/// window, so they are made as the copies need them.
#[cfg(feature = "window-shell")]
const BYTE_SLOTS: usize = 3;

#[cfg(feature = "window-shell")]
impl ByteSurface {
    pub(super) fn new(link: Arc<super::host::HostLink>, size: [u32; 2]) -> Self {
        Self {
            link,
            size,
            slots: Vec::new(),
            slot_size: [0, 0],
            pending: std::collections::VecDeque::new(),
            #[cfg(target_os = "linux")]
            shows: 0,
            #[cfg(target_os = "linux")]
            shrank: None,
            // A start takes memory faster than anything here could follow: large pictures only
            // with room for all of them.
            small: cfg!(target_os = "linux"),
        }
    }

    /// The size of the next picture. Several of them are on their way to the window at any time,
    /// which near the driver's limit is what ends the game.
    fn drawn_size(&mut self) -> [u32; 2] {
        #[cfg(target_os = "linux")]
        {
            let shows = self.shows;
            self.shows = shows.wrapping_add(1);
            if shows.is_multiple_of(8) {
                let bytes = self.size.iter().map(|&v| u64::from(v)).product::<u64>() * 4;
                let first = shows == 0;
                let stay = self.shrank.is_some_and(|at| at.elapsed() < SMALL_FOR);
                let small = bytes >= LARGE_PICTURE
                    && (stay || super::disc_cache::short_for_pictures(self.small, bytes));
                if small != self.small || first && small {
                    self.small = small;
                    self.shrank = (small && !first).then(Instant::now);
                    if first && !small {
                        return self.size;
                    }
                    eprintln!(
                        "display: {}",
                        if small {
                            "little memory is free, pictures get half the window's size"
                        } else {
                            "pictures get the window's size again"
                        }
                    );
                }
            }
        }
        if self.small {
            self.size.map(|v| v.div_ceil(2))
        } else {
            self.size
        }
    }

    /// Hands the newest finished copy to the shell and frees older finished ones.
    fn deliver(&mut self, gfx: &alchemii_vulkan::Vulkan) {
        use alchemii_gfx::{Backend, ReadState};
        gfx.poll(false);
        let mut newest = None;
        while let Some(&(index, size, pitch)) = self.pending.front() {
            match gfx.read_state(self.slots[index]) {
                ReadState::Pending => break,
                ReadState::Ready => newest = Some((index, size, pitch)),
                _ => {}
            }
            self.pending.pop_front();
        }
        if let Some((index, [width, height], pitch)) = newest {
            let bgra = gfx.take_read(self.slots[index]);
            if self.link.pictures.wanted() {
                self.link
                    .keep_picture([width, height], || (bgra.clone(), pitch as usize));
            }
            if let Some(sink) = self.link.sink() {
                sink.bytes(width, height, pitch as usize, bgra);
            }
        }
    }
}

#[cfg(feature = "window-shell")]
impl WindowSurface for ByteSurface {
    type Gfx = alchemii_vulkan::Vulkan;

    fn shown(&self, picture: [usize; 2], bounds: [f32; 4]) {
        self.link.set_shown(picture, bounds);
    }

    fn enlarged(&self) -> f32 {
        if self.small { 2.0 } else { 1.0 }
    }

    fn covered(&self) -> bool {
        self.link.sink().is_some_and(|sink| sink.covered())
    }

    fn show(
        &mut self,
        gfx: &alchemii_vulkan::Vulkan,
        blit: impl FnOnce(
            alchemii_gfx::Texture,
            alchemii_gfx::Format,
            [u32; 2],
            Option<alchemii_gfx::Texture>,
        ),
    ) -> Result<bool, String> {
        use alchemii_gfx::Backend;
        let size = self.drawn_size();
        let [width, height] = size;
        if width == 0 || height == 0 {
            return Ok(false);
        }
        self.deliver(gfx);
        // The read-back pitch is aligned to 256 bytes.
        let pitch = (width * 4).next_multiple_of(256);
        if self.slot_size != size {
            // Copies of the old size are dropped with their slots.
            gfx.poll(true);
            for slot in self.slots.drain(..) {
                gfx.destroy_read_slot(slot);
            }
            self.pending.clear();
            self.slot_size = size;
        }
        let copying = |slot| self.pending.iter().any(|&(index, ..)| index == slot);
        let index = match (0..self.slots.len()).find(|&slot| !copying(slot)) {
            Some(index) => index,
            None if self.slots.len() < BYTE_SLOTS => {
                self.slots.push(gfx.create_read_slot(pitch * height));
                self.slots.len() - 1
            }
            // Every slot still copying: the shell keeps its last picture this field.
            None => return Ok(false),
        };
        gfx.configure_surface(width, height);
        let target = gfx.acquire_surface();
        blit(target, alchemii_gfx::Format::Bgra8, size, None);
        let mut list = alchemii_gfx::List::new();
        list.read(alchemii_gfx::Read {
            texture: target,
            mip: 0,
            aspect: alchemii_gfx::Aspect::All,
            rect: alchemii_gfx::Rect::sized(width, height),
            slot: self.slots[index],
            offset: 0,
            bytes_per_row: pitch,
        });
        gfx.submit(&list);
        gfx.release_surface(target);
        self.pending.push_back((index, size, pitch));
        Ok(true)
    }

    fn resize(&mut self, _: &alchemii_vulkan::Vulkan, size: [u32; 2]) {
        self.size = size;
    }

    fn flush_preview(&mut self, gfx: &alchemii_vulkan::Vulkan) {
        alchemii_gfx::Backend::poll(gfx, true);
        self.deliver(gfx);
    }

    fn policy(&mut self, _: &alchemii_vulkan::Vulkan, _: super::presentation::Options) {}
}

/// Hands the executor's exported frames to the shell's sink.
#[cfg(all(feature = "window-shell", target_os = "macos"))]
struct LinkSink(Arc<super::host::HostLink>);

#[cfg(all(feature = "window-shell", target_os = "macos"))]
impl alchemii_metal::export::Sink for LinkSink {
    fn frame(&self, frame: alchemii_metal::export::ExportedFrame) {
        if self.0.pictures.wanted() {
            self.0.keep_picture([frame.width, frame.height], || {
                frame.wait();
                frame.surface.read()
            });
        }
        if let Some(sink) = self.0.sink() {
            sink.metal(frame);
        }
    }
}

#[cfg(feature = "window-shell")]
struct Display<S: WindowSurface> {
    surface: S,
    core_hz: u32,
    observer: Option<Observer>,
    viewport: Arc<Mutex<Option<[f32; 4]>>>,
}

#[cfg(feature = "window-shell")]
struct WindowPicture<B: alchemii_gfx::Backend> {
    image: alchemii_gpu::DisplayPicture<B>,
    wide: bool,
    reference: Option<alchemii_gpu::DisplayPicture<B>>,
    anamorphic: bool,
}

#[cfg(feature = "window-shell")]
impl<B: alchemii_gfx::Backend> WindowPicture<B> {
    /// The picture the pointer calibration sees: at guest size, since an enhanced one can be
    /// too large for it, unless the shown picture covers more than the guest's.
    fn observed(&self) -> &alchemii_gpu::DisplayPicture<B> {
        let widened = self.wide && !self.anamorphic;
        self.reference
            .as_ref()
            .filter(|_| !widened)
            .unwrap_or(&self.image)
    }
}

#[cfg(feature = "window-shell")]
impl<B: alchemii_gfx::Backend> Clone for WindowPicture<B> {
    fn clone(&self) -> Self {
        Self {
            image: self.image.clone(),
            wide: self.wide,
            reference: self.reference.clone(),
            anamorphic: self.anamorphic,
        }
    }
}

#[cfg(feature = "window-shell")]
enum WindowWork<B: alchemii_gfx::Backend> {
    Field(FieldTime, WindowPicture<B>),
    Resize([u32; 2]),
    Reanchor,
    Policy(super::presentation::Options),
    Preview(WindowOptions, bool),
    Reset,
}

/// Starts the window's presenter thread once the worker has its renderer.
#[cfg(feature = "window-shell")]
type StartPresenter<B> = Box<dyn FnOnce(B) -> Result<PresenterThread<B>, String> + Send>;

/// Surface acquisition can block independently of guest rendering and readbacks.
#[cfg(feature = "window-shell")]
struct PresenterThread<B: alchemii_gfx::Backend> {
    input: mpsc::Sender<WindowWork<B>>,
    thread: JoinHandle<Result<(), String>>,
}

#[cfg(feature = "window-shell")]
impl<B: alchemii_gfx::Backend + Send> PresenterThread<B>
where
    alchemii_gpu::DisplayPicture<B>: Send,
    alchemii_gpu::DisplayRead<B>: Send,
{
    fn start<S: WindowSurface<Gfx = B>>(
        mut display: Display<S>,
        mut pacing: Pacer<(WindowPicture<B>, u64)>,
        gfx: B,
        mut filter: alchemii_render::display::Options,
    ) -> Result<Self, String> {
        let core_hz = display.core_hz;
        let (input, work) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("alchemii presentation".into())
            .spawn(move || {
                let mut presenter = alchemii_gpu::Presenter::new(&gfx);
                presenter.set_filter(filter);
                let mut picture_size = PictureSize::requested();
                let mut last: Option<WindowPicture<B>> = None;
                let mut deadline: Option<Instant> = None;
                loop {
                    let next = match deadline {
                        Some(deadline) => match work
                            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                        {
                            Ok(work) => Some(work),
                            Err(mpsc::RecvTimeoutError::Timeout) => None,
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        },
                        None => match work.recv() {
                            Ok(work) => Some(work),
                            Err(_) => break,
                        },
                    };
                    let mut redraw = false;
                    // After a surface stall, consider the whole ready burst before selecting
                    // a due field. Bound each drain so deadlines cannot starve.
                    for command in next.into_iter().chain(work.try_iter()).take(128) {
                        match command {
                            WindowWork::Field(time, picture) => {
                                pacing.push(Instant::now(), time, (picture, time.cycle));
                            }
                            WindowWork::Resize(size) => {
                                display.surface.resize(&gfx, size);
                                redraw = true;
                            }
                            WindowWork::Preview(options, reference_only) => {
                                pacing.reset();
                                if filter != options.filter {
                                    filter = options.filter;
                                    presenter.set_filter(filter);
                                }
                                if reference_only && let Some(picture) = &mut last {
                                    if let Some(reference) = picture.reference.take() {
                                        picture.image = reference;
                                    }
                                    picture.wide = picture.anamorphic
                                        && options.aspect != super::DisplayWidescreen::Off;
                                }
                                redraw = true;
                            }
                            WindowWork::Reanchor => pacing.reset(),
                            WindowWork::Policy(options) => {
                                pacing = Pacer::window(options.pacing, core_hz);
                                display.surface.policy(&gfx, options);
                                redraw = true;
                            }
                            WindowWork::Reset => {
                                pacing.reset();
                                last = None;
                            }
                        }
                    }
                    if display.surface.covered() {
                        // The guest can keep servicing Bluetooth. Avoid the
                        // window-size blit, readback and upload to Rune.
                        pacing.reset();
                        deadline = None;
                        alchemii_gpu::retire_dropped_textures();
                        continue;
                    }
                    let mut show = |shown: &WindowPicture<B>, cycle: Option<u64>| {
                        let (picture, wide) = (&shown.image, shown.wide);
                        if cycle.is_none() {
                            display.surface.flush_preview(&gfx);
                        }
                        let mut viewport = None;
                        let presented =
                            display
                                .surface
                                .show(&gfx, |target, format, size, overlay| {
                                    let bounds = picture.viewport(size, wide, filter.fit);
                                    viewport = Some(bounds);
                                    presenter.present_display_over(
                                        picture, target, format, bounds, overlay,
                                    );
                                })?;
                        if presented {
                            let enlarged = display.surface.enlarged();
                            viewport = viewport.map(|bounds| bounds.map(|v| v * enlarged));
                            if cycle.is_none() {
                                display.surface.flush_preview(&gfx);
                            }
                            if let Some(bounds) = viewport {
                                display.surface.shown(picture.size(), bounds);
                            }
                            *display.viewport.lock().expect("picture viewport lock") = viewport;
                        }
                        if presented && let Some(size) = &mut picture_size {
                            size.shown(picture);
                        }
                        if presented
                            && let Some(cycle) = cycle
                            && let Some(observer) = &mut display.observer
                        {
                            observer.presented(cycle, shown.observed());
                        }
                        // Pictures last held here retire on this thread.
                        alchemii_gpu::retire_dropped_textures();
                        Ok::<_, String>(presented)
                    };
                    let mut submitted = false;
                    deadline = pacing.submit(Instant::now(), |(picture, cycle)| {
                        submitted = show(picture, Some(*cycle))?;
                        if submitted {
                            last = Some(picture.clone());
                        }
                        Ok::<_, String>(submitted.then(Instant::now))
                    })?;
                    // Redraw for GUI changes while the guest is paused.
                    if redraw
                        && !submitted
                        && let Some(picture) = &last
                    {
                        show(picture, None)?;
                    }
                }
                Ok(())
            })
            .map_err(|error| error.to_string())?;
        Ok(Self { input, thread })
    }
}

#[cfg(feature = "window-shell")]
impl<B: alchemii_gfx::Backend> PresenterThread<B> {
    fn send(&self, work: WindowWork<B>) -> Result<(), String> {
        self.input
            .send(work)
            .map_err(|_| "GPU presentation worker stopped".into())
    }

    fn finish(self) -> Result<(), String> {
        drop(self.input);
        self.thread
            .join()
            .map_err(|_| "GPU presentation worker panicked")?
    }
}

pub struct Worker {
    // Presentations submitted, and frames received for them.
    presented: Arc<AtomicU64>,
    received: AtomicU64,
    input: SyncSender<Work>,
    pending: Arc<Pending>,
    frames: Receiver<Result<Frame, String>>,
    replies: Arc<Mutex<Receiver<Reply>>>,
    thread: Option<JoinHandle<Result<(), String>>>,
    exact: bool,
    copy_pixel_budget: usize,
    max_copy_dimension: u32,
    texture_keys: bool,
    copy_dependencies: bool,
    fast_efb: Option<SharedEfb>,
    efb_peeked: Arc<AtomicBool>,
    pub statistics: Arc<ReadStatistics>,
}

fn texture_paths(args: &Arguments) -> Result<Option<alchemii_gpu::texture_packs::Paths>, String> {
    let pack = args.settings.texture_pack.as_deref();
    if pack.is_none() && !args.settings.texture_dump {
        return Ok(None);
    }
    let root = args
        .storage
        .clone()
        .map_or_else(super::default_storage_path, Ok)?;
    let game = || {
        args.texture_game_code.map_or_else(
            || "unknown".into(),
            |bytes| {
                bytes
                    .into_iter()
                    .map(|byte| {
                        if byte.is_ascii_alphanumeric() {
                            char::from(byte)
                        } else {
                            '_'
                        }
                    })
                    .collect::<String>()
            },
        )
    };
    let pack = pack.and_then(|name| {
        let packs = root.join("texture-packs");
        // Require an exact component match on case-insensitive host volumes too.
        let mut entries = std::fs::read_dir(&packs).ok()?;
        entries.find_map(|entry| {
            let entry = entry.ok()?;
            (entry.file_name() == name).then(|| entry.path().join("v1"))
        })
    });
    if pack.is_none() && !args.settings.texture_dump {
        return Ok(None);
    }
    Ok(Some(alchemii_gpu::texture_packs::Paths {
        pack,
        dumps: args
            .settings
            .texture_dump
            .then(|| root.join("texture-dumps").join(game()).join("v1")),
    }))
}

impl Worker {
    pub(super) fn headless(args: &Arguments) -> Result<Self, String> {
        // Command buffer and device failures surface through the back ends themselves.
        let (_, failures) = mpsc::sync_channel(1);
        match native_gfx()? {
            #[cfg(target_os = "macos")]
            NativeGfx::Metal(gfx) => {
                let max_texture_size = alchemii_gfx::Backend::caps(&gfx).max_texture_size;
                Self::start(
                    gfx,
                    max_texture_size,
                    true,
                    args,
                    failures,
                    #[cfg(feature = "window-shell")]
                    None,
                )
            }
            NativeGfx::Vulkan(gfx) => {
                let max_texture_size = alchemii_gfx::Backend::caps(&gfx).max_texture_size;
                Self::start(
                    gfx,
                    max_texture_size,
                    false,
                    args,
                    failures,
                    #[cfg(feature = "window-shell")]
                    None,
                )
            }
        }
    }

    /// The window's renderer: the project's Metal executor on macOS (Vulkan through MoltenVK
    /// with `ALCHEMII_DESKTOP_GFX=vulkan`), the Vulkan executor elsewhere. An error means the
    /// back end could not start; the window then shows the software renderer.
    #[cfg(feature = "window-shell")]
    pub(super) fn window(
        window: Arc<winit::window::Window>,
        size: [u32; 2],
        args: &Arguments,
        core_hz: u32,
        viewport: Arc<Mutex<Option<[f32; 4]>>>,
        observer: Option<Observer>,
    ) -> Result<Self, String> {
        gpu_refused()?;
        if vulkan_desktop() {
            return Self::vulkan_window(window, size, args, core_hz, viewport, observer);
        }
        #[cfg(target_os = "macos")]
        return Self::metal_window(window, size, args, core_hz, viewport, observer);
        #[cfg(not(target_os = "macos"))]
        unreachable!("Vulkan is the desktop back end off macOS")
    }

    /// The renderer for a shell that owns the window (docs/rune-gui-rust.md): Metal drawing
    /// into exported IOSurfaces on macOS; Vulkan elsewhere (or with `ALCHEMII_DESKTOP_GFX=vulkan`),
    /// its pictures read back and handed to the shell as bytes.
    #[cfg(feature = "window-shell")]
    pub(super) fn hosted(
        link: Arc<super::host::HostLink>,
        size: [u32; 2],
        args: &Arguments,
        core_hz: u32,
        viewport: Arc<Mutex<Option<[f32; 4]>>>,
        observer: Option<Observer>,
    ) -> Result<Self, String> {
        gpu_refused()?;
        #[cfg(target_os = "macos")]
        if !vulkan_desktop() {
            let (gfx, surface) = metal_for_host(link, size)?;
            let max_texture_size = alchemii_gfx::Backend::caps(&gfx).max_texture_size;
            let display = Display {
                surface,
                core_hz,
                observer,
                viewport,
            };
            let pacing = Pacer::window(args.presentation.pacing, core_hz);
            let filter = args.filter;
            let (_, failures) = mpsc::sync_channel(1);
            return Self::start(
                gfx,
                max_texture_size,
                true,
                args,
                failures,
                Some(Box::new(move |gfx| {
                    PresenterThread::start(display, pacing, gfx, filter)
                })),
            );
        }
        back_end_refused()?;
        let gfx = super::vulkan::open(None)?;
        let max_texture_size = alchemii_gfx::Backend::caps(&gfx).max_texture_size;
        let display = Display {
            surface: ByteSurface::new(link, size),
            core_hz,
            observer,
            viewport,
        };
        let pacing = Pacer::window(args.presentation.pacing, core_hz);
        let filter = args.filter;
        // Vulkan failures panic in the executor (device loss included).
        let (_, failures) = mpsc::sync_channel(1);
        Self::start(
            gfx,
            max_texture_size,
            false,
            args,
            failures,
            Some(Box::new(move |gfx| {
                PresenterThread::start(display, pacing, gfx, filter)
            })),
        )
    }

    #[cfg(feature = "window-shell")]
    fn vulkan_window(
        window: Arc<winit::window::Window>,
        size: [u32; 2],
        args: &Arguments,
        core_hz: u32,
        viewport: Arc<Mutex<Option<[f32; 4]>>>,
        observer: Option<Observer>,
    ) -> Result<Self, String> {
        let mut surface = super::vulkan::vulkan_for_window(&window, size)?;
        let gfx = surface.vulkan().clone();
        let max_texture_size = alchemii_gfx::Backend::caps(&gfx).max_texture_size;
        surface.policy(&gfx, args.presentation);
        let display = Display {
            surface,
            core_hz,
            observer,
            viewport,
        };
        let pacing = Pacer::window(args.presentation.pacing, core_hz);
        let filter = args.filter;
        // Vulkan failures panic in the executor (device loss included).
        let (_, failures) = mpsc::sync_channel(1);
        Self::start(
            gfx,
            max_texture_size,
            false,
            args,
            failures,
            Some(Box::new(move |gfx| {
                PresenterThread::start(display, pacing, gfx, filter)
            })),
        )
    }

    #[cfg(all(feature = "window-shell", target_os = "macos"))]
    fn metal_window(
        window: Arc<winit::window::Window>,
        size: [u32; 2],
        args: &Arguments,
        core_hz: u32,
        viewport: Arc<Mutex<Option<[f32; 4]>>>,
        observer: Option<Observer>,
    ) -> Result<Self, String> {
        let (gfx, layer) = metal_for_window(&window, size)?;
        let max_texture_size = alchemii_gfx::Backend::caps(&gfx).max_texture_size;
        let mut surface = MetalSurface::new(&gfx, layer, size);
        surface.policy(&gfx, args.presentation);
        let display = Display {
            surface,
            core_hz,
            observer,
            viewport,
        };
        let pacing = Pacer::window(args.presentation.pacing, core_hz);
        let filter = args.filter;
        // Metal command buffer failures surface through the executor's error scopes.
        let (_, failures) = mpsc::sync_channel(1);
        Self::start(
            gfx,
            max_texture_size,
            true,
            args,
            failures,
            Some(Box::new(move |gfx| {
                PresenterThread::start(display, pacing, gfx, filter)
            })),
        )
    }

    /// `metal` keeps the field policies measured on Metal.
    fn start<B: alchemii_gfx::Backend + Send>(
        gfx: B,
        max_texture_size: u32,
        metal: bool,
        args: &Arguments,
        failures: Receiver<String>,
        #[cfg(feature = "window-shell")] presenter: Option<StartPresenter<B>>,
    ) -> Result<Self, String>
    where
        alchemii_gpu::DisplayPicture<B>: Send,
        alchemii_gpu::DisplayRead<B>: Send,
    {
        let mut writer = args.record.as_deref().map(recording::open).transpose()?;
        let (input, work) = mpsc::sync_channel(128);
        let (recycle, spare): (Sender<Chunk>, _) = mpsc::channel();
        let (output, frames) = mpsc::channel();
        let (reply, replies) = mpsc::channel();
        let exact = args.exact_copies;
        let unread_frames = args.no_frame_pixels;
        // Unread fields end one field behind the GPU, except on Metal, whose polled wait for
        // the field just submitted was measured as a gain (PERFORMANCE.md) and is kept.
        let lag_unread_fields = unread_frames && !metal;
        // Rendering outside Metal submits each field's command buffers together, headless or
        // windowed. Window-image and widescreen renderers join the field's batch, the batch
        // goes to the GPU when the field is presented, before the presentation thread or a
        // surface can show it, and the menu painter draws after that submission.
        let batch_fields = !metal;
        // Sharing strip and fan vertices changes texture gradients at shared edges only on
        // Metal; elsewhere those draws keep their indices (the GPU mip selection test).
        let share_gradient_vertices = !metal;
        let fast_efb: Option<SharedEfb> = (args.fast.depth && !exact).then(Arc::default);
        let worker_efb = fast_efb.clone();
        let efb_peeked = Arc::<AtomicBool>::default();
        let worker_peeked = Arc::clone(&efb_peeked);
        let statistics = Arc::<ReadStatistics>::default();
        let worker_statistics = Arc::clone(&statistics);
        let options = Options {
            scale: args.scale.unwrap_or(1),
            // EFB reads take their own snapshot when they need one (spec 05 section 8.3).
            efb_readbacks: false,
        };
        // Keep the pending textures within the renderer's 64 MiB retention budget.
        let copy_pixel_budget = (64 * 1024 * 1024 / 4) / (options.scale as usize).pow(2);
        let max_copy_dimension = max_texture_size / options.scale;
        #[cfg(feature = "window-shell")]
        let has_window = presenter.is_some();
        #[cfg(not(feature = "window-shell"))]
        let has_window = false;
        let fast_transform = args.fast.transform;
        let hud = (args.display_widescreen == super::DisplayWidescreen::Auto).then_some(match args
            .settings
            .widescreen_hud
        {
            super::WidescreenHud::Center => alchemii_gpu::WidescreenHud::Center,
            super::WidescreenHud::Stretch => alchemii_gpu::WidescreenHud::Stretch,
        });
        let presentation = alchemii_gpu::PresentationOptions {
            anisotropy: args.anisotropy.unwrap_or(1),
            msaa: args.msaa.unwrap_or(1),
            ..Default::default()
        };
        #[cfg(feature = "window-shell")]
        let mut current_options = WindowOptions::from_args(args);
        let copy_dependencies = hud.is_some() || has_window;
        let pipeline_list = args.pipeline_list.clone();
        let first_visits = FirstVisits::of(args.fast.play && has_window && writer.is_none())?;
        let texture_paths = texture_paths(args)?;
        let texture_keys = texture_paths.is_some();
        let (initialize, initialized) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("alchemii graphics".into())
            .spawn(move || {
                worker_statistics
                    .worker_thread
                    .store(schedule::thread_id(), Ordering::Relaxed);
                let mut renderer = Renderer::new(gfx.clone(), options)
                .inspect_err(|error| {
                    let _ = initialize.send(Err(error.clone()));
                })?;
                instrument(&mut renderer);
                if lag_unread_fields {
                    renderer.lag_unread_fields();
                }
                if batch_fields {
                    renderer.batch_field_submissions();
                }
                if share_gradient_vertices {
                    renderer.share_gradient_vertices();
                }
                renderer.set_fast_transform(fast_transform);
                if let Some(paths) = texture_paths {
                    renderer.configure_texture_assets(paths);
                }
                if has_window {
                    let result = if let Some(hud) = hud {
                        wait(renderer.configure_widescreen(hud, presentation))
                    } else {
                        wait(renderer.configure_presentation(presentation))
                    };
                    result.inspect_err(|error| {
                        let _ = initialize.send(Err(error.clone()));
                    })?;
                }
                match first_visits {
                    FirstVisits::Wait => {}
                    FirstVisits::General => renderer.draw_while_compiling(),
                    FirstVisits::AlwaysGeneral => renderer.force_general_pipelines(),
                }
                let mut pipeline_list = pipeline_list.map(super::pipeline_list::PipelineList::open);
                if let Some(list) = &pipeline_list {
                    renderer.compile_ahead(list.states());
                }
                #[cfg(feature = "window-shell")]
                let presenter = presenter
                    .map(|start| start(gfx.clone()))
                    .transpose()
                    .inspect_err(|error| {
                        let _ = initialize.send(Err(error.clone()));
                    })?;
                if let Ok(error) = failures.try_recv() {
                    let _ = initialize.send(Err(error.clone()));
                    return Err(error);
                }
                let _ = initialize.send(Ok(()));
                #[cfg(feature = "window-shell")]
                let mut previous: Option<(alchemii_gpu::Picture<B>, bool, bool)> = None;
                #[cfg(feature = "window-shell")]
                let mut prepared: Option<(WindowOptions, Option<alchemii_gpu::PreparedImage<B>>)> = None;
                #[cfg(feature = "window-shell")]
                let mut commit_display = false;
                let mut dirty = DirtyField::default();
                let mut layout_cache = alchemii_gx::DirectLayoutCache::default();
                let mut fields = 0;
                let mut scratch = DirectScratch::default();
                let mut field_trace = field_timing::FieldTrace::from_environment();
                let process = || -> Result<(), String> {
                    while let Ok(work) = work.recv() {
                        if let Ok(error) = failures.try_recv() {
                            return Err(error);
                        }
                        match work {
                            Work::ReadCopy(range) => {
                                let result = field_timing::read_copy(&mut field_trace, || {
                                    renderer.read_copy_wait(range)
                                });
                                let _ = reply.send(Reply::Copy(result));
                            }
                            Work::ReadEfb => {
                                let _ = reply.send(Reply::Efb(renderer.read_efb_wait()));
                            }
                            Work::Render(mut chunk, field) => {
                                for entry in chunk.entries.drain(..) {
                                    let mut command = match entry {
                                        Entry::Command(command) => {
                                            command.map_vertices(|batch, state| {
                                                batch.decode_with_cache(state, &mut layout_cache)
                                            })
                                        }
                                        Entry::Direct(entry) => {
                                            let draw = scratch.load(
                                                &mut chunk.states,
                                                &chunk.slots,
                                                &chunk.changes,
                                                &mut chunk.resources,
                                                &entry,
                                            );
                                            let counts = &chunk.counts[entry.counts];
                                            let bytes = &chunk.bytes[entry.bytes];
                                            if worker_efb.is_some() {
                                                dirty.drew();
                                            }
                                            let mut decode = |draw: &mut Draw, count, bytes: &[u8]| {
                                                assert!(layout_cache.decode_fifo(
                                                    &draw.state,
                                                    entry.format,
                                                    count,
                                                    bytes,
                                                    &mut draw.vertices,
                                                ));
                                            };
                                            // A recording lists each draw.
                                            if counts.len() > 1
                                                && writer.is_none()
                                                && renderer.merges_runs(draw.primitive)
                                            {
                                                decode(draw, entry.vertices, bytes);
                                                if renderer.draw_run(draw, counts) {
                                                    continue;
                                                }
                                            }
                                            for (count, bytes) in
                                                alchemii_gx::split_run(counts, bytes)
                                            {
                                                decode(draw, count, bytes);
                                                // A recording keeps the draw, so it gets its own.
                                                if let Some(writer) = &mut writer {
                                                    let mut command =
                                                        Command::Draw(Box::new(draw.clone()));
                                                    writer
                                                        .push(&mut command)
                                                        .map_err(|e| e.to_string())?;
                                                }
                                                renderer.draw(draw);
                                            }
                                            continue;
                                        }
                                    };
                                    if let Some(writer) = &mut writer {
                                        writer.push(&mut command).map_err(|e| e.to_string())?;
                                    }
                                    if worker_efb.is_some()
                                        && dirty.before(&command, &worker_peeked)
                                    {
                                        if renderer.request_readback() {
                                            worker_statistics
                                                .efb_snapshots
                                                .fetch_add(1, Ordering::Relaxed);
                                        } else {
                                            // Retry on the next field if the GPU is still
                                            // reading the preceding snapshot.
                                            dirty.0 = true;
                                        }
                                    }
                                    #[cfg(feature = "window-shell")]
                                    if commit_display && matches!(command, Command::Present(_))
                                        && let Some((options, image)) = prepared.take()
                                    {
                                        commit_display = false;
                                        if let Some(image) = image {
                                            renderer.apply_window_image(image, true);
                                            if let Some((picture, _, _)) = &mut previous {
                                                picture.use_reference_image();
                                            }
                                        }
                                        current_options = options;
                                        if let Some(presenter) = &presenter {
                                            presenter.send(WindowWork::Policy(options.timing))?;
                                        }
                                    }
                                    if let Some(mut picture) = renderer.push_for_window(command, field) {
                                        #[cfg(feature = "window-shell")]
                                        let wide = field.aspect == WindowAspect::Anamorphic || picture.is_widened();
                                        #[cfg(feature = "window-shell")]
                                        let paced = presenter.is_some();
                                        #[cfg(not(feature = "window-shell"))]
                                        let paced = false;
                                        let frame = if paced {
                                            picture.frame.rgb = Vec::new();
                                            let frame = picture.frame.clone();
                                            #[cfg(feature = "window-shell")]
                                            if let Some(presenter) = &presenter
                                                && let Some(image) = picture.for_display(previous.as_ref().and_then(
                                                    |(field, field_wide, _)| (*field_wide == wide).then_some(field)
                                                ))
                                            {
                                                let anamorphic = field.aspect == WindowAspect::Anamorphic;
                                                let reference = if picture.has_enhanced_image() {
                                                    let mut base = picture.clone();
                                                    base.use_reference_image();
                                                    let previous = previous.as_ref().and_then(|(field, _, old_aspect)| {
                                                        (*old_aspect == anamorphic).then(|| {
                                                            let mut old = field.clone();
                                                            old.use_reference_image();
                                                            old
                                                        })
                                                    });
                                                    base.for_display(previous.as_ref())
                                                } else {
                                                    None
                                                };
                                                presenter.send(WindowWork::Field(
                                                    FieldTime::from(&frame), WindowPicture { image, wide, reference, anamorphic },
                                                ))?;
                                            }
                                            #[cfg(feature = "window-shell")]
                                            {
                                                previous = Some((picture, wide, field.aspect == WindowAspect::Anamorphic));
                                            }
                                            frame
                                        } else if worker_efb.is_some() {
                                            // Fast peeks observe snapshot publication, so keep
                                            // their existing capture wait policy.
                                            renderer.capture(picture)?
                                        } else if unread_frames {
                                            // Nothing will look at the pixels: wait for the GPU
                                            // to finish the field and skip the readback.
                                            renderer.finish_without_pixels(picture)
                                        } else {
                                            renderer.capture_polled(picture)?
                                        };
                                        if let Some(shared) = &worker_efb
                                            && let Some(snapshot) = renderer.take_readback()
                                        {
                                            // Headless capture has already waited for the GPU.
                                            // A window publishes whichever readback is ready.
                                            let old = shared
                                                .lock()
                                                .expect("GPU snapshot lock")
                                                .replace(Arc::new(snapshot));
                                            drop(old);
                                        }
                                        fields += 1;
                                        if let Some(list) = &mut pipeline_list {
                                            list.add(renderer.take_pipeline_descriptions());
                                        }
                                        let renderer_statistics = renderer.statistics();
                                        *worker_statistics.fields.lock().expect("GPU statistics lock") =
                                            FieldStatistics {
                                                fields,
                                                renderer: renderer_statistics,
                                            };
                                        worker_statistics.publish_draws(
                                            layout_cache.statistics(),
                                            &scratch,
                                        );
                                        let stamp = field_trace.as_ref()
                                            .map(|trace| (frame.number, trace.elapsed_ns()));
                                        let _ = output.send(Ok(frame));
                                        if let Some((number, host_ns)) = stamp {
                                            field_timing::record(
                                                &mut field_trace, fields, number, host_ns, &renderer_statistics,
                                            );
                                        }
                                    }
                                }
                                // The guest thread reuses the buffers and the banks kept here.
                                scratch.release(&mut chunk.resources);
                                chunk.release_states();
                                let _ = recycle.send(chunk);
                            }
                            #[cfg(feature = "window-shell")]
                            Work::Resize(size) => {
                                if let Some(presenter) = &presenter {
                                    presenter.send(WindowWork::Resize(size))?;
                                }
                            }
                            #[cfg(feature = "window-shell")]
                            Work::Reset => {
                                previous = None;
                                if let Some(presenter) = &presenter {
                                    presenter.send(WindowWork::Reset)?;
                                }
                                let mut command = Command::Reset;
                                if let Some(writer) = &mut writer {
                                    writer.push(&mut command).map_err(|e| e.to_string())?;
                                }
                                if worker_efb.is_some() {
                                    dirty.before(&command, &worker_peeked);
                                }
                                renderer.push(command);
                            }
                            #[cfg(feature = "window-shell")]
                            Work::PausePresentation => {
                                if let Some(presenter) = &presenter {
                                    presenter.send(WindowWork::Reanchor)?;
                                }
                            }
                            #[cfg(feature = "window-shell")]
                            Work::PrepareDisplay(options, ready) => {
                                let image = if options.image == current_options.image {
                                    Ok(None)
                                } else {
                                    wait(renderer.prepare_window_image(options.image)).map(Some)
                                };
                                let result = image.and_then(|image| {
                                    if let Some(presenter) = &presenter {
                                        presenter.send(WindowWork::Preview(
                                            options, image.is_some() || options.aspect != current_options.aspect,
                                        ))?;
                                    }
                                    prepared = Some((options, image));
                                    Ok(())
                                });
                                let _ = ready.send(result);
                            }
                            #[cfg(feature = "window-shell")]
                            Work::CommitDisplay => commit_display = true,
                            Work::Finish => break,
                        }
                    }
                    if let Some(writer) = &mut writer {
                        writer.flush().map_err(|e| e.to_string())?;
                    }
                    Ok(())
                };
                let mut process = process;
                let result = process().inspect_err(|error| {
                    let _ = output.send(Err(error.clone()));
                });
                // The last unread field may still be on the GPU.
                renderer.finish_unread_fields();
                if let Some(trace) = field_trace {
                    trace.finish();
                }
                *worker_statistics
                    .worker_schedule
                    .lock()
                    .expect("GPU worker schedule lock") = schedule::Schedule::this_thread();
                if let Some(stats) = renderer.widescreen_statistics() {
                    let ineligible = stats.ineligible.values().sum::<u64>();
                    eprintln!(
                        "graphics: synthetic widescreen: {} widened, {ineligible} ineligible, {} fields without a live copy",
                        stats.widened, stats.fields_without_live_copy,
                    );
                    for (reason, count) in &stats.ineligible {
                        eprintln!("graphics:   {reason}: {count}");
                    }
                }
                #[cfg(feature = "window-shell")]
                if let Some(presenter) = presenter {
                    let finish = presenter.finish();
                    return result.and(finish);
                }
                result
            })
            .map_err(|error| error.to_string())?;
        initialized
            .recv()
            .map_err(|_| "GPU worker stopped during initialization")??;
        Ok(Self {
            presented: Arc::default(),
            received: AtomicU64::new(0),
            input,
            pending: Arc::new(Pending {
                outbox: Mutex::new(Outbox {
                    spare: Some(spare),
                    ..Outbox::default()
                }),
                ..Pending::default()
            }),
            frames,
            replies: Arc::new(Mutex::new(replies)),
            thread: Some(thread),
            exact,
            copy_pixel_budget,
            max_copy_dimension,
            texture_keys,
            copy_dependencies,
            fast_efb,
            efb_peeked,
            statistics,
        })
    }

    pub fn attach(&self, machine: &mut Machine) {
        machine.set_render_sink(
            if self.exact {
                RenderMode::Mirror
            } else {
                RenderMode::External
            },
            self.sink(),
        );
    }

    /// A sink for a machine this process does not run: the render stream of a game module
    /// (docs/wasm-host-abi.md), decoded into the same queue [`Self::attach`] gives a machine.
    /// Mirror mode (exact copies) needs the native machine's software fields.
    pub fn stream_sink(&self) -> Result<Box<dyn super::stream_sink::PacketSink>, String> {
        if self.exact {
            return Err("exact copies need a native build".into());
        }
        Ok(Box::new(super::stream_sink::StreamSink::new(self.sink())))
    }

    fn sink(&self) -> Queued {
        Queued {
            presented: Arc::clone(&self.presented),
            input: self.input.clone(),
            pending: Arc::clone(&self.pending),
            replies: Arc::clone(&self.replies),
            unavailable: HashSet::new(),
            copy_pixel_budget: self.copy_pixel_budget,
            max_copy_dimension: self.max_copy_dimension,
            texture_keys: self.texture_keys,
            copy_dependencies: self.copy_dependencies,
            efb: EfbReads::default(),
            window_field: WindowField::default(),
            fast_efb: self.fast_efb.clone(),
            efb_peeked: Arc::clone(&self.efb_peeked),
            last_fast_snapshot: None,
            statistics: Arc::clone(&self.statistics),
            chunk: None,
            counted: SubmitStatistics::default(),
            registers: None,
        }
    }

    fn drain(&self) {
        let queued = self.pending.take_all();
        for work in queued {
            if waits::send(&self.input, work, Phase::GpuQueue).is_err() {
                break;
            }
        }
    }

    /// How the guest thread has packed draws for the worker so far.
    pub fn submit_statistics(&self) -> SubmitStatistics {
        self.pending
            .outbox
            .lock()
            .expect("GPU outbox lock")
            .statistics
    }

    pub(super) fn submitted_frames(&self) -> u64 {
        self.presented.load(Ordering::Relaxed)
    }

    #[cfg(feature = "window-shell")]
    pub(super) fn last_submitted_field(&self) -> Option<(u64, u64)> {
        self.pending
            .outbox
            .lock()
            .expect("GPU outbox lock")
            .last_field
    }

    pub fn frame(&self) -> Result<Option<Frame>, String> {
        self.drain();
        if self.received.load(Ordering::Relaxed) >= self.presented.load(Ordering::Relaxed) {
            return Ok(None);
        }
        self.received.fetch_add(1, Ordering::Relaxed);
        waits::recv(&self.frames, Phase::Gpu)
            .map_err(|_| "GPU worker stopped before presentation")?
            .map(Some)
    }

    /// The frames the worker has finished, in order, waiting only while more than
    /// `outstanding` presentations have no frame yet. Exact read-backs wait for their own snapshot.
    pub fn finished_frames(&self, outstanding: u64) -> Result<Vec<Frame>, String> {
        self.drain();
        let mut frames = Vec::new();
        loop {
            let received = self.received.load(Ordering::Relaxed);
            let waiting = self.presented.load(Ordering::Relaxed) - received;
            if waiting == 0 {
                break;
            }
            let frame = if waiting > outstanding {
                waits::recv(&self.frames, Phase::Gpu)
                    .map_err(|_| "GPU worker stopped before presentation")?
            } else {
                match self.frames.try_recv() {
                    Ok(frame) => frame,
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        return Err("GPU worker stopped before presentation".into());
                    }
                }
            };
            self.received.store(received + 1, Ordering::Relaxed);
            frames.push(frame?);
        }
        Ok(frames)
    }

    #[cfg(feature = "window-shell")]
    pub fn resize(&self, size: [u32; 2]) {
        self.drain();
        let _ = waits::send(&self.input, Work::Resize(size), Phase::GpuQueue);
    }

    #[cfg(feature = "window-shell")]
    pub fn reset(&self) -> Result<(), String> {
        // Finish old fields before resetting the renderer or clearing a shared snapshot.
        self.finished_frames(0)?;
        self.pending
            .outbox
            .lock()
            .expect("GPU outbox lock")
            .last_field = None;
        if let Some(shared) = &self.fast_efb {
            self.efb_peeked.store(false, Ordering::Relaxed);
            let old = shared.lock().expect("GPU snapshot lock").take();
            drop(old);
        }
        let _ = waits::send(&self.input, Work::Reset, Phase::GpuQueue);
        Ok(())
    }

    #[cfg(feature = "window-shell")]
    pub(super) fn pause_presentation(&self, mode: FramePacing) {
        if mode != FramePacing::Default {
            self.drain();
            let _ = waits::send(&self.input, Work::PausePresentation, Phase::GpuQueue);
        }
    }

    /// A handle the window thread uses to draw the in-game menu over the picture.
    #[cfg(feature = "window-shell")]
    pub(super) fn commit_display(&self) -> Result<(), String> {
        self.drain();
        waits::send(&self.input, Work::CommitDisplay, Phase::GpuQueue)
            .map_err(|_| "GPU worker stopped".into())
    }

    #[cfg(feature = "window-shell")]
    pub fn overlay(&self) -> Overlay {
        Overlay(self.input.clone())
    }

    pub fn finish(&mut self) -> Result<(), String> {
        if let Some(thread) = self.thread.take() {
            self.drain();
            let _ = self.input.send(Work::Finish);
            return thread.join().map_err(|_| "GPU worker panicked")?;
        }
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

pub fn replay(path: &Path, scale: u32) -> Result<(), String> {
    replay_from(path, scale, 0)
}

pub fn replay_from(path: &Path, scale: u32, from_cycle: u64) -> Result<(), String> {
    replay_with_presentation(path, scale, from_cycle, 1, 1)
}

/// Measure a recorded scene without creating a window or changing its captured guest image.
pub fn replay_with_presentation(
    path: &Path,
    scale: u32,
    from_cycle: u64,
    anisotropy: u8,
    msaa: u32,
) -> Result<(), String> {
    let stream = Reader::new(BufReader::new(File::open(path).map_err(|e| e.to_string())?))
        .map_err(|e| e.to_string())?;
    match native_gfx()? {
        #[cfg(target_os = "macos")]
        NativeGfx::Metal(gfx) => {
            replay_on(gfx, "Metal", stream, scale, from_cycle, anisotropy, msaa)
        }
        NativeGfx::Vulkan(gfx) => {
            replay_on(gfx, "Vulkan", stream, scale, from_cycle, anisotropy, msaa)
        }
    }
}

fn replay_on<B: alchemii_gfx::Backend>(
    gfx: B,
    api: &str,
    mut stream: Reader<BufReader<File>>,
    scale: u32,
    from_cycle: u64,
    anisotropy: u8,
    msaa: u32,
) -> Result<(), String> {
    println!("GPU {api}, scale {scale}");
    let mut gpu = Renderer::new(
        gfx,
        Options {
            scale,
            efb_readbacks: false,
        },
    )?;
    instrument(&mut gpu);
    // Outside Metal, draws share their vertices through indices.
    if api != "Metal" {
        gpu.share_gradient_vertices();
    }
    let presentation = alchemii_gpu::PresentationOptions {
        anisotropy,
        msaa,
        ..Default::default()
    };
    if presentation.active() {
        wait(gpu.configure_presentation(presentation))?;
    }
    let mut frame_start = Instant::now();
    let mut times = Vec::new();
    let mut warmup = alchemii_gpu::Statistics::default();
    let mut warmup_window = 0;
    let mut image_bytes = 0;
    let mut enhanced_fields = 0;
    while let Some(command) = stream.read().map_err(|e| e.to_string())? {
        if let Some(picture) = gpu.push(command) {
            let backend = gpu.backend();
            backend.wait(backend.submit(&alchemii_gfx::List::new()));
            if picture.frame.time >= from_cycle {
                times.push(frame_start.elapsed());
                image_bytes = image_bytes.max(gpu.presentation_statistics().image_bytes);
                enhanced_fields += usize::from(picture.has_enhanced_image());
            } else {
                warmup = gpu.statistics();
                warmup_window = gpu.presentation_statistics().image.map_or(0, |s| s.draws);
            }
            frame_start = Instant::now();
        }
    }
    gpu.flush();
    let backend = gpu.backend();
    backend.wait(backend.submit(&alchemii_gfx::List::new()));
    let mut stats = gpu.statistics();
    stats.draws -= warmup.draws;
    stats.shaders -= warmup.shaders;
    stats.pipelines -= warmup.pipelines;
    report(&times, stats);
    let display = gpu.presentation_statistics();
    println!(
        "peak retained GPU image payload at measured fields: {:.2} MiB",
        image_bytes as f64 / 1048576.0,
    );
    if presentation.active() {
        let window = display.image.unwrap_or_default();
        println!(
            "window image: {enhanced_fields}/{} fields, {} samples allocated, {} draws, {} shaders, {} pipelines",
            times.len(),
            display.samples,
            window.draws - warmup_window,
            window.shaders,
            window.pipelines,
        );
    }
    Ok(())
}

fn report(times: &[Duration], stats: alchemii_gpu::Statistics) {
    for (i, time) in times.iter().enumerate() {
        println!("frame {} {:.3} ms", i + 1, time.as_secs_f64() * 1e3);
    }
    let mean = times.iter().sum::<Duration>().as_secs_f64() * 1e3 / times.len().max(1) as f64;
    let mut sorted = times.to_vec();
    sorted.sort_unstable();
    let p95 = sorted
        .get(sorted.len().saturating_sub(sorted.len() / 20 + 1))
        .copied()
        .unwrap_or_default();
    println!(
        "{} frames, {} draws, {} shaders, {} pipelines, {:.3} ms mean, {:.3} ms p95, longest compile {:.3} ms",
        times.len(),
        stats.draws,
        stats.shaders,
        stats.pipelines,
        mean,
        p95.as_secs_f64() * 1e3,
        stats.longest_compile.as_secs_f64() * 1e3,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use alchemii_gx::Decoder;
    use alchemii_render::{Clear, Copy as EfbCopy, Present, Rect};

    const TIMEOUT: Duration = Duration::from_secs(5);
    const DEPTH_ADDRESS: u32 = 1 << 22;

    /// Whether a headless worker failed only because this host has no GPU back end.
    fn no_back_end(error: &str) -> bool {
        error == "no Metal device" || error.starts_with("Vulkan: ")
    }

    #[test]
    fn texture_storage_paths_use_run_game_code_and_exact_pack_name() {
        let root =
            std::env::temp_dir().join(format!("alchemii-texture-paths-{}", std::process::id()));
        let pack = root.join("texture-packs/Fixture/v1");
        std::fs::create_dir_all(&pack).unwrap();
        let mut args = Arguments {
            storage: Some(root.clone()),
            ..Arguments::default()
        };
        assert!(texture_paths(&args).unwrap().is_none());
        args.settings.texture_dump = true;
        args.settings.texture_pack = Some("Fixture".into());
        for (code, expected) in [
            (Some(*b"AB12"), "AB12"),
            (Some([b'C', b'D', b'/', 255]), "CD__"),
            (None, "unknown"),
        ] {
            args.texture_game_code = code;
            let paths = texture_paths(&args).unwrap().unwrap();
            assert_eq!(paths.pack.as_ref(), Some(&pack));
            assert_eq!(
                paths.dumps,
                Some(root.join("texture-dumps").join(expected).join("v1"))
            );
        }
        args.settings.texture_pack = Some("fixture".into());
        assert!(texture_paths(&args).unwrap().unwrap().pack.is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    fn clear(depth: u32) -> Command {
        Command::Clear(Clear {
            rect: Rect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            },
            colour: (depth << 8).to_be_bytes(),
            colour_mask: true,
            alpha_mask: false,
            depth: Some(depth),
            format: 0,
        })
    }

    fn present(number: u64) -> Command {
        Command::Present(Present {
            frame: Frame {
                number,
                time: number * 100,
                field_cycles: 100,
                width: 1,
                height: 1,
                even: number.is_multiple_of(2),
                interlaced: false,
                rgb: vec![0; 3],
            },
            range: None,
            stride: 0,
            yuyv: None,
            bands: Vec::new(),
        })
    }

    struct Quiet;
    impl alchemii_gx::Memory for Quiet {
        fn read(&self, _: u32, _: &mut [u8]) -> bool {
            false
        }
    }
    impl alchemii_gx::Sink for Quiet {
        fn draw(&mut self, _: &State, _: Primitive, _: &[alchemii_gx::Vertex]) {}
        fn bp_write(&mut self, _: &State, _: u8, _: u32) {}
        fn display_list(&mut self, _: u32, _: u32) {}
        fn problem(&mut self, _: alchemii_gx::Problem) {}
    }

    fn bp(out: &mut Vec<u8>, register: u8, value: u32) {
        out.push(0x61);
        out.extend(((u32::from(register) << 24) | value).to_be_bytes());
    }

    fn xfb_decoder() -> Decoder {
        // Give the centre row full weight. The reset filter has all taps at zero.
        let mut commands = Vec::new();
        bp(&mut commands, 0x53, (32 << 12) | (32 << 18));
        let mut decoder = Decoder::default();
        decoder.feed(&commands, &Quiet, &mut Quiet);
        decoder
    }

    /// An XFB copy of the 2x2 EFB pixels at `[x, y]` into a range of its own, and that range.
    /// A clear queued in the renderer's batch is drawn before the copy only when it changes
    /// what the copy reads.
    fn xfb_copy(state: &State, [x, y]: [u32; 2], generation: u64) -> (Command, Range) {
        let range = Range {
            address: 0x10_0000 * generation as u32,
            bytes: 8,
            generation,
        };
        let copy = Command::Copy(Box::new(EfbCopy {
            pending_ram: false,
            state: state.clone(),
            control: 1 << 14,
            rect: Rect {
                x,
                y,
                width: 2,
                height: 2,
            },
            destination: range.address,
            stride: 4,
            range: Some(range),
        }));
        (copy, range)
    }

    /// A 2x2 field shown from the XFB copy in `range`.
    fn present_copy(number: u64, range: Range) -> Command {
        let Command::Present(mut field) = present(number) else {
            unreachable!()
        };
        field.frame.width = 2;
        field.frame.height = 2;
        field.frame.rgb = vec![0; 2 * 2 * 3];
        field.range = Some(range);
        field.stride = 4;
        Command::Present(field)
    }

    #[test]
    fn fast_peek_never_sends_work_and_copy_still_drains_and_waits() {
        let (input, work) = mpsc::sync_channel(0);
        let (reply, replies) = mpsc::channel();
        let (result, answer) = mpsc::channel();
        let statistics = Arc::<ReadStatistics>::default();
        let shared = SharedEfb::default();
        let mut sink = Queued {
            presented: Arc::default(),
            input,
            pending: Arc::default(),
            replies: Arc::new(Mutex::new(replies)),
            unavailable: HashSet::new(),
            copy_pixel_budget: 16 * 1024 * 1024,
            max_copy_dimension: 8192,
            efb: EfbReads::default(),
            window_field: WindowField::default(),
            fast_efb: Some(Arc::clone(&shared)),
            texture_keys: false,
            copy_dependencies: false,
            efb_peeked: Arc::default(),
            last_fast_snapshot: None,
            statistics: Arc::clone(&statistics),
            chunk: None,
            counted: SubmitStatistics::default(),
            registers: None,
        };
        let range = Range {
            address: 32,
            bytes: 32,
            generation: 1,
        };
        // Hold the publication lock while peeking. The worker has no snapshot yet, and
        // there is no receiver servicing the queued EFB clear.
        let publishing = shared.lock().unwrap();
        let guest = thread::spawn(move || {
            let decoder = Decoder::default();
            sink.submit(clear(0x12_3456));
            assert!(!sink.needs_drain());
            sink.submit(present(0));
            assert!(sink.needs_drain());
            let pe = [0, 0, 0, 0, 1];
            result.send(sink.read_efb(decoder.state(), &pe, 0)).unwrap();
            let copy = sink.read_copy(range);
            assert!(!sink.needs_drain());
            copy
        });
        assert_eq!(answer.recv_timeout(TIMEOUT).unwrap(), 0xff00_0000);
        drop(publishing);

        let drained = work.recv_timeout(TIMEOUT).unwrap();
        assert!(
            matches!(drained, Work::Render(chunk, _) if matches!(chunk.entries.as_slice(), [Entry::Command(Command::Clear(_)), Entry::Command(Command::Present(_))]))
        );
        assert!(
            matches!(work.recv_timeout(TIMEOUT).unwrap(), Work::ReadCopy(request) if request == range)
        );
        reply
            .send(Reply::Copy(Some(CopyPixels {
                size: [1, 1],
                rgba: vec![1, 2, 3, 4],
            })))
            .unwrap();
        assert_eq!(guest.join().unwrap().unwrap().rgba, [1, 2, 3, 4]);
        assert_eq!(statistics.efb_snapshots.load(Ordering::Relaxed), 0);
        assert_eq!(statistics.copy_reads.load(Ordering::Relaxed), 1);
    }

    fn test_sink(input: SyncSender<Work>, spare: Receiver<Chunk>) -> Queued {
        let (_, replies) = mpsc::channel();
        Queued {
            presented: Arc::default(),
            input,
            pending: Arc::new(Pending {
                outbox: Mutex::new(Outbox {
                    spare: Some(spare),
                    ..Outbox::default()
                }),
                ..Pending::default()
            }),
            replies: Arc::new(Mutex::new(replies)),
            unavailable: HashSet::new(),
            copy_pixel_budget: 16 * 1024 * 1024,
            max_copy_dimension: 8192,
            efb: EfbReads::default(),
            window_field: WindowField::default(),
            fast_efb: None,
            texture_keys: false,
            copy_dependencies: false,
            efb_peeked: Arc::default(),
            last_fast_snapshot: None,
            statistics: Arc::default(),
            chunk: None,
            counted: SubmitStatistics::default(),
            registers: None,
        }
    }

    #[test]
    fn direct_draws_share_unchanged_state_and_reuse_returned_chunks() {
        let (input, work) = mpsc::sync_channel(4);
        let (recycle, spare) = mpsc::channel();
        let mut sink = test_sink(input, spare);
        let state = Decoder::default().state().clone();
        let changed = state.with_register_changes(&[(0x30, 5)]).unwrap();
        let images = std::array::from_fn(|_| None);
        let draw = |sink: &mut Queued, state: &State, bytes: &[u8], dependencies: &[u64]| {
            sink.submit_direct_draw(
                state,
                Primitive::Triangles,
                0,
                1,
                bytes,
                [[0; 4]; 4],
                [[0; 4]; 4],
                &images,
                dependencies,
            );
        };
        draw(&mut sink, &state, &[1, 2, 3], &[]);
        draw(&mut sink, &state, &[4, 5], &[]);
        draw(&mut sink, &changed, &[6], &[]);
        draw(&mut sink, &changed, &[7], &[9]);
        sink.submit(present(0));
        let Work::Render(chunk, _) = work.recv_timeout(TIMEOUT).unwrap() else {
            panic!("expected a chunk");
        };
        assert_eq!(chunk.bytes, [1, 2, 3, 4, 5, 6, 7]);
        // The first draw sends the whole state, the third only the word that changed.
        assert_eq!(chunk.states, std::slice::from_ref(&state));
        assert_eq!(chunk.slots, [StateSlot::Whole(0), StateSlot::Changes(0..1)]);
        assert_eq!(chunk.changes, [(0x30, 5)]);
        assert_eq!(chunk.resources.len(), 2);
        assert_eq!(chunk.resources[1].copy_dependencies, [9]);
        let draws: Vec<_> = chunk
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Direct(draw) => {
                    assert_eq!(chunk.counts[draw.counts.clone()], [draw.vertices as u16]);
                    Some((draw.state, draw.resources, draw.bytes.clone()))
                }
                Entry::Command(_) => None,
            })
            .collect();
        assert_eq!(
            draws,
            [
                (Some(0), 0, 0..3),
                (None, 0, 3..5),
                (Some(1), 0, 5..6),
                (None, 1, 6..7)
            ]
        );
        assert!(matches!(
            chunk.entries.last(),
            Some(Entry::Command(Command::Present(_)))
        ));
        // The worker hands the chunk back; the next one reuses it, emptied.
        recycle.send(chunk).unwrap();
        draw(&mut sink, &changed, &[8], &[]);
        sink.submit(present(1));
        let Work::Render(chunk, _) = work.recv_timeout(TIMEOUT).unwrap() else {
            panic!("expected a chunk");
        };
        assert_eq!(chunk.bytes, [8]);
        // The worker's state already has the registers, so the reused chunk carries none.
        assert!(chunk.states.is_empty() && chunk.slots.is_empty() && chunk.changes.is_empty());
        assert_eq!(chunk.entries.len(), 2);
        let statistics = sink.pending.outbox.lock().unwrap().statistics;
        assert_eq!(
            [
                statistics.direct_draws,
                statistics.shared_states,
                statistics.full_states,
                statistics.state_deltas,
                statistics.delta_words,
                statistics.shared_resources,
                statistics.reused_chunks,
                statistics.new_chunks,
                statistics.outbox_locks,
            ],
            [5, 3, 1, 1, 1, 2, 1, 1, 3]
        );
        // Draws between hand-overs stay with the sink. Returning to the host hands the
        // partial chunk to the outbox, where the worker handle's drain finds it.
        draw(&mut sink, &changed, &[9], &[]);
        assert!(sink.pending.outbox.lock().unwrap().chunk.entries.is_empty());
        sink.returning_to_host();
        let queued = sink.pending.take_all();
        assert!(matches!(
            queued.front(),
            Some(Work::Render(chunk, _)) if chunk.bytes == [9] && chunk.entries.len() == 1
        ));
        // The next draw goes into the chunk the drain left in the outbox, and dropping the
        // sink hands that one over too.
        draw(&mut sink, &changed, &[10], &[]);
        let pending = Arc::clone(&sink.pending);
        drop(sink);
        let Some(Work::Render(chunk, _)) = pending.take_all().pop_front() else {
            panic!("expected the dropped sink's chunk");
        };
        assert_eq!(chunk.bytes, [10]);
        assert_eq!(pending.outbox.lock().unwrap().statistics.direct_draws, 7);
    }

    #[test]
    fn a_run_carries_the_same_draws_in_the_same_chunks() {
        let state = Decoder::default().state().clone();
        let changed = state.with_register_changes(&[(0x30, 5)]).unwrap();
        let images = std::array::from_fn(|_| None);
        // More draws than two chunks hold, of 1 to 3 vertices of 2 bytes.
        let counts: Vec<u16> = (0..2 * CHUNK_COMMANDS + 40)
            .map(|n| n as u16 % 3 + 1)
            .collect();
        let vertices: usize = counts.iter().copied().map(usize::from).sum();
        let bytes: Vec<u8> = (0..2 * vertices).map(|n| n as u8).collect();
        let sent = |merged: bool| {
            let (input, work) = mpsc::sync_channel(8);
            let (_recycle, spare) = mpsc::channel();
            let mut sink = test_sink(input, spare);
            for (state, dependencies) in [(&state, &[][..]), (&changed, &[]), (&changed, &[9])] {
                let (colours, constants) = ([[1; 4]; 4], [[2; 4]; 4]);
                if merged {
                    sink.submit_direct_run(
                        state,
                        Primitive::TriangleStrip,
                        3,
                        &counts,
                        &bytes,
                        colours,
                        constants,
                        &images,
                        dependencies,
                    );
                    continue;
                }
                for (count, bytes) in alchemii_gx::split_run(&counts, &bytes) {
                    sink.submit_direct_draw(
                        state,
                        Primitive::TriangleStrip,
                        3,
                        count,
                        bytes,
                        colours,
                        constants,
                        &images,
                        dependencies,
                    );
                }
            }
            sink.submit(present(0));
            let mut chunks = Vec::new();
            while let Ok(Work::Render(chunk, _)) = work.try_recv() {
                // Each draw with what its run shares; only the first of a run may change state.
                let mut entries = Vec::new();
                for entry in &chunk.entries {
                    let Entry::Direct(run) = entry else {
                        entries.push("command".to_owned());
                        continue;
                    };
                    let mut state = run.state;
                    let bytes = &chunk.bytes[run.bytes.clone()];
                    let mut vertices = 0;
                    for (count, bytes) in
                        alchemii_gx::split_run(&chunk.counts[run.counts.clone()], bytes)
                    {
                        vertices += count;
                        entries.push(format!(
                            "{:?}",
                            (
                                state.take(),
                                run.resources,
                                run.primitive,
                                run.format,
                                count,
                                bytes,
                                run.colours,
                                run.constants
                            )
                        ));
                    }
                    assert_eq!(vertices, run.vertices);
                }
                let resources: Vec<_> = chunk
                    .resources
                    .iter()
                    .map(|resources| resources.copy_dependencies.clone())
                    .collect();
                chunks.push((entries, chunk.bytes, chunk.slots, chunk.changes, resources));
            }
            let statistics = sink.pending.outbox.lock().unwrap().statistics;
            let statistics = [
                statistics.direct_draws,
                statistics.shared_states,
                statistics.full_states,
                statistics.state_deltas,
                statistics.shared_resources,
            ];
            (chunks, statistics)
        };
        let (apart, merged) = (sent(false), sent(true));
        assert_eq!(apart.0.len(), 7);
        assert_eq!(merged, apart);
    }

    #[test]
    fn scratch_draw_keeps_its_state_and_applies_each_change_once() {
        let first = Decoder::default().state().clone();
        let second = first.with_register_changes(&[(0x30, 5)]).unwrap();
        let third = second
            .with_register_changes(&[(0x31, 6), (State::REGISTER_SNAPSHOT_WORDS - 2, 7)])
            .unwrap();
        let resources = |dependency| DrawResources {
            images: std::array::from_fn(|_| None),
            copy_dependencies: vec![dependency],
        };
        let entry = |state, resources, count| DirectDraw {
            state,
            resources,
            primitive: Primitive::Triangles,
            format: 0,
            counts: 0..1,
            vertices: count,
            bytes: 0..0,
            colours: [[count as i32; 4]; 4],
            constants: [[0; 4]; 4],
        };
        let mut scratch = DirectScratch::default();
        let mut mirror = RegisterMirror::new(&first);
        let mut changes = Vec::new();
        let mut deltas = DeltaStatistics::default();
        mirror.record_changes(&second, &mut changes, &mut deltas);
        let to_third = changes.len();
        mirror.record_changes(&third, &mut changes, &mut deltas);
        assert_eq!(
            changes,
            [
                (0x30, 5),
                (0x31, 6),
                ((State::REGISTER_SNAPSHOT_WORDS - 2) as u16, 7)
            ]
        );
        assert_eq!((deltas.deltas, deltas.words), (2, 3));
        // A chunk that starts the worker's state, then one that only changes it.
        let mut states = vec![first.clone()];
        let slots = vec![StateSlot::Whole(0), StateSlot::Changes(0..to_third)];
        let mut shared = vec![resources(1), resources(2)];
        for (state, slot, count, expected) in [
            (Some(0), 0, 3, &first),
            (Some(1), 0, 3, &second),
            (None, 1, 2, &second),
        ] {
            let draw = scratch.load(
                &mut states,
                &slots,
                &changes,
                &mut shared,
                &entry(state, slot, count),
            );
            assert_eq!(draw.state, *expected);
            assert_eq!(draw.copy_dependencies, [slot as u64 + 1]);
            assert_eq!(draw.colours, [[count as i32; 4]; 4]);
            draw.vertices.resize(count, Default::default());
        }
        scratch.release(&mut shared);
        assert_eq!(shared[0].copy_dependencies, [1]);
        assert_eq!(shared[1].copy_dependencies, [2]);
        let slots = vec![StateSlot::Changes(to_third..changes.len())];
        let draw = scratch.load(
            &mut [],
            &slots,
            &changes,
            &mut shared,
            &entry(Some(0), 1, 1),
        );
        assert_eq!(draw.state, third);
        scratch.release(&mut shared);
        // Only the very first draw had no vertex storage yet.
        assert_eq!(
            (scratch.draws, scratch.reuses, scratch.applied_deltas),
            (4, 3, 2)
        );
    }

    #[test]
    fn fast_snapshot_budget_is_one_per_dirty_field() {
        let mut dirty = DirtyField::default();
        let peeked = AtomicBool::default();
        assert!(!dirty.before(&clear(1), &peeked));
        assert!(!dirty.before(&present(0), &peeked));
        assert!(!dirty.before(&clear(2), &peeked));
        assert!(!dirty.before(&present(1), &peeked));
        peeked.store(true, Ordering::Relaxed);
        assert!(dirty.before(&present(2), &peeked));
        assert!(!dirty.before(&present(3), &peeked));
        assert!(!dirty.before(&Command::Reset, &peeked));
        assert!(dirty.before(&present(4), &peeked));
    }

    #[test]
    fn batched_worker_submits_fields_together_and_reads_see_every_command() {
        let mut worker = match Worker::headless(&Arguments {
            no_frame_pixels: true,
            ..Default::default()
        }) {
            Ok(worker) => worker,
            Err(error) if no_back_end(&error) => {
                eprintln!("batched GPU worker test skipped: {error}");
                return;
            }
            Err(error) => panic!("{error}"),
        };
        let decoder = xfb_decoder();
        let state = decoder.state();
        let mut sink = worker.sink();
        let pe = [0; 5];
        // Presents a field and returns the renderer's counts as it delivered it.
        fn field(sink: &mut Queued, worker: &Worker, present: Command) -> alchemii_gpu::Statistics {
            sink.submit(present);
            assert_eq!(worker.finished_frames(0).unwrap().len(), 1);
            worker.statistics.fields.lock().unwrap().renderer
        }
        // Metal keeps one submission per command buffer.
        let batched = !cfg!(target_vendor = "apple");

        // Clears stay in the renderer's batch until something needs the EFB. The read is
        // answered after both clears, which one render pass draws.
        sink.submit(clear(0x11_1111));
        sink.submit(clear(0x22_3344));
        assert_eq!(sink.read_efb(state, &pe, DEPTH_ADDRESS), 0x22_3344);
        // A copy over a queued clear draws it first: a pass for the clear, one for the copy.
        // Both go to the GPU together when the field is presented.
        sink.submit(clear(0x44_5566));
        let (copy, first) = xfb_copy(state, [0, 0], 1);
        sink.submit(copy);
        let after_copy = field(&mut sink, &worker, present_copy(0, first));
        assert_eq!(after_copy.command_buffers, 3);
        assert_eq!(after_copy.submits, if batched { 2 } else { 3 });
        assert_eq!(after_copy.flushes.fills, 3);
        assert_eq!(after_copy.flushes.fill_passes, 2);

        // A copy elsewhere leaves the clear queued, and presenting does not draw it: the
        // field's picture comes from the copy. Only the copy's pass goes to the GPU.
        sink.submit(clear(0x55_6677));
        let (copy, second) = xfb_copy(state, [64, 64], 2);
        sink.submit(copy);
        let deferred = field(&mut sink, &worker, present_copy(1, second));
        assert_eq!(deferred.command_buffers, after_copy.command_buffers + 1);
        assert_eq!(deferred.submits, after_copy.submits + 1);
        assert_eq!(deferred.flushes.fills, 4);
        assert_eq!(deferred.flushes.fill_passes, 2);

        // A read still sees the queued clear, which it draws and submits on its own.
        assert_eq!(sink.read_efb(state, &pe, DEPTH_ADDRESS), 0x55_6677);
        let read = field(&mut sink, &worker, present_copy(2, second));
        assert_eq!(read.command_buffers, deferred.command_buffers + 1);
        assert_eq!(read.submits, deferred.submits + 1);
        assert_eq!(read.flushes.fill_passes, 3);
        assert_eq!(
            worker.statistics.fields.lock().unwrap().fields,
            3,
            "every field was delivered"
        );
        worker.finish().unwrap();
    }

    #[test]
    fn fast_worker_publishes_latest_snapshot_and_captures_in_order() {
        let mut worker = match Worker::headless(&Arguments {
            fast: super::super::FastMode {
                depth: true,
                ..Default::default()
            },
            ..Default::default()
        }) {
            Ok(worker) => worker,
            Err(error) if no_back_end(&error) => {
                eprintln!("fast GPU worker test skipped: {error}");
                return;
            }
            Err(error) => panic!("{error}"),
        };
        let decoder = Decoder::default();
        let mut sink = worker.sink();
        let state = decoder.state();
        let pe = [0; 5];

        sink.submit(clear(0x12_3456));
        sink.submit(present(0));
        assert_eq!(worker.finished_frames(0).unwrap()[0].number, 0);
        assert_eq!(worker.statistics.efb_snapshots.load(Ordering::Relaxed), 0);
        assert_eq!(sink.read_efb(state, &pe, DEPTH_ADDRESS), 0);

        sink.submit(clear(0x22_3344));
        sink.submit(present(1));
        sink.submit(present(2));
        let mut frames = worker.finished_frames(OUTSTANDING_FIELDS).unwrap();
        frames.extend(worker.finished_frames(0).unwrap());
        assert_eq!(
            frames.iter().map(|frame| frame.number).collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(sink.read_efb(state, &pe, DEPTH_ADDRESS), 0x22_3344);
        assert_eq!(sink.read_efb(state, &pe, 0), 0x22_3344);
        assert_eq!(worker.statistics.efb_snapshots.load(Ordering::Relaxed), 1);

        sink.submit(clear(0x44_3322));
        // This clear is still in the machine-side outbox.
        assert_eq!(sink.read_efb(state, &pe, DEPTH_ADDRESS), 0x22_3344);
        sink.submit(present(3));
        assert_eq!(worker.finished_frames(0).unwrap()[0].number, 3);
        assert_eq!(sink.read_efb(state, &pe, DEPTH_ADDRESS), 0x44_3322);
        assert_eq!(sink.read_efb(state, &pe, 0), 0x44_3322);
        assert_eq!(worker.statistics.efb_snapshots.load(Ordering::Relaxed), 2);
        worker.finish().unwrap();
    }

    #[test]
    fn unread_worker_frames_keep_their_numbers_and_carry_no_pixels() {
        let mut worker = match Worker::headless(&Arguments {
            no_frame_pixels: true,
            ..Default::default()
        }) {
            Ok(worker) => worker,
            Err(error) if no_back_end(&error) => {
                eprintln!("unread GPU worker test skipped: {error}");
                return;
            }
            Err(error) => panic!("{error}"),
        };
        let decoder = xfb_decoder();
        let state = decoder.state();
        let mut sink = worker.sink();
        // The clear lies under the copy, so the field draws it; the second field shows the
        // same copy again and adds no GPU work of its own.
        sink.submit(clear(0x12_3456));
        let (copy, range) = xfb_copy(state, [0, 0], 1);
        sink.submit(copy);
        sink.submit(present_copy(0, range));
        sink.submit(present_copy(1, range));
        let mut frames = worker.finished_frames(OUTSTANDING_FIELDS).unwrap();
        frames.extend(worker.finished_frames(0).unwrap());
        assert_eq!(
            frames.iter().map(|frame| frame.number).collect::<Vec<_>>(),
            [0, 1]
        );
        assert!(frames.iter().all(|frame| frame.rgb.is_empty()));
        assert!(
            frames
                .iter()
                .all(|frame| (frame.width, frame.height) == (2, 2))
        );
        let fields = *worker.statistics.fields.lock().unwrap();
        assert_eq!(fields.fields, 2);
        assert_eq!(fields.renderer.field_waits.fields, 2);
        // The clear's pass and the copy's, submitted together except on Metal.
        assert_eq!(fields.renderer.command_buffers, 2);
        assert_eq!(
            fields.renderer.submits,
            if cfg!(target_vendor = "apple") { 2 } else { 1 }
        );
        assert_eq!(fields.renderer.flushes.fill_passes, 1);
        worker.finish().unwrap();

        // Read fields carry the copied clear colours (within the XFB's colour conversion).
        let mut worker = Worker::headless(&Arguments::default()).unwrap();
        let mut sink = worker.sink();
        for (number, depth) in [(0, 0x12_3456_u32), (1, 0x55_6677)] {
            // The clear covers every pixel the copy reads.
            let Command::Clear(mut whole) = clear(depth) else {
                unreachable!()
            };
            whole.rect.width = 2;
            whole.rect.height = 2;
            sink.submit(Command::Clear(whole));
            let (copy, range) = xfb_copy(state, [0, 0], number + 1);
            sink.submit(copy);
            sink.submit(present_copy(number, range));
            let frames = worker.finished_frames(0).unwrap();
            assert_eq!(frames[0].rgb.len(), frames[0].width * frames[0].height * 3);
            let colour = &depth.to_be_bytes()[1..];
            for pixel in frames[0].rgb.chunks(3) {
                assert!(
                    pixel.iter().zip(colour).all(|(a, b)| a.abs_diff(*b) <= 8),
                    "field {number}: {pixel:?} is not near {colour:?}"
                );
            }
        }
        worker.finish().unwrap();
    }
}

mod schedule;
