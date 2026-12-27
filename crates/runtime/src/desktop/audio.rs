use crate::AudioBlock;
use alchemii_audio::{Config, Stream};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, BufWriter, Write},
    path::Path,
};

#[derive(Clone, Copy)]
pub(super) struct Options {
    pub rate: u32,
    pub latency: u32,
    pub volume: f32,
    pub mute: bool,
    pub disabled: bool,
}

impl Default for Options {
    fn default() -> Self {
        let config = Config::default();
        Self {
            rate: config.host_rate,
            latency: config.latency_ms,
            volume: 1.0,
            mute: false,
            disabled: false,
        }
    }
}

impl Options {
    fn stream(self, rate: u32) -> Option<Stream> {
        let mut stream = Stream::new(Config {
            host_rate: rate,
            latency_ms: self.latency,
        })?;
        stream.set_volume(self.volume);
        stream.set_muted(self.mute);
        Some(stream)
    }
}

fn push(stream: &mut Stream, block: &AudioBlock) {
    stream.push(
        block.rate,
        &block.samples.map(|[right, left]| [left, right]),
    );
}

#[derive(Serialize)]
pub(super) struct WavReport {
    rate: u32,
    frames: u64,
    pcm_sha256: String,
    pairs_pushed: u64,
    drops: u64,
    underruns: u64,
    excerpt: Excerpt,
}

#[derive(Default, Serialize)]
struct Excerpt {
    first_frame: u64,
    frames: u64,
    peak: u16,
    nonzero_samples: u64,
}

pub(super) fn write_wav(
    path: &Path,
    options: Options,
    core_hz: u32,
    end: u64,
    blocks: &[AudioBlock],
) -> Result<WavReport, String> {
    let file = File::create(path).map_err(|err| format!("{}: {err}", path.display()))?;
    write_pcm(BufWriter::new(file), options, core_hz, end, blocks)
        .map_err(|err| format!("{}: {err}", path.display()))
}

fn write_pcm(
    mut writer: impl Write,
    options: Options,
    core_hz: u32,
    end: u64,
    blocks: &[AudioBlock],
) -> io::Result<WavReport> {
    let frames = frames_at(end, options.rate, core_hz);
    let max_frames = u128::from((u32::MAX - 36) / 4);
    if frames > max_frames {
        return Err(io::Error::other("audio WAV exceeds the RIFF size limit"));
    }
    let frames = frames as u64;
    let mut stream = options
        .stream(options.rate)
        .ok_or_else(|| io::Error::other("invalid WAV sample rate"))?;
    write_header(&mut writer, options.rate, frames as u32 * 4)?;
    let mut pcm = Pcm {
        writer,
        hash: Sha256::new(),
        excerpt: Excerpt::default(),
        written: 0,
        rate: options.rate,
    };
    if !options.disabled {
        for block in blocks.iter().take_while(|block| block.time < end) {
            let before = frames_at(block.time, options.rate, core_hz);
            pcm.fill_to(before as u64, &mut stream)?;
            push(&mut stream, block);
        }
    }
    pcm.fill_to(frames, &mut stream)?;
    pcm.writer.flush()?;
    if pcm.excerpt.frames == 0 {
        pcm.excerpt.frames = frames.min(u64::from(options.rate));
    }
    let stats = stream.stats();
    Ok(WavReport {
        rate: options.rate,
        frames,
        pcm_sha256: super::digest_hex(pcm.hash.finalize()),
        pairs_pushed: stats.pushed,
        drops: stats.dropped,
        underruns: stats.underruns,
        excerpt: pcm.excerpt,
    })
}

fn frames_at(cycle: u64, rate: u32, core_hz: u32) -> u128 {
    // Output sample zero is at guest cycle zero. Count samples strictly before this cycle.
    (u128::from(cycle) * u128::from(rate)).div_ceil(u128::from(core_hz))
}

fn write_header(writer: &mut impl Write, rate: u32, bytes: u32) -> io::Result<()> {
    writer.write_all(b"RIFF")?;
    writer.write_all(&(36 + bytes).to_le_bytes())?;
    writer.write_all(b"WAVEfmt ")?;
    writer.write_all(&16u32.to_le_bytes())?;
    writer.write_all(&1u16.to_le_bytes())?; // PCM
    writer.write_all(&2u16.to_le_bytes())?; // stereo
    writer.write_all(&rate.to_le_bytes())?;
    writer.write_all(&(rate * 4).to_le_bytes())?;
    writer.write_all(&4u16.to_le_bytes())?; // bytes per frame
    writer.write_all(&16u16.to_le_bytes())?;
    writer.write_all(b"data")?;
    writer.write_all(&bytes.to_le_bytes())
}

struct Pcm<W> {
    writer: W,
    hash: Sha256,
    excerpt: Excerpt,
    written: u64,
    rate: u32,
}

impl<W: Write> Pcm<W> {
    fn fill_to(&mut self, end: u64, stream: &mut Stream) -> io::Result<()> {
        let mut stereo = [0.0; 2048];
        let mut encoded = [0; 4096];
        while self.written < end {
            let frames = (end - self.written).min(1024) as usize;
            stream.fill(&mut stereo[..frames * 2]);
            for (index, (samples, bytes)) in stereo[..frames * 2]
                .as_chunks::<2>()
                .0
                .iter()
                .zip(encoded.as_chunks_mut::<4>().0)
                .enumerate()
            {
                let pair = [quantize(samples[0]), quantize(samples[1])];
                bytes[..2].copy_from_slice(&pair[0].to_le_bytes());
                bytes[2..].copy_from_slice(&pair[1].to_le_bytes());
                if self.excerpt.frames == 0 && pair != [0; 2] {
                    self.excerpt.first_frame = self.written + index as u64;
                }
                if (self.excerpt.frames != 0 || pair != [0; 2])
                    && self.excerpt.frames < u64::from(self.rate)
                {
                    self.excerpt.frames += 1;
                    for sample in pair {
                        self.excerpt.peak = self.excerpt.peak.max(sample.unsigned_abs());
                        self.excerpt.nonzero_samples += u64::from(sample != 0);
                    }
                }
            }
            self.writer.write_all(&encoded[..frames * 4])?;
            self.hash.update(&encoded[..frames * 4]);
            self.written += frames as u64;
        }
        Ok(())
    }
}

fn quantize(sample: f32) -> i16 {
    (sample * 32_768.0).round() as i16
}

#[cfg(feature = "window-shell")]
pub(super) mod device {
    use super::super::window::UiBridge;
    use super::{Options, push};
    use crate::AudioBlock;
    use cpal::{
        FromSample, Sample, SampleFormat, SizedSample,
        traits::{DeviceTrait, HostTrait, StreamTrait},
    };
    use crossbeam_queue::ArrayQueue;
    use alchemii_audio::Stream;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    };

    // 500 ms of blocks at the highest guest sample rate.
    const QUEUE_BLOCKS: usize = 3_000;
    // 20 ms of eight-pair blocks at 48 kHz.
    const LOW_WATER_BLOCKS: usize = 120;

    pub(in crate::desktop) type Queue = Arc<ArrayQueue<AudioBlock>>;

    pub(in crate::desktop) struct Output {
        _stream: cpal::Stream,
        pub queue: Queue,
        pub underruns: Option<Arc<AtomicU64>>,
        pub sound: Arc<LiveSound>,
    }

    /// Volume and mute that the output callback picks up while it plays.
    pub(in crate::desktop) struct LiveSound {
        volume: AtomicU32,
        mute: AtomicBool,
    }

    impl LiveSound {
        fn new(volume: f32, mute: bool) -> Self {
            Self {
                volume: AtomicU32::new(volume.to_bits()),
                mute: AtomicBool::new(mute),
            }
        }

        pub fn set(&self, volume: f32, mute: bool) {
            self.volume.store(volume.to_bits(), Ordering::Relaxed);
            self.mute.store(mute, Ordering::Relaxed);
        }

        fn get(&self) -> (f32, bool) {
            (
                f32::from_bits(self.volume.load(Ordering::Relaxed)),
                self.mute.load(Ordering::Relaxed),
            )
        }
    }

    pub(in crate::desktop) fn open(
        options: Options,
        bridge: &Arc<UiBridge>,
        count_underruns: bool,
    ) -> Result<Output, String> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or("no default audio output device")?;
        let format = device
            .default_output_config()
            .map_err(|err| err.to_string())?;
        let stream = options
            .stream(format.sample_rate().0)
            .ok_or("unsupported output sample rate")?;
        let queue = Arc::new(ArrayQueue::new(QUEUE_BLOCKS));
        let config = format.config();
        let underruns = count_underruns.then(Arc::<AtomicU64>::default);
        let sound = Arc::new(LiveSound::new(options.volume, options.mute));
        let callback = Callback {
            queue: Arc::clone(&queue),
            bridge: Arc::clone(bridge),
            underruns: underruns.clone(),
            sound: Arc::clone(&sound),
        };
        let output = match format.sample_format() {
            SampleFormat::I8 => make::<i8>(&device, &config, stream, callback),
            SampleFormat::I16 => make::<i16>(&device, &config, stream, callback),
            SampleFormat::I32 => make::<i32>(&device, &config, stream, callback),
            SampleFormat::I64 => make::<i64>(&device, &config, stream, callback),
            SampleFormat::U8 => make::<u8>(&device, &config, stream, callback),
            SampleFormat::U16 => make::<u16>(&device, &config, stream, callback),
            SampleFormat::U32 => make::<u32>(&device, &config, stream, callback),
            SampleFormat::U64 => make::<u64>(&device, &config, stream, callback),
            SampleFormat::F32 => make::<f32>(&device, &config, stream, callback),
            SampleFormat::F64 => make::<f64>(&device, &config, stream, callback),
            other => return Err(format!("unsupported output sample format {other:?}")),
        }
        .map_err(|err| err.to_string())?;
        output.play().map_err(|err| err.to_string())?;
        Ok(Output {
            _stream: output,
            queue,
            underruns,
            sound,
        })
    }

    struct Callback {
        queue: Queue,
        bridge: Arc<UiBridge>,
        underruns: Option<Arc<AtomicU64>>,
        sound: Arc<LiveSound>,
    }

    fn make<T: SizedSample + FromSample<f32>>(
        device: &cpal::Device,
        config: &cpal::StreamConfig,
        mut stream: Stream,
        Callback {
            queue,
            bridge,
            underruns,
            sound,
        }: Callback,
    ) -> Result<cpal::Stream, cpal::BuildStreamError> {
        let channels = usize::from(config.channels).max(1);
        let rate = config.sample_rate.0;
        let reported = AtomicBool::new(false);
        let mut stereo = [0.0; 2048];
        let mut applied = sound.get();
        device.build_output_stream(
            config,
            move |data: &mut [T], _| {
                // The stream ramps its gain, so a change from HOME doesn't click.
                let wanted = sound.get();
                if wanted != applied {
                    stream.set_volume(wanted.0);
                    stream.set_muted(wanted.1);
                    applied = wanted;
                }
                // Bounded even when the guest keeps writing faster than the host consumes.
                let queued = queue.len();
                for _ in 0..queued {
                    let Some(block) = queue.pop() else { break };
                    push(&mut stream, &block);
                }
                let drained = queued >= LOW_WATER_BLOCKS && queue.len() < LOW_WATER_BLOCKS;
                for output in data.chunks_mut(1024 * channels) {
                    let frames = output.len() / channels;
                    stream.fill(&mut stereo[..frames * 2]);
                    super::super::ui_audio::add_overlay(&mut stereo[..frames * 2], rate);
                    for (frame, pair) in output
                        .chunks_exact_mut(channels)
                        .zip(stereo.as_chunks::<2>().0.iter())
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
                if let Some(count) = &underruns {
                    count.store(stream.stats().underruns, Ordering::Relaxed);
                }
                if drained {
                    bridge.wake_guest();
                }
            },
            move |error| {
                if !reported.swap(true, Ordering::Relaxed) {
                    eprintln!("audio output: {error}");
                }
            },
            None,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_replays_guest_timed_blocks_in_stereo() {
        let mut wav = Vec::new();
        let blocks: Vec<_> = (0..6_000)
            .step_by(16)
            .map(|time| AudioBlock {
                time,
                rate: 48_000,
                samples: [[-8000, 16000]; 8],
            })
            .collect();
        let options = Options {
            rate: 44_100,
            latency: 20,
            ..Options::default()
        };
        let report = write_pcm(&mut wav, options, 96_000, 6_000, &blocks).unwrap();
        assert_eq!(report.frames, 2757);
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[24..28], &44_100u32.to_le_bytes());
        assert_eq!(&wav[40..44], &11028u32.to_le_bytes());
        let data = &wav[44..];
        assert_eq!(data.len(), 11028);
        assert!(data[..875 * 4].iter().all(|&sample| sample == 0));
        assert_eq!(&data[2000 * 4..][..2], &16000i16.to_le_bytes());
        assert_eq!(&data[2000 * 4 + 2..][..2], &(-8000i16).to_le_bytes());
        assert_eq!(report.excerpt.peak, 16000);
        let mut replay = Vec::new();
        let repeated = write_pcm(&mut replay, options, 96_000, 6_000, &blocks).unwrap();
        assert_eq!(report.pcm_sha256, repeated.pcm_sha256);
        assert_eq!(wav, replay);
        let mut silent = Vec::new();
        let mute = Options {
            mute: true,
            ..options
        };
        let report = write_pcm(&mut silent, mute, 96_000, 6_000, &blocks).unwrap();
        assert_eq!(report.excerpt.peak, 0);
        assert!(silent[44..].iter().all(|&sample| sample == 0));
    }
}
