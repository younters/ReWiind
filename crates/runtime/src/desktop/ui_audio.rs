//! The shell's own sounds. The home menu has no game, so it opens the default output itself
//! ([`open`]); in a game's process the shell's sound is added to the game's running stream
//! ([`overlay`]), after the game's samples are final and without touching their timing.

use cpal::{
    BufferSize, FromSample, Sample, SampleFormat, SizedSample, StreamConfig, SupportedBufferSize,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicBool, Ordering},
};

/// Frames per second a source renders at.
pub const RATE: u32 = 48_000;
/// The buffer asked of the device: about 11 ms, so a press is heard at once.
const FRAMES: u32 = 512;
const BLOCK: usize = 256;

/// Adds its next frames to a silent block of any length. Runs on the audio thread.
pub type Source = Box<dyn FnMut(&mut [[f32; 2]]) + Send>;

/// A source at the device's rate.
struct Rated {
    source: Source,
    block: Vec<[f32; 2]>,
    used: usize,
    /// The last four source frames, and the position between the middle two.
    near: [[f32; 2]; 4],
    at: f64,
}

impl Rated {
    fn new(source: Source) -> Self {
        Self {
            source,
            block: vec![[0.0; 2]; BLOCK],
            used: BLOCK,
            near: [[0.0; 2]; 4],
            at: 0.0,
        }
    }

    fn pull(&mut self) -> [f32; 2] {
        if self.used == BLOCK {
            self.block.fill([0.0; 2]);
            (self.source)(&mut self.block);
            self.used = 0;
        }
        self.used += 1;
        self.block[self.used - 1]
    }

    /// Adds interleaved stereo frames at `rate`.
    fn add(&mut self, out: &mut [f32], rate: u32) {
        let step = f64::from(RATE) / f64::from(rate.max(1));
        for frame in out.as_chunks_mut::<2>().0 {
            let wanted = if rate == RATE {
                self.pull()
            } else {
                self.at += step;
                while self.at >= 1.0 {
                    self.at -= 1.0;
                    self.near.rotate_left(1);
                    self.near[3] = self.pull();
                }
                let x = self.at as f32;
                std::array::from_fn(|side| {
                    let [a, b, c, d] = self.near.map(|frame| frame[side]);
                    // Catmull-Rom.
                    b + 0.5
                        * x
                        * (c - a
                            + x * (2.0 * a - 5.0 * b + 4.0 * c - d + x * (3.0 * (b - c) + d - a)))
                })
            };
            for (out, wanted) in frame.iter_mut().zip(wanted) {
                *out = (*out + wanted).clamp(-1.0, 1.0);
            }
        }
    }
}

static OVERLAY: Mutex<Option<Rated>> = Mutex::new(None);

/// Mixes `source` into the running game's output from now on; `None` ends it. Without a game
/// output (no device, or `--no-audio`) it stays silent.
pub fn overlay(source: Option<Source>) {
    let old = std::mem::replace(
        &mut *OVERLAY.lock().unwrap_or_else(PoisonError::into_inner),
        source.map(Rated::new),
    );
    drop(old);
}

/// A shell sound source is mixed into the game's output now.
pub fn overlaid() -> bool {
    OVERLAY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_some()
}

/// The game's output callback adds the shell's sound here. It never waits: while the shell
/// swaps sources it goes without for one block.
pub(super) fn add_overlay(out: &mut [f32], rate: u32) {
    if let Ok(mut overlay) = OVERLAY.try_lock()
        && let Some(overlay) = &mut *overlay
    {
        overlay.add(out, rate);
    }
}

/// An open output device, closed when dropped. It stays on the thread that opened it.
pub struct Output {
    _stream: cpal::Stream,
    failed: Arc<AtomicBool>,
}

impl Output {
    /// The device went away.
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }
}

/// Opens the default output device for `source` alone.
pub fn open(source: Source) -> Result<Output, String> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or("no default audio output device")?;
    let format = device
        .default_output_config()
        .map_err(|error| error.to_string())?;
    let mut config = format.config();
    if let SupportedBufferSize::Range { min, max } = format.buffer_size()
        && min <= max
    {
        config.buffer_size = BufferSize::Fixed(FRAMES.clamp(*min, *max));
    }
    // A device may refuse a size it reports, so the source has to survive a second try.
    let source = Arc::new(Mutex::new(Rated::new(source)));
    let make = |config: &StreamConfig| {
        let source = Arc::clone(&source);
        match format.sample_format() {
            SampleFormat::I16 => start::<i16>(&device, config, source),
            SampleFormat::I32 => start::<i32>(&device, config, source),
            SampleFormat::U16 => start::<u16>(&device, config, source),
            SampleFormat::F32 => start::<f32>(&device, config, source),
            other => Err(format!("unsupported output sample format {other:?}")),
        }
    };
    make(&config).or_else(|_| {
        config.buffer_size = BufferSize::Default;
        make(&config)
    })
}

fn start<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &StreamConfig,
    source: Arc<Mutex<Rated>>,
) -> Result<Output, String> {
    let channels = usize::from(config.channels).max(1);
    let rate = config.sample_rate.0;
    let failed = Arc::new(AtomicBool::new(false));
    let report = Arc::clone(&failed);
    let mut stereo = [0.0; BLOCK * 2];
    let stream = device
        .build_output_stream(
            config,
            move |data: &mut [T], _| {
                // Only this callback locks it once the stream runs.
                let mut source = source.lock().unwrap_or_else(PoisonError::into_inner);
                for output in data.chunks_mut(BLOCK * channels) {
                    let frames = output.len() / channels;
                    let stereo = &mut stereo[..frames * 2];
                    stereo.fill(0.0);
                    source.add(stereo, rate);
                    for (frame, pair) in output
                        .chunks_exact_mut(channels)
                        .zip(stereo.as_chunks::<2>().0)
                    {
                        if channels == 1 {
                            frame[0] = Sample::from_sample((pair[0] + pair[1]) * 0.5);
                        } else {
                            frame[0] = Sample::from_sample(pair[0]);
                            frame[1] = Sample::from_sample(pair[1]);
                            frame[2..].fill(T::EQUILIBRIUM);
                        }
                    }
                    output[frames * channels..].fill(T::EQUILIBRIUM);
                }
            },
            move |_| report.store(true, Ordering::Relaxed),
            None,
        )
        .map_err(|error| error.to_string())?;
    stream.play().map_err(|error| error.to_string())?;
    Ok(Output {
        _stream: stream,
        failed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1 kHz tone at any device rate keeps its pitch and level, and adds to what is there.
    #[test]
    fn a_source_plays_at_the_devices_rate() {
        for rate in [44_100, 48_000, 96_000] {
            let mut n = 0u32;
            let mut rated = Rated::new(Box::new(move |out| {
                for frame in out {
                    let x = f64::from(n) * 1000.0 / f64::from(RATE) * std::f64::consts::TAU;
                    *frame = [x.sin() as f32 * 0.25; 2];
                    n += 1;
                }
            }));
            let mut out = vec![0.5; rate as usize * 2];
            rated.add(&mut out, rate);
            let left: Vec<f32> = out.chunks(2).skip(8).map(|f| f[0] - 0.5).collect();
            let peak = left.iter().fold(0.0f32, |a, b| a.max(b.abs()));
            assert!((peak - 0.25).abs() < 0.003, "{rate}: {peak}");
            let rises = left
                .windows(2)
                .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
                .count();
            assert!((998..=1001).contains(&rises), "{rate}: {rises}");
        }
    }

    #[test]
    fn the_overlay_adds_to_game_audio_only_while_set() {
        let mut game = [0.25; 8];
        add_overlay(&mut game, RATE);
        assert_eq!(game, [0.25; 8]);
        overlay(Some(Box::new(|out| out.fill([0.5, -0.5]))));
        add_overlay(&mut game, RATE);
        assert_eq!(game, [0.75, -0.25, 0.75, -0.25, 0.75, -0.25, 0.75, -0.25]);
        overlay(None);
        add_overlay(&mut game, RATE);
        assert_eq!(game[0], 0.75);
    }

    /// Opens this machine's output with a source of zeros, so nothing is audible:
    /// `cargo test -p alchemii-runtime --features window-shell -- --ignored silent --nocapture`.
    #[test]
    #[ignore = "opens the audio device"]
    fn silent_device_asks_for_frames_in_time() {
        let (send, receive) = std::sync::mpsc::channel();
        let began = std::time::Instant::now();
        let output = open(Box::new(move |_| {
            let _ = send.send(began.elapsed());
        }))
        .unwrap();
        println!("open took {:?}", began.elapsed());
        std::thread::sleep(std::time::Duration::from_secs(2));
        assert!(!output.failed());
        drop(output);
        let calls: Vec<_> = receive.iter().collect();
        let rate = (calls.len() * BLOCK) as f64 / (calls[calls.len() - 1] - calls[0]).as_secs_f64();
        let longest = calls.windows(2).map(|w| w[1] - w[0]).max();
        println!(
            "first frames after {:?}, {rate:.0} frames/s, longest wait {longest:?}",
            calls[0]
        );
        assert!((rate - f64::from(RATE)).abs() < 2_500.0, "{rate}");
    }
}
