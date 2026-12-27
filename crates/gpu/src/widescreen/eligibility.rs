use std::collections::{HashMap, HashSet};

use alchemii_render::{Clear, Copy, Draw, HEIGHT, Rect, WIDTH};

use super::{Ineligible, contains, defines_pixels, orthographic};

const RGB: u8 = 1;
const ALPHA: u8 = 2;
const DEPTH: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Bounds {
    x: i32,
    y: i32,
    right: i32,
    bottom: i32,
}

impl From<Rect> for Bounds {
    fn from(rect: Rect) -> Self {
        Self {
            x: rect.x as i32,
            y: rect.y as i32,
            right: rect.x.saturating_add(rect.width) as i32,
            bottom: rect.y.saturating_add(rect.height) as i32,
        }
    }
}

impl Bounds {
    fn contains(self, other: Self) -> bool {
        self.x <= other.x
            && self.y <= other.y
            && self.right >= other.right
            && self.bottom >= other.bottom
    }

    fn intersects(self, other: Self) -> bool {
        self.x.max(other.x) < self.right.min(other.right)
            && self.y.max(other.y) < self.bottom.min(other.bottom)
    }

    fn empty(self) -> bool {
        self.x >= self.right || self.y >= self.bottom
    }
}

pub(super) use crate::presentation::defines_footprint;

fn clear_writes(clear: Clear) -> u8 {
    if clear.format == 3 {
        return DEPTH * u8::from(clear.colour_mask || clear.depth.is_some());
    }
    (RGB * u8::from(clear.colour_mask))
        | (ALPHA * u8::from(clear.alpha_mask))
        | (DEPTH * u8::from(clear.depth.is_some()))
}

#[derive(Debug, PartialEq)]
struct DrawState {
    perspective: Option<([f64; 2], bool)>,
    scissor: Bounds,
    writes: u8,
    dependencies: Vec<u64>,
}

impl DrawState {
    fn read(draw: &Draw) -> Self {
        let state = &draw.state;
        let bp = |address| state.bp(address);
        let xf = |address| f64::from(f32::from_bits(state.xf(address)));
        let offset_x = ((bp(0x59) & 1023) * 2) as i32;
        let offset_y = (((bp(0x59) >> 10) & 1023) * 2) as i32;
        let x = xf(0x101d) - f64::from(offset_x);
        let half_width = xf(0x101a).abs();
        let perspective = (!orthographic(state)).then(|| {
            let valid = (0x1020..0x1026).all(|address| xf(address).is_finite())
                && xf(0x1020) != 0.0
                && xf(0x1022) != 0.0;
            ([x - half_width, x + half_width], valid)
        });
        let scissor = Bounds {
            x: (bp(0x20) >> 12 & 4095) as i32 - offset_x,
            y: (bp(0x20) & 4095) as i32 - offset_y,
            right: (bp(0x21) >> 12 & 4095) as i32 - offset_x + 1,
            bottom: (bp(0x21) & 4095) as i32 - offset_y + 1,
        };
        let format = bp(0x43) & 7;
        let colour = bp(0x41);
        let keep = colour & 3 == 2 && colour >> 12 & 15 == 5;
        let rgb = colour & 8 != 0 && !keep;
        let alpha = colour & 16 != 0 && (!keep || (format == 1 && bp(0x42) & 0x100 != 0));
        let z = bp(0x40) & 0x11 == 0x11;
        let writes = if format == 3 {
            DEPTH * u8::from(z || colour & 8 != 0)
        } else {
            (RGB * u8::from(rgb)) | (ALPHA * u8::from(alpha)) | (DEPTH * u8::from(z))
        };
        Self {
            perspective,
            scissor,
            writes,
            dependencies: draw.copy_dependencies.clone(),
        }
    }

    fn full_width(&self, source: Bounds) -> bool {
        self.perspective.is_some_and(|([left, right], _)| {
            (left - f64::from(source.x)).abs() <= 0.5
                && (right - f64::from(source.right)).abs() <= 0.5
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Origin {
    Unknown,
    Independent,
    MainView,
}

struct Producer {
    region: Bounds,
    origin: Origin,
    inputs: Vec<u64>,
}

struct TextureCopy {
    id: Option<u64>,
    source: Bounds,
    region: Bounds,
}

enum Event {
    Draw(DrawState),
    Texture(TextureCopy),
    Clear(Clear),
    Poke,
}

#[derive(Default)]
pub(super) struct Eligibility {
    history: Vec<Event>,
    producers: HashMap<u64, Producer>,
}

pub(super) struct Qualified {
    pub perspective: bool,
    pub offscreen_passes: usize,
}

impl Eligibility {
    pub(super) fn begin_transition(&mut self) {
        self.history.clear();
    }

    pub(super) fn reset(&mut self) {
        self.history.clear();
        self.producers.clear();
    }

    pub(super) fn retain_live_producers(&mut self, mut pending: Vec<u64>) {
        // In-flight draws and descendants of surviving copies still need their
        // original producers, even after the source bytes have been replaced.
        for event in &self.history {
            if let Event::Draw(draw) = event {
                pending.extend_from_slice(&draw.dependencies);
            }
        }
        let mut live = HashSet::new();
        while let Some(id) = pending.pop() {
            if let Some(producer) = self.producers.get(&id)
                && live.insert(id)
            {
                pending.extend_from_slice(&producer.inputs);
            }
        }
        self.producers.retain(|id, _| live.contains(id));
    }

    pub(super) fn draw(&mut self, draw: &Draw) {
        if draw.vertices.is_empty() {
            return;
        }
        let draw = DrawState::read(draw);
        if !matches!(self.history.last(), Some(Event::Draw(last)) if *last == draw) {
            self.history.push(Event::Draw(draw));
        }
    }

    pub(super) fn clear(&mut self, clear: Clear) {
        if defines_pixels(clear) && contains(clear.rect, 0, WIDTH, 0, HEIGHT) {
            self.history.clear();
        }
        self.history.push(Event::Clear(clear));
    }

    pub(super) fn poke(&mut self) {
        self.history.push(Event::Poke);
    }

    pub(super) fn texture_copy(&mut self, copy: &Copy) {
        let region = copy.filter_footprint().into();
        let id = copy.range.map(|range| range.generation);
        if let Some(id) = id {
            // For a copy before a picture's defining clear, keep the possible
            // inputs to the copied pixels since this region was last defined.
            let mut inputs = Vec::new();
            for event in self.history.iter().rev() {
                match event {
                    Event::Clear(clear)
                        if defines_pixels(*clear) && Bounds::from(clear.rect).contains(region) =>
                    {
                        break;
                    }
                    Event::Draw(draw) if draw.writes != 0 && draw.scissor.intersects(region) => {
                        inputs.extend_from_slice(&draw.dependencies);
                    }
                    _ => {}
                }
            }
            inputs.sort_unstable();
            inputs.dedup();
            self.producers.insert(
                id,
                Producer {
                    region,
                    origin: Origin::Unknown,
                    inputs,
                },
            );
        }
        self.history.push(Event::Texture(TextureCopy {
            id,
            source: copy.rect.into(),
            region,
        }));
    }

    pub(super) fn display(&mut self, copy: &Copy) -> Result<Qualified, Ineligible> {
        let source = Bounds::from(copy.rect);
        let display: Bounds = copy.filter_footprint().into();
        let efb = Bounds {
            x: 0,
            y: 0,
            right: WIDTH as i32,
            bottom: HEIGHT as i32,
        };
        if source.empty() || !efb.contains(source) {
            return Err(Ineligible::OutsideEfb);
        }
        let start = self.history.iter().rposition(
            |event| matches!(event, Event::Clear(clear) if defines_footprint(*clear, copy)),
        );
        let events = &self.history[start.map_or(0, |index| index + 1)..];
        let first_perspective = events
            .iter()
            .position(|event| matches!(event, Event::Draw(draw) if draw.perspective.is_some()));
        let last_draw = events
            .iter()
            .rposition(|event| matches!(event, Event::Draw(_)));
        let mut fallback = None;
        let mut pass_start = 0;
        let mut offscreen_passes = 0;
        let mut leftovers = Leftovers::default();
        let mut live_orthographic = Vec::new();
        for (index, event) in events.iter().enumerate() {
            let reason = match event {
                Event::Draw(draw) if draw.perspective.is_some() => {
                    if !draw.full_width(source) {
                        Some(Ineligible::PartialViewport)
                    } else if draw.perspective.is_some_and(|(_, valid)| !valid) {
                        Some(Ineligible::InvalidProjection)
                    } else {
                        None
                    }
                }
                Event::Draw(draw) if first_perspective.is_some_and(|first| index > first) => {
                    live_orthographic.push(draw.scissor);
                    None
                }
                Event::Poke => Some(Ineligible::Poke),
                Event::Texture(texture) if texture.source.contains(source) => {
                    mark_main_view(&mut self.producers, texture.id);
                    if first_perspective.is_none_or(|first| index < first) {
                        pass_start = index + 1;
                    }
                    Some(Ineligible::MainViewCopy)
                }
                Event::Texture(texture) if first_perspective.is_none_or(|first| index < first) => {
                    let draws = &events[pass_start..index];
                    pass_start = index + 1;
                    leftovers.follow(draws, display, &mut self.producers);
                    let reason = independent_failure(texture, draws, efb, source, display);
                    if reason.is_none()
                        && first_perspective.is_some_and(|first| {
                            matches!(&events[first], Event::Draw(draw) if draw.full_width(source))
                        })
                    {
                        offscreen_passes += 1;
                        leftovers.pass(texture.id, &mut self.producers);
                        None
                    } else {
                        reason.or(Some(Ineligible::MainViewCopy))
                    }
                }
                Event::Texture(texture) => {
                    mark_main_view(&mut self.producers, texture.id);
                    if texture.region.intersects(display)
                        && live_orthographic
                            .iter()
                            .any(|scissor| scissor.intersects(texture.source))
                    {
                        Some(Ineligible::LiveOverlap)
                    } else if last_draw.is_some_and(|last| index < last) {
                        Some(Ineligible::MainViewCopy)
                    } else {
                        None
                    }
                }
                _ => None,
            };
            fallback = fallback.or(reason);
        }
        // What comes before the first draw on the picture can still clean up after the passes.
        let rest = &events[pass_start..];
        let drawn = rest
            .iter()
            .position(|event| matches!(event, Event::Draw(_)));
        let rest = &rest[..drawn.unwrap_or(rest.len())];
        leftovers.follow(rest, display, &mut self.producers);
        if !leftovers.changes.is_empty() {
            fallback = fallback.or(Some(Ineligible::OffscreenCleanup));
        }
        if let Some(reason) = fallback {
            return Err(reason);
        }

        let mut known = HashMap::new();
        for event in &events[pass_start..] {
            if let Event::Draw(draw) = event
                && draw
                    .dependencies
                    .iter()
                    .any(|&id| !independent(&self.producers, id, display, &mut known))
            {
                return Err(Ineligible::MainViewDependency);
            }
        }
        Ok(Qualified {
            perspective: first_perspective.is_some(),
            offscreen_passes,
        })
    }
}

/// What the offscreen passes of a picture have changed in the display footprint and no clear has
/// replaced yet. The presentation image has the clears but not the passes, so the two agree again
/// once nothing is left.
#[derive(Default)]
struct Leftovers {
    /// Where, and which components, as [`clear_writes`] gives them.
    changes: Vec<(Bounds, u8)>,
    /// What every draw in the passes so far depends on. A pass can copy pixels that an earlier
    /// one left.
    inputs: Vec<u64>,
    /// The passes whose results are independent once nothing is left.
    waiting: Vec<(u64, Vec<u64>)>,
}

impl Leftovers {
    fn follow(
        &mut self,
        events: &[Event],
        display: Bounds,
        producers: &mut HashMap<u64, Producer>,
    ) {
        for event in events {
            match event {
                Event::Draw(draw) => {
                    self.inputs.extend_from_slice(&draw.dependencies);
                    let change = (draw.scissor, draw.writes);
                    if draw.writes != 0
                        && draw.scissor.intersects(display)
                        && !self.changes.contains(&change)
                    {
                        self.changes.push(change);
                    }
                }
                Event::Clear(clear) => {
                    let rect = Bounds::from(clear.rect);
                    self.changes.retain_mut(|(changed, writes)| {
                        if rect.contains(*changed) {
                            *writes &= !clear_writes(*clear);
                        }
                        *writes != 0
                    });
                    self.settle(producers);
                }
                _ => {}
            }
        }
    }

    /// A qualifying pass ended with the copy `id`.
    fn pass(&mut self, id: Option<u64>, producers: &mut HashMap<u64, Producer>) {
        if let Some(id) = id {
            self.inputs.sort_unstable();
            self.inputs.dedup();
            self.waiting.push((id, self.inputs.clone()));
        }
        self.settle(producers);
    }

    fn settle(&mut self, producers: &mut HashMap<u64, Producer>) {
        if !self.changes.is_empty() {
            return;
        }
        for (id, inputs) in self.waiting.drain(..) {
            if let Some(producer) = producers.get_mut(&id)
                && producer.origin != Origin::MainView
            {
                producer.origin = Origin::Independent;
                producer.inputs.extend(inputs);
                producer.inputs.sort_unstable();
                producer.inputs.dedup();
            }
        }
    }
}

fn mark_main_view(producers: &mut HashMap<u64, Producer>, id: Option<u64>) {
    if let Some(producer) = id.and_then(|id| producers.get_mut(&id)) {
        producer.origin = Origin::MainView;
    }
}

fn independent(
    producers: &HashMap<u64, Producer>,
    id: u64,
    display: Bounds,
    known: &mut HashMap<u64, bool>,
) -> bool {
    if let Some(&independent) = known.get(&id) {
        return independent;
    }
    let independent = producers.get(&id).is_some_and(|producer| {
        (producer.origin == Origin::Independent
            || (producer.origin == Origin::Unknown && !producer.region.intersects(display)))
            && producer
                .inputs
                .iter()
                .all(|&input| input < id && independent(producers, input, display, known))
    });
    known.insert(id, independent);
    independent
}

fn independent_failure(
    texture: &TextureCopy,
    draws: &[Event],
    efb: Bounds,
    source: Bounds,
    display: Bounds,
) -> Option<Ineligible> {
    let confined = efb.contains(texture.source)
        && efb.contains(texture.region)
        && texture.region.right - texture.region.x < source.right - source.x
        && texture.region.bottom - texture.region.y < source.bottom - source.y
        && draws.iter().all(|event| match event {
            // Replay omits the pass, and nothing outside the display footprint is shown.
            Event::Draw(draw) => {
                draw.scissor.empty()
                    || !draw.scissor.intersects(display)
                    || texture.source.contains(draw.scissor)
            }
            _ => true,
        });
    (!confined).then_some(Ineligible::OffscreenConfinement)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alchemii_render::Range;

    #[test]
    fn copy_producers_stay_flat_across_repeated_fields() {
        let mut eligibility = Eligibility::default();
        let clear = Clear {
            rect: Rect {
                x: 0,
                y: 0,
                width: WIDTH,
                height: HEIGHT,
            },
            colour: [0; 4],
            colour_mask: true,
            alpha_mask: true,
            depth: Some(0),
            format: 0,
        };
        let mut copy = Copy {
            pending_ram: false,
            state: alchemii_gx::Decoder::new().state().clone(),
            control: 0,
            rect: Rect {
                x: 0,
                y: 0,
                width: 8,
                height: 8,
            },
            destination: 32,
            stride: 32,
            range: None,
        };
        for generation in 1..=216_000 {
            eligibility.clear(clear);
            copy.range = Some(Range {
                address: 32,
                bytes: 32,
                generation,
            });
            eligibility.texture_copy(&copy);
            eligibility.retain_live_producers(vec![generation]);
            assert_eq!(eligibility.producers.len(), 1);
            assert!(eligibility.producers.capacity() <= 8);
        }
        eligibility.retain_live_producers(Vec::new());
        assert!(eligibility.producers.is_empty());
    }

    #[test]
    fn overwritten_sources_survive_while_draws_or_descendants_need_them() {
        let mut eligibility = Eligibility::default();
        let region = Bounds {
            x: 0,
            y: 0,
            right: 8,
            bottom: 8,
        };
        eligibility.producers.insert(
            1,
            Producer {
                region,
                origin: Origin::MainView,
                inputs: vec![],
            },
        );
        eligibility.producers.insert(
            2,
            Producer {
                region,
                origin: Origin::Independent,
                inputs: vec![1],
            },
        );
        eligibility.history.push(Event::Draw(DrawState {
            perspective: None,
            scissor: region,
            writes: RGB,
            dependencies: vec![2],
        }));
        eligibility.retain_live_producers(vec![]);
        assert_eq!(eligibility.producers.len(), 2);
        eligibility.history.clear();
        eligibility.retain_live_producers(vec![2]);
        assert!(!independent(
            &eligibility.producers,
            2,
            region,
            &mut HashMap::new()
        ));
        assert_eq!(eligibility.producers.len(), 2);
        eligibility.retain_live_producers(vec![]);
        assert!(eligibility.producers.is_empty());
    }
}
