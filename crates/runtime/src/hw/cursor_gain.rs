//! How far a title moves its cursor for the library's pointer position (spec 03c §1, "Cursor
//! gain"), from its calls of the library's own routine.

use crate::library::CursorCall;
use alchemii_wii::remote::{PictureSettings, Pointer, library_scale};

/// How close a call's position is to Remote 1's to be that. Titles pass it on unchanged, but a
/// moving mouse is a sample or two ahead.
const SAME: f32 = 0.01;
/// How far apart two positions show that the call follows the mouse.
const MOVED: f32 = 0.05;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CursorGain {
    /// The library's position for Remote 1 as last sampled, for a live mouse.
    position: Option<[f32; 2]>,
    /// The first position a call had.
    first: Option<[f32; 2]>,
    follows: bool,
    /// The widest rectangle and its ratio.
    widest: Option<CursorCall>,
}

fn apart(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).abs().max((a[1] - b[1]).abs())
}

/// The library's position for what the camera sees.
fn position(settings: PictureSettings, origin: f32, pointer: Pointer) -> Option<[f32; 2]> {
    let [x, y] = settings.midpoint(pointer)?;
    let scale = library_scale(origin);
    Some([
        scale * (512. - x as f32) / 512.,
        scale * ((y as f32 - 384.) / 512. + origin),
    ])
}

impl CursorGain {
    /// Remote 1's pointer for the next field. Without the library's origin nothing is known.
    pub fn sample(
        &mut self,
        settings: PictureSettings,
        origin: Option<f32>,
        pointer: Option<Pointer>,
    ) {
        match origin {
            Some(origin) => {
                self.position = pointer.and_then(|pointer| position(settings, origin, pointer));
            }
            None => *self = Self::default(),
        }
    }

    pub fn called(&mut self, call: CursorCall) {
        let Some(position) = self.position else {
            return;
        };
        let usual = |value: f32| value.is_finite() && value > 0.;
        if apart(call.position, position) > SAME
            || !usual(call.ratio)
            || !call.size.into_iter().all(usual)
        {
            return;
        }
        let first = *self.first.get_or_insert(position);
        self.follows |= apart(first, position) > MOVED;
        if self
            .widest
            .is_none_or(|widest| call.size[0] >= widest.size[0])
        {
            self.widest = Some(call);
        }
    }

    pub fn gain(&self, widescreen: bool) -> Option<[f32; 2]> {
        let call = self.widest.filter(|_| self.follows)?;
        // One factor for every title (spec 03c, "Cursor gain").
        let wide = if widescreen { 1.15 } else { 1. };
        let [w, h] = call.size;
        Some(
            [1.2 * 0.908 * call.ratio * h / w * wide, 1.2 * wide].map(|gain| {
                if (0.6..=1.6).contains(&gain) {
                    gain
                } else {
                    1.
                }
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: f32 = 0.2;
    const SETTINGS: PictureSettings = PictureSettings {
        bar_above: false,
        widescreen: false,
    };

    fn at(gain: &mut CursorGain, x: f32, y: f32) -> [f32; 2] {
        let pointer = Pointer::picture([x, y]);
        gain.sample(SETTINGS, Some(ORIGIN), pointer);
        gain.position.unwrap()
    }

    fn call(position: [f32; 2], size: [f32; 2]) -> CursorCall {
        CursorCall {
            position,
            ratio: 1.10132,
            size,
        }
    }

    #[test]
    fn a_gain_counts_once_the_calls_follow_the_mouse() {
        let mut gain = CursorGain::default();
        let here = at(&mut gain, 0.4, 0.5);
        gain.called(call(here, [608., 456.]));
        gain.called(call(here, [608., 456.]));
        assert_eq!(gain.gain(false), None);
        let there = at(&mut gain, 0.6, 0.5);
        assert!(there[0] > here[0]);
        // Another Remote's, or one that stands still.
        gain.called(call(here, [608., 456.]));
        assert_eq!(gain.gain(false), None);
        gain.called(call(there, [608., 456.]));
        let close = |found: Option<[f32; 2]>, wanted| apart(found.unwrap(), wanted) < 1e-3;
        assert!(close(gain.gain(false), [0.9, 1.2]));
        // A part of the picture does not say how large that is; a wider one does.
        gain.called(call(there, [100., 100.]));
        gain.called(call(there, [832., 456.]));
        assert!(close(gain.gain(true), [0.7564, 1.38]));
        // The smallest gain seen, at 16:9 (spec 03c).
        let mut narrow = call(there, [832., 456.]);
        narrow.ratio = 0.93294;
        let mut other = CursorGain::default();
        let first = at(&mut other, 0.4, 0.5);
        other.called(CursorCall {
            position: first,
            ..narrow
        });
        at(&mut other, 0.6, 0.5);
        other.called(narrow);
        assert!(close(other.gain(true), [0.6407, 1.38]));
        // An unusual one is left alone, on its axis.
        gain.called(call(there, [2000., 456.]));
        assert!(close(gain.gain(false), [1., 1.2]));
        gain.sample(SETTINGS, None, None);
        assert_eq!(gain.gain(false), None);
    }
}
