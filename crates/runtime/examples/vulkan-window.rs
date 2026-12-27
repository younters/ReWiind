//! Vulkan window smoke test (stage 6 of docs/rust-no-wgpu.md): a winit window shown through the
//! desktop's Vulkan display (`desktop::vulkan`), the way the desktop uses it. The main thread
//! records a stand-in picture; a presenter thread owns the display, blits the picture (a clear)
//! and presents, with two frames in flight. On macOS it runs through MoltenVK (the shipped macOS build draws with
//! Metal).
//!
//! `cargo run -p alchemii-runtime --features vulkan --example vulkan-window [-- frames]`
//!
//! Exits after `frames` presented frames (default 120) and fails on any validation message
//! (debug builds validate when the layer is installed).

use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use alchemii_gfx::{Backend, List, PassDesc, Start};
use alchemii_runtime::desktop::vulkan::{self as display, Surface};
use alchemii_vulkan::Vulkan;
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    raw_window_handle::{HasDisplayHandle, HasWindowHandle},
    window::{Window, WindowId},
};

/// Fields the main thread may run ahead of the presenter.
const IN_FLIGHT: usize = 2;

enum Work {
    Field(f32),
    Resize([u32; 2]),
}

struct Running {
    window: Arc<Window>,
    vulkan: Vulkan,
    /// Work for the presenter thread; dropping it stops the thread.
    to_presenter: Option<SyncSender<Work>>,
    /// One token back per field the presenter finished (shown or skipped).
    done: Receiver<bool>,
    presenter: Option<JoinHandle<Result<(), String>>>,
    size: [u32; 2],
    in_flight: usize,
    recorded: u32,
    shown: u32,
    started: Instant,
}

struct App {
    frames: u32,
    running: Option<Running>,
    failed: Option<String>,
}

impl App {
    fn start(&mut self, event_loop: &ActiveEventLoop) -> Result<Running, String> {
        let window = Arc::new(
            event_loop
                .create_window(
                    Window::default_attributes()
                        .with_title("Alchemii Vulkan window smoke")
                        .with_inner_size(winit::dpi::LogicalSize::new(640.0, 480.0)),
                )
                .map_err(|e| e.to_string())?,
        );
        let raw_display = window.display_handle().map_err(|e| e.to_string())?.as_raw();
        let handle = window.window_handle().map_err(|e| e.to_string())?.as_raw();
        let vulkan = display::open(Some(raw_display))?;
        println!("Vulkan device: {}", vulkan.device().name());
        // SAFETY: a live window on the main thread (winit callback).
        unsafe { display::set_backing_scale(handle, window.scale_factor()) };
        let size = window.inner_size();
        let size = [size.width, size.height];
        // SAFETY: main thread; the window outlives the display: the presenter thread is
        // joined before the window is dropped (`stop`).
        let mut shown_display = unsafe { Surface::new(vulkan.clone(), raw_display, handle, size) }?;
        shown_display.set_vsync(true);

        let (to_presenter, work) = mpsc::sync_channel::<Work>(IN_FLIGHT);
        let (done_tx, done) = mpsc::channel();
        let presenter = thread::Builder::new()
            .name("vulkan presenter".into())
            .spawn(move || {
                let gfx = shown_display.vulkan().clone();
                let result = (|| {
                    while let Ok(work) = work.recv() {
                        match work {
                            Work::Resize(size) => shown_display.resize(size),
                            Work::Field(t) => {
                                let shown = shown_display.show(|target, _, _, _| {
                                    // The stand-in picture: an animated clear.
                                    let mut list = List::new();
                                    let mut pass =
                                        PassDesc::load(target, alchemii_gfx::Texture::NONE);
                                    pass.colour_start = Start::Clear;
                                    pass.clear_colour =
                                        [0.1, 0.2 + 0.2 * f64::from(t.sin()).abs(), 0.4, 1.0];
                                    list.pass(pass);
                                    list.end_pass();
                                    gfx.submit(&list);
                                })?;
                                if done_tx.send(shown).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    Ok(())
                })();
                drop(shown_display);
                result
            })
            .map_err(|e| e.to_string())?;

        Ok(Running {
            window,
            vulkan,
            to_presenter: Some(to_presenter),
            done,
            presenter: Some(presenter),
            size,
            in_flight: 0,
            recorded: 0,
            shown: 0,
            started: Instant::now(),
        })
    }
}

impl Running {
    /// Takes back finished fields; with `block`, waits for at least one.
    fn collect(&mut self, block: bool) {
        if block
            && self.in_flight > 0
            && let Ok(shown) = self.done.recv_timeout(Duration::from_secs(10))
        {
            self.in_flight -= 1;
            self.shown += u32::from(shown);
        }
        while let Ok(shown) = self.done.try_recv() {
            self.in_flight -= 1;
            self.shown += u32::from(shown);
        }
    }

    fn send(&self, work: Work) -> bool {
        self.to_presenter
            .as_ref()
            .is_some_and(|tx| tx.send(work).is_ok())
    }

    fn frame(&mut self) {
        self.collect(false);
        if self.in_flight >= IN_FLIGHT {
            self.collect(true);
        }
        // This is the recording thread: it releases deferred objects.
        self.vulkan.release_deferred();

        let size = self.window.inner_size();
        let size = [size.width, size.height];
        if size != self.size {
            self.size = size;
            self.send(Work::Resize(size));
        }
        if size[0] == 0 || size[1] == 0 {
            return;
        }
        let elapsed = self.started.elapsed().as_secs_f32();
        if self.send(Work::Field(elapsed)) {
            self.in_flight += 1;
            self.recorded += 1;
        }
    }

    fn stop(mut self) -> Result<(u32, u32, u32), String> {
        self.to_presenter.take();
        let result = self
            .presenter
            .take()
            .map(|thread| {
                thread
                    .join()
                    .map_err(|_| "presenter panicked".to_string())?
            })
            .unwrap_or(Ok(()));
        self.collect(false);
        self.vulkan.release_deferred();
        let device = self.vulkan.device();
        device.wait_idle();
        result.map(|()| (self.recorded, self.shown, device.validation_messages()))
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.running.is_some() {
            return;
        }
        match self.start(event_loop) {
            Ok(running) => self.running = Some(running),
            Err(error) => {
                self.failed = Some(error);
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(running) = &self.running
                    && let Ok(handle) = running.window.window_handle()
                {
                    // SAFETY: a live window on the main thread (winit callback).
                    unsafe { display::set_backing_scale(handle.as_raw(), scale_factor) };
                }
            }
            WindowEvent::RedrawRequested => {
                let Some(running) = &mut self.running else {
                    return;
                };
                running.frame();
                if running.shown >= self.frames || running.recorded >= self.frames * 4 {
                    event_loop.exit();
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(running) = &self.running {
            running.window.request_redraw();
        }
    }
}

fn main() {
    let frames = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(120);
    let event_loop = EventLoop::new().expect("event loop");
    event_loop.set_control_flow(ControlFlow::Poll);
    let mut app = App {
        frames,
        running: None,
        failed: None,
    };
    event_loop.run_app(&mut app).expect("event loop run");
    if let Some(error) = app.failed {
        eprintln!("Vulkan window smoke failed: {error}");
        std::process::exit(1);
    }
    let Some(running) = app.running.take() else {
        eprintln!("Vulkan window smoke: no window");
        std::process::exit(1);
    };
    let (recorded, shown, messages) = match running.stop() {
        Ok(counts) => counts,
        Err(error) => {
            eprintln!("Vulkan window smoke failed: {error}");
            std::process::exit(1);
        }
    };
    eprintln!("Vulkan window smoke: {recorded} frames recorded, {shown} presented");
    eprintln!("Vulkan validation warnings and errors: {messages}");
    if shown < frames || messages != 0 {
        std::process::exit(1);
    }
}
