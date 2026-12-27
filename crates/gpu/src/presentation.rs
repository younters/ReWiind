//! A second EFB for presentation. The ordinary renderer owns all guest observations and copy inputs.

use alchemii_gfx::{Backend, ErrorFilter};
use alchemii_render::{Clear, Copy, Image, Present, WIDTH, WindowField};

use crate::{
    BoundImage, FastMap, ImageConfig, Picture, Renderer,
    blit::Target,
    owned::{ImageView, OwnedTexture},
};

#[derive(Clone, Copy, Debug)]
pub struct PresentationOptions {
    pub anisotropy: u8,
    pub msaa: u32,
    /// Opt in to an independent presentation image for another pixel-changing option.
    pub separate_image: bool,
}

impl Default for PresentationOptions {
    fn default() -> Self {
        Self {
            anisotropy: 1,
            msaa: 1,
            separate_image: false,
        }
    }
}

impl PresentationOptions {
    pub fn active(self) -> bool {
        self.anisotropy != 1 || self.msaa != 1 || self.separate_image
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PresentationStatistics {
    pub image: Option<crate::Statistics>,
    pub samples: u32,
    /// Currently retained EFB attachments and copies, excluding transient fields and texture caches.
    pub image_bytes: u64,
}

pub(crate) enum WindowPicture<B: Backend> {
    Enhanced(OwnedTexture<B>),
    Widened(OwnedTexture<B>),
    Scanout(OwnedTexture<B>),
}

impl<B: Backend> Clone for WindowPicture<B> {
    fn clone(&self) -> Self {
        match self {
            Self::Enhanced(texture) => Self::Enhanced(texture.clone()),
            Self::Widened(texture) => Self::Widened(texture.clone()),
            Self::Scanout(texture) => Self::Scanout(texture.clone()),
        }
    }
}

impl<B: Backend> WindowPicture<B> {
    pub(crate) fn texture(&self) -> &OwnedTexture<B> {
        match self {
            Self::Enhanced(texture) | Self::Widened(texture) | Self::Scanout(texture) => texture,
        }
    }
}

pub(crate) enum GuestTextures<'a, B: Backend> {
    Live {
        copies: &'a crate::blit::Blitter<B>,
        views: &'a FastMap<u64, BoundImage<B>>,
    },
    Captured(&'a [Option<ImageView<B>>; 8]),
}

impl<B: Backend> GuestTextures<'_, B> {
    pub(crate) fn retained(&self, map: usize, image: &Image) -> Option<ImageView<B>> {
        match self {
            Self::Live { copies, views } => views.get(&image.id).map_or_else(
                || copies.retained_texture(image),
                |bound| bound.retained.then(|| bound.view.clone()),
            ),
            Self::Captured(views) => views[map].clone(),
        }
    }

    pub(crate) fn uploaded(&self, id: u64) -> Option<ImageView<B>> {
        match self {
            Self::Live { views, .. } => views.get(&id).map(|bound| bound.view.clone()),
            Self::Captured(_) => None,
        }
    }
}

/// The sample counts the device can render the EFB with, from its capabilities.
pub fn sample_counts<B: Backend>(gfx: &B) -> Vec<u32> {
    let counts = gfx.caps().sample_counts;
    [1, 2, 4, 8]
        .into_iter()
        .filter(|&count: &u32| counts & (1 << count.trailing_zeros()) != 0)
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowImage {
    pub scale: u32,
    pub anisotropy: u8,
    pub msaa: u32,
    pub hud: Option<crate::WidescreenHud>,
}

/// Presentation resources allocated and checked before committing an edit.
pub struct PreparedImage<B: Backend> {
    regular: Option<Box<Renderer<B>>>,
    wide: Option<Box<crate::widescreen::Widescreen<B>>>,
}

pub(crate) fn defines_footprint(clear: Clear, copy: &Copy) -> bool {
    let footprint = copy.filter_footprint();
    let rect = clear.rect;
    clear.format != 3
        && clear.colour_mask
        && clear.alpha_mask
        && clear.depth.is_some()
        && rect.x <= footprint.x
        && rect.x + rect.width >= footprint.x + footprint.width
        && rect.y <= footprint.y
        && rect.y + rect.height >= footprint.y + footprint.height
}

impl<B: Backend> Renderer<B> {
    pub async fn prepare_window_image(
        &mut self,
        config: WindowImage,
    ) -> Result<PreparedImage<B>, String> {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.window(
                crate::record::PREPARE_WINDOW,
                config.scale,
                config.anisotropy,
                config.msaa,
                config.hud,
            );
        }
        let options = PresentationOptions {
            anisotropy: config.anisotropy,
            msaa: config.msaa,
            separate_image: config.scale != self.options.scale,
        };
        let regular = self
            .presentation_image(options, WIDTH * config.scale, config.scale)
            .await?
            .map(Box::new);
        let wide = if let Some(hud) = config.hud {
            let image = self
                .presentation_image(
                    PresentationOptions {
                        separate_image: true,
                        ..options
                    },
                    (WIDTH * config.scale * 4).div_ceil(3),
                    config.scale,
                )
                .await?;
            Some(Box::new(crate::widescreen::Widescreen::new(hud, image)))
        } else {
            None
        };
        Ok(PreparedImage { regular, wide })
    }

    /// Change only window resources. The guest EFB and its copy cache stay live.
    pub fn apply_window_image(&mut self, image: PreparedImage<B>, live: bool) {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.setting("apply_window_image", live.into());
        }
        self.presentation = image.regular;
        self.widescreen = image.wide;
        self.presentation_clears = (live && self.presentation.is_some()).then(Vec::new);
        if live && let Some(wide) = &mut self.widescreen {
            wide.begin_transition();
        }
    }

    /// Configure once, before submitting commands. Use a fresh renderer when changing options.
    /// A single-sample guest EFB remains the only source of peeks, copies to textures and capture.
    pub async fn configure_presentation(
        &mut self,
        options: PresentationOptions,
    ) -> Result<(), String> {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.presentation(crate::record::CONFIGURE_PRESENTATION, options, None);
        }
        self.presentation = self
            .presentation_image(options, WIDTH * self.options.scale, self.options.scale)
            .await?
            .map(Box::new);
        Ok(())
    }

    pub(crate) async fn presentation_image(
        &mut self,
        options: PresentationOptions,
        width: u32,
        scale: u32,
    ) -> Result<Option<Self>, String> {
        if !matches!(options.anisotropy, 1 | 2 | 4 | 8 | 16)
            || !matches!(options.msaa, 1 | 2 | 4 | 8)
        {
            return Err("invalid anisotropy or MSAA level".into());
        }
        #[cfg(not(target_arch = "wasm32"))]
        let replacements = self
            .texture_assets
            .as_ref()
            .is_some_and(|assets| assets.replaces_textures());
        #[cfg(target_arch = "wasm32")]
        let replacements = false;
        if !options.active() && !replacements {
            return Ok(None);
        }
        for count in sample_counts(&self.gfx).into_iter().rev() {
            if count > options.msaa {
                continue;
            }
            if count == 1 && options.anisotropy == 1 && !options.separate_image && !replacements {
                break;
            }
            let gfx = self.gfx.clone();
            for filter in [
                ErrorFilter::Validation,
                ErrorFilter::Internal,
                ErrorFilter::OutOfMemory,
            ] {
                gfx.push_error_scope(filter);
            }
            let image = Self::new_image(
                gfx.clone(),
                crate::Options {
                    efb_readbacks: false,
                    scale,
                },
                ImageConfig {
                    anisotropy: options.anisotropy,
                    samples: count,
                    width,
                    replacements,
                },
            );
            let mut failed = false;
            for _ in 0..3 {
                failed |= crate::pop_error_scope(&gfx).await.is_some();
            }
            if !failed {
                if count < options.msaa {
                    self.report_reduced_msaa(count, &format!("requested {}", options.msaa));
                }
                let image = image.map(|mut image| {
                    image.share_gradient_vertices = self.share_gradient_vertices;
                    image.fast_transform = self.fast_transform;
                    #[cfg(not(target_arch = "wasm32"))]
                    image.join_batch(&self.submission);
                    image
                });
                return image.map(Some);
            }
            if count == 1 {
                return Err("could not allocate the presentation EFB".into());
            }
        }
        self.report_reduced_msaa(1, &format!("requested {}", options.msaa));
        Ok(None)
    }

    pub fn presentation_statistics(&self) -> PresentationStatistics {
        let mut image_bytes = self.attachment_bytes() + self.blit.retained_bytes();
        let mut image_stats = None;
        let mut samples = 1;
        for image in self
            .presentation
            .iter()
            .map(Box::as_ref)
            .chain(self.widescreen.iter().flat_map(|wide| wide.images()))
        {
            image_bytes += image.attachment_bytes() + image.blit.retained_bytes();
            samples = samples.max(image.depth.sample_count());
            image_stats.get_or_insert_with(|| image.statistics());
        }
        PresentationStatistics {
            image: image_stats,
            samples,
            image_bytes,
        }
    }

    pub(crate) fn attachment_bytes(&self) -> u64 {
        let samples = u64::from(self.depth.sample_count());
        8 * samples * u64::from(self.colour.width()) * u64::from(self.colour.height())
    }

    pub(crate) fn report_reduced_msaa(&mut self, samples: u32, reason: &str) {
        let reported = &mut self.reduced_msaa[samples as usize];
        if !*reported && let Some(log) = &mut self.diagnostic {
            log(&format!("graphics: MSAA reduced to {samples} ({reason})"));
            *reported = true;
        }
    }

    pub(crate) fn copy_presentation(&mut self, copy: &Copy) {
        let Some(image) = &mut self.presentation else {
            return;
        };
        let Some(range) = copy.range else { return };
        if copy.control & (1 << 14) == 0 {
            image.blit.forget_address(range.address);
            return;
        }
        if self
            .presentation_clears
            .as_ref()
            .is_some_and(|clears| !clears.iter().any(|clear| defines_footprint(*clear, copy)))
        {
            image.blit.forget_address(range.address);
            return;
        }
        // The copy shader converts each colour sample to the copy's source format and
        // resolves it before vertical filtering and gamma. Depth remains per sample.
        let samples = image.depth.sample_count();
        if samples > 1 && (!image.msaa_valid || copy.state.bp(0x43) & 7 == 3) {
            image.blit.forget_address(range.address);
            self.report_reduced_msaa(1, "picture requires single-sample pixel operations");
            return;
        }
        image.flush();
        image.blit.copy(
            &mut image.submission,
            Target {
                colour: image.colour.id,
                // The single-sample binding is unused on multisampled colour copies.
                depth: if samples > 1 {
                    self.depth.id
                } else {
                    image.depth.id
                },
                scale: image.options.scale,
            },
            copy,
            false,
        );
    }

    pub(crate) fn picture(&mut self, present: Present, field: WindowField) -> Picture<B> {
        let retained = self.blit.field(&mut self.submission, &present, None);
        let joined = if retained.is_none() {
            self.blit.joined_field(&mut self.submission, &present)
        } else {
            None
        };
        if joined.is_some() {
            self.stats.joined_fields += 1;
        } else if retained.is_none() {
            self.stats.unscaled_fields += 1;
        }
        let separate = self.presentation.is_some() || self.widescreen.is_some();
        let complete = separate && self.blit.complete_field(&present, field.copy);
        let live = field
            .copy
            .or_else(|| retained.as_ref().map(|(_, range)| *range));
        let wide = self
            .widescreen
            .as_mut()
            .and_then(|wide| wide.field(&present, live, complete, field.aspect));
        let enhanced = if let Some(wide) = wide {
            Some(WindowPicture::Widened(wide))
        } else if separate && complete && live.is_some() {
            let enhanced = self.presentation.as_mut().and_then(|image| {
                image
                    .blit
                    .field(&mut image.submission, &present, live)
                    .map(|(texture, _)| WindowPicture::Enhanced(texture))
            });
            enhanced.or_else(|| {
                if retained.as_ref().map(|(_, range)| *range) == live {
                    return None;
                }
                self.blit
                    .field(&mut self.submission, &present, live)
                    .map(|(texture, _)| WindowPicture::Scanout(texture))
            })
        } else if joined.is_some() {
            self.presentation.as_mut().and_then(|image| {
                image
                    .blit
                    .joined_field(&mut image.submission, &present)
                    .map(WindowPicture::Enhanced)
            })
        } else if separate
            && retained.is_some()
            && (present.yuyv.is_some() || !present.frame.rgb.is_empty())
        {
            // The existing capture matcher predates the complete-line requirement.
            Some(WindowPicture::Scanout(
                self.blit
                    .picture(
                        Present {
                            frame: present.frame.clone(),
                            range: None,
                            stride: present.stride,
                            yuyv: present.yuyv.clone(),
                            bands: Vec::new(),
                        },
                        None,
                    )
                    .texture,
            ))
        } else {
            None
        };
        let mut picture = self
            .blit
            .picture(present, retained.map(|(texture, _)| texture).or(joined));
        picture.presentation = enhanced;
        if self.options.efb_readbacks {
            self.request_readback();
        }
        picture
    }
}
