//! The audio side: effects over crossfading music, at the player's volumes.

use crate::{
    DEFAULT_VOLUME, RATE,
    music::Player,
    recording::{Recording, Tape},
};
use std::sync::Arc;

/// A rendered effect.
pub struct Clip {
    pub frames: Vec<[f32; 2]>,
    pub ducks: bool,
}

/// What the shell's side asks of the mixer.
pub enum Command {
    /// Plays an effect after `wait` frames.
    Play { clip: Arc<Clip>, wait: u32 },
    /// Fades every playing effect out at once, before a preview starts over.
    Hush,
    /// Crossfades to another piece, or to nothing, over `seconds`.
    Music {
        player: Option<Box<Player>>,
        seconds: f32,
    },
    /// Plays a recording at once in the music's place, which fades out over `seconds`.
    Recording {
        recording: Arc<Recording>,
        seconds: f32,
    },
    /// Volumes from 0 to 100.
    Volume { music: u8, effects: u8 },
}

/// How a 0 to 100 volume scales samples: silent at 0, unchanged at the default.
pub fn gain(volume: u8) -> f32 {
    let x = f32::from(volume.min(100)) / f32::from(DEFAULT_VOLUME);
    x * x
}

struct Playing {
    clip: Arc<Clip>,
    wait: u32,
    at: usize,
    /// Falls from 1 once hushed.
    level: f32,
    hushed: bool,
}

enum Source {
    Music(Box<Player>),
    Recording(Tape),
}

struct Track {
    source: Source,
    /// Position of the fade, 0 to 1, and its change per frame.
    fade: f32,
    step: f32,
}

/// A gain that glides to its target, so a change never clicks.
struct Glide {
    now: f32,
    to: f32,
    /// The share of the distance covered per frame.
    rate: f32,
}

impl Glide {
    fn next(&mut self) -> f32 {
        self.now += (self.to - self.now) * self.rate;
        if (self.now - self.to).abs() < 1e-5 {
            self.now = self.to;
        }
        self.now
    }
}

pub struct Mixer {
    playing: Vec<Playing>,
    tracks: Vec<Track>,
    music: Glide,
    effects: Glide,
    duck: Glide,
    /// Frames until the music comes back up.
    ducked: u32,
    scratch: Vec<[f32; 2]>,
}

/// Effects sounding at once.
const MOST: usize = 16;
const BLOCK: usize = 256;
/// The music under a large effect, about 5 dB down.
const DUCKED: f32 = 0.55;

impl Default for Mixer {
    fn default() -> Self {
        let glide = |rate| Glide {
            now: 1.0,
            to: 1.0,
            rate,
        };
        Self {
            playing: Vec::with_capacity(MOST + 1),
            tracks: Vec::with_capacity(4),
            music: glide(0.0008),
            effects: glide(0.004),
            duck: glide(0.0002),
            ducked: 0,
            scratch: vec![[0.0; 2]; BLOCK],
        }
    }
}

impl Mixer {
    pub fn apply(&mut self, command: Command) {
        match command {
            Command::Play { clip, wait } => {
                if clip.ducks {
                    self.duck();
                }
                if self.playing.len() == MOST {
                    // The one nearest its end is the quietest.
                    let done = (0..MOST).min_by_key(|&i| {
                        let playing = &self.playing[i];
                        playing.clip.frames.len() - playing.at
                    });
                    self.playing.swap_remove(done.unwrap_or(0));
                }
                self.playing.push(Playing {
                    clip,
                    wait,
                    at: 0,
                    level: 1.0,
                    hushed: false,
                });
            }
            Command::Hush => {
                // One that has not begun never does.
                self.playing.retain(|playing| playing.at > 0);
                for playing in &mut self.playing {
                    playing.hushed = true;
                }
            }
            Command::Music { player, seconds } => {
                let step = self.fade_out(seconds);
                if let Some(player) = player {
                    self.tracks.push(Track {
                        source: Source::Music(player),
                        fade: 0.0,
                        step,
                    });
                }
            }
            Command::Recording { recording, seconds } => {
                let step = self.fade_out(seconds);
                self.tracks.push(Track {
                    source: Source::Recording(Tape::new(recording)),
                    fade: 1.0,
                    step,
                });
            }
            Command::Volume { music, effects } => {
                self.music.to = gain(music);
                self.effects.to = gain(effects);
            }
        }
    }

    /// Lets what plays go over some seconds, and says how much that is per frame.
    fn fade_out(&mut self, seconds: f32) -> f32 {
        let step = 1.0 / (seconds.max(0.01) * RATE as f32);
        for track in &mut self.tracks {
            track.step = -step;
        }
        step
    }

    /// Lowers the music for a moment.
    fn duck(&mut self) {
        self.duck.to = DUCKED;
        self.ducked = RATE * 6 / 10;
    }

    /// Nothing is playing or fading.
    pub fn silent(&self) -> bool {
        self.playing.is_empty() && self.tracks.is_empty()
    }

    /// Adds the next frames to `out`, at [`RATE`].
    pub fn mix(&mut self, out: &mut [[f32; 2]]) {
        if self.silent() {
            self.music.now = self.music.to;
            self.effects.now = self.effects.to;
            return;
        }
        for out in out.chunks_mut(BLOCK) {
            self.block(out);
        }
    }

    fn block(&mut self, out: &mut [[f32; 2]]) {
        let mut sum = [[0.0f32; 2]; BLOCK];
        let sum = &mut sum[..out.len()];
        let scratch = &mut self.scratch[..out.len()];
        // Music turned right down holds its place and costs nothing.
        let audible = self.music.now > 0.0 || self.music.to > 0.0;
        self.tracks.retain_mut(|track| {
            if audible {
                match &mut track.source {
                    Source::Music(player) => player.render(scratch),
                    Source::Recording(tape) => tape.render(scratch),
                }
                for (sum, frame) in sum.iter_mut().zip(scratch.iter()) {
                    track.fade = (track.fade + track.step).clamp(0.0, 1.0);
                    let x = track.fade * (2.0 - track.fade);
                    sum[0] += frame[0] * x;
                    sum[1] += frame[1] * x;
                }
            } else {
                track.fade = (track.fade + track.step * scratch.len() as f32).clamp(0.0, 1.0);
            }
            let done = matches!(&track.source, Source::Recording(tape) if tape.done());
            !done && (track.fade > 0.0 || track.step > 0.0)
        });
        for frame in sum.iter_mut() {
            self.ducked = self.ducked.saturating_sub(1);
            if self.ducked == 0 {
                self.duck.to = 1.0;
            }
            let gain = self.music.next() * self.duck.next();
            *frame = frame.map(|sample| sample * gain);
        }
        // Every playing effect shares one volume glide.
        let gains: [f32; BLOCK] = std::array::from_fn(|i| {
            if i < sum.len() {
                self.effects.next()
            } else {
                0.0
            }
        });
        self.playing.retain_mut(|playing| {
            let skip = (playing.wait as usize).min(sum.len());
            playing.wait -= skip as u32;
            for (frame, gain) in sum.iter_mut().zip(&gains).skip(skip) {
                let Some(from) = playing.clip.frames.get(playing.at) else {
                    return false;
                };
                if playing.hushed {
                    playing.level = (playing.level - 1.0 / 700.0).max(0.0);
                }
                let gain = gain * playing.level;
                frame[0] += from[0] * gain;
                frame[1] += from[1] * gain;
                playing.at += 1;
            }
            playing.level > 0.0
        });
        for (out, frame) in out.iter_mut().zip(sum.iter()) {
            out[0] = (out[0] + limit(frame[0])).clamp(-1.0, 1.0);
            out[1] = (out[1] + limit(frame[1])).clamp(-1.0, 1.0);
        }
    }
}

/// Leaves samples alone up to 0.6 and bends the rest to stay under 0.95.
fn limit(x: f32) -> f32 {
    const KNEE: f32 = 0.6;
    const ROOM: f32 = 0.35;
    let over = x.abs() - KNEE;
    if over <= 0.0 {
        return x;
    }
    (KNEE + ROOM * over / (over + ROOM)).copysign(x)
}
