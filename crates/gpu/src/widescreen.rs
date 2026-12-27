//! Synthesizes a wide presentation from a copy's source rectangle and the draws that defined it.

mod eligibility;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ops::Range as PixelRange;

use alchemii_gfx::{Backend, CompareFunction};
use alchemii_gx::State;
use alchemii_render::{Clear, Copy, Draw, HEIGHT, Present, Range, Rect, WIDTH, WindowAspect};
use alchemii_transform::HorizontalMapping;

use crate::{
    ImageConfig, Options, Renderer, ReplacementViews,
    blit::{Blitter, Target},
    owned::{ImageView, OwnedTexture},
    presentation::{GuestTextures, PresentationOptions},
};

const EXPANSION: f64 = 4.0 / 3.0;

/// Horizontal mapping of orthographic draws in synthetic 16:9 (04c §2.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WidescreenHud {
    /// Keep the original horizontal scale and center the HUD.
    #[default]
    Center,
    /// Scale the HUD to the expanded source width.
    Stretch,
}

/// Run totals for synthetic widescreen. Each live copy is counted on its first selected field.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WidescreenStatistics {
    /// Live pictures that used synthetic widescreen.
    pub widened: u64,
    /// Live pictures that kept the original geometry, grouped by the first applicable reason.
    pub ineligible: BTreeMap<&'static str, u64>,
    /// VI fields without a matching live copy, including CPU-authored XFBs.
    pub fields_without_live_copy: u64,
}

#[derive(Clone, Copy)]
pub(crate) enum Ineligible {
    MissingBoundary,
    OffscreenConfinement,
    OffscreenCleanup,
    LiveOverlap,
    MainViewCopy,
    MainViewDependency,
    Poke,
    PartialViewport,
    InvalidProjection,
    OutsideEfb,
    Anamorphic,
    AmbiguousAspect,
    RenderArea,
    UnavailableImage,
}

impl Ineligible {
    fn label(self) -> &'static str {
        match self {
            Self::MissingBoundary => "missing defining reset or clear",
            Self::OffscreenConfinement => "offscreen pass outside its region",
            Self::OffscreenCleanup => "incomplete offscreen cleanup",
            Self::LiveOverlap => "overlap with the live display footprint",
            Self::MainViewCopy => "main-view copy",
            Self::MainViewDependency => "main-view texture dependency",
            Self::Poke => "CPU EFB poke",
            Self::PartialViewport => "partial perspective viewport",
            Self::InvalidProjection => "invalid perspective projection",
            Self::OutsideEfb => "source outside EFB",
            Self::Anamorphic => "guest anamorphic",
            Self::AmbiguousAspect => "ambiguous perspective aspect",
            Self::RenderArea => "widened render area unavailable",
            Self::UnavailableImage => "wide copy unavailable",
        }
    }
}

struct ReplayDraw<B: Backend> {
    draw: Draw,
    retained: [Option<ImageView<B>>; 8],
    replacements: Option<ReplacementViews<B>>,
}

enum Event<B: Backend> {
    Draw(Box<ReplayDraw<B>>),
    Clear(Clear),
    TextureCopy,
}

struct Candidate {
    range: Range,
    geometry: Result<bool, Ineligible>,
    single_sample: bool,
    counted: bool,
}

pub(crate) struct Widescreen<B: Backend> {
    hud: WidescreenHud,
    image: Option<Renderer<B>>,
    single_sample: Option<Renderer<B>>,
    replay: ReplayHistory<B>,
    eligibility: eligibility::Eligibility,
    copies: HashMap<u32, Candidate>,
    stats: WidescreenStatistics,
}

impl<B: Backend> Widescreen<B> {
    pub(crate) fn new(hud: WidescreenHud, image: Option<Renderer<B>>) -> Self {
        Self {
            hud,
            image,
            single_sample: None,
            replay: ReplayHistory::new(),
            eligibility: eligibility::Eligibility::default(),
            copies: HashMap::new(),
            stats: WidescreenStatistics::default(),
        }
    }

    pub(crate) fn begin_transition(&mut self) {
        self.replay.discard();
        self.eligibility.begin_transition();
    }

    pub(crate) fn images(&self) -> impl Iterator<Item = &Renderer<B>> {
        self.image.iter().chain(&self.single_sample)
    }

    pub(crate) fn images_mut(&mut self) -> impl Iterator<Item = &mut Renderer<B>> {
        self.image.iter_mut().chain(&mut self.single_sample)
    }

    pub(crate) fn reset(&mut self) {
        self.replay.reset();
        self.eligibility.reset();
        self.copies.clear();
        for image in self.image.iter_mut().chain(&mut self.single_sample) {
            image.push(alchemii_render::Command::Reset);
        }
    }

    pub(crate) fn poke(&mut self) {
        self.eligibility.poke();
        self.replay.discard();
    }

    pub(crate) fn retain_live_producers(&mut self, generations: Vec<u64>) {
        self.eligibility.retain_live_producers(generations);
    }

    pub(crate) fn clear(&mut self, clear: Clear) {
        self.eligibility.clear(clear);
        if self.image.is_some() {
            if defines_pixels(clear) && contains(clear.rect, 0, WIDTH, 0, HEIGHT) {
                self.replay.discard();
            }
            self.replay.push(Event::Clear(clear));
        }
    }

    pub(crate) fn draw(
        &mut self,
        draw: &Draw,
        guest: &GuestTextures<'_, B>,
        replacements: Option<ReplacementViews<B>>,
    ) {
        self.eligibility.draw(draw);
        if self.image.is_some() && !draw.vertices.is_empty() {
            let retained = std::array::from_fn(|map| {
                draw.images[map]
                    .as_ref()
                    .and_then(|image| guest.retained(map, image))
            });
            self.replay.push(Event::Draw(Box::new(ReplayDraw {
                draw: draw.clone(),
                retained,
                replacements,
            })));
        }
    }

    pub(crate) fn field(
        &mut self,
        present: &Present,
        retained: Option<Range>,
        complete: bool,
        aspect: WindowAspect,
    ) -> Option<OwnedTexture<B>> {
        let Some(range) = retained.filter(|_| complete) else {
            self.stats.fields_without_live_copy += 1;
            return None;
        };
        let Some(copy) = self
            .copies
            .get_mut(&range.address)
            .filter(|copy| copy.range == range)
        else {
            self.stats.fields_without_live_copy += 1;
            return None;
        };
        let result = if aspect == WindowAspect::Anamorphic {
            Err(Ineligible::Anamorphic)
        } else {
            copy.geometry.and_then(|perspective| match aspect {
                WindowAspect::Unknown if perspective => Err(Ineligible::AmbiguousAspect),
                _ => {
                    let image = if copy.single_sample {
                        &mut self.single_sample
                    } else {
                        &mut self.image
                    };
                    let image = image.as_mut().ok_or(Ineligible::RenderArea)?;
                    image
                        .blit
                        .field(&mut image.submission, present, Some(range))
                        .map(|(texture, _)| texture)
                        .ok_or(Ineligible::UnavailableImage)
                }
            })
        };
        if !copy.counted {
            copy.counted = true;
            match &result {
                Ok(_) => self.stats.widened += 1,
                Err(reason) => *self.stats.ineligible.entry(reason.label()).or_default() += 1,
            }
        }
        result.ok()
    }
}

// Copy rectangles can change. Preserve older snapshots until they exceed the
// replay budget, so a smaller clear does not become a boundary for a larger copy.
const MAX_REPLAY_BYTES: usize = 128 * 1024 * 1024;

struct ReplayHistory<B: Backend> {
    events: VecDeque<Event<B>>,
    bytes: usize,
    from_reset: bool,
}

impl<B: Backend> Event<B> {
    fn replay_cost(&self) -> usize {
        size_of::<Self>()
            + match self {
                Self::Draw(draw) => {
                    // Include an allowance for the shared XF/BP register snapshots.
                    4096 + size_of::<ReplayDraw<B>>() + size_of_val(draw.draw.vertices.as_slice())
                }
                _ => 0,
            }
    }
}

impl<B: Backend> ReplayHistory<B> {
    fn new() -> Self {
        Self {
            events: VecDeque::new(),
            bytes: 0,
            from_reset: true,
        }
    }

    fn discard(&mut self) {
        self.events.clear();
        self.bytes = 0;
        self.from_reset = false;
    }

    fn reset(&mut self) {
        self.discard();
        self.from_reset = true;
    }

    fn push(&mut self, event: Event<B>) {
        let cost = event.replay_cost();
        while self.bytes + cost > MAX_REPLAY_BYTES {
            self.from_reset = false;
            let Some(event) = self.events.pop_front() else {
                return;
            };
            self.bytes -= event.replay_cost();
        }
        self.bytes += cost;
        self.events.push_back(event);
    }

    fn interval(&mut self, copy: &Copy) -> Result<(&[Event<B>], bool), Ineligible> {
        let events = self.events.make_contiguous();
        if let Some(start) = events.iter().rposition(|event| {
            matches!(event, Event::Clear(clear) if eligibility::defines_footprint(*clear, copy))
        }) {
            Ok((&events[start..], false))
        } else if self.from_reset {
            Ok((events, true))
        } else {
            Err(Ineligible::MissingBoundary)
        }
    }
}

fn defines_pixels(clear: Clear) -> bool {
    clear.format != 3 && clear.colour_mask && clear.alpha_mask && clear.depth.is_some()
}

fn contains(clear: Rect, left: u32, right: u32, top: u32, bottom: u32) -> bool {
    clear.x <= left
        && clear.x + clear.width >= right
        && clear.y <= top
        && clear.y + clear.height >= bottom
}

fn orthographic(state: &State) -> bool {
    state.xf(0x1026) & 1 != 0
}

fn pixel_edge(x: f64, scale: u32) -> u32 {
    // Choose the first host pixel whose center lies on or to the right of the edge.
    (x * f64::from(scale) - 0.5).ceil() as u32
}

#[derive(Clone, Copy)]
pub(crate) struct Mapping {
    source: Rect,
    hud: WidescreenHud,
}

impl Mapping {
    fn shift(self) -> f64 {
        (f64::from(self.source.x) + f64::from(self.source.width) * 0.5) / 3.0
    }

    fn source_x(self, scale: u32) -> PixelRange<u32> {
        pixel_edge(f64::from(self.source.x) * EXPANSION, scale)
            ..pixel_edge(
                f64::from(self.source.x + self.source.width) * EXPANSION,
                scale,
            )
    }

    fn stretch_hud(self) -> bool {
        self.hud == WidescreenHud::Stretch
    }

    pub(crate) fn viewport(self, state: &State) -> HorizontalMapping {
        let ortho = orthographic(state);
        let stretch = !ortho || self.stretch_hud();
        HorizontalMapping {
            clip_scale: if ortho { 1.0 } else { 0.75 },
            viewport_scale: if stretch { EXPANSION as f32 } else { 1.0 },
            viewport_shift: if stretch { 0.0 } else { self.shift() as f32 },
        }
    }

    pub(crate) fn scissor(self, rect: Rect, state: &State, scale: u32) -> [u32; 4] {
        let offset = ((state.bp(0x59) & 1023) * 2) as i32;
        let edge = |register| ((state.bp(register) >> 12) & 4095) as i32 - offset;
        let left = edge(0x20);
        let right = edge(0x21) + 1;
        let stretch = if orthographic(state) {
            self.stretch_hud()
        } else {
            left <= self.source.x as i32 && right >= (self.source.x + self.source.width) as i32
        };
        let map = |x| {
            let x = f64::from(x);
            pixel_edge(
                if stretch {
                    x * EXPANSION
                } else {
                    x + self.shift()
                },
                scale,
            )
        };
        let source = self.source_x(scale);
        let x = map(left).max(source.start);
        let width = map(right).min(source.end).saturating_sub(x);
        [x, rect.y * scale, width, rect.height * scale]
    }

    fn clear_pixels(rect: Rect, scale: u32) -> [u32; 4] {
        let x = pixel_edge(f64::from(rect.x) * EXPANSION, scale);
        let right = pixel_edge(
            f64::from((rect.x + rect.width).min(WIDTH)) * EXPANSION,
            scale,
        );
        [
            x,
            rect.y * scale,
            right.saturating_sub(x),
            rect.height.min(HEIGHT.saturating_sub(rect.y)) * scale,
        ]
    }
}

impl<B: Backend> Renderer<B> {
    /// Configure auto widening before submitting commands. The wide image is used only
    /// for window presentation and can fall back independently of the ordinary EFB.
    pub async fn configure_widescreen(
        &mut self,
        hud: WidescreenHud,
        options: PresentationOptions,
    ) -> Result<(), String> {
        #[cfg(feature = "record-ops")]
        let log = {
            let mut log = self.record.lock().expect("op log").take();
            if let Some(log) = log.as_deref_mut() {
                log.presentation(crate::record::CONFIGURE_WIDESCREEN, options, Some(hud));
            }
            log
        };
        let configured = self.configure_presentation(options).await;
        #[cfg(feature = "record-ops")]
        {
            *self.record.lock().expect("op log") = log;
        }
        configured?;
        let width = (WIDTH * self.options.scale * 4).div_ceil(3);
        let image = self
            .presentation_image(
                PresentationOptions {
                    separate_image: true,
                    ..options
                },
                width,
                self.options.scale,
            )
            .await;
        let image = match image {
            Ok(image) => image,
            Err(error) => {
                if let Some(log) = &mut self.diagnostic {
                    log(&format!(
                        "graphics: synthetic widescreen disabled ({error})"
                    ));
                }
                None
            }
        };
        self.widescreen = Some(Box::new(Widescreen::new(hud, image)));
        Ok(())
    }

    /// Returns run totals when synthetic widescreen is enabled.
    pub fn widescreen_statistics(&self) -> Option<&WidescreenStatistics> {
        self.widescreen.as_ref().map(|wide| &wide.stats)
    }

    pub(crate) fn copy_widescreen(&mut self, copy: &Copy) {
        let Some(wide) = &mut self.widescreen else {
            return;
        };
        if copy.control & (1 << 14) == 0 {
            wide.eligibility.texture_copy(copy);
            if wide.image.is_some() {
                wide.replay.push(Event::TextureCopy);
            }
            return;
        }
        let eligible = wide.eligibility.display(copy);
        let Some(range) = copy.range else { return };
        let mut candidate = Candidate {
            range,
            geometry: Err(Ineligible::RenderArea),
            single_sample: false,
            counted: false,
        };
        candidate.geometry = eligible.and_then(|eligible| {
            let image = wide.image.as_mut().ok_or(Ineligible::RenderArea)?;
            let (events, from_reset) = wide.replay.interval(copy)?;
            let mapping = Mapping {
                source: copy.rect,
                hud: wide.hud,
            };
            let scale = image.options.scale;
            image.replay_wide(events, from_reset, mapping, eligible.offscreen_passes);
            image.flush();
            let samples = image.depth.sample_count();
            let selected = if samples > 1 && (!image.msaa_valid || copy.state.bp(0x43) & 7 == 3) {
                if wide.single_sample.is_none() {
                    wide.single_sample = Self::new_image(
                        image.gfx.clone(),
                        Options {
                            scale,
                            efb_readbacks: false,
                        },
                        ImageConfig {
                            anisotropy: image.anisotropy,
                            samples: 1,
                            width: image.colour.width(),
                            replacements: image.replacements.is_some(),
                        },
                    )
                    .ok();
                    if let Some(single) = &mut wide.single_sample {
                        single.share_gradient_vertices = image.share_gradient_vertices;
                        single.fast_transform = image.fast_transform;
                        #[cfg(not(target_arch = "wasm32"))]
                        single.join_batch(&image.submission);
                    }
                }
                let mut single = wide.single_sample.as_mut();
                if let Some(image) = single.as_deref_mut() {
                    image.replay_wide(events, from_reset, mapping, eligible.offscreen_passes);
                    image.flush();
                    candidate.single_sample = true;
                }
                single
            } else {
                Some(image)
            };
            let selected = selected.ok_or(Ineligible::RenderArea)?;
            let colour = selected.colour.id;
            let samples = selected.depth.sample_count();
            let depth = if samples > 1 {
                self.depth.id
            } else {
                selected.depth.id
            };
            selected.blit.copy_mapped(
                &mut selected.submission,
                Target {
                    colour,
                    depth,
                    scale,
                },
                copy,
                Some(mapping.source_x(scale)),
                false,
            );
            Ok(eligible.perspective)
        });
        let reduced = candidate.single_sample;
        wide.copies.insert(range.address, candidate);
        if reduced {
            self.report_reduced_msaa(1, "wide picture requires single-sample pixel operations");
        }
    }

    fn replay_wide(
        &mut self,
        events: &[Event<B>],
        from_reset: bool,
        mapping: Mapping,
        mut offscreen_passes: usize,
    ) {
        self.msaa_valid = true;
        if from_reset {
            Blitter::clear_attachments(&mut self.submission, self.colour.id, self.depth.id);
        }
        for event in events {
            match event {
                Event::Draw(draw) if offscreen_passes == 0 => self.draw_image(
                    &draw.draw,
                    Some(&GuestTextures::Captured(&draw.retained)),
                    draw.replacements.as_ref(),
                    Some(mapping),
                ),
                Event::Draw(_) => {}
                Event::TextureCopy => offscreen_passes = offscreen_passes.saturating_sub(1),
                Event::Clear(clear) => {
                    let fill = self.blit.fill(
                        self.depth.sample_count(),
                        *clear,
                        CompareFunction::Always,
                        Mapping::clear_pixels(clear.rect, self.options.scale),
                    );
                    self.queue_fill(fill);
                }
            }
        }
    }
}
