//! Voices and room. A voice is a handful of damped sine partials (complex rotators) with an
//! optional band of noise; mallets, bells, pads and the whistle differ only in their tables.

use crate::{
    RATE,
    math::{self, Rng},
};

/// Frames per control step. Rendering always advances in whole steps, so the output does not
/// depend on the caller's block size.
pub const STEP: usize = 64;

/// A partial: frequency ratio, level, and seconds to fall to 1/e (0 sustains).
type Partial = (f32, f32, f32);

pub struct Instrument {
    pub partials: &'static [Partial],
    /// Attack in seconds.
    pub attack: f32,
    /// Seconds to fall to 1/e after the note ends; 0 lets the note ring.
    pub release: f32,
    /// Cents between the two copies of each partial, spread left and right; 0 keeps one copy.
    pub spread: f32,
    /// Vibrato depth in cents, at about 4.6 Hz, fading in after the attack.
    pub vibrato: f32,
    /// Noise at the strike: level, centre in hertz, seconds to fall to 1/e.
    pub knock: (f32, f32, f32),
    /// Reverb send.
    pub send: f32,
}

/// The base of every table: no partials, no noise.
pub const SILENT: Instrument = Instrument {
    partials: &[],
    attack: 0.004,
    release: 0.0,
    spread: 0.0,
    vibrato: 0.0,
    knock: (0.0, 1000.0, 0.01),
    send: 0.2,
};

#[derive(Clone, Copy)]
pub struct Note {
    pub key: f64,
    pub level: f32,
    pub pan: f32,
    /// Seconds until the release.
    pub gate: f32,
    /// Semitones the pitch settles from.
    pub bend: f32,
    /// Seconds for the bend to halve.
    pub glide: f32,
}

impl Default for Note {
    fn default() -> Self {
        Self {
            key: 69.0,
            level: 1.0,
            pan: 0.0,
            gate: 0.3,
            bend: 0.0,
            glide: 0.022,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Rotator {
    re: f32,
    im: f32,
    step_re: f32,
    step_im: f32,
    left: f32,
    right: f32,
    omega: f64,
    decay: f64,
}

impl Rotator {
    fn tune(&mut self, ratio: f64) {
        let (sin, cos) = math::sin_cos(self.omega * ratio);
        self.step_re = (cos * self.decay) as f32;
        self.step_im = (sin * self.decay) as f32;
    }
}

/// A band of noise. A strike decays; a sweep rises and falls over its length while its centre
/// and position move.
#[derive(Clone)]
struct Noise {
    rng: Rng,
    low: f32,
    band: f32,
    soft: [f32; 2],
    level: f32,
    fall: f32,
    from: f64,
    to: f64,
    damping: f32,
    pan: (f32, f32),
    sweep: bool,
}

pub struct Voice {
    parts: [Rotator; 8],
    used: usize,
    noise: Option<Noise>,
    wait: u32,
    age: u32,
    attack: u32,
    gate: u32,
    end: u32,
    release: f32,
    level: f32,
    vibrato: f32,
    bend: f32,
    glide: f32,
    pub send: f32,
}

fn frames(seconds: f32) -> u32 {
    (seconds * RATE as f32) as u32
}

impl Voice {
    pub fn new(instrument: &Instrument, note: Note, wait: u32, seed: u32) -> Self {
        let hz = math::hertz(note.key);
        // Higher bars ring shorter.
        let ring = math::exp2((69.0 - note.key) / 24.0).clamp(0.4, 1.8);
        let mut parts = [Rotator::default(); 8];
        let mut used = 0;
        let mut longest = instrument.knock.2 * 10.0;
        for &(ratio, level, seconds) in instrument.partials {
            let seconds = f64::from(seconds) * ring;
            longest = longest.max(seconds as f32 * 9.5);
            let copies: &[f32] = if instrument.spread > 0.0 {
                &[-1.0, 1.0]
            } else {
                &[0.0]
            };
            for &side in copies {
                let cents = f64::from(side * instrument.spread / 2.0);
                // A softer strike also loses its upper partials.
                let tone = if ratio > 1.0 {
                    0.6 + 0.4 * note.level
                } else {
                    1.0
                };
                let (left, right) = math::pan((note.pan + side * 0.55).clamp(-1.0, 1.0));
                let level = level * tone * note.level / copies.len() as f32;
                let mut part = Rotator {
                    re: 1.0,
                    left: left * level,
                    right: right * level,
                    omega: hz
                        * f64::from(ratio)
                        * math::exp2(cents / 1200.0)
                        * std::f64::consts::TAU
                        / f64::from(RATE),
                    decay: if seconds > 0.0 {
                        math::decay(seconds)
                    } else {
                        1.0
                    },
                    ..Rotator::default()
                };
                // No partial goes near the top of the band.
                if part.omega < 0.9 {
                    part.tune(1.0);
                    parts[used] = part;
                    used += 1;
                }
            }
        }
        let (level, centre, fall) = instrument.knock;
        let gate = frames(note.gate);
        let sustained = instrument.partials.iter().any(|p| p.2 == 0.0);
        let mut end = if sustained { u32::MAX } else { frames(longest) };
        if instrument.release > 0.0 {
            end = end.min(gate + frames(instrument.release * 9.5));
        }
        Self {
            parts,
            used,
            noise: (level > 0.0).then(|| Noise {
                rng: Rng::new(seed),
                low: 0.0,
                band: 0.0,
                soft: [0.0; 2],
                level: level * note.level,
                fall: math::decay(f64::from(fall)) as f32,
                from: f64::from(centre),
                to: f64::from(centre),
                damping: 1.1,
                pan: (note.pan, note.pan),
                sweep: false,
            }),
            wait,
            age: 0,
            attack: frames(instrument.attack).max(1),
            gate: if instrument.release > 0.0 {
                gate
            } else {
                u32::MAX
            },
            end,
            release: if instrument.release > 0.0 {
                math::decay(f64::from(instrument.release)) as f32
            } else {
                1.0
            },
            level: 1.0,
            vibrato: instrument.vibrato,
            bend: note.bend,
            glide: note.glide,
            send: instrument.send,
        }
    }

    /// Air moving from one pitch and side to another.
    pub fn sweep(hz: (f32, f32), pan: (f32, f32), seconds: f32, level: f32, wait: u32) -> Self {
        let mut voice = Self::new(&SILENT, Note::default(), wait, 0);
        voice.noise = Some(Noise {
            rng: Rng::new(77),
            low: 0.0,
            band: 0.0,
            soft: [0.0; 2],
            level,
            fall: 1.0,
            from: f64::from(hz.0),
            to: f64::from(hz.1),
            damping: 0.75,
            pan,
            sweep: true,
        });
        voice.attack = 1;
        voice.end = frames(seconds);
        voice.send = 0.25;
        voice
    }

    /// Adds one step to `dry` and `wet`. False once the voice is over.
    pub fn render(&mut self, dry: &mut [[f32; 2]; STEP], wet: &mut [[f32; 2]; STEP]) -> bool {
        if self.wait as usize >= STEP {
            self.wait -= STEP as u32;
            return true;
        }
        let start = std::mem::take(&mut self.wait) as usize;
        if self.vibrato != 0.0 || self.bend != 0.0 {
            let seconds = f64::from(self.age) / f64::from(RATE);
            let fade = ((seconds - 0.15) * 2.0).clamp(0.0, 1.0);
            let (wave, _) = math::sin_cos(seconds * 4.6 * std::f64::consts::TAU);
            let bend = f64::from(self.bend) * math::exp2(-seconds / f64::from(self.glide));
            let semitones = wave * fade * f64::from(self.vibrato) / 100.0 + bend;
            let ratio = math::exp2(semitones / 12.0);
            for part in &mut self.parts[..self.used] {
                part.tune(ratio);
            }
        }
        // Filter and pan settings hold for one step; the noise is quiet enough not to zip.
        let along = (f64::from(self.age) / f64::from(self.end.max(1))).min(1.0);
        let mut noise = self.noise.as_mut().map(|noise| {
            let ratio = noise.to / noise.from;
            let hz = if noise.sweep {
                noise.from * (1.0 + (ratio - 1.0) * along)
            } else {
                noise.from
            };
            let (sin, _) = math::sin_cos(std::f64::consts::PI * hz / f64::from(RATE));
            let (left, right) = math::pan(noise.pan.0 + (noise.pan.1 - noise.pan.0) * along as f32);
            (noise, 2.0 * sin as f32, left, right)
        });
        for (dry, wet) in dry.iter_mut().zip(wet.iter_mut()).skip(start) {
            let mut envelope = self.level;
            if self.age < self.attack {
                let x = self.age as f32 / self.attack as f32;
                envelope *= x * x * (3.0 - 2.0 * x);
            }
            if self.age >= self.gate {
                self.level *= self.release;
            }
            let mut left = 0.0;
            let mut right = 0.0;
            for part in &mut self.parts[..self.used] {
                let re = part.re * part.step_re - part.im * part.step_im;
                let im = part.re * part.step_im + part.im * part.step_re;
                part.re = re;
                part.im = im;
                left += im * part.left;
                right += im * part.right;
            }
            if let Some((noise, cutoff, l, r)) = &mut noise {
                noise.low += *cutoff * noise.band;
                let high = noise.rng.next() - noise.low - noise.damping * noise.band;
                noise.band += *cutoff * high;
                let mut level = noise.level;
                if noise.sweep {
                    let x = (self.age as f32 / self.end as f32).min(1.0);
                    let hump = 4.0 * x * (1.0 - x);
                    level *= hump * hump;
                } else {
                    noise.level *= noise.fall;
                }
                // Two more poles keep the hiss off the top.
                let pole = (*cutoff * 1.5).min(0.8);
                noise.soft[0] += pole * (noise.band - noise.soft[0]);
                noise.soft[1] += pole * (noise.soft[0] - noise.soft[1]);
                left += noise.soft[1] * level * *l;
                right += noise.soft[1] * level * *r;
            }
            left *= envelope;
            right *= envelope;
            dry[0] += left;
            dry[1] += right;
            wet[0] += left * self.send;
            wet[1] += right * self.send;
            self.age = self.age.saturating_add(1);
        }
        self.age < self.end
    }
}

/// A small light room: eight damped delay lines feeding each other through a reflection.
pub struct Room {
    lines: [Vec<f32>; 8],
    at: [usize; 8],
    damp: [f32; 8],
    gain: [f32; 8],
}

impl Room {
    /// `seconds` is the time to fall by 60 dB.
    pub fn new(seconds: f64) -> Self {
        const LENGTHS: [usize; 8] = [1123, 1381, 1613, 1867, 2137, 2411, 2707, 3001];
        Self {
            lines: LENGTHS.map(|n| vec![0.0; n]),
            at: [0; 8],
            damp: [0.0; 8],
            gain: LENGTHS.map(|n| math::db(-60.0 * n as f64 / f64::from(RATE) / seconds)),
        }
    }

    pub fn add(&mut self, wet: &[[f32; 2]; STEP], out: &mut [[f32; 2]; STEP]) {
        for (wet, out) in wet.iter().zip(out) {
            let mut taps = [0.0; 8];
            for (i, tap) in taps.iter_mut().enumerate() {
                let read = self.lines[i][self.at[i]];
                // Walls take the top off each pass.
                self.damp[i] += 0.42 * (read - self.damp[i]);
                *tap = self.damp[i] * self.gain[i];
            }
            let mix = taps.iter().sum::<f32>() * 0.25;
            for (i, tap) in taps.iter().enumerate() {
                self.lines[i][self.at[i]] = wet[i & 1] + tap - mix;
                self.at[i] += 1;
                if self.at[i] == self.lines[i].len() {
                    self.at[i] = 0;
                }
            }
            out[0] += (taps[0] - taps[2] + taps[4] - taps[6]) * 0.5;
            out[1] += (taps[1] - taps[3] + taps[5] - taps[7]) * 0.5;
        }
    }
}

/// The last stage of every sound: removes anything below hearing and rounds off the top.
#[derive(Default)]
pub struct Finish {
    slow: [f32; 2],
    round: [f32; 2],
}

impl Finish {
    pub fn apply(&mut self, block: &mut [[f32; 2]; STEP], gain: f32) {
        for frame in block {
            for (i, sample) in frame.iter_mut().enumerate() {
                self.slow[i] += 0.0035 * (*sample - self.slow[i]);
                self.round[i] += 0.62 * (*sample - self.slow[i] - self.round[i]);
                *sample = self.round[i] * gain;
            }
        }
    }
}
