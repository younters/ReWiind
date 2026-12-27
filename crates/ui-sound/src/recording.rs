//! A sound of the player's own title, in place of the music while its page is open.

use crate::RATE;
use std::sync::Arc;

/// Samples as the title has them, at its own rate.
#[derive(Debug)]
pub struct Recording {
    /// Frames in a second.
    pub rate: u32,
    pub frames: Vec<[i16; 2]>,
    /// Where it goes on after its end, when it does.
    pub repeats: Option<usize>,
}

/// Recordings are shared and never change: each is only like itself.
impl PartialEq for Recording {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

/// Titles master their sounds louder than the menu's music is.
const LEVEL: f32 = 0.6;

/// A recording as it plays.
pub(crate) struct Tape {
    recording: Arc<Recording>,
    at: f64,
}

impl Tape {
    pub fn new(recording: Arc<Recording>) -> Self {
        Self { recording, at: 0. }
    }

    /// Whether it has come to its end.
    pub fn done(&self) -> bool {
        self.recording.repeats.is_none() && self.at >= self.recording.frames.len() as f64
    }

    /// Fills `out`, at [`RATE`].
    pub fn render(&mut self, out: &mut [[f32; 2]]) {
        let Recording {
            rate,
            frames,
            repeats,
        } = &*self.recording;
        let step = f64::from(*rate) / f64::from(RATE);
        let length = frames.len();
        let start = repeats.filter(|&start| start < length);
        let frame = |n: usize| -> [f32; 2] {
            let n = match start {
                Some(start) if n >= length => start + (n - length) % (length - start),
                _ => n,
            };
            frames.get(n).map_or([0.; 2], |frame| {
                frame.map(|v| f32::from(v) / 32768. * LEVEL)
            })
        };
        for out in out {
            if let Some(start) = start
                && self.at >= length as f64
            {
                self.at = start as f64 + (self.at - length as f64) % (length - start) as f64;
            }
            let n = self.at as usize;
            let t = (self.at - n as f64) as f32;
            // A curve through the four frames around it.
            let near = [
                frame(n.saturating_sub(1)),
                frame(n),
                frame(n + 1),
                frame(n + 2),
            ];
            *out = std::array::from_fn(|side| {
                let [a, b, c, d] = near.map(|frame| frame[side]);
                b + t / 2.
                    * (c - a + t * (2. * a - 5. * b + 4. * c - d + t * (3. * (b - c) + d - a)))
            });
            if start.is_some() || self.at < length as f64 {
                self.at += step;
            }
        }
    }
}
