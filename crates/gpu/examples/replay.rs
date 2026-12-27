//! Headless native host for the graphics worker (`zig/gpu/native.zig`). Each input file is one
//! unpaced worker-ring recording. stdout gets length-prefixed replies and presented images as
//! the browser dump does; diagnostics go to stderr. `scripts/gfx-native-compare.py` runs it.
//!
//! `replay <stream> [--backend metal|vulkan] [--sync-validation] [--dump-spirv <dir>]`. Without `--backend`, a binary named `replay-vulkan` runs Vulkan, else
//! Metal on macOS and Vulkan elsewhere. `--sync-validation` requires the Vulkan validation and
//! synchronization-validation layers and reports their message count; `--dump-spirv` writes
//! every Vulkan shader module. The packet handling follows the browser worker
//! (`src/bin/alchemii-graphics-worker.rs`) on any `alchemii_gfx::Backend`; a back end adds an
//! arm to `main` and, if its surfaces are not ordinary textures, a `Native::surface_pixels`.
//!
//! Environment: `ALCHEMII_GFX_PIPELINES=general|specialized`,
//! `ALCHEMII_METAL_FRAMES_IN_FLIGHT`,
//! `ALCHEMII_METAL_BINARY_ARCHIVE`.

use std::{
    cell::{Cell, RefCell},
    future::Future,
    io::{Cursor, Write},
    pin::pin,
    rc::Rc,
    task::{Context, Poll, Waker},
};

use alchemii_gfx::{Aspect, Backend, ErrorFilter, Format, List, ReadState, Rect, Status};
use alchemii_gpu::{
    DisplayPicture, EfbSnapshot, Options, Picture, PreparedImage, Renderer, WidescreenHud,
    WindowImage,
};
use alchemii_render::{Command, Range, WindowAspect, WindowField, stream};

// The packet kinds of crates/cli/web/graphics-ring.mjs.
const COMMANDS: u32 = 0;
const CAPTURE: u32 = 1;
const PEEK: u32 = 2;
const COPY: u32 = 3;
const RESET: u32 = 4;
const PREPARE_DISPLAY: u32 = 5;
const APPLY_DISPLAY: u32 = 6;
const WINDOW_FIELD: u32 = 7;
const PREPARE_START: u32 = 8;
const PAUSE_DISPLAY: u32 = 9;
const CONFIGURE: u32 = 10;
const FIELD: u32 = 11;
const IMAGE: u32 = 0x8000_0000;
const CANVAS: [u32; 2] = [640, 528];

type Failure = String;

/// What a back end adds for replay: reading back a presented surface.
trait Native: Backend {
    /// The presented surface's rows and their pitch. The default reads it as a texture.
    fn surface_pixels(&self, surface: alchemii_gfx::Texture) -> Result<(Vec<u8>, u32), Failure> {
        let [width, height] = CANVAS;
        let pitch = (width * 4).next_multiple_of(u32::from(self.caps().copy_row_alignment));
        let slot = self.create_read_slot(pitch * height);
        let mut list = List::new();
        list.read(alchemii_gfx::Read {
            texture: surface,
            mip: 0,
            aspect: Aspect::All,
            rect: Rect::sized(width, height),
            slot,
            offset: 0,
            bytes_per_row: pitch,
        });
        self.wait(self.submit(&list));
        let ready = self.read_state(slot) == ReadState::Ready;
        let pixels = ready.then(|| self.take_read(slot));
        self.destroy_read_slot(slot);
        pixels
            .map(|p| (p, pitch))
            .ok_or_else(|| "canvas readback failed".into())
    }
}

impl Native for alchemii_vulkan::Vulkan {}

#[cfg(target_os = "macos")]
impl Native for alchemii_metal::Metal {
    fn surface_pixels(&self, surface: alchemii_gfx::Texture) -> Result<(Vec<u8>, u32), Failure> {
        alchemii_metal::Metal::surface_pixels(self, surface).map_err(|e| e.to_string())
    }
}

/// Runs a renderer future to completion. Native back ends settle while polled, so the futures
/// make progress on their own.
fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
        std::thread::yield_now();
    }
}

fn image(scale: u32, anisotropy: u8, msaa: u32, hud: u8) -> WindowImage {
    WindowImage {
        scale,
        anisotropy,
        msaa,
        hud: match hud {
            1 => Some(WidescreenHud::Center),
            2 => Some(WidescreenHud::Stretch),
            _ => None,
        },
    }
}

struct Field<B: Backend> {
    picture: DisplayPicture<B>,
    cycle: f64,
    wide: bool,
}

struct Host<B: Native, W: Write> {
    gfx: B,
    out: W,
    packet: Rc<Cell<u32>>,
    format: Format,
    renderer: Renderer<B>,
    next_renderer: Option<(Renderer<B>, WindowImage)>,
    pending: Option<(WindowImage, Option<PreparedImage<B>>)>,
    image: WindowImage,
    commit: bool,
    metadata: WindowField,
    last_wide: bool,
    display: Option<Field<B>>,
    reader: stream::Reader<Cursor<Vec<u8>>>,
    field: Option<Picture<B>>,
    efb: Option<EfbSnapshot>,
    depth: bool,
    transform: bool,
}

fn open_scopes<B: Backend>(gfx: &B) {
    gfx.push_error_scope(ErrorFilter::OutOfMemory);
    gfx.push_error_scope(ErrorFilter::Validation);
}

/// Closes the two scopes `open_scopes` opened, after the work in them completes.
fn close_scopes<B: Backend>(gfx: &B) -> Result<(), Failure> {
    let results = Rc::new(RefCell::new(Vec::new()));
    for _ in 0..2 {
        let sink = Rc::clone(&results);
        gfx.pop_error_scope(Box::new(move |s| sink.borrow_mut().push(s)));
    }
    while results.borrow().len() < 2 {
        gfx.poll(true);
    }
    let failed = results
        .borrow_mut()
        .drain(..)
        .find(|s| s.status != Status::Ok);
    failed.map_or(Ok(()), |s| Err(s.message))
}

fn make_renderer<B: Native>(
    gfx: &B,
    scale: u32,
    packet: &Rc<Cell<u32>>,
) -> Result<Renderer<B>, Failure> {
    let mut renderer = Renderer::new(
        gfx.clone(),
        Options {
            scale,
            efb_readbacks: false,
        },
    )?;
    let packet = Rc::clone(packet);
    renderer.set_diagnostic(move |line| eprintln!("packet {}: {line}", packet.get()));
    if std::env::var("ALCHEMII_GFX_PIPELINES").as_deref() == Ok("general") {
        renderer.force_general_pipelines();
    }
    Ok(renderer)
}

impl<B: Native, W: Write> Host<B, W> {
    fn new(gfx: B, out: W) -> Result<Self, Failure> {
        let packet = Rc::new(Cell::new(0));
        open_scopes(&gfx);
        let renderer = make_renderer(&gfx, 1, &packet)?;
        close_scopes(&gfx)?;
        open_scopes(&gfx);
        Ok(Self {
            format: gfx.surface_format().unwrap_or(Format::Rgba8),
            gfx,
            out,
            packet,
            renderer,
            next_renderer: None,
            pending: None,
            image: image(1, 1, 1, 0),
            commit: false,
            metadata: WindowField::default(),
            last_wide: false,
            display: None,
            reader: stream::Reader::for_worker(Cursor::new(Vec::new())),
            field: None,
            efb: None,
            depth: false,
            transform: false,
        })
    }

    fn record(&mut self, kind: u32, packet: u32, bytes: &[u8]) -> Result<(), Failure> {
        let mut header = [0; 12];
        for (i, word) in [kind, packet, bytes.len() as u32].into_iter().enumerate() {
            header[i * 4..][..4].copy_from_slice(&word.to_le_bytes());
        }
        self.out.write_all(&header).map_err(|e| e.to_string())?;
        self.out.write_all(bytes).map_err(|e| e.to_string())
    }

    /// The worker's `check_field`: resolves every allocation and command since the last check.
    fn check_field(&mut self, reply: bool) -> Result<(), Failure> {
        if !reply && self.display.is_none() {
            return Ok(());
        }
        let result = close_scopes(&self.gfx);
        open_scopes(&self.gfx);
        result
    }

    fn commands(&mut self, bytes: &[u8]) -> Result<(), Failure> {
        *self.reader.inner_mut() = Cursor::new(bytes.to_vec());
        loop {
            let (renderer, efb, depth) = (&mut self.renderer, &mut self.efb, self.depth);
            let command = self
                .reader
                .read_with_runs(|draw, counts| {
                    if !depth {
                        *efb = None;
                    }
                    if !counts.is_empty() {
                        return renderer.draw_run(draw, counts);
                    }
                    renderer.draw(draw);
                    true
                })
                .map_err(|e| e.to_string())?;
            let Some(command) = command else { break };
            if matches!(command, Command::Reset) {
                self.efb = None;
                if let Some((renderer, config)) = self.next_renderer.take() {
                    self.renderer = renderer;
                    self.image = config;
                }
                self.renderer.set_fast_transform(self.transform);
                self.pending = None;
                self.commit = false;
                self.metadata = WindowField::default();
                self.last_wide = false;
                self.field = None;
                self.display = None;
            } else if !self.depth && matches!(command, Command::Clear(_) | Command::Write { .. }) {
                self.efb = None;
            }
            if self.commit
                && matches!(command, Command::Present(_))
                && let Some((config, prepared)) = self.pending.take()
            {
                self.commit = false;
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
                    .map(|display| Field {
                        picture: display,
                        cycle: picture.frame.time as f64,
                        wide,
                    });
                if self.depth {
                    self.renderer.request_readback();
                }
                self.field = Some(picture);
                self.last_wide = wide;
            }
        }
        self.reader.inner_mut().get_mut().clear();
        Ok(())
    }

    fn show(&mut self, field: Field<B>) -> Result<(), Failure> {
        let target = self.gfx.acquire_surface();
        let [width, height] = CANVAS;
        let viewport = [0., 0., width as f32, height as f32];
        self.renderer
            .present_display(&field.picture, target, self.format, viewport);
        let (pixels, pitch) = self.gfx.surface_pixels(target)?;
        self.gfx.release_surface(target);
        let mut bytes = Vec::with_capacity(24 + (width * height * 4) as usize);
        bytes.extend(field.cycle.to_bits().to_le_bytes());
        bytes.extend(u32::from(field.wide).to_le_bytes());
        bytes.extend(width.to_le_bytes());
        bytes.extend(height.to_le_bytes());
        bytes.extend(u32::from(self.format == Format::Bgra8).to_le_bytes());
        for row in pixels.chunks(pitch as usize).take(height as usize) {
            bytes.extend_from_slice(&row[..(width * 4) as usize]);
        }
        self.record(IMAGE, self.packet.get(), &bytes)
    }

    fn peek(&mut self, request: &[u8]) -> Result<Vec<u8>, Failure> {
        if request.len() != 18 {
            return Err("Bad EFB request".into());
        }
        let word = |at: usize| u32::from_le_bytes(request[at..at + 4].try_into().expect("four"));
        let pe: [u16; 5] =
            std::array::from_fn(|i| u16::from_le_bytes([request[8 + i * 2], request[9 + i * 2]]));
        if self.depth
            && let Some(snapshot) = self.renderer.take_readback()
        {
            self.efb = Some(snapshot);
        }
        if self.efb.is_none() {
            self.efb = Some(self.renderer.read_efb_wait().ok_or("EFB readback failed")?);
        }
        let efb = self.efb.as_ref().expect("EFB snapshot");
        Ok(efb
            .read_format(word(0), &pe, word(4))
            .to_le_bytes()
            .to_vec())
    }

    fn copy(&mut self, request: &[u8]) -> Result<Vec<u8>, Failure> {
        let range: Range = serde_json::from_slice(request).map_err(|e| e.to_string())?;
        let pixels = self
            .renderer
            .read_copy_wait(range)
            .ok_or_else(|| format!("GPU copy at {:#010x} is unavailable", range.address))?;
        let mut bytes = Vec::with_capacity(8 + pixels.rgba.len());
        for axis in pixels.size {
            bytes.extend_from_slice(&(axis as u32).to_le_bytes());
        }
        bytes.extend_from_slice(&pixels.rgba);
        Ok(bytes)
    }

    fn prepare(&mut self, kind: u32, body: &[u8]) -> Result<(), Failure> {
        let settings: serde_json::Value =
            serde_json::from_slice(body).map_err(|e| e.to_string())?;
        let number = |name: &str| settings[name].as_u64().ok_or(format!("missing {name}"));
        let text = |name: &str| settings[name].as_str().unwrap_or_default().to_owned();
        let pacing = settings["frame_pacing"].as_str().unwrap_or("default");
        if pacing != "default" {
            return Err("unsupported frame pacing".into());
        }
        let hud = if text("display_widescreen") == "auto" {
            if text("widescreen_hud") == "stretch" {
                2
            } else {
                1
            }
        } else {
            0
        };
        let (scale, anisotropy, msaa) = (number("scale")?, number("anisotropy")?, number("msaa")?);
        let config = image(scale as u32, anisotropy as u8, msaa as u32, hud);
        if kind == PREPARE_START {
            open_scopes(&self.gfx);
            let renderer = make_renderer(&self.gfx, config.scale, &self.packet);
            close_scopes(&self.gfx)?;
            let mut renderer = renderer?;
            let prepared = block_on(renderer.prepare_window_image(config))?;
            renderer.apply_window_image(prepared, false);
            self.next_renderer = Some((renderer, config));
        } else {
            let prepared = if config == self.image {
                None
            } else {
                match block_on(self.renderer.prepare_window_image(config)) {
                    Ok(prepared) => Some(prepared),
                    Err(message) => {
                        return self.record(kind, self.packet.get(), message.as_bytes());
                    }
                }
            };
            self.pending = Some((config, prepared));
        }
        self.record(kind, self.packet.get(), &[0])
    }

    fn packet(&mut self, kind: u32, body: &[u8]) -> Result<(), Failure> {
        let reply = match kind {
            COMMANDS | FIELD | CAPTURE | RESET => {
                self.commands(body)?;
                self.check_field(false)?;
                if let Some(field) = self.display.take() {
                    self.show(field)?;
                }
                if kind != CAPTURE {
                    return Ok(());
                }
                let field = self.field.clone().ok_or("No GPU field to capture")?;
                self.renderer.capture(field)?.rgb
            }
            PEEK => self.peek(body)?,
            COPY => self.copy(body)?,
            CONFIGURE => {
                let [flags] = body else {
                    return Err("invalid configuration".into());
                };
                self.depth = flags & 1 != 0;
                self.transform = flags & 2 != 0;
                self.renderer.set_fast_transform(self.transform);
                return Ok(());
            }
            WINDOW_FIELD => {
                self.metadata = serde_json::from_slice(body).map_err(|e| e.to_string())?;
                return Ok(());
            }
            PREPARE_START | PREPARE_DISPLAY => return self.prepare(kind, body),
            APPLY_DISPLAY => {
                self.commit = true;
                return Ok(());
            }
            PAUSE_DISPLAY => return Ok(()),
            _ => return Err(format!("invalid packet kind {kind}")),
        };
        self.record(kind, self.packet.get(), &reply)?;
        self.check_field(true)
    }

    fn replay(&mut self, mut stream: &[u8]) -> Result<(), Failure> {
        while !stream.is_empty() {
            let header = stream.get(..8).ok_or("truncated header")?;
            let kind = u32::from_le_bytes(header[..4].try_into().expect("four"));
            let count = u32::from_le_bytes(header[4..].try_into().expect("four")) as usize;
            let size = 8 + count.next_multiple_of(8);
            if size > stream.len() {
                return Err("truncated packet".into());
            }
            self.packet(kind, &stream[8..8 + count])?;
            self.gfx.poll(false);
            stream = &stream[size..];
            self.packet.set(self.packet.get() + 1);
        }
        self.gfx.poll(true);
        self.out.flush().map_err(|e| e.to_string())
    }
}

fn run<B: Native>(gfx: B, stream: &[u8]) -> Result<(), Failure> {
    let out = std::io::BufWriter::with_capacity(64 << 10, std::io::stdout().lock());
    let mut host = Host::new(gfx, out)?;
    let result = host.replay(stream);
    if let Err(message) = &result {
        eprintln!("packet {}: {message}", host.packet.get());
    }
    result
}

#[cfg(target_os = "macos")]
fn metal(stream: &[u8]) -> Result<(), Failure> {
    let device = alchemii_metal::Device::new().ok_or("no Metal device")?;
    let mut options = alchemii_metal::Options::new(CANVAS[0], CANVAS[1]);
    if let Ok(setting) = std::env::var("ALCHEMII_METAL_FRAMES_IN_FLIGHT") {
        options.frames_in_flight = setting
            .parse()
            .ok()
            .filter(|&n| n != 0)
            .ok_or("invalid ALCHEMII_METAL_FRAMES_IN_FLIGHT")?;
    }
    options.archive_path = std::env::var_os("ALCHEMII_METAL_BINARY_ARCHIVE").map(Into::into);
    let gfx = alchemii_metal::Metal::new(device, options).map_err(|e| e.to_string())?;
    run(gfx, stream)
}

#[derive(Default)]
struct VulkanSettings {
    sync_validation: bool,
    dump_spirv: Option<std::path::PathBuf>,
}

fn vulkan(stream: &[u8], settings: VulkanSettings) -> Result<(), Failure> {
    use alchemii_vulkan::device::Validation;
    let mut options = alchemii_vulkan::Options::for_build();
    if settings.sync_validation {
        options.validation = Validation::Required;
        options.synchronization_validation = true;
    }
    let device =
        std::sync::Arc::new(alchemii_vulkan::Device::new(&options).map_err(|e| e.to_string())?);
    let gfx = alchemii_vulkan::Vulkan::new(std::sync::Arc::clone(&device));
    gfx.configure_surface(CANVAS[0], CANVAS[1]);
    if let Some(directory) = settings.dump_spirv {
        gfx.dump_spirv(directory);
    }
    let result = run(gfx, stream);
    if device.validation_enabled() {
        eprintln!(
            "Vulkan validation warnings and errors: {}",
            device.validation_messages()
        );
    }
    result
}

fn main() {
    let program = std::env::args().next().unwrap_or_default();
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!(
            "usage: replay <stream> [--backend metal|vulkan] [--sync-validation] [--dump-spirv <dir>]"
        );
        std::process::exit(2);
    };
    let named_vulkan = std::path::Path::new(&program)
        .file_stem()
        .is_some_and(|stem| stem.to_string_lossy().ends_with("vulkan"));
    let mut backend = String::from(if named_vulkan || cfg!(not(target_os = "macos")) {
        "vulkan"
    } else {
        "metal"
    });
    let mut settings = VulkanSettings::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--sync-validation" => settings.sync_validation = true,
            "--backend" | "--dump-spirv" => {
                let Some(value) = args.next() else {
                    eprintln!("replay option {arg} needs a value");
                    std::process::exit(2);
                };
                if arg == "--backend" {
                    backend = value;
                } else {
                    settings.dump_spirv = Some(value.into());
                }
            }
            _ => {
                eprintln!("invalid replay option {arg}");
                std::process::exit(2);
            }
        }
    }
    let stream = std::fs::read(&path).unwrap_or_else(|error| {
        eprintln!("{path}: {error}");
        std::process::exit(1);
    });
    let result = match backend.as_str() {
        #[cfg(target_os = "macos")]
        "metal" => metal(&stream),
        "vulkan" => vulkan(&stream, settings),
        other => Err(format!("unsupported back end {other}")),
    };
    if result.is_err() {
        std::process::exit(1);
    }
}
