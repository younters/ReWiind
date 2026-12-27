use std::fmt;

const RATE_32K: u32 = 32_000;
const RATE_48K: u32 = 48_000;
pub const MAX_HOST_RATE: u32 = 768_000;

// Common 96,000 Hz timebase: 32 kHz pair = 3 ticks, 48 kHz pair = 2 ticks, 1 ms = 96 ticks.
const TICKS_PER_MS: u64 = 96;
const TICKS_32K: u64 = 3;
const TICKS_48K: u64 = 2;
const MAX_TICKS: u64 = 500 * TICKS_PER_MS;

// Power-of-two capacity strictly above 500 ms at 48,000 Hz (24,000 pairs).
const RING_CAP: usize = 32_768;
const RING_MASK: usize = RING_CAP - 1;

const CORRECTION_GAIN: f64 = 0.02;
const MAX_CORRECTION: f64 = 0.005;
const MAX_CORRECTION_STEP: f64 = 0.000_005;
const INV_I16_SCALE: f64 = 1.0 / 32_768.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    pub host_rate: u32,
    pub latency_ms: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host_rate: 48_000,
            latency_ms: 60,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub pushed: u64,
    pub produced: u64,
    pub dropped: u64,
    pub underruns: u64,
    pub buffered_ms: f64,
    pub correction: f64,
}

#[derive(Clone, Copy, Debug, Default)]
struct Pair {
    samples: [i16; 2],
    is_48k: bool,
}

#[derive(Clone)]
struct RingBuf {
    data: Vec<Pair>,
    head: usize,
    len: usize,
    counts: [usize; 2], // [32 kHz, 48 kHz]
}

impl RingBuf {
    fn new() -> Self {
        Self {
            data: vec![Pair::default(); RING_CAP],
            head: 0,
            len: 0,
            counts: [0, 0],
        }
    }

    #[inline]
    fn buffered_ticks(&self) -> u64 {
        self.counts[0] as u64 * TICKS_32K + self.counts[1] as u64 * TICKS_48K
    }

    #[inline]
    fn get(&self, offset: usize) -> Pair {
        self.data[(self.head + offset) & RING_MASK]
    }

    #[inline]
    fn push_slice(&mut self, samples: &[[i16; 2]], is_48k: bool) {
        for &s in samples {
            debug_assert!(self.len < RING_CAP);
            self.data[(self.head + self.len) & RING_MASK] = Pair { samples: s, is_48k };
            self.len += 1;
        }
        self.counts[usize::from(is_48k)] += samples.len();
    }

    #[inline]
    fn pop_front(&mut self) -> Option<Pair> {
        if self.len == 0 {
            return None;
        }
        let pair = self.data[self.head];
        self.head = (self.head + 1) & RING_MASK;
        self.len -= 1;
        self.counts[usize::from(pair.is_48k)] -= 1;
        Some(pair)
    }

    #[inline]
    fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
        self.counts = [0, 0];
    }
}

impl fmt::Debug for RingBuf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RingBuf").field("len", &self.len).finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Waiting,
    Playing(usize),
    FadingOut(usize),
}

#[derive(Clone, Debug)]
pub struct Stream {
    inv_host_rate: f64,
    ratios: [f64; 2], // [32 kHz / host_rate, 48 kHz / host_rate]
    target_ticks: u64,
    fade_frames: usize,
    volume_ramp_frames: f64,
    buf: RingBuf,
    prev: Option<[i16; 2]>,
    frac: f64,
    state: State,
    last_frame: [f64; 2],
    smoothed_error: f64,
    correction: f64,
    volume: f64,
    muted: bool,
    gain: f64,
    gain_start: f64,
    gain_frames: u64,
    pushed: u64,
    produced: u64,
    dropped: u64,
    underruns: u64,
}

impl Stream {
    pub fn new(config: Config) -> Option<Stream> {
        if config.host_rate == 0 || config.host_rate > MAX_HOST_RATE {
            return None;
        }
        let latency_ms = config.latency_ms.clamp(20, 300);
        let host_rate_u64 = u64::from(config.host_rate);
        let host_rate_f = f64::from(config.host_rate);
        Some(Self {
            inv_host_rate: 1.0 / host_rate_f,
            ratios: [
                f64::from(RATE_32K) / host_rate_f,
                f64::from(RATE_48K) / host_rate_f,
            ],
            target_ticks: u64::from(latency_ms) * TICKS_PER_MS,
            fade_frames: (host_rate_u64 * 5).div_ceil(1000) as usize,
            volume_ramp_frames: (host_rate_u64 * 10).div_ceil(1000) as f64,
            buf: RingBuf::new(),
            prev: None,
            frac: 0.0,
            state: State::Waiting,
            last_frame: [0.0, 0.0],
            smoothed_error: 0.0,
            correction: 0.0,
            volume: 1.0,
            muted: false,
            gain: 1.0,
            gain_start: 1.0,
            gain_frames: 0,
            pushed: 0,
            produced: 0,
            dropped: 0,
            underruns: 0,
        })
    }

    /// Stereo pairs (left, right) at 32_000 or 48_000 pairs per second; any other rate is ignored and counted as dropped.
    pub fn push(&mut self, rate: u32, pairs: &[[i16; 2]]) {
        let (is_48k, tick_per_pair, max_pairs) = match rate {
            RATE_32K => (false, TICKS_32K, (MAX_TICKS / TICKS_32K) as usize),
            RATE_48K => (true, TICKS_48K, (MAX_TICKS / TICKS_48K) as usize),
            _ => {
                self.dropped = self.dropped.saturating_add(pairs.len() as u64);
                return;
            }
        };
        if pairs.is_empty() {
            return;
        }
        self.pushed = self.pushed.saturating_add(pairs.len() as u64);

        let mut removed_any = false;
        let slice = if pairs.len() > max_pairs {
            let dropped = self.buf.len as u64 + (pairs.len() - max_pairs) as u64;
            self.buf.clear();
            self.dropped = self.dropped.saturating_add(dropped);
            removed_any = true;
            &pairs[pairs.len() - max_pairs..]
        } else {
            let incoming_ticks = pairs.len() as u64 * tick_per_pair;
            while self.buf.buffered_ticks() + incoming_ticks > MAX_TICKS
                && self.buf.pop_front().is_some()
            {
                self.dropped = self.dropped.saturating_add(1);
                removed_any = true;
            }
            pairs
        };

        self.buf.push_slice(slice, is_48k);
        if removed_any {
            self.frac = 0.0;
            self.prev = None;
            if matches!(self.state, State::Playing(_)) {
                self.state = State::Playing(0);
            }
        }
    }

    /// Fills interleaved left, right frames; an odd trailing element is set to 0.0.
    pub fn fill(&mut self, out: &mut [f32]) {
        let (frames, rem) = out.as_chunks_mut::<2>();
        for frame in frames {
            self.step_gain();
            self.produced = self.produced.saturating_add(1);
            *frame = match self.state {
                State::Waiting => {
                    if self.buf.buffered_ticks() >= self.target_ticks && self.buf.len >= 3 {
                        self.smoothed_error = 0.0;
                        self.state = State::Playing(0);
                        self.play_frame(0)
                    } else {
                        [0.0, 0.0]
                    }
                }
                State::Playing(fade_in) => {
                    if self.buf.len < 3 {
                        self.underruns = self.underruns.saturating_add(1);
                        self.fade_out_frame(0)
                    } else {
                        self.play_frame(fade_in)
                    }
                }
                State::FadingOut(fade_out) => self.fade_out_frame(fade_out),
            };
        }
        if let Some(trailing) = rem.first_mut() {
            *trailing = 0.0;
        }
    }

    pub fn set_volume(&mut self, volume: f32) {
        if volume.is_nan() {
            return;
        }
        let old = self.target_gain();
        self.volume = f64::from(volume.clamp(0.0, 1.0)) + 0.0;
        if self.target_gain() != old {
            self.gain_start = self.gain;
            self.gain_frames = 0;
        }
    }

    pub fn set_muted(&mut self, muted: bool) {
        let old = self.target_gain();
        self.muted = muted;
        if self.target_gain() != old {
            self.gain_start = self.gain;
            self.gain_frames = 0;
        }
    }

    pub fn stats(&self) -> Stats {
        Stats {
            pushed: self.pushed,
            produced: self.produced,
            dropped: self.dropped,
            underruns: self.underruns,
            buffered_ms: self.buf.buffered_ticks() as f64 / TICKS_PER_MS as f64,
            correction: self.correction,
        }
    }

    #[inline]
    fn target_gain(&self) -> f64 {
        if self.muted { 0.0 } else { self.volume }
    }

    #[inline]
    fn step_gain(&mut self) {
        let target = self.target_gain();
        if self.gain == target {
            return;
        }
        self.gain_frames += 1;
        let delta = self.gain_frames as f64 / self.volume_ramp_frames;
        self.gain = if target > self.gain_start {
            (self.gain_start + delta).min(target)
        } else {
            (self.gain_start - delta).max(target)
        };
    }

    #[inline]
    fn play_frame(&mut self, fade_in: usize) -> [f32; 2] {
        let target_f = self.target_ticks as f64;
        let error = (self.buf.buffered_ticks() as f64 - target_f) / target_f;
        self.smoothed_error += self.inv_host_rate * (error - self.smoothed_error);
        let target_corr =
            (CORRECTION_GAIN * self.smoothed_error).clamp(-MAX_CORRECTION, MAX_CORRECTION);
        let corr_delta =
            (target_corr - self.correction).clamp(-MAX_CORRECTION_STEP, MAX_CORRECTION_STEP);
        self.correction = (self.correction + corr_delta).clamp(-MAX_CORRECTION, MAX_CORRECTION);

        let pair1 = self.buf.get(0);
        let p1 = pair1.samples;
        let p0 = self.prev.unwrap_or(p1);
        let p2 = self.buf.get(1).samples;
        let p3 = self.buf.get(2).samples;
        let raw_l = catmull_rom(p0[0], p1[0], p2[0], p3[0], self.frac);
        let raw_r = catmull_rom(p0[1], p1[1], p2[1], p3[1], self.frac);

        let fade = if fade_in < self.fade_frames {
            self.state = State::Playing(fade_in + 1);
            fade_in as f64 / self.fade_frames as f64
        } else {
            1.0
        };
        let pre_vol = [raw_l * fade, raw_r * fade];
        self.last_frame = pre_vol;

        self.frac += self.ratios[usize::from(pair1.is_48k)] * (1.0 + self.correction);
        let advance = self.frac.floor() as usize;
        self.frac -= advance as f64;
        if advance > self.buf.len {
            self.buf.clear();
            self.frac = 0.0;
            self.prev = None;
        } else {
            for _ in 0..advance {
                if let Some(pair) = self.buf.pop_front() {
                    self.prev = Some(pair.samples);
                }
            }
        }

        [
            clamp_output(pre_vol[0] * self.gain),
            clamp_output(pre_vol[1] * self.gain),
        ]
    }

    #[inline]
    fn fade_out_frame(&mut self, fade_out: usize) -> [f32; 2] {
        let factor = (self.fade_frames - fade_out) as f64 / self.fade_frames as f64;
        self.state = if fade_out + 1 >= self.fade_frames {
            State::Waiting
        } else {
            State::FadingOut(fade_out + 1)
        };
        [
            clamp_output(self.last_frame[0] * factor * self.gain),
            clamp_output(self.last_frame[1] * factor * self.gain),
        ]
    }
}

#[inline]
fn catmull_rom(s0: i16, s1: i16, s2: i16, s3: i16, t: f64) -> f64 {
    let (y0, y1, y2, y3) = (
        f64::from(s0) * INV_I16_SCALE,
        f64::from(s1) * INV_I16_SCALE,
        f64::from(s2) * INV_I16_SCALE,
        f64::from(s3) * INV_I16_SCALE,
    );
    let a = 3.0 * (y1 - y2) + (y3 - y0);
    let b = 2.0 * (y0 - y1) + 3.0 * (y2 - y1) + (y2 - y3);
    let c = y2 - y0;
    let d = 2.0 * y1;
    0.5 * (((a * t + b) * t + c) * t + d)
}

#[inline]
fn clamp_output(sample: f64) -> f32 {
    let s = sample.clamp(-1.0, 1.0) as f32;
    if s == 0.0 { 0.0 } else { s }
}
