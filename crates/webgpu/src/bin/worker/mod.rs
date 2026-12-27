// The waits hold the worker's state for their whole run, as the wasm-bindgen worker's
// `&mut self` methods did; JavaScript starts one at a time, and `show` skips a field while one
// runs.
#![allow(clippy::await_holding_refcell_ref)]

use std::{
    cell::RefCell,
    future::Future,
    io::Cursor,
    rc::Rc,
    task::{Poll, Waker},
    time::Duration,
};

use alchemii_gfx::{Backend, ErrorFilter, Format, Limit, Settlement, Status};
use alchemii_gpu::{
    DisplayPicture, DisplayRead, EfbSnapshot, Options, Picture, PipelineMode, PreparedImage,
    Presenter, Renderer, WidescreenHud, WindowImage,
};
use alchemii_render::{Command, Range, WindowAspect, WindowField, display, stream};
use alchemii_webgpu::WebGpu;

mod executor;

use executor::spawn;

mod host {
    #[link(wasm_import_module = "gpu")]
    unsafe extern "C" {
        pub fn now() -> f64;
        pub fn warn(pointer: u32, length: u32);
        pub fn fail(pointer: u32, length: u32) -> !;
        pub fn complete(job: u32, status: i32, pointer: u32, length: u32);
    }
}

fn address<T>(pointer: *const T) -> u32 {
    pointer as usize as u32
}

fn length(bytes: &[u8]) -> u32 {
    u32::try_from(bytes.len()).expect("worker reply exceeds u32")
}

fn now() -> f64 {
    // SAFETY: an import returning a plain number.
    unsafe { host::now() }
}

fn warn(line: &str) {
    // SAFETY: the text is live wasm memory for the call.
    unsafe { host::warn(address(line.as_ptr()), length(line.as_bytes())) }
}

fn resolve(job: u32, bytes: &[u8]) {
    // SAFETY: the bytes are live wasm memory for the call; JavaScript copies them.
    unsafe { host::complete(job, 0, address(bytes.as_ptr()), length(bytes)) }
}

fn reject(job: u32, text: &str) {
    // SAFETY: as for `resolve`.
    unsafe { host::complete(job, 1, address(text.as_ptr()), length(text.as_bytes())) }
}

/// A panic stops the worker: JavaScript throws the message out of the export.
fn stop_on_panic() {
    std::panic::set_hook(Box::new(|info| {
        let text = info.to_string();
        // SAFETY: the text is live wasm memory for the call, which does not return.
        unsafe { host::fail(address(text.as_ptr()), length(text.as_bytes())) }
    }));
}

thread_local! {
    /// Request bytes from JavaScript: packets, peek and copy requests, window fields and
    /// pipeline descriptions.
    static INPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    /// The message of the last export that returned a negative status.
    static MESSAGE: RefCell<String> = const { RefCell::new(String::new()) };
    static GRAPHICS: RefCell<Option<Rc<RefCell<Graphics>>>> = const { RefCell::new(None) };
    /// Fields moved to JavaScript, by id less one.
    static FIELDS: RefCell<Vec<Option<GraphicsField>>> = const { RefCell::new(Vec::new()) };
    static DESCRIPTION: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
    static FENCES: RefCell<Fences> = RefCell::new(Fences::default());
}

fn input(length: u32) -> Vec<u8> {
    INPUT.with_borrow(|input| {
        input
            .get(..length as usize)
            .expect("request exceeds GPU input buffer")
            .to_vec()
    })
}

fn set_message(text: impl ToString) -> i32 {
    MESSAGE.set(text.to_string());
    -1
}

fn graphics() -> Rc<RefCell<Graphics>> {
    GRAPHICS.with_borrow(|graphics| {
        Rc::clone(
            graphics
                .as_ref()
                .expect("the graphics worker is not created"),
        )
    })
}

fn image(scale: u32, anisotropy: u32, msaa: u32, hud: u32) -> WindowImage {
    WindowImage {
        scale,
        anisotropy: u8::try_from(anisotropy).unwrap_or(u8::MAX),
        msaa,
        hud: match hud {
            1 => Some(WidescreenHud::Center),
            2 => Some(WidescreenHud::Stretch),
            _ => None,
        },
    }
}

fn instrument(renderer: &mut Renderer<WebGpu>) {
    renderer.defer_submissions();
    let started = now();
    renderer.set_clock(move || Duration::from_secs_f64((now() - started).max(0.0) / 1000.0));
    renderer.set_diagnostic(warn);
}

/// The scopes `check_field` closes. They cover everything outside the narrower scopes of a
/// launch, a display change or a readback.
fn open_scopes(gfx: &WebGpu) {
    gfx.push_error_scope(ErrorFilter::OutOfMemory);
    gfx.push_error_scope(ErrorFilter::Validation);
}

/// Pops `count` scopes now, innermost first, and settles with their outcomes in that order.
fn pop_scopes(gfx: &WebGpu, count: usize) -> impl Future<Output = Vec<Settlement>> + use<> {
    struct Shared {
        slots: Vec<Option<Settlement>>,
        waker: Option<Waker>,
    }
    let shared = Rc::new(RefCell::new(Shared {
        slots: vec![None; count],
        waker: None,
    }));
    for slot in 0..count {
        let shared = Rc::clone(&shared);
        gfx.pop_error_scope(Box::new(move |settlement| {
            let waker = {
                let mut shared = shared.borrow_mut();
                shared.slots[slot] = Some(settlement);
                shared.waker.take()
            };
            if let Some(waker) = waker {
                waker.wake();
            }
        }));
    }
    std::future::poll_fn(move |context| {
        let mut shared = shared.borrow_mut();
        if shared.slots.iter().all(Option::is_some) {
            Poll::Ready(
                shared
                    .slots
                    .iter_mut()
                    .map(|s| s.take().expect("settled"))
                    .collect(),
            )
        } else {
            shared.waker = Some(context.waker().clone());
            Poll::Pending
        }
    })
}

/// Out of memory before validation, from scopes popped validation first.
fn scope_error(scopes: &[Settlement]) -> Option<&Settlement> {
    scopes.iter().rev().find(|s| s.status != Status::Ok)
}

/// The text of a failed launch or display change.
fn scope_text(scope: &Settlement) -> &str {
    if scope.status == Status::OutOfMemory {
        "Out of Memory"
    } else {
        &scope.message
    }
}

/// The text the page shows when the worker stops.
fn describe_scope(scope: &Settlement) -> &str {
    if scope.status == Status::OutOfMemory {
        "The GPU ran out of memory."
    } else {
        &scope.message
    }
}

struct GraphicsField {
    picture: DisplayPicture<WebGpu>,
    native: [usize; 2],
    cycle: f64,
    wide: bool,
}

struct Observation {
    interval: u64,
    next: u64,
    pending: Option<(u64, [usize; 2], DisplayRead<WebGpu>)>,
}

/// Presented fields and how many of them the GPU has finished. Each presented field is
/// followed by a work-done callback that counts it. The callbacks carry the worker's
/// generation, because they may settle after a new worker replaced it.
#[derive(Default)]
struct Fences {
    generation: u64,
    shown: u64,
    finished: u64,
    waiting: Option<(u32, u64)>,
}

struct Graphics {
    gfx: WebGpu,
    renderer: Renderer<WebGpu>,
    presenter: Presenter<WebGpu>,
    next_renderer: Option<(Renderer<WebGpu>, WindowImage)>,
    pending: Option<(WindowImage, Option<PreparedImage<WebGpu>>)>,
    image: WindowImage,
    commit: bool,
    metadata: WindowField,
    last_wide: bool,
    display: Option<GraphicsField>,
    canvas: [u32; 2],
    shown: Option<GraphicsField>,
    /// The last filtered picture's size, and the size of its place on the canvas.
    placed: Option<[[u32; 2]; 2]>,
    format: Format,
    reader: stream::Reader<Cursor<Vec<u8>>>,
    field: Option<Picture<WebGpu>>,
    efb: Option<EfbSnapshot>,
    depth: bool,
    /// Use the Play preset's vertex transform ([`Renderer::set_fast_transform`]).
    transform: bool,
    observation: Option<Observation>,
    observed: Vec<u8>,
}

impl Graphics {
    fn commands(&mut self, bytes: Vec<u8>) -> Result<(bool, Vec<u8>), String> {
        *self.reader.inner_mut() = Cursor::new(bytes);
        let mut boundary = false;
        while let Some(command) = self
            .reader
            .read_with_runs(|draw, counts| {
                if !self.depth {
                    self.efb = None;
                }
                if !counts.is_empty() {
                    return self.renderer.draw_run(draw, counts);
                }
                self.renderer.draw(draw);
                true
            })
            .map_err(|error| error.to_string())?
        {
            if matches!(command, Command::Reset) {
                self.efb = None;
                if let Some((renderer, config)) = self.next_renderer.take() {
                    self.renderer = renderer;
                    self.image = config;
                }
                // The machine configures the worker as it boots, before this reset brings
                // in the renderer prepared for its launch.
                self.renderer.set_fast_transform(self.transform);
                self.pending = None;
                self.commit = false;
                self.metadata = WindowField::default();
                self.last_wide = false;
                self.field = None;
                self.display = None;
                self.shown = None;
                self.observation = None;
            } else if !self.depth && matches!(command, Command::Clear(_) | Command::Write { .. }) {
                self.efb = None;
            }
            if self.commit
                && matches!(command, Command::Present(_))
                && let Some((config, prepared)) = self.pending.take()
            {
                self.commit = false;
                boundary = true;
                if let Some(prepared) = prepared {
                    self.renderer.apply_window_image(prepared, true);
                    if let Some(picture) = &mut self.field {
                        picture.use_reference_image();
                    }
                }
                self.image = config;
            }
            if let Some(picture) = self.renderer.push_for_window(command, self.metadata) {
                let wide = self.metadata.aspect == WindowAspect::Anamorphic || picture.is_widened();
                self.display = picture
                    .for_display(self.field.as_ref().filter(|_| self.last_wide == wide))
                    .map(|display| GraphicsField {
                        picture: display,
                        native: [
                            picture.frame.width,
                            picture.frame.height * if picture.frame.interlaced { 2 } else { 1 },
                        ],
                        cycle: picture.frame.time as f64,
                        wide,
                    });
                self.renderer.submit_field();
                // Keep the pending XFB texture on the GPU. Only a guest read needs a mapped
                // copy, and read_copy_now resolves that exact generation. A speculative
                // transfer here delays the canvas behind a full-frame copy and the following
                // error scope.
                if self.depth {
                    self.renderer.request_readback();
                }
                self.field = Some(picture);
                self.last_wide = wide;
            }
        }
        let bytes = std::mem::take(self.reader.inner_mut().get_mut());
        Ok((boundary, bytes))
    }

    fn show(&mut self, field: &GraphicsField, options: Option<display::Options>, observe: bool) {
        let surface = self.gfx.acquire_surface();
        if let Some(options) = options {
            let viewport = field.picture.viewport(self.canvas, field.wide, options.fit);
            self.placed = Some([
                field.picture.size().map(|v| v as u32),
                [viewport[2], viewport[3]].map(|v| v as u32),
            ]);
            self.presenter.set_filter(options);
            self.presenter
                .present_display_in(&field.picture, surface, self.format, viewport);
        } else {
            // The frozen graphics replay compares its original pre-filter blit.
            let viewport = [0.0, 0.0, self.canvas[0] as f32, self.canvas[1] as f32];
            self.renderer
                .present_display(&field.picture, surface, self.format, viewport);
        }
        self.renderer.submit_field();
        self.gfx.release_surface(surface);
        fence(&self.gfx);
        if observe
            && let Some(observer) = &mut self.observation
            && observer.pending.is_none()
            && field.cycle >= observer.next as f64
        {
            let cycle = field.cycle as u64;
            observer.next = cycle.wrapping_add(observer.interval);
            if let Some(read) = field.picture.observe() {
                observer.pending = Some((cycle, field.picture.observed_size(), read));
            }
        }
    }
}

/// Follows the work submitted so far with a callback that counts one finished field.
fn fence(gfx: &WebGpu) {
    let generation = FENCES.with_borrow_mut(|fences| {
        fences.shown += 1;
        fences.generation
    });
    // A failure (a lost device) also counts, so nothing waits for a fence that never lands.
    gfx.on_submitted_work_done(Box::new(move |_| {
        let ready = FENCES.with_borrow_mut(|fences| {
            if fences.generation != generation {
                return None;
            }
            fences.finished += 1;
            let (job, target) = fences.waiting?;
            (fences.finished >= target).then(|| {
                fences.waiting = None;
                job
            })
        });
        if let Some(job) = ready {
            resolve(job, &[]);
        }
    }));
}

/// `Graphics::create`.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_create(job: u32, width: u32, height: u32) {
    stop_on_panic();
    alchemii_webgpu::set_after_settled(executor::run_ready);
    let gfx = WebGpu::new();
    let Some(format) = gfx.surface_format() else {
        return reject(job, "No supported WebGPU canvas format");
    };
    open_scopes(&gfx);
    let created = Renderer::new(
        gfx.clone(),
        Options {
            scale: 1,
            efb_readbacks: false,
        },
    );
    let scopes = pop_scopes(&gfx, 2);
    spawn(async move {
        let scopes = scopes.await;
        if let Some(scope) = scope_error(&scopes) {
            return reject(job, scope_text(scope));
        }
        let mut renderer = match created {
            Ok(renderer) => renderer,
            Err(error) => return reject(job, &error),
        };
        instrument(&mut renderer);
        open_scopes(&gfx);
        let graphics = Graphics {
            presenter: Presenter::new(&gfx),
            gfx,
            renderer,
            next_renderer: None,
            pending: None,
            image: image(1, 1, 1, 0),
            commit: false,
            metadata: WindowField::default(),
            last_wide: false,
            display: None,
            canvas: [width, height],
            shown: None,
            placed: None,
            format,
            reader: stream::Reader::for_worker(Cursor::new(Vec::new())),
            field: None,
            efb: None,
            depth: false,
            transform: false,
            observation: None,
            observed: Vec::new(),
        };
        GRAPHICS.set(Some(Rc::new(RefCell::new(graphics))));
        FENCES.with_borrow_mut(|fences| {
            *fences = Fences {
                generation: fences.generation + 1,
                ..Fences::default()
            }
        });
        resolve(job, &[]);
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_input(length: u32) -> u32 {
    INPUT.with_borrow_mut(|input| {
        input.resize(length as usize, 0);
        address(input.as_ptr())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_message() -> u32 {
    MESSAGE.with_borrow(|message| address(message.as_ptr()))
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_message_length() -> u32 {
    MESSAGE.with_borrow(|message| length(message.as_bytes()))
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_max_texture_size() -> u32 {
    graphics().borrow().gfx.limit(Limit::MaxTextureSize)
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_prepare_start(
    job: u32,
    scale: u32,
    anisotropy: u32,
    msaa: u32,
    hud: u32,
    mode: u32,
) {
    let pipeline_mode = match mode {
        0 => PipelineMode::Background,
        1 => PipelineMode::General,
        2 => PipelineMode::Specialized,
        _ => return reject(job, "Invalid graphics pipeline mode"),
    };
    let config = image(scale, anisotropy, msaa, hud);
    let (gfx, format) = {
        let graphics = graphics();
        let graphics = graphics.borrow();
        (graphics.gfx.clone(), graphics.format)
    };
    open_scopes(&gfx);
    let created = Renderer::new(
        gfx.clone(),
        Options {
            scale,
            efb_readbacks: false,
        },
    );
    let scopes = pop_scopes(&gfx, 2);
    spawn(async move {
        if let Some(scope) = scope_error(&scopes.await) {
            return reject(job, scope_text(scope));
        }
        let mut renderer = match created {
            Ok(renderer) => renderer,
            Err(error) => return reject(job, &error),
        };
        instrument(&mut renderer);
        let prepared = match renderer.prepare_window_image(config).await {
            Ok(prepared) => prepared,
            Err(error) => return reject(job, &error),
        };
        renderer.apply_window_image(prepared, false);
        open_scopes(&gfx);
        renderer.prepare_pipelines(format, pipeline_mode);
        if let Some(scope) = scope_error(&pop_scopes(&gfx, 2).await) {
            return reject(job, scope_text(scope));
        }
        graphics().borrow_mut().next_renderer = Some((renderer, config));
        resolve(job, &[]);
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_prepare_display(
    job: u32,
    scale: u32,
    anisotropy: u32,
    msaa: u32,
    hud: u32,
) {
    let config = image(scale, anisotropy, msaa, hud);
    spawn(async move {
        let graphics = graphics();
        let mut graphics = graphics.borrow_mut();
        let prepared = if config == graphics.image {
            None
        } else {
            match graphics.renderer.prepare_window_image(config).await {
                Ok(prepared) => Some(prepared),
                Err(error) => return reject(job, &error),
            }
        };
        graphics.pending = Some((config, prepared));
        resolve(job, &[]);
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_apply_display() {
    graphics().borrow_mut().commit = true;
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_window_field(length: u32) -> i32 {
    match serde_json::from_slice(&input(length)) {
        Ok(metadata) => {
            graphics().borrow_mut().metadata = metadata;
            0
        }
        Err(error) => set_message(error),
    }
}

/// Processes one record batch; each ends at a command boundary. Returns 1 at a display
/// boundary, 0 otherwise, or -1 with a message.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_commands(length: u32) -> i32 {
    let mut bytes = INPUT.take();
    bytes.truncate(length as usize);
    let result = graphics().borrow_mut().commands(bytes);
    match result {
        Ok((boundary, bytes)) => {
            INPUT.set(bytes);
            i32::from(boundary)
        }
        Err(error) => set_message(error),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_configure(depth: u32, transform: u32) {
    let graphics = graphics();
    let mut graphics = graphics.borrow_mut();
    graphics.depth = depth != 0;
    graphics.transform = transform != 0;
    graphics.renderer.set_fast_transform(transform != 0);
}

/// Resolves every allocation and command since the last check, before the caller shows a
/// field or answers the machine. A failed one must never reach the canvas or capture.
/// Returns 0 with nothing to gate: the scopes then stay open until the next field or reply.
///
/// Using a resource that was never allocated is a validation error, and the browser would
/// report that alone before this resolves. Catching both names the cause. The next scopes
/// open in the same call, so no work falls between two checks.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_check_field(reply: u32, job: u32) -> u32 {
    let graphics = graphics();
    let graphics = graphics.borrow();
    if reply == 0 && graphics.display.is_none() {
        return 0;
    }
    let scopes = pop_scopes(&graphics.gfx, 2);
    open_scopes(&graphics.gfx);
    spawn(async move {
        match scope_error(&scopes.await) {
            Some(scope) => reject(job, describe_scope(scope)),
            None => resolve(job, &[]),
        }
    });
    1
}

/// A pointer to the next pipeline description's words, or 0.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_take_pipeline_description() -> u32 {
    let Some(description) = graphics().borrow_mut().renderer.take_pipeline_description() else {
        return 0;
    };
    DESCRIPTION.set(description);
    DESCRIPTION.with_borrow(|description| address(description.as_ptr()))
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_description_words() -> u32 {
    DESCRIPTION.with_borrow(|description| description.len() as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_warm_pipeline(words: u32) {
    let bytes = input(words * 4);
    let words: Vec<u32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_le_bytes(*word))
        .collect();
    graphics().borrow_mut().renderer.warm_pipeline(&words);
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_service_pipelines() {
    graphics().borrow_mut().renderer.service_pipelines();
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_general_draws() -> f64 {
    graphics().borrow().renderer.statistics().general_draws as f64
}

/// Moves the displayed field to JavaScript: its id, or 0.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_take_display() -> u32 {
    let Some(field) = graphics().borrow_mut().display.take() else {
        return 0;
    };
    FIELDS.with_borrow_mut(|fields| {
        let index = match fields.iter().position(Option::is_none) {
            Some(index) => index,
            None => {
                fields.push(None);
                fields.len() - 1
            }
        };
        fields[index] = Some(field);
        index as u32 + 1
    })
}

fn take_field(id: u32) -> Option<GraphicsField> {
    FIELDS.with_borrow_mut(|fields| fields.get_mut((id as usize).checked_sub(1)?)?.take())
}

fn with_field<R>(id: u32, f: impl FnOnce(&GraphicsField) -> R) -> Option<R> {
    FIELDS.with_borrow(|fields| fields.get((id as usize).checked_sub(1)?)?.as_ref().map(f))
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_field_cycle(id: u32) -> f64 {
    with_field(id, |field| field.cycle).unwrap_or(0.0)
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_field_wide(id: u32) -> u32 {
    with_field(id, |field| u32::from(field.wide)).unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_field_native_size(id: u32) -> u32 {
    with_field(id, |field| {
        ((field.native[0] as u32) << 16) | (field.native[1] as u32)
    })
    .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_free_field(id: u32) {
    drop(take_field(id));
}

/// The last filtered picture's size (`place` 0) or its place's on the canvas (1), as width in
/// the upper half and height in the lower; 0 before the first.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_shown_size(place: u32) -> u32 {
    let sizes = graphics().borrow().placed;
    sizes.map_or(0, |sizes| {
        let [width, height] = sizes[usize::from(place != 0)];
        (width << 16) | height
    })
}

/// Shows and consumes a live field. Invalid handles return 0, and so does a field shown
/// while a readback or display change holds the renderer: it is dropped.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_show(
    id: u32,
    width: u32,
    height: u32,
    filter: u32,
    sharpness: f32,
    whole: u32,
) -> u32 {
    let new_field = take_field(id);
    if id != 0 && new_field.is_none() {
        return 0;
    }
    let Some(graphics) = GRAPHICS.with_borrow(Clone::clone) else {
        return 0;
    };
    let Ok(mut graphics) = graphics.try_borrow_mut() else {
        return 0;
    };
    let Some(field) = new_field.or_else(|| graphics.shown.take()) else {
        return 0;
    };
    let options = display::Options {
        filter: match filter {
            0 => display::Filter::Nearest,
            1 => display::Filter::Bilinear,
            3 => display::Filter::Spatial,
            _ => display::Filter::SharpBilinear,
        },
        sharpness,
        fit: if whole != 0 {
            display::Fit::Whole
        } else {
            display::Fit::Fill
        },
    };
    let filtered = width != 0 && height != 0;
    if filtered {
        graphics.canvas = [width, height];
    }
    graphics.show(&field, filtered.then_some(options), id != 0);
    if filtered {
        graphics.shown = Some(field);
    }
    1
}

/// A job that resolves once at most `in_flight` presented fields are still on the GPU, or
/// 0 if that is already so.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_settled(in_flight: u32, job: u32) -> u32 {
    FENCES.with_borrow_mut(|fences| {
        let target = fences.shown.saturating_sub(u64::from(in_flight));
        if fences.finished >= target {
            return 0;
        }
        fences.waiting = Some((job, target));
        1
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_set_observation(interval: u32) {
    graphics().borrow_mut().observation = (interval != 0).then_some(Observation {
        interval: u64::from(interval),
        next: 0,
        pending: None,
    });
}

/// A pointer to the next observation's bytes (time, width, height, RGB rows), or 0.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_take_observation() -> u32 {
    let graphics = graphics();
    let mut graphics = graphics.borrow_mut();
    let graphics = &mut *graphics;
    graphics.observed = Vec::new();
    let Some(observer) = graphics.observation.as_mut() else {
        return 0;
    };
    let Some((time, [width, height], read)) = observer.pending.as_ref() else {
        return 0;
    };
    let Some(result) = read.completed() else {
        return 0;
    };
    let (time, width, height) = (*time, *width as u32, *height as u32);
    observer.pending = None;
    let Ok(rgb) = result else {
        return 0;
    };
    let mut bytes = Vec::with_capacity(16 + rgb.len());
    bytes.extend(time.to_le_bytes());
    bytes.extend(width.to_le_bytes());
    bytes.extend(height.to_le_bytes());
    bytes.extend(rgb);
    graphics.observed = bytes;
    address(graphics.observed.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_observation_length() -> u32 {
    length(&graphics().borrow().observed)
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_capture(job: u32) {
    spawn(async move {
        let graphics = graphics();
        let mut graphics = graphics.borrow_mut();
        let Some(field) = graphics.field.clone() else {
            return reject(job, "No GPU field to capture");
        };
        match graphics.renderer.capture_async(field).await {
            Ok(frame) => resolve(job, &frame.rgb),
            Err(error) => reject(job, &error),
        }
    });
}

/// The EFB request: format, address, then five PE control registers.
fn efb_request(request: &[u8]) -> Result<(u32, u32, [u16; 5]), &'static str> {
    let (format, rest) = request.split_at_checked(4).ok_or("Bad EFB request")?;
    let (address, pe) = rest.split_at_checked(4).ok_or("Bad EFB request")?;
    let (pe, tail) = pe.as_chunks::<2>();
    let pe: [[u8; 2]; 5] = pe.try_into().map_err(|_| "Bad EFB control registers")?;
    if !tail.is_empty() {
        return Err("Bad EFB request size");
    }
    let word = |bytes: &[u8]| u32::from_le_bytes(bytes.try_into().expect("fixed-width slice"));
    Ok((word(format), word(address), pe.map(u16::from_le_bytes)))
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_peek(job: u32, length: u32) {
    let request = input(length);
    spawn(async move {
        let (format, address, pe) = match efb_request(&request) {
            Ok(request) => request,
            Err(error) => return reject(job, error),
        };
        let graphics = graphics();
        let mut graphics = graphics.borrow_mut();
        if graphics.depth
            && let Some(snapshot) = graphics.renderer.take_readback()
        {
            graphics.efb = Some(snapshot);
        }
        if graphics.efb.is_none() {
            match graphics.renderer.read_efb_now().await {
                Ok(snapshot) => graphics.efb = Some(snapshot),
                Err(error) => return reject(job, &error),
            }
        }
        let value = graphics
            .efb
            .as_ref()
            .expect("EFB snapshot")
            .read_format(format, &pe, address);
        resolve(job, &value.to_le_bytes());
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_gpu_copy(job: u32, length: u32) {
    let request = input(length);
    spawn(async move {
        let range: Range = match serde_json::from_slice(&request) {
            Ok(range) => range,
            Err(error) => return reject(job, &error.to_string()),
        };
        let graphics = graphics();
        let mut graphics = graphics.borrow_mut();
        match graphics.renderer.read_copy_now(range).await {
            Ok(pixels) => {
                let mut bytes = Vec::with_capacity(8 + pixels.rgba.len());
                for axis in pixels.size {
                    bytes.extend_from_slice(&(axis as u32).to_le_bytes());
                }
                bytes.extend_from_slice(&pixels.rgba);
                resolve(job, &bytes);
            }
            Err(error) => reject(job, &error),
        }
    });
}
