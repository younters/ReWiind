//! The desktop window's Vulkan surface (stage 6 of docs/rust-no-wgpu.md): the default on
//! Linux and Windows, and on macOS through MoltenVK with `ALCHEMII_DESKTOP_GFX=vulkan` for
//! development (the shipped macOS build draws with Metal).
//!
//! Like the Metal surface: the picture is drawn into an offscreen BGRA8 surface texture, and
//! the result is copied into the swapchain. The surface
//! is made on the main thread (the window system's surface) and is then owned by the
//! presenter thread. The swapchain keeps two frames in flight and the window waits for a free
//! one instead of dropping fields. The guest's recording thread calls `release_deferred`.

use alchemii_gfx::{Backend, Format, Texture};
use alchemii_vulkan::{
    Device, Options, Vulkan,
    presenter::Presenter,
    raw_window_handle::{RawDisplayHandle, RawWindowHandle},
    surface,
};
use std::sync::Arc;

/// The swapchain's and surface texture's format: `B8G8R8A8_UNORM`, holding gamma-space
/// values like the Metal layer's.
pub const SURFACE_FORMAT: Format = Format::Bgra8;

/// Opens the Vulkan device, for a window on `display` when given: the build's validation
/// default (validation with synchronization checks in debug builds when the layer is
/// installed).
pub fn open(display: Option<RawDisplayHandle>) -> Result<Vulkan, String> {
    let mut options = Options::for_build();
    if let Some(display) = display {
        options.surface_extensions =
            surface::instance_extensions(display).map_err(|e| e.to_string())?;
    }
    alchemii_vulkan::executor::on_fatal(|error| {
        super::ending::trouble(super::ending::Cause::of(&error.to_string()), error);
    });
    alchemii_vulkan::device::on_refused(|| {
        super::ending::starved();
        #[cfg(target_os = "linux")]
        super::disc_cache::give_way();
    });
    // One start without memory for the file named here, to check what the player sees then.
    if std::env::var_os("ALCHEMII_REFUSE_START").is_some_and(|f| std::fs::remove_file(f).is_ok()) {
        return Err(format!("Vulkan: {}", alchemii_vulkan::Error::OutOfMemory));
    }
    let device = Device::new(&options).map_err(|e| format!("Vulkan: {e}"))?;
    Ok(Vulkan::new(Arc::new(device)))
}

/// Keeps a macOS window's layer scale equal to its backing scale (MoltenVK sizes the swapchain
/// from it). Nothing on other systems. Call at start-up and on scale-factor changes.
///
/// # Safety
///
/// `window` must name a live window, and this must run on the main thread.
pub unsafe fn set_backing_scale(window: RawWindowHandle, scale: f64) {
    // SAFETY: the caller's guarantee.
    unsafe { surface::set_backing_scale(window, scale) };
}

/// A window's swapchain and the surface texture size.
pub struct Surface {
    vulkan: Vulkan,
    presenter: Presenter,
    size: [u32; 2],
    /// Frames shown; with `ALCHEMII_VULKAN_MEMORY_LOG` set, device memory is logged every 60.
    shown: u64,
    memory_log: bool,
}

// The presenter thread owns the surface.
const _: () = {
    const fn send<T: Send>() {}
    send::<Surface>();
};

impl Surface {
    /// Attaches to a window of `size` pixels.
    ///
    /// # Safety
    ///
    /// Main thread only. The handles must stay valid until the surface is dropped, and
    /// `vulkan` must come from [`open`] with the same display.
    pub unsafe fn new(
        vulkan: Vulkan,
        display: RawDisplayHandle,
        window: RawWindowHandle,
        size: [u32; 2],
    ) -> Result<Self, String> {
        // SAFETY: the caller's guarantee.
        let mut presenter = unsafe { Presenter::new(vulkan.device(), display, window) }
            .map_err(|e| format!("Vulkan surface: {e}"))?;
        presenter.set_wait(true);
        let mut surface = Self {
            vulkan,
            presenter,
            size: [0, 0],
            shown: 0,
            memory_log: std::env::var_os("ALCHEMII_VULKAN_MEMORY_LOG").is_some(),
        };
        surface.resize(size);
        Ok(surface)
    }

    pub fn vulkan(&self) -> &Vulkan {
        &self.vulkan
    }

    pub fn size(&self) -> [u32; 2] {
        self.size
    }

    pub fn resize(&mut self, size: [u32; 2]) {
        self.size = size;
        if size[0] != 0 && size[1] != 0 {
            self.vulkan.configure_surface(size[0], size[1]);
        }
    }

    /// FIFO with vsync; immediate or mailbox (when offered) without.
    pub fn set_vsync(&mut self, on: bool) {
        self.presenter.set_vsync(on);
    }

    /// Draws the next frame: `blit` records and submits the picture into the surface texture
    /// (format [`SURFACE_FORMAT`], the window's size); then it is copied into the swapchain and
    /// presented. False means the window
    /// had no image (minimised, resizing): skip the frame.
    pub fn show(
        &mut self,
        blit: impl FnOnce(Texture, Format, [u32; 2], Option<Texture>),
    ) -> Result<bool, String> {
        let size = self.size;
        if size[0] == 0 || size[1] == 0 {
            return Ok(false);
        }
        let target = self.vulkan.acquire_surface();
        blit(target, SURFACE_FORMAT, size, None);
        let shown = self.vulkan.present_surface(&mut self.presenter, target);
        // The release waits for the copy into the swapchain.
        self.vulkan.release_surface(target);
        self.shown += 1;
        if self.memory_log && self.shown.is_multiple_of(60) {
            let usage = self.vulkan.device().memory_usage();
            eprintln!(
                "vulkan memory: frame {} blocks {} bytes {} allocations {}",
                self.shown, usage.blocks, usage.bytes, usage.allocations
            );
        }
        shown.map_err(|e| format!("Vulkan present: {e}"))
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        let device = self.vulkan.device();
        device.wait_idle();
        if device.validation_enabled() {
            eprintln!(
                "Vulkan validation warnings and errors: {}",
                device.validation_messages()
            );
        }
    }
}

#[cfg(feature = "window-shell")]
pub(super) use window::*;

#[cfg(feature = "window-shell")]
mod window {
    use alchemii_gfx::Backend;
    use alchemii_vulkan::Vulkan;
    use winit::{
        raw_window_handle::{HasDisplayHandle, HasWindowHandle},
        window::Window,
    };

    use super::{Surface, open, set_backing_scale};
    use crate::desktop::{
        gpu::{WindowSurface, sample_counts},
        presentation,
    };

    /// The Vulkan device and a surface for `window` (main thread).
    pub fn vulkan_for_window(window: &Window, size: [u32; 2]) -> Result<Surface, String> {
        let display = window.display_handle().map_err(|e| e.to_string())?.as_raw();
        let handle = window.window_handle().map_err(|e| e.to_string())?.as_raw();
        crate::desktop::gpu::back_end_refused()?;
        let vulkan = open(Some(display)).map_err(crate::desktop::gpu::back_end_error)?;
        // SAFETY: a live window, and windows are opened and handled on the main thread.
        unsafe { set_backing_scale(handle, window.scale_factor()) };
        // SAFETY: as above; the window outlives the surface (the worker and the home window
        // drop their surfaces before the window).
        unsafe { Surface::new(vulkan, display, handle, [size[0].max(1), size[1].max(1)]) }
    }

    /// What the GUI may offer on Vulkan: FIFO, and immediate or mailbox without vsync.
    pub fn vulkan_capabilities(gfx: &Vulkan) -> alchemii_gui::display::Capabilities {
        let caps = gfx.caps();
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
            upscaler: alchemii_gui::display::Upscaler::Fsr1,
        }
    }

    /// The capabilities without a window (the device alone).
    pub fn probe() -> Result<alchemii_gui::display::Capabilities, String> {
        Ok(vulkan_capabilities(&open(None)?))
    }

    impl WindowSurface for Surface {
        type Gfx = Vulkan;

        fn show(
            &mut self,
            _: &Vulkan,
            blit: impl FnOnce(
                alchemii_gfx::Texture,
                alchemii_gfx::Format,
                [u32; 2],
                Option<alchemii_gfx::Texture>,
            ),
        ) -> Result<bool, String> {
            Surface::show(self, blit)
        }

        fn resize(&mut self, _: &Vulkan, size: [u32; 2]) {
            if self.size() != size {
                Surface::resize(self, size);
            }
        }

        fn policy(&mut self, _: &Vulkan, options: presentation::Options) {
            self.set_vsync(options.vsync_on());
        }
    }
}
