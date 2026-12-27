//! Infers the host display aspect from the GX draws that produced the selected XFB.

use std::collections::BTreeMap;

use alchemii_gx::State;
use alchemii_render::{Clear, Copy, Range, Rect, WindowAspect, WindowField};

use super::{copy::CopyRows, output::Generations};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Aspect {
    Standard,
    Wide,
}

impl Aspect {
    fn preferred(wide: bool) -> Self {
        if wide { Self::Wide } else { Self::Standard }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Projection {
    left: f64,
    right: f64,
    implied: Option<f64>,
}

impl Projection {
    fn read(state: &State) -> Option<Self> {
        if state.xf(0x1026) & 1 != 0 {
            return None;
        }
        let xf = |index| f64::from(f32::from_bits(state.xf(index)));
        let half_width = xf(0x101a).abs();
        // The XF origin already includes the viewport bias. Use the same offset
        // subtraction as the rasterizer to find the viewport in EFB coordinates.
        let x = xf(0x101d) - 2.0 * f64::from(state.bp(0x59) & 1023);
        let height = 2.0 * xf(0x101b).abs();
        let (p0, p2) = (xf(0x1020), xf(0x1022));
        let implied = (half_width.is_finite()
            && half_width > 0.0
            && height.is_finite()
            && height > 0.0
            && p0.is_finite()
            && p2.is_finite()
            && p0 > 0.0
            && p2 > 0.0
            && xf(0x1021) == 0.0
            && xf(0x1023) == 0.0)
            .then(|| p2 / p0 * height / (2.0 * half_width));
        Some(Self {
            left: x - half_width,
            right: x + half_width,
            implied,
        })
    }

    fn covers_width(self, rect: Rect) -> bool {
        (self.left - f64::from(rect.x)).abs() <= 0.5
            && (self.right - f64::from(rect.x + rect.width)).abs() <= 0.5
    }

    fn aspect(self, rect: Rect) -> Option<Aspect> {
        let ratio = self.implied? * f64::from(rect.width) / f64::from(rect.height);
        [(4.0 / 3.0, Aspect::Standard), (16.0 / 9.0, Aspect::Wide)]
            .into_iter()
            .find_map(|(target, aspect)| ((ratio / target - 1.0).abs() <= 0.1).then_some(aspect))
    }
}

enum Evidence {
    Perspective(Projection),
    Clear(Rect),
}

struct DisplayCopy {
    range: Range,
    stride: u32,
    width: usize,
    last_row: usize,
    aspect: Option<Aspect>,
    preference: Option<Aspect>,
}

impl DisplayCopy {
    fn matches(
        &self,
        ram: &Generations,
        address: u32,
        width: usize,
        height: usize,
        stride: u32,
    ) -> bool {
        let Some(offset) = address.checked_sub(self.range.address) else {
            return false;
        };
        if width != self.width
            || height == 0
            || (self.stride as usize) < width * 2
            || stride == 0
            || !offset.is_multiple_of(self.stride)
            || !stride.is_multiple_of(self.stride)
        {
            return false;
        }
        let first = (offset / self.stride) as usize;
        let step = (stride / self.stride) as usize;
        first + (height - 1) * step <= self.last_row
            && (0..height).all(|line| {
                ram.generation(address + line as u32 * stride, width * 2) == self.range.generation
            })
    }
}

#[derive(Default)]
pub(crate) struct Detection {
    evidence: Vec<Evidence>,
    copies: BTreeMap<u32, DisplayCopy>,
    latest: Option<Aspect>,
    // Outer None means there has been no display copy.
    preference_at_copy: Option<Option<Aspect>>,
    /// Only a console set to 16:9 gives a wide picture (spec 04c section 2.1, `off`).
    pub console_only: bool,
    /// The console's preference at the last field.
    preference: Option<bool>,
}

impl Detection {
    pub fn reset(&mut self) {
        *self = Self {
            console_only: self.console_only,
            ..Default::default()
        };
    }

    pub fn draw(&mut self, state: &State) {
        if let Some(projection) = Projection::read(state)
            && !matches!(self.evidence.last(), Some(Evidence::Perspective(last)) if *last == projection)
        {
            self.evidence.push(Evidence::Perspective(projection));
        }
    }

    pub fn copy(
        &mut self,
        copy: &Copy,
        rows: Option<&CopyRows>,
        clear: Option<&Clear>,
        sysconf: impl FnOnce() -> Option<bool>,
    ) {
        if copy.control & (1 << 14) != 0 {
            let decision = self.infer(copy);
            let preference = self
                .latest
                .is_none()
                .then(sysconf)
                .flatten()
                .map(Aspect::preferred);
            self.preference_at_copy = Some(preference);
            self.evidence.clear();
            if let (Some(range), Some(rows)) = (copy.range, rows) {
                let step = if copy.control & (1 << 9) != 0 { 2 } else { 1 };
                self.copies.insert(
                    range.address,
                    DisplayCopy {
                        range,
                        stride: copy.stride,
                        width: copy.rect.width.div_ceil(step) as usize,
                        last_row: rows.last,
                        aspect: decision,
                        preference,
                    },
                );
            }
        }
        if let Some(clear) = clear
            && clear.format != 3
            && clear.colour_mask
            && clear.alpha_mask
            && clear.depth.is_some()
        {
            self.evidence.push(Evidence::Clear(clear.rect));
        }
    }

    fn infer(&self, copy: &Copy) -> Option<Aspect> {
        let mut aspect = None;
        for evidence in self.evidence.iter().rev() {
            match evidence {
                Evidence::Clear(clear) if covers_source(*clear, copy) => break,
                Evidence::Perspective(projection) if projection.covers_width(copy.rect) => {
                    let found = projection.aspect(copy.rect)?;
                    if aspect.is_some_and(|previous| previous != found) {
                        return None;
                    }
                    aspect = Some(found);
                }
                _ => {}
            }
        }
        aspect
    }

    pub fn present(
        &mut self,
        ram: &Generations,
        field: Option<(u32, usize, usize, u32)>,
        sysconf: impl FnOnce() -> Option<bool>,
    ) -> WindowField {
        let matched = field.and_then(|(address, width, height, stride)| {
            self.copies
                .range(..=address)
                .rev()
                .map(|(_, copy)| copy)
                .find(|copy| copy.matches(ram, address, width, height, stride))
        });
        let determined = matched.and_then(|copy| copy.aspect);
        let preference = sysconf();
        if std::mem::replace(&mut self.preference, preference) != preference {
            self.latest = None;
        }
        if let Some(aspect) = determined {
            self.latest = Some(aspect);
        }
        let wide = if let Some(aspect) = self.latest {
            aspect == Aspect::Wide
        } else {
            match matched
                .map(|copy| copy.preference)
                .or(self.preference_at_copy)
            {
                Some(preference) => preference == Some(Aspect::Wide),
                None => preference == Some(true),
            }
        };
        let wide = wide && !(self.console_only && preference != Some(true));
        WindowField {
            aspect: if wide {
                WindowAspect::Anamorphic
            } else if determined == Some(Aspect::Standard) {
                WindowAspect::Standard
            } else {
                WindowAspect::Unknown
            },
            copy: matched.map(|copy| copy.range),
        }
    }
}

fn covers_source(clear: Rect, copy: &Copy) -> bool {
    let source = copy.filter_footprint();
    clear.x <= source.x
        && clear.x + clear.width >= source.x + source.width
        && clear.y <= source.y
        && clear.y + clear.height >= source.y + source.height
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: Rect = Rect {
        x: 0,
        y: 0,
        width: 640,
        height: 480,
    };

    fn projection(ratio: f32, width: f32, height: f32, off_axis: f32) -> State {
        struct Discard;
        impl alchemii_gx::Sink for Discard {
            fn draw(&mut self, _: &State, _: alchemii_gx::Primitive, _: &[alchemii_gx::Vertex]) {}
            fn bp_write(&mut self, _: &State, _: u8, _: u32) {}
            fn display_list(&mut self, _: u32, _: u32) {}
            fn problem(&mut self, problem: alchemii_gx::Problem) {
                panic!("invalid projection fixture: {problem:?}");
            }
        }
        impl alchemii_gx::Memory for Discard {
            fn read(&self, _: u32, _: &mut [u8]) -> bool {
                false
            }
        }
        let mut decoder = alchemii_gx::Decoder::default();
        let mut commands = vec![0x61, 0x59, 0, 0, 171];
        for (index, registers) in [
            (0x101a_u16, &[width / 2.0, -height / 2.0, 1.0, 662.0][..]),
            (0x1020, &[1.0, off_axis, ratio, 0.0]),
        ] {
            commands.extend([0x10, 0, registers.len() as u8 - 1]);
            commands.extend(index.to_be_bytes());
            commands.extend(registers.iter().flat_map(|reg| reg.to_be_bytes()));
        }
        decoder.feed(&commands, &Discard, &mut Discard);
        decoder.state().clone()
    }

    fn copy() -> Copy {
        Copy {
            pending_ram: false,
            state: projection(1.0, 640.0, 480.0, 0.0),
            rect: SOURCE,
            control: 1 << 14,
            destination: 0,
            stride: 1280,
            range: None,
        }
    }

    #[test]
    fn bands_infer_aspect_after_accounting_for_viewport_height() {
        for (ratio, height, expected) in [
            (1.21, 480.0, Some(Aspect::Standard)),
            (1.40, 480.0, Some(Aspect::Standard)),
            (1.46, 480.0, Some(Aspect::Standard)),
            (1.50, 480.0, None),
            (1.61, 480.0, Some(Aspect::Wide)),
            (1.95, 480.0, Some(Aspect::Wide)),
            (1.98, 480.0, None),
            (16.0 / 9.0, 360.0, Some(Aspect::Standard)),
        ] {
            let mut detection = Detection::default();
            detection.draw(&projection(ratio, 640.0, height, 0.0));
            assert_eq!(detection.infer(&copy()), expected, "ratio {ratio}");
        }
    }

    #[test]
    fn inference_ignores_partial_views_and_starts_after_the_defining_clear() {
        let copy = copy();
        let mut detection = Detection::default();
        detection.draw(&projection(16.0 / 9.0, 640.0, 480.0, 0.0));
        detection.draw(&projection(4.0 / 3.0, 320.0, 480.0, 0.0));
        assert_eq!(detection.infer(&copy), Some(Aspect::Wide));
        detection.draw(&projection(16.0 / 9.0, 640.0, 480.0, 0.5));
        assert_eq!(detection.infer(&copy), None);
        detection.evidence.push(Evidence::Clear(SOURCE));
        detection.draw(&projection(4.0 / 3.0, 640.0, 480.0, 0.0));
        assert_eq!(detection.infer(&copy), Some(Aspect::Standard));
        detection.draw(&projection(16.0 / 9.0, 640.0, 480.0, 0.0));
        assert_eq!(detection.infer(&copy), None);
    }

    /// Spec 04c section 2.1: the shape follows the console's setting with the widescreen option
    /// off, also when a title changes it, and a determination from before that is forgotten.
    #[test]
    fn the_picture_follows_the_consoles_setting() {
        let ram = Generations::new(0x1000, 0);
        let shown = |detection: &mut Detection, setting| {
            detection.present(&ram, None, || setting).aspect == WindowAspect::Anamorphic
        };
        for console_only in [false, true] {
            let mut detection = Detection {
                console_only,
                ..Default::default()
            };
            for setting in [None, Some(false), Some(true), Some(false), Some(true)] {
                assert_eq!(shown(&mut detection, setting), setting == Some(true));
            }
            detection.latest = Some(Aspect::Standard);
            assert!(!shown(&mut detection, Some(true)));
            assert!(!shown(&mut detection, Some(false)));
            assert!(shown(&mut detection, Some(true)));
            // A title that draws wide on a 4:3 console is wide only with the option.
            shown(&mut detection, Some(false));
            detection.latest = Some(Aspect::Wide);
            assert_eq!(shown(&mut detection, Some(false)), !console_only);
        }
    }
}
