//! AX list execution for play mode (spec 02c sections 4 and 8).

use super::{
    FRAME_SAMPLES, Planes, Revision, SliceTiming, command, decode_slice, export_planes,
    mix_channels, mix_early_channels, seed_planes, stereo_output,
};
use crate::hw::Context;
use alchemii_accelerator::Memory;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::OnceLock;

const PLANE_BYTES: usize = FRAME_SAMPLES * 4;

#[derive(Clone, Default, Deserialize, Serialize)]
pub(in crate::hw::dsp) struct Ax {
    pub size: Option<u16>,
    previous_voice: Option<[i16; 32]>,
    #[serde(default)]
    limiter: Limiter,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(in crate::hw::dsp::hle) struct Limiter {
    gain: u32,
    remaining: u16,
}

impl Limiter {
    pub(in crate::hw::dsp::hle) fn apply<const N: usize>(
        &mut self,
        main: &mut [[i32; N]],
        threshold: u16,
        release: u16,
    ) {
        const UNITY: u32 = 1 << 16;
        let peak = main
            .iter()
            .flatten()
            .map(|sample| sample.unsigned_abs())
            .max()
            .unwrap_or(0);
        if peak > u32::from(threshold) {
            let limit = ((u64::from(threshold) << 16) / u64::from(peak)) as u32;
            self.gain = if self.remaining == 0 {
                limit
            } else {
                self.gain.min(limit)
            };
            self.remaining = release;
        } else if self.remaining != 0 {
            self.gain += (UNITY - self.gain.min(UNITY)).div_ceil(u32::from(self.remaining));
            self.remaining -= 1;
        } else {
            return;
        }
        for sample in main.iter_mut().flatten() {
            *sample = ((i64::from(*sample) * i64::from(self.gain.min(UNITY))) >> 16) as i32;
        }
    }
}

pub(in crate::hw::dsp::hle) fn address(words: &[u16]) -> u32 {
    (u32::from(words[0]) << 16) | u32::from(words[1])
}

pub(in crate::hw::dsp::hle) fn read<'a>(
    cx: &'a mut Context<'_>,
    address: u32,
    size: usize,
) -> Result<&'a [u8], &'static str> {
    if address & 3 != 0 {
        return Err("unaligned read");
    }
    cx.read_dma_ram(address & cx.main_address_mask(), size)
        .ok_or("unmapped read")
}

pub(in crate::hw::dsp::hle) fn write(
    cx: &mut Context<'_>,
    address: u32,
    bytes: &[u8],
) -> Result<(), &'static str> {
    if address & 3 != 0 {
        return Err("unaligned write");
    }
    cx.write_ram(address & cx.main_address_mask(), bytes)
        .then_some(())
        .ok_or("unmapped write")
}

pub(in crate::hw::dsp::hle) fn plane_bytes(plane: &[i32]) -> Vec<u8> {
    plane.iter().flat_map(|value| value.to_be_bytes()).collect()
}

pub(in crate::hw::dsp::hle) fn plane_words(bytes: &[u8]) -> impl Iterator<Item = i32> + '_ {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| i32::from_be_bytes(*word))
}

fn add_planes(planes: &mut [[i32; FRAME_SAMPLES]], bytes: &[u8]) {
    for (dest, value) in planes.iter_mut().flatten().zip(plane_words(bytes)) {
        *dest = dest.saturating_add(value);
    }
}

fn play_mix(
    revision: Revision,
    planes: &mut Planes,
    slice: usize,
    voice: &mut [u16],
    left: &[i16; 32],
    right: &[i16; 32],
) {
    match revision {
        Revision::Early => mix_early_channels(planes, slice, voice, left, right),
        Revision::Later => {
            let select = voice[6];
            let routing = [
                (0x0001, 0x0008),
                (0x0002, 0x0008),
                (0x0004, 0x0008),
                (0x0010, 0x0040),
                (0x0020, 0x0040),
                (0x0080, 0x0100),
                (0x0200, 0x0800),
                (0x0400, 0x0800),
                (0x1000, 0x2000),
            ];
            mix_channels(
                planes,
                slice,
                voice,
                left,
                right,
                routing.map(|(enable, ramp)| (select & enable != 0, select & ramp != 0)),
            );
        }
    }
}

impl Ax {
    fn render_voice(
        &mut self,
        revision: Revision,
        cx: &mut Context<'_>,
        memory: &mut dyn Memory,
        planes: &mut Planes,
        voice: &mut [u16],
        note: &mut impl FnMut(String),
    ) -> Result<(), &'static str> {
        let update_count: usize = voice[0x22..0x27].iter().copied().map(usize::from).sum();
        if update_count > 32 {
            return Err("slice update count");
        }
        if voice[7] == 0 && voice[0x1b] == 0 && update_count == 0 {
            return Ok(());
        }
        let mut updates = [0; 64];
        if update_count != 0 {
            for (dest, word) in updates.iter_mut().zip(
                read(cx, address(&voice[0x27..]), update_count * 4)?
                    .as_chunks::<2>()
                    .0,
            ) {
                *dest = u16::from_be_bytes(*word);
            }
        }
        static COEF: OnceLock<Vec<u16>> = OnceLock::new();
        let coefficients = COEF.get_or_init(|| alchemii_dsp::Core::new().coefficients().to_vec());
        let mut records = updates.as_chunks::<2>().0;
        let mut history = [0; 32];
        let mut active = false;
        let mut delay_buffer = None;
        for slice in 0..5 {
            let (applied, rest) = records
                .split_at_checked(usize::from(voice[0x22 + slice]))
                .ok_or("slice update count")?;
            records = rest;
            for &[index, value] in applied {
                if let Some(word) = voice.get_mut(usize::from(index)) {
                    *word = value;
                } else {
                    note(format!("AX update word {index:#04x}"));
                }
            }

            let delayed = voice[0x1b] != 0;
            if delayed {
                let address = address(&voice[0x1c..]);
                if delay_buffer != Some(address) {
                    let bytes = read(cx, address, 64)?.as_chunks::<2>().0;
                    history = std::array::from_fn(|i| i16::from_be_bytes(bytes[i]));
                    delay_buffer = Some(address);
                }
            }
            if voice[7] == 0 {
                continue;
            }
            let samples = decode_slice(
                voice,
                memory,
                coefficients,
                &mut SliceTiming::default(),
                Some(revision),
            )
            .ok_or("voice source or converter")?;
            if delayed {
                let channels: [[i16; 32]; 2] = std::array::from_fn(|side| {
                    let position = usize::from(voice[0x1e + side]).min(32);
                    std::array::from_fn(|i| {
                        let k = i + position;
                        if k < 32 { history[k] } else { samples[k - 32] }
                    })
                });
                play_mix(revision, planes, slice, voice, &channels[0], &channels[1]);
                for side in 0..2 {
                    let target = voice[0x20 + side];
                    let position = &mut voice[0x1e + side];
                    *position = match (*position).cmp(&target) {
                        std::cmp::Ordering::Less => *position + 1,
                        std::cmp::Ordering::Greater => *position - 1,
                        std::cmp::Ordering::Equal => *position,
                    };
                }
            } else {
                play_mix(revision, planes, slice, voice, &samples, &samples);
            }
            history = samples;
            active = true;
        }
        if active {
            self.previous_voice = Some(history);
        }
        if let Some(address) = delay_buffer {
            if let Some(samples) = self.previous_voice {
                let bytes: Vec<_> = samples.into_iter().flat_map(i16::to_be_bytes).collect();
                write(cx, address, &bytes)?;
            } else {
                write(cx, address, &plane_bytes(&planes[0][..16]))?;
            }
        }
        Ok(())
    }

    fn voices(
        &mut self,
        revision: Revision,
        cx: &mut Context<'_>,
        memory: &mut dyn Memory,
        planes: &mut Planes,
        mut next: u32,
        note: &mut impl FnMut(String),
    ) -> Result<(), &'static str> {
        let words = match revision {
            Revision::Early => 96,
            Revision::Later => 98,
        };
        let mut visited = BTreeSet::new();
        while next != 0 {
            let current = next & cx.main_address_mask();
            if !visited.insert(current) {
                return Err("cyclic voice chain");
            }
            let mut voice = [0; 98];
            let voice = &mut voice[..words];
            for (dest, word) in voice
                .iter_mut()
                .zip(read(cx, current, words * 2)?.as_chunks::<2>().0)
            {
                *dest = u16::from_be_bytes(*word);
            }
            next = address(voice);
            let mut mixed = *planes;
            if let Err(reason) = self.render_voice(revision, cx, memory, &mut mixed, voice, note) {
                note(format!("AX voice: {reason}"));
                continue;
            }
            *planes = mixed;
            next = address(voice);
            let bytes: Vec<_> = voice.iter().flat_map(|word| word.to_be_bytes()).collect();
            write(cx, current, &bytes)?;
        }
        Ok(())
    }

    pub(in crate::hw::dsp) fn render(
        &mut self,
        later: bool,
        cx: &mut Context<'_>,
        memory: &mut dyn Memory,
        mut segment: u32,
        mut length: u16,
        mut note: impl FnMut(String),
    ) {
        let revision = if later {
            Revision::Later
        } else {
            Revision::Early
        };
        let mut planes = [[0; FRAME_SAMPLES]; 9];
        let mut voice = 0;
        let mut visited = BTreeSet::new();
        'segments: loop {
            if !visited.insert((segment & cx.main_address_mask(), length)) {
                note("AX cyclic continuation".into());
                return;
            }
            let Ok(bytes) = read(cx, segment, usize::from(length).next_multiple_of(4)) else {
                note("AX unmapped list".into());
                return;
            };
            let words: Vec<_> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|word| u16::from_be_bytes(*word))
                .collect();
            let mut rest = words.as_slice();
            while let Some(&next) = rest.first() {
                let decoded = match next {
                    0x08 => rest[1..]
                        .split_at_checked(10)
                        .map(|(operands, tail)| (next, operands, tail)),
                    0x0a..=0x0c => Some((next, &rest[1..1], &rest[1..])),
                    _ => command(revision, rest),
                };
                let Some((opcode, operands, tail)) = decoded else {
                    note(format!(
                        "AX command {next:#04x}: unknown layout or truncated operands"
                    ));
                    return;
                };
                rest = tail;
                match opcode {
                    0x0f => return,
                    0x0d if operands[2] >= 32 && operands[2].is_multiple_of(32) => {
                        segment = address(operands);
                        length = operands[2];
                        continue 'segments;
                    }
                    0x08 | 0x0d => note(format!("AX command {opcode:#04x}: uncovered operands")),
                    0x0a..=0x0c => {}
                    0x12 => self
                        .limiter
                        .apply(&mut planes[..2], operands[0], operands[1]),
                    0x02 => voice = address(operands),
                    0x03 => {
                        if let Err(reason) =
                            self.voices(revision, cx, memory, &mut planes, voice, &mut note)
                        {
                            note(format!("AX command 0x03: {reason}"));
                        }
                    }
                    _ => {
                        if let Err(reason) = plane_command(opcode, operands, cx, &mut planes) {
                            note(format!("AX command {opcode:#04x}: {reason}"));
                        }
                    }
                }
            }
            note("AX missing list end".into());
            return;
        }
    }
}

fn plane_command(
    opcode: u16,
    operands: &[u16],
    cx: &mut Context<'_>,
    planes: &mut Planes,
) -> Result<(), &'static str> {
    let pointer = address(operands);
    match opcode {
        0 => {
            *planes = seed_planes(
                read(cx, pointer, 64)?
                    .try_into()
                    .expect("fixed-width slice"),
            )
        }
        1 => {
            let input = read(cx, pointer, 9 * PLANE_BYTES)?;
            for (i, (dest, value)) in planes
                .iter_mut()
                .flatten()
                .zip(plane_words(input))
                .enumerate()
            {
                let gain = i64::from(operands[2 + i / (FRAME_SAMPLES * 3)]);
                let sum = i64::from(*dest) + ((i64::from(value) * gain) >> 15);
                *dest = sum.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            }
        }
        4 | 5 => {
            write(cx, pointer, &export_planes(planes, usize::from(opcode - 3)))?;
            add_planes(
                &mut planes[..3],
                read(cx, address(&operands[2..]), 3 * PLANE_BYTES)?,
            );
        }
        6 => write(cx, pointer, &export_planes(planes, 0))?,
        7 | 0x11 => {
            let input = read(cx, pointer, PLANE_BYTES)?;
            for (i, value) in plane_words(input).enumerate() {
                planes[0][i] = if opcode == 7 {
                    value
                } else {
                    value.saturating_neg()
                };
                planes[1][i] = value;
                planes[2][i] = 0;
            }
        }
        9 => add_planes(&mut planes[..3], read(cx, pointer, 3 * PLANE_BYTES)?),
        0x0e => {
            let stereo = address(&operands[2..]);
            write(cx, pointer, &plane_bytes(&planes[2]))?;
            let pcm = stereo_output(&planes[0], &planes[1]);
            for (slice, bytes) in pcm.as_chunks::<128>().0.iter().enumerate() {
                write(cx, stereo.wrapping_add(slice as u32 * 128), bytes)?;
            }
        }
        0x10 => {
            let send: Vec<_> = planes[6..8]
                .iter()
                .flatten()
                .flat_map(|v| v.to_be_bytes())
                .collect();
            write(cx, pointer, &send)?;
            let input = read(cx, address(&operands[2..]), 2 * PLANE_BYTES)?;
            for (i, value) in plane_words(input).enumerate() {
                let (channel, sample) = (i / FRAME_SAMPLES, i % FRAME_SAMPLES);
                planes[6 + channel][sample] = value;
                let main = &mut planes[channel][sample];
                *main = if channel == 0 {
                    main.saturating_add(value)
                } else {
                    main.saturating_sub(value)
                };
            }
        }
        0x13 => {
            write(cx, pointer, &export_planes(planes, 1))?;
            write(cx, address(&operands[2..]), &plane_bytes(&planes[8]))?;
            for (i, plane) in [0, 1, 6, 7].into_iter().enumerate() {
                let pointer = address(&operands[4 + i * 2..]);
                add_planes(&mut planes[plane..=plane], read(cx, pointer, PLANE_BYTES)?);
            }
        }
        _ => unreachable!("decoded plane command {opcode:#04x}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Source(Vec<u8>);

    impl Memory for Source {
        fn read(&self, address: u32) -> u8 {
            self.0[address as usize]
        }

        fn write(&mut self, _: u32, _: u8) {
            unreachable!()
        }
    }

    #[test]
    fn later_ax_skips_ten_operands_and_limits_only_the_stereo_planes() {
        let mut machine =
            crate::Machine::new(crate::Config::new(crate::Profile::GameCube), crate::NullBus);
        machine.attach_gamecube(
            crate::HardwareConfig::default(),
            vec![],
            None,
            crate::hw::SilentHost,
        );
        machine.hardware_operation(0, |_, cx| {
            let mut seeds = [0; 64];
            seeds[..4].copy_from_slice(&2000_i32.to_be_bytes());
            seeds[6..10].copy_from_slice(&(-4000_i32).to_be_bytes());
            seeds[12..16].copy_from_slice(&3000_i32.to_be_bytes());
            assert!(cx.write_ram(0x1000, &seeds));
            let mut list: Vec<u16> = vec![0, 0, 0x1000, 8];
            list.extend([0x0f; 10]);
            list.extend([
                0x0a, 0x0b, 0x0c, 0x12, 1000, 2, 0, 0, 0x0e, 0, 0x3000, 0, 0x4000, 0x0f,
            ]);
            let mut bytes: Vec<_> = list.into_iter().flat_map(u16::to_be_bytes).collect();
            let length = bytes.len().next_multiple_of(4);
            bytes.resize(length, 0);
            assert!(cx.write_ram(0x2000, &bytes));
            let mut audio = Ax::default();
            let mut notes = Vec::new();
            audio.render(
                true,
                cx,
                &mut Source(Vec::new()),
                0x2000,
                length as u16,
                |note| notes.push(note),
            );
            assert_eq!(notes, ["AX command 0x08: uncovered operands"]);
            assert_eq!(cx.read_ram(0x3000, 4), Some(&3000_i32.to_be_bytes()[..]));
            assert_eq!(cx.read_ram(0x4000, 4), Some(&[0xfc, 0x18, 0x01, 0xf4][..]));
            let mut quiet = [[512; FRAME_SAMPLES]; 2];
            audio.limiter.apply(&mut quiet, 1000, 2);
            assert_eq!(quiet[0][0], 320);
            let mut next = [[512; FRAME_SAMPLES]; 2];
            audio.limiter.apply(&mut next, 1000, 2);
            assert_eq!(next[0][0], 512);
        });
    }

    #[test]
    fn pcm_tone_preserves_pitch_volume_and_routing() {
        let tone =
            |i| (8192.0 * (f64::from(i) * std::f64::consts::TAU / 32.0).sin()).round() as i16;
        let mut source = Source((0..512).flat_map(|i| tone(i).to_be_bytes()).collect());
        for (revision, routing) in [(Revision::Early, 8), (Revision::Later, 9)] {
            for ratio in [0x8000_u32, 0x10000] {
                for step in [0, 32] {
                    let mut planes = [[0; FRAME_SAMPLES]; 9];
                    let mut voice = [0; 98];
                    voice[4] = 1;
                    voice[6] = routing;
                    voice[7] = 1;
                    voice[9] = 0x4000;
                    voice[0x0a] = step;
                    voice[0x32] = 0x7fff;
                    voice[0x38] = 0x000a;
                    voice[0x3c] = 511;
                    voice[0x4f] = 0x0800;
                    voice[0x53] = (ratio >> 16) as u16;
                    voice[0x54] = ratio as u16;
                    for slice in 0..5 {
                        let samples = decode_slice(
                            &mut voice,
                            &mut source,
                            &[],
                            &mut SliceTiming::default(),
                            Some(revision),
                        )
                        .unwrap();
                        play_mix(revision, &mut planes, slice, &mut voice, &samples, &samples);
                    }
                    let output = &planes[0][2..];
                    let peaks: Vec<_> = output
                        .windows(3)
                        .enumerate()
                        .filter_map(|(i, x)| {
                            (x[1] >= x[0] && x[1] > x[2] && x[1] > 1000).then_some(i)
                        })
                        .collect();
                    let period =
                        (peaks[peaks.len() - 1] - peaks[0]) as f64 / (peaks.len() - 1) as f64;
                    let expected_period = 32.0 * 65536.0 / f64::from(ratio);
                    assert!((period / expected_period - 1.0).abs() < 0.01);
                    let error: f64 = output
                        .iter()
                        .enumerate()
                        .map(|(i, &actual)| {
                            let position = (i + 2) as f64 * f64::from(ratio) / 65536.0;
                            let expected = 8192.0
                                * (position * std::f64::consts::TAU / 32.0).sin()
                                * f64::from(0x4000 + step * (i as u16 + 2))
                                / 32768.0;
                            f64::from(actual).powi(2) - expected.powi(2)
                        })
                        .sum();
                    let expected_power = f64::from(4096_i32.pow(2)) * 0.5 * output.len() as f64;
                    assert!(error.abs() / expected_power < 0.24, "{error}");
                    assert!(planes[1..].iter().flatten().all(|&sample| sample == 0));
                    assert_eq!(voice[9], 0x4000 + step * 160);
                    assert_eq!(voice[0x3e], ((ratio * 160) >> 16) as u16);
                }
            }
        }
    }

    #[test]
    fn aux_callback_can_scale_a_published_send_into_the_next_main_mix() {
        let mut machine =
            crate::Machine::new(crate::Config::new(crate::Profile::GameCube), crate::NullBus);
        machine.attach_gamecube(
            crate::HardwareConfig::default(),
            vec![],
            None,
            crate::hw::SilentHost,
        );
        machine.hardware_operation(0, |_, cx| {
            for (revision, routing) in [(Revision::Early, 1), (Revision::Later, 0x0010)] {
                let mut planes = [[0; FRAME_SAMPLES]; 9];
                let mut voice = [0; 98];
                voice[6] = routing;
                voice[0x0d] = 0x8000;
                for slice in 0..5 {
                    play_mix(
                        revision,
                        &mut planes,
                        slice,
                        &mut voice,
                        &[4096; 32],
                        &[0; 32],
                    );
                }
                let args = [0, 0x1000, 0, 0x2000];
                assert!(cx.write_ram(0x2000, &[0; 3 * PLANE_BYTES]));
                plane_command(4, &args, cx, &mut planes).unwrap();
                assert_eq!(planes[0], [0; FRAME_SAMPLES]);
                let send = cx.read_ram(0x1000, 3 * PLANE_BYTES).unwrap();
                let scaled: Vec<_> = plane_words(send)
                    .flat_map(|value| (value / 4).to_be_bytes())
                    .collect();
                assert!(cx.write_ram(0x2000, &scaled));
                plane_command(4, &args, cx, &mut planes).unwrap();
                assert_eq!(planes[0], [1024; FRAME_SAMPLES]);
                assert_eq!(planes[1], [0; FRAME_SAMPLES]);
            }
        });
    }

    #[test]
    fn adpcm_uses_both_predictor_terms() {
        use alchemii_accelerator::Accelerator;
        let mut source = Source(vec![0x02, 0x78, 0x13, 0x42, 0x7e, 0x05, 0x65, 0x10]);
        let mut decoder = Accelerator::default();
        decoder.write(0xffd7, 15, &mut source);
        decoder.write(0xffa0, 1024, &mut source);
        decoder.write(0xffa1, (-256_i16) as u16, &mut source);
        decoder.write(0xffdb, 80, &mut source);
        decoder.write(0xffdc, 35, &mut source);
        let mut previous = [80_i32, 35];
        for code in [7, -8, 1, 3, 4, 2, 7, -2, 0, 5, 6, 5, 1, 0] {
            let expected = ((code * 8192 + previous[0] * 1024 - previous[1] * 256 + 1024) >> 11)
                .clamp(-32768, 32767);
            assert_eq!(i32::from(decoder.read(0xffdd, &source).0 as i16), expected);
            previous = [expected, previous[0]];
        }
    }
}
