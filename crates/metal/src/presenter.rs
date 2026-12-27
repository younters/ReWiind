//! The presenter thread (`zig/gfx/metal/presenter.zig`): it acquires the drawable or the
//! replay's offscreen target, blits the picture with the present pipeline, then presents the
//! drawable or reads the target back. The graphics thread never presents.
//!
//! `submit` enqueues the presentation's command buffer on the graphics thread, which
//! reserves its place on the queue: a blocked `nextDrawable` can delay later buffers, but a
//! later list that reuses the picture texture as a render target still runs after the blit
//! that reads it, without the graphics thread waiting for acquisition.

use std::io::Write as _;
use std::ptr::{self, NonNull};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_foundation::CGSize;
use objc2_metal::{MTLCommandBuffer, MTLDrawable, MTLPixelFormat, MTLTexture as _};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};
use raw_window_handle::RawWindowHandle;

use crate::Serial;
use crate::device::{Device, Error, MAX_TEXTURE_SIZE};
use crate::encoder::{self, ColourAttachment, Encoder, SAMPLER_SLOTS, Start, TEXTURE_SLOTS};
use crate::export::Ring;
use crate::metalfx::{self, Upscaler};
use crate::pipeline::MtlPipeline;
use crate::queue::{CommandBuffer, Commit, SharedEvent};
use crate::rings::Buffer;
use crate::shared::Shared;
use crate::texture::{self, MtlSampler, MtlTexture, Rect};

/// Opt-in presentation trace: with `ALCHEMII_PRESENT_TIMING` naming a file, every window
/// presentation records how long `nextDrawable` blocked and when the drawable reached the
/// screen (`presentedTime`, 0 if it never did). Written when the presenter stops. Host-only:
/// it changes neither guest timing nor output.
struct PresentTrace {
    path: std::path::PathBuf,
    /// Per presentation, in order: (acquire wait in ns, presented time in host seconds).
    rows: Vec<(u64, f64)>,
}

static PRESENT_TRACE: LazyLock<Option<Mutex<PresentTrace>>> = LazyLock::new(|| {
    let path = std::env::var_os("ALCHEMII_PRESENT_TIMING")?;
    Some(Mutex::new(PresentTrace {
        path: path.into(),
        rows: Vec::new(),
    }))
});

fn write_present_trace() {
    let Some(trace) = PRESENT_TRACE.as_ref() else {
        return;
    };
    let trace = trace.lock().unwrap_or_else(|e| e.into_inner());
    if trace.rows.is_empty() {
        return;
    }
    let mut text = String::from("presentation\tacquire_ns\tpresented_s\n");
    for (index, (acquire, presented)) in trace.rows.iter().enumerate() {
        text.push_str(&format!("{}\t{acquire}\t{presented:.6}\n", index + 1));
    }
    if let Err(error) =
        std::fs::File::create(&trace.path).and_then(|mut f| f.write_all(text.as_bytes()))
    {
        eprintln!("present timing: {error}");
    }
}

/// A `CAMetalLayer` attached to a window's view, configured for the device and BGRA8.
#[derive(Clone)]
pub struct Layer(Shared<Retained<CAMetalLayer>>);

impl Layer {
    /// Makes the view of an AppKit window handle layer-backed by a new Metal layer.
    ///
    /// # Safety
    ///
    /// `handle` must name a live `NSView`, and this must run on the main thread (AppKit).
    pub unsafe fn from_window(handle: RawWindowHandle, device: &Device) -> Result<Layer, Error> {
        let RawWindowHandle::AppKit(appkit) = handle else {
            return Err(Error::Internal("Metal needs an AppKit window".into()));
        };
        let view: *mut AnyObject = appkit.ns_view.as_ptr().cast();
        // SAFETY: a new layer is configured before any other thread sees it.
        let layer = unsafe {
            let layer = CAMetalLayer::new();
            layer.setDevice(Some(&device.device));
            layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            layer
        };
        // SAFETY: the caller guarantees a live view on the main thread. `setWantsLayer:`
        // takes a BOOL and `setLayer:` a CALayer, which the view retains.
        unsafe {
            let _: () = msg_send![view, setWantsLayer: true];
            let _: () = msg_send![view, setLayer: &*layer];
        }
        Ok(Layer(Shared(layer)))
    }

    /// The window owner keeps the drawable size equal to the view's pixel size.
    pub fn resize(&self, width: u32, height: u32) {
        // SAFETY: a property write; CAMetalLayer properties are safe to set from any thread.
        unsafe {
            self.0
                .setDrawableSize(CGSize::new(f64::from(width), f64::from(height)))
        };
    }

    /// The view's backing scale (points to pixels), so the layer's contents map 1:1 onto
    /// Retina pixels rather than being treated as 1x.
    pub fn set_contents_scale(&self, scale: f64) {
        self.0.setContentsScale(scale);
    }

    /// Lets the presenter read drawables back ([`Presentation`]s made to be captured). Off
    /// by default: framebuffer-only drawables are faster.
    pub fn set_framebuffer_only(&self, only: bool) {
        // SAFETY: as above.
        unsafe { self.0.setFramebufferOnly(only) };
    }

    pub fn set_vsync(&self, on: bool) {
        // SAFETY: as above.
        unsafe { self.0.setDisplaySyncEnabled(on) };
    }
}

/// The interface texture drawn over the whole target and its pipeline.
pub type Overlay = (Shared<Retained<MtlTexture>>, Shared<Retained<MtlPipeline>>);

/// What the presenter did with one presentation.
#[derive(Default)]
struct Outcome {
    /// The presenter has encoded and committed the presentation.
    finished: bool,
    rendered: bool,
    pitch: u32,
    target: Option<Shared<Retained<MtlTexture>>>,
    buffer: Option<Shared<Buffer>>,
}

/// One field's picture on its way to the screen or the offscreen target. The graphics thread
/// keeps it (retired at `serial`) so everything it names lives until the GPU is done.
pub struct Presentation {
    pub serial: Serial,
    /// The canvas size the viewport is given in.
    pub canvas: (u32, u32),
    /// x, y, width, height of the picture on the canvas.
    pub viewport: [f32; 4],
    pub params: Option<[u32; 4]>,
    pub pipeline: Shared<Retained<MtlPipeline>>,
    pub sampler: Shared<Retained<MtlSampler>>,
    /// The picture (or its top field), bound at the utility texture slot.
    pub top: Shared<Retained<MtlTexture>>,
    /// A woven picture's bottom field, bound at texture 2 (Metal index 1).
    pub bottom: Option<Shared<Retained<MtlTexture>>>,
    /// The interface drawn over the whole target, with its own pipeline.
    pub overlay: Option<Overlay>,
    pub commit: Arc<Commit>,
    /// Also read the drawable back (the layer must not be framebuffer-only).
    pub capture: bool,
    command: Shared<Retained<CommandBuffer>>,
    outcome: Mutex<Outcome>,
}

impl Presentation {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        serial: Serial,
        command: Retained<CommandBuffer>,
        canvas: (u32, u32),
        viewport: [f32; 4],
        params: Option<[u32; 4]>,
        pipeline: Retained<MtlPipeline>,
        sampler: Retained<MtlSampler>,
        top: Retained<MtlTexture>,
        bottom: Option<Retained<MtlTexture>>,
        overlay: Option<(Retained<MtlTexture>, Retained<MtlPipeline>)>,
        capture: bool,
    ) -> Arc<Presentation> {
        Arc::new(Presentation {
            serial,
            canvas,
            viewport,
            params,
            pipeline: Shared(pipeline),
            sampler: Shared(sampler),
            top: Shared(top),
            bottom: bottom.map(Shared),
            overlay: overlay.map(|(t, p)| (Shared(t), Shared(p))),
            commit: Arc::new(Commit::default()),
            capture,
            command: Shared(command),
            outcome: Mutex::new(Outcome::default()),
        })
    }

    /// The presentation's command buffer, for queue tracking.
    pub fn command(&self) -> Retained<CommandBuffer> {
        self.command.0.clone()
    }

    /// The offscreen target's BGRA rows and their pitch. Call once the serial has completed.
    pub fn pixels(&self, failed: bool) -> Result<(Vec<u8>, u32), Error> {
        let outcome = self.outcome.lock().unwrap_or_else(|e| e.into_inner());
        if failed || !outcome.finished || !outcome.rendered {
            return Err(Error::Internal("Metal presentation failed".into()));
        }
        let buffer = outcome
            .buffer
            .as_ref()
            .ok_or_else(|| Error::Internal("no canvas read buffer".into()))?;
        // SAFETY: the caller waited for the serial, so the copy into the buffer is complete
        // and nothing writes it again.
        Ok((unsafe { buffer.bytes() }.to_vec(), outcome.pitch))
    }
}

type Message = Option<Arc<Presentation>>;

pub struct Presenter {
    sender: Option<SyncSender<Message>>,
    thread: Option<JoinHandle<()>>,
}

impl Presenter {
    /// Starts the presenter thread. With no layer it renders into offscreen targets and
    /// reads them back (replay). At most `frames` presentations wait at once.
    pub fn new(
        device: &Device,
        event: Retained<SharedEvent>,
        layer: Option<Layer>,
        export: Option<Arc<dyn crate::export::Sink>>,
        frames: u8,
    ) -> Presenter {
        let (sender, receiver) = sync_channel::<Message>(usize::from(frames.max(1)));
        let device = Shared(device.clone());
        let event = Shared(event);
        let thread = std::thread::Builder::new()
            .name("alchemii-metal-presenter".into())
            .spawn(move || {
                let mut ring = export.map(Ring::new);
                let mut upscaler = Upscaler::default();
                while let Ok(Some(presentation)) = receiver.recv() {
                    run(
                        &device,
                        &event,
                        layer.as_ref(),
                        ring.as_mut(),
                        &mut upscaler,
                        &presentation,
                    );
                }
            })
            .expect("could not start the Metal presenter thread");
        Presenter {
            sender: Some(sender),
            thread: Some(thread),
        }
    }

    /// Reserves the presentation's command buffer's place on the queue. The returned hand-off
    /// gives it to the presenter thread; send it outside the executor's lock, since it blocks
    /// while the presenter has its fill of waiting presentations.
    pub fn submit(&self, presentation: Arc<Presentation>) -> Handoff {
        presentation.command.enqueue();
        Handoff {
            sender: self.sender.clone().expect("presenter is running"),
            presentation,
        }
    }
}

/// A presentation on its way to the presenter thread.
#[must_use = "the presentation reaches the presenter only when sent"]
pub struct Handoff {
    sender: SyncSender<Message>,
    presentation: Arc<Presentation>,
}

impl Handoff {
    pub fn send(self) {
        self.sender
            .send(Some(self.presentation))
            .expect("Metal presenter thread stopped");
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        if let Some(sender) = self.sender.take() {
            let _ = sender.send(None);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        write_present_trace();
    }
}

fn run(
    device: &Device,
    event: &Shared<Retained<SharedEvent>>,
    layer: Option<&Layer>,
    mut ring: Option<&mut Ring>,
    upscaler: &mut Upscaler,
    p: &Presentation,
) {
    let mut exported = None;
    let rendered = {
        // Autorelease pool: drawables and descriptors are autoreleased.
        objc2::rc::autoreleasepool(|_| {
            render(
                device,
                layer,
                ring.as_deref_mut(),
                upscaler,
                &mut exported,
                p,
            )
        })
    };
    {
        let mut outcome = p.outcome.lock().unwrap_or_else(|e| e.into_inner());
        outcome.rendered = rendered;
        outcome.finished = true;
    }
    let command = &p.command;
    command.encodeSignalEvent_value(ProtocolObject::from_ref(&***event), p.serial);
    command.commit();
    p.commit.signal();
    if let (Some(ring), Some(index)) = (ring, exported) {
        if rendered {
            ring.send(index, event, p.serial);
        } else {
            ring.abandon(index);
        }
    }
}

fn render(
    device: &Device,
    layer: Option<&Layer>,
    ring: Option<&mut Ring>,
    upscaler: &mut Upscaler,
    exported: &mut Option<usize>,
    p: &Presentation,
) -> bool {
    let drawable = match layer {
        Some(layer) => {
            let asked = Instant::now();
            // SAFETY: a plain call on the layer; it may block until a drawable is free.
            match unsafe { layer.0.nextDrawable() } {
                Some(drawable) => {
                    trace_presentation(&drawable, asked);
                    Some(drawable)
                }
                None => return false,
            }
        }
        None => None,
    };
    let (texture, width, height) = match &drawable {
        None if let Some(ring) = ring => {
            // The export target: a free slot of the ring, or no picture this time.
            let (width, height) = p.canvas;
            let Some(index) = ring.acquire(device, width, height) else {
                return false;
            };
            *exported = Some(index);
            (ring.texture(index), width, height)
        }
        None => {
            let (width, height) = p.canvas;
            let Some(target) = texture::new_target(device, width, height) else {
                return false;
            };
            p.outcome.lock().unwrap_or_else(|e| e.into_inner()).target =
                Some(Shared(target.clone()));
            (target, width, height)
        }
        Some(drawable) => {
            // The drawable can be unusable while the window is resized or hidden: the next
            // field acquires again and uses the returned texture's pixel size.
            // SAFETY: a property read on a live drawable.
            let texture = unsafe { drawable.texture() };
            let (width, height) = (texture.width(), texture.height());
            if width == 0
                || height == 0
                || width > MAX_TEXTURE_SIZE as usize
                || height > MAX_TEXTURE_SIZE as usize
            {
                return false;
            }
            keep_until_completed(&p.command, Shared(drawable.clone()));
            (texture, width as u32, height as u32)
        }
    };

    let scale_x = width as f32 / p.canvas.0 as f32;
    let scale_y = height as f32 / p.canvas.1 as f32;
    let [x, y, w, h] = p.viewport;
    let mut params = p.params;
    let [x, y, w, h] = if let Some(params) = &mut params {
        let x = (x * scale_x).round().min((width - 1) as f32);
        let y = (y * scale_y).round().min((height - 1) as f32);
        let w = (w * scale_x).round().clamp(1.0, width as f32 - x);
        let h = (h * scale_y).round().clamp(1.0, height as f32 - y);
        params[0] = w.to_bits();
        params[1] = h.to_bits();
        [x, y, w, h]
    } else {
        [x * scale_x, y * scale_y, w * scale_x, h * scale_y]
    };
    // MetalFX Spatial: upscale the picture to the viewport's pixels before the pass, then
    // the Sharp bilinear pipeline draws it 1:1. Otherwise that pipeline draws the picture.
    let upscaled = params
        .filter(|params| params[3] != 0 && p.bottom.is_none())
        .and_then(|_| upscaler.encode(device, &p.command, &p.top, w as u32, h as u32))
        .map(|(output, keep)| {
            metalfx::keep_until_completed(&p.command, keep);
            output
        });

    let mut e = Encoder::new(p.command.0.clone());
    let colour = ColourAttachment {
        texture: &texture,
        level: 0,
        start: Start::Clear,
        clear: [0.0, 0.0, 0.0, 1.0],
    };
    if !e.begin(Some(colour), None, (width, height)) {
        return false;
    }
    if let Some(params) = &params {
        e.params(2, params);
    }
    e.viewport([x, y, w, h, 0.0, 1.0]);
    e.set_pipeline(&p.pipeline, None);
    let mut textures = [ptr::null::<MtlTexture>(); TEXTURE_SLOTS];
    let mut samplers = [ptr::null::<MtlSampler>(); SAMPLER_SLOTS];
    textures[16] = upscaled.as_deref().unwrap_or(&**p.top);
    textures[1] = p.bottom.as_ref().map_or(ptr::null(), |b| &***b);
    samplers[9] = &**p.sampler;
    e.bindings(&textures, &samplers);
    e.draw(0, 3, false);
    if let Some((overlay, pipeline)) = &p.overlay {
        e.viewport([0.0, 0.0, width as f32, height as f32, 0.0, 1.0]);
        e.set_pipeline(pipeline, None);
        textures[16] = &***overlay;
        textures[1] = ptr::null();
        e.bindings(&textures, &samplers);
        e.draw(0, 3, false);
    }
    e.end();
    if (drawable.is_none() && exported.is_none()) || p.capture {
        let pitch = (width * 4).next_multiple_of(256);
        let Some(buffer) = Buffer::create(device, pitch as usize * height as usize) else {
            return false;
        };
        encoder::read(
            &mut e,
            &texture,
            0,
            Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
            &buffer.object,
            0,
            pitch,
        );
        e.finish_blit();
        let mut outcome = p.outcome.lock().unwrap_or_else(|e| e.into_inner());
        outcome.pitch = pitch;
        outcome.buffer = Some(Shared(buffer));
    }
    if let Some(drawable) = drawable {
        p.command
            .presentDrawable(ProtocolObject::<dyn MTLDrawable>::from_ref(&*drawable));
    }
    true
}

/// Records the acquire wait and, once shown, the drawable's presented time.
fn trace_presentation(drawable: &ProtocolObject<dyn CAMetalDrawable>, asked: Instant) {
    let Some(trace) = PRESENT_TRACE.as_ref() else {
        return;
    };
    let index = {
        let mut trace = trace.lock().unwrap_or_else(|e| e.into_inner());
        trace.rows.push((asked.elapsed().as_nanos() as u64, 0.0));
        trace.rows.len() - 1
    };
    let handler = RcBlock::new(move |shown: NonNull<ProtocolObject<dyn MTLDrawable>>| {
        // SAFETY: Metal passes the live drawable the handler was added to.
        let time = unsafe { shown.as_ref().presentedTime() };
        if let Some(trace) = PRESENT_TRACE.as_ref() {
            // -1 marks a drawable the system reported as never shown.
            let time = if time > 0.0 { time } else { -1.0 };
            trace.lock().unwrap_or_else(|e| e.into_inner()).rows[index].1 = time;
        }
    });
    // SAFETY: Metal copies the block, which captures only an index.
    unsafe { drawable.addPresentedHandler(&*handler as *const _ as *mut _) };
}

/// Unretained command buffers do not keep the drawable alive: a completion handler owns a
/// reference until the GPU is done.
fn keep_until_completed(
    command: &CommandBuffer,
    drawable: Shared<Retained<ProtocolObject<dyn CAMetalDrawable>>>,
) {
    let handler = RcBlock::new(move |_: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
        let _ = &drawable;
    });
    // SAFETY: Metal copies the block; the block owns its captured reference.
    unsafe { command.addCompletedHandler(&*handler as *const _ as *mut _) };
}
