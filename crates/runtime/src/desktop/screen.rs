//! Shows the software renderer's fields in the desktop window (spec 09 section 3) through the
//! window's own back end, Metal on macOS and Vulkan elsewhere, stretched into a 4:3 picture
//! with black bars like the GPU renderer's, with the in-game menu over it. Without the back
//! end the window does not open (spec 09 section 3).

use super::gpu::WindowSurface;
use crate::Frame;
use alchemii_gpu::{DisplayPicture, Presenter};
use std::sync::Arc;
use winit::window::Window;

/// The window's surface and presenter when the software renderer draws the fields.
struct Native<S: WindowSurface> {
    gfx: S::Gfx,
    surface: S,
    presenter: Presenter<S::Gfx>,
    filter: alchemii_render::display::Options,
    /// The last picture, redrawn under menu changes.
    picture: Option<(DisplayPicture<S::Gfx>, bool)>,
}

impl<S: WindowSurface> Native<S> {
    fn new(
        gfx: S::Gfx,
        mut surface: S,
        options: super::presentation::Options,
        filter: alchemii_render::display::Options,
    ) -> Self {
        surface.policy(&gfx, options);
        let mut presenter = Presenter::new(&gfx);
        presenter.set_filter(filter);
        Self {
            presenter,
            filter,
            gfx,
            surface,
            picture: None,
        }
    }

    fn present(&mut self, [width, height]: [u32; 2], rgb: &[u8], wide: bool) -> bool {
        // Consume the field without uploading it or scheduling a retry.
        if self.surface.covered() {
            return true;
        }
        self.picture = Some((
            DisplayPicture::from_rgb(&self.gfx, [width, height], rgb),
            wide,
        ));
        self.draw()
    }

    fn redraw(&mut self) {
        if self.surface.covered() {
            return;
        }
        self.surface.flush_preview(&self.gfx);
        if self.draw() {
            self.surface.flush_preview(&self.gfx);
        }
    }

    fn draw(&mut self) -> bool {
        let Some((picture, wide)) = &self.picture else {
            return false;
        };
        let presenter = &mut self.presenter;
        let mut bounds = None;
        let shown = self
            .surface
            .show(&self.gfx, |target, format, size, overlay| {
                let viewport = picture.viewport(size, *wide, self.filter.fit);
                bounds = Some(viewport);
                presenter.present_display_over(picture, target, format, viewport, overlay);
            });
        if let (Ok(true), Some(bounds)) = (&shown, bounds) {
            self.surface.shown(picture.size(), bounds);
        }
        alchemii_gfx::Backend::release_deferred(&self.gfx);
        alchemii_gpu::retire_dropped_textures();
        match shown {
            Ok(shown) => shown,
            Err(error) => {
                eprintln!("software picture: {error}");
                false
            }
        }
    }
}

// One per window, for the window's life: the variants' sizes don't matter.
#[allow(clippy::large_enum_variant)]
enum Surface {
    #[cfg(target_os = "macos")]
    Metal(Native<super::gpu::MetalSurface>),
    Vulkan(Native<super::vulkan::Surface>),
    #[cfg(target_os = "macos")]
    HostedMetal(Native<super::gpu::ExportSurface>),
    HostedVulkan(Native<super::gpu::ByteSurface>),
}

/// The window's surface when the software renderer draws the fields.
pub(super) struct Screen(Surface);

/// Runs `$body` on whichever back end's surface the screen has.
macro_rules! each {
    ($screen:expr, $native:ident => $body:expr) => {
        match $screen {
            #[cfg(target_os = "macos")]
            Surface::Metal($native) => $body,
            Surface::Vulkan($native) => $body,
            #[cfg(target_os = "macos")]
            Surface::HostedMetal($native) => $body,
            Surface::HostedVulkan($native) => $body,
        }
    };
}

impl Screen {
    pub fn new(
        window: Arc<Window>,
        size: [u32; 2],
        options: super::presentation::Options,
        filter: alchemii_render::display::Options,
    ) -> Result<Self, String> {
        let size = [size[0].max(1), size[1].max(1)];
        Self::native(&window, size, options, filter).map(Self)
    }

    /// The same software fields, sent through the Rune shell's frame sink.
    pub fn hosted(
        link: Arc<super::host::HostLink>,
        size: [u32; 2],
        options: super::presentation::Options,
        filter: alchemii_render::display::Options,
    ) -> Result<Self, String> {
        #[cfg(target_os = "macos")]
        if !super::gpu::vulkan_desktop() {
            let (gfx, surface) = super::gpu::metal_for_host(link, size)?;
            return Ok(Self(Surface::HostedMetal(Native::new(
                gfx, surface, options, filter,
            ))));
        }
        super::gpu::back_end_refused()?;
        let gfx = super::vulkan::open(None)?;
        let surface = super::gpu::ByteSurface::new(link, size);
        Ok(Self(Surface::HostedVulkan(Native::new(
            gfx, surface, options, filter,
        ))))
    }

    fn native(
        window: &Window,
        size: [u32; 2],
        options: super::presentation::Options,
        filter: alchemii_render::display::Options,
    ) -> Result<Surface, String> {
        #[cfg(target_os = "macos")]
        if !super::gpu::vulkan_desktop() {
            let (gfx, layer) = super::gpu::metal_for_window(window, size)?;
            let surface = super::gpu::MetalSurface::new(&gfx, layer, size);
            return Ok(Surface::Metal(Native::new(gfx, surface, options, filter)));
        }
        let surface = super::vulkan::vulkan_for_window(window, size)?;
        let gfx = surface.vulkan().clone();
        Ok(Surface::Vulkan(Native::new(gfx, surface, options, filter)))
    }

    pub fn viewport(&self, size: [u32; 2]) -> Option<[f32; 4]> {
        each!(&self.0, native => native.picture.as_ref().map(|(picture, wide)| {
            picture.viewport(size, *wide, native.filter.fit)
        }))
    }

    pub fn display_policy(&mut self, options: super::presentation::Options) {
        each!(&mut self.0, native => {
            native.surface.policy(&native.gfx, options);
            native.redraw();
        });
    }

    pub fn set_display(&mut self, options: super::gpu::WindowOptions) {
        each!(&mut self.0, native => {
            native.filter = options.filter;
            native.presenter.set_filter(options.filter);
            if options.aspect == super::DisplayWidescreen::Off
                && let Some((_, wide)) = &mut native.picture
            {
                *wide = false;
            }
        });
        self.display_policy(options.timing);
    }

    pub fn resize(&mut self, size: [u32; 2]) {
        let size = [size[0].max(1), size[1].max(1)];
        each!(&mut self.0, native => {
            WindowSurface::resize(&mut native.surface, &native.gfx, size);
            native.redraw();
        });
    }

    /// Shows the progressive picture or a pair of interlaced fields.
    pub fn present(&mut self, frame: &Frame, previous: Option<&Frame>, wide: bool) -> bool {
        let (Ok(width), Ok(mut height)) = (u32::try_from(frame.width), u32::try_from(frame.height))
        else {
            return false;
        };
        if width == 0 || height == 0 || frame.rgb.len() < frame.width * frame.height * 3 {
            return false;
        }
        let whole = if frame.interlaced {
            let Some(rgb) = super::capture::whole_frame(frame, previous) else {
                // Wait for the other field while leaving the current picture on screen.
                return true;
            };
            height *= 2;
            Some(rgb)
        } else {
            None
        };
        let rgb = whole.as_deref().unwrap_or(&frame.rgb);
        let rgb = &rgb[..width as usize * height as usize * 3];
        each!(&mut self.0, native => native.present([width, height], rgb, wide))
    }
}

#[cfg(test)]
mod tests {
    use super::super::gpu::{letterbox, picture_bounds};

    #[cfg(target_os = "macos")]
    #[test]
    fn hosted_software_redraws_the_retained_frame_with_new_picture_settings() {
        use super::*;
        use crate::desktop::{Arguments, gpu::WindowOptions, host::HostLink};
        use alchemii_render::display::{Filter, Fit};

        let size = [160, 120];
        let link = Arc::new(HostLink::new("Software presentation test"));
        let (gfx, surface) = super::super::gpu::metal_for_host(link.clone(), size).unwrap();
        let mut options = WindowOptions::from_args(&Arguments::default());
        let mut screen = Screen(Surface::HostedMetal(Native::new(
            gfx,
            surface,
            options.timing,
            options.filter,
        )));
        let frame = Frame {
            number: 0,
            time: 0,
            field_cycles: 1,
            width: 64,
            height: 48,
            even: true,
            interlaced: false,
            rgb: vec![128; 64 * 48 * 3],
        };
        assert!(screen.present(&frame, None, false));
        assert_eq!(screen.viewport(size), Some([0., 0., 160., 120.]));

        options.filter.fit = Fit::Whole;
        options.filter.filter = Filter::Bilinear;
        screen.set_display(options);
        assert_eq!(screen.viewport(size), Some([16., 12., 128., 96.]));
        let shown = link.shown().unwrap();
        assert_eq!((shown.picture, shown.output), ([64, 48], [128, 96]));
    }

    #[test]
    fn anamorphic_pictures_use_the_window_aspect_only() {
        assert_eq!(picture_bounds([640, 480], true), [0.0, 60.0, 640.0, 360.0]);
        assert_eq!(picture_bounds([1080, 540], true), [60.0, 0.0, 960.0, 540.0]);
    }

    #[test]
    fn pictures_keep_four_by_three_centred() {
        assert_eq!(letterbox([640, 480]), [0.0, 0.0, 640.0, 480.0]);
        assert_eq!(letterbox([1000, 480]), [180.0, 0.0, 640.0, 480.0]);
        assert_eq!(letterbox([640, 1000]), [0.0, 260.0, 640.0, 480.0]);
    }
}
