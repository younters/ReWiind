//! Wii AX lists and mixing (02c §8.6).

use super::{
    Revision, SliceTiming, decode_samples,
    play::{Limiter, address, plane_bytes, plane_words, read, write},
    ramp_planes,
};
use crate::hw::Context;
use alchemii_accelerator::Memory;
use serde::{Deserialize, Serialize};
use std::{cell::RefCell, collections::BTreeSet, sync::OnceLock};

pub(in crate::hw::dsp::hle) const FRAME: usize = 96;
const PLANE_BYTES: usize = FRAME * 4;
const VOICE_WORDS: usize = 155;
const MAX_TRANSFER_WORDS: usize = 160;
const REMOTE_SAMPLES: usize = 18;
const UNITY: u16 = 0x8000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(in crate::hw::dsp) enum Numbering {
    Old,
    NewFixedVolume,
    New,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(in crate::hw::dsp) struct Abi {
    pub numbering: Numbering,
    pub voice_bytes: u16,
    pub updates: bool,
    pub biquad: bool,
    pub seed_bytes: u16,
    pub sync: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::hw::dsp::hle) enum Command {
    Seed,
    Add,
    SubtractLeft,
    Split,
    SetVoice,
    Voices,
    Aux(usize),
    AuxDolby(usize),
    Compressor,
    Output(bool),
    Remote,
    End,
}

impl Numbering {
    pub(in crate::hw::dsp::hle) fn decode(self, opcode: u16) -> Option<(Command, usize)> {
        use Command::*;
        let old = self == Self::Old;
        let volume = usize::from(self == Self::New);
        Some(match opcode {
            0 => (Seed, 2),
            1 => (Add, 2),
            2 => (SubtractLeft, 2),
            3 => (Split, 2),
            4 if old => (SetVoice, 2),
            opcode => match opcode - u16::from(old) {
                4 => (Voices, if old { 0 } else { 2 }),
                n @ 5..=7 => (Aux(1 + usize::from(n - 5)), 5),
                n @ 8..=9 => (AuxDolby(1 + usize::from(n - 8)), 13),
                10 => (Compressor, 4),
                n @ 11..=12 => (Output(n == 12), 4 + volume),
                13 => (Remote, 8),
                14 => (End, 0),
                _ => return None,
            },
        })
    }

    pub(in crate::hw::dsp::hle) fn opcode(self, new: u16) -> u16 {
        new + u16::from(new >= 4 && self == Self::Old)
    }
}

impl Abi {
    fn stored_words(self) -> usize {
        usize::from(self.voice_bytes).next_multiple_of(4) / 2
    }

    pub fn valid(self) -> bool {
        let words = self.voice_index(VOICE_WORDS);
        let bytes = words * 2;
        [bytes, bytes.next_multiple_of(4), bytes.next_multiple_of(32)]
            .contains(&usize::from(self.voice_bytes))
            && matches!(self.seed_bytes, 72 | 120)
    }

    pub(in crate::hw::dsp::hle) fn voice_index(self, index: usize) -> usize {
        index
            - 5 * usize::from(!self.updates && index >= 58)
            - 10 * usize::from(!self.biquad && index >= 112)
    }

    #[cfg(test)]
    fn has_word(self, index: usize) -> bool {
        (self.updates || !(53..58).contains(&index))
            && (self.biquad || !(102..112).contains(&index))
    }

    /// The runs of voice words this ABI stores, each contiguous in both layouts:
    /// `(voice range start, stored start, length)`.
    fn stored_runs(self) -> impl Iterator<Item = (usize, usize, usize)> {
        [
            (0, 53, true),
            (53, 58, self.updates),
            (58, 102, true),
            (102, 112, self.biquad),
        ]
        .into_iter()
        .chain([(112, VOICE_WORDS, true)])
        .filter(|&(_, _, stored)| stored)
        .map(move |(start, end, _)| (start, self.voice_index(start), end - start))
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(in crate::hw::dsp) struct WiiAx {
    pub size: Option<u16>,
    #[serde(default)]
    voice_list: u32,
    output_volume: u16,
    aux_volume: [u16; 3],
    limiter: Limiter,
}

impl Default for WiiAx {
    fn default() -> Self {
        Self {
            size: None,
            voice_list: 0,
            output_volume: UNITY,
            aux_volume: [UNITY; 3],
            limiter: Limiter::default(),
        }
    }
}

struct Mix {
    planes: [[i32; FRAME]; 12],
    remote: [[i32; FRAME]; 8],
}

struct MainMemory<'a, 'b>(RefCell<&'a mut Context<'b>>);

impl Memory for MainMemory<'_, '_> {
    fn read(&self, address: u32) -> u8 {
        // The accelerator exposes shared reads. A pending EFB copy makes a
        // guest read update backing RAM, including for samples in MEM2.
        self.0
            .borrow_mut()
            .read_dma_ram(address, 1)
            .map_or(0, |data| data[0])
    }

    fn write(&mut self, _: u32, _: u8) {
        unreachable!("AX decoder only reads sample memory")
    }
}

fn sample_byte(format: u16, cursor: u32) -> Option<u32> {
    match format {
        0 => Some(cursor / 2),
        0x19 => Some(cursor),
        0x0a => cursor.checked_mul(2),
        _ => None,
    }
}

fn apply_gain(sample: i32, gain: u16) -> i32 {
    ((i64::from(sample) * i64::from(gain)) >> 15).clamp(i64::from(i32::MIN), i64::from(i32::MAX))
        as i32
}

fn pcm(sample: i32) -> i16 {
    sample.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

fn mix_volume<const N: usize>(
    dest: &mut [i32; N],
    samples: &[i16; N],
    volume: &mut [u16; 2],
) -> i16 {
    let [mut gain, step] = *volume;
    let mut last = 0;
    if gain != 0 || step != 0 {
        for (out, &sample) in dest.iter_mut().zip(samples) {
            // `apply_gain` without its widening: a 16-bit sample times a 16-bit gain fits in
            // an `i32`, and the shift leaves it within 17 bits.
            last = (i32::from(sample) * i32::from(gain)) >> 15;
            *out = out.saturating_add(last);
            gain = gain.wrapping_add(step);
        }
        volume[0] = gain;
    }
    pcm(last)
}

fn ramp(from: u16, to: u16, sample: usize) -> u16 {
    let from = i32::from(from);
    (from + ((i32::from(to) - from) * sample as i32) / FRAME as i32) as u16
}

fn return_plane(dest: &mut [i32; FRAME], values: &[u8], from: u16, to: u16) {
    for (i, (out, value)) in dest.iter_mut().zip(plane_words(values)).enumerate() {
        *out = out.saturating_add(apply_gain(value, ramp(from, to, i)));
    }
}

/// Whether `Mix::render_voice` leaves the voice in its stored `words` unchanged and mixes
/// nothing: it is stopped, has no delay line, and asks for no slice updates.
fn idle_voice(words: &[u16], abi: Abi) -> bool {
    words[8] == 0 && words[34] == 0 && (!abi.updates || words[53..56] == [0; 3])
}

/// The accelerator and SRC state use the same fields as GameCube AX.
fn decode_voice<const N: usize>(
    voice: &mut [u16; VOICE_WORDS],
    cx: &mut Context<'_>,
) -> Result<[i16; N], &'static str> {
    if voice[8] > 1 || voice[4] > 2 || voice[60] > 1 || address(&voice[88..]) > 16 << 16 {
        return Err("voice source or converter");
    }
    let format = voice[61];
    let end = address(&voice[64..]);
    let end_byte = sample_byte(format, end).ok_or("invalid voice format")?;
    let sample_bytes = if format == 0x0a { 2 } else { 1 };
    let mapped = |cursor| {
        cursor <= end
            && sample_byte(format, cursor).is_some_and(|first| {
                cx.read_ram(first, (end_byte - first) as usize + sample_bytes)
                    .is_some()
            })
    };
    if !mapped(address(&voice[66..])) || voice[60] != 0 && !mapped(address(&voice[62..])) {
        return Err("unmapped voice source");
    }

    let mut source = [0; 98];
    source[4..6].copy_from_slice(&voice[4..6]);
    source[7] = voice[8];
    source[0x32..0x34].copy_from_slice(&voice[58..60]);
    source[0x37..0x5d].copy_from_slice(&voice[60..98]);
    let mut memory = MainMemory(RefCell::new(cx));
    static COEFFICIENTS: OnceLock<Vec<u16>> = OnceLock::new();
    let coefficients =
        COEFFICIENTS.get_or_init(|| alchemii_dsp::Core::new().coefficients().to_vec());
    let mut samples = decode_samples::<N, true>(
        &mut source,
        &mut memory,
        coefficients,
        &mut SliceTiming::default(),
        Some(Revision::Early),
    )
    .ok_or("voice source or converter")?;
    voice[8] = source[7];
    voice[58..60].copy_from_slice(&source[0x32..0x34]);
    voice[60..98].copy_from_slice(&source[0x37..0x5d]);
    for sample in &mut samples {
        if voice[98] != 0 {
            let input = i64::from(*sample) * i64::from(voice[100]);
            let history = i64::from(voice[99] as i16) * i64::from(voice[101] as i16);
            *sample = pcm(((input + history) >> 15) as i32);
            voice[99] = *sample as u16;
        }
        if voice[102] != 0 {
            let mut sum = i64::from(*sample) * i64::from(voice[107] as i16);
            for i in 0..4 {
                sum += i64::from(voice[103 + i] as i16) * i64::from(voice[108 + i] as i16);
            }
            voice[104] = voice[103];
            voice[103] = *sample as u16;
            voice[106] = voice[105];
            *sample = pcm((sum >> 15) as i32);
            voice[105] = *sample as u16;
        }
    }
    Ok(samples)
}

impl Mix {
    fn render_voice(
        &mut self,
        cx: &mut Context<'_>,
        voice: &mut [u16; VOICE_WORDS],
        abi: Abi,
    ) -> Result<(), &'static str> {
        let update_count = voice[53..56].iter().map(|&n| usize::from(n)).sum::<usize>();
        let mut updates = Vec::new();
        if abi.updates && update_count != 0 {
            if update_count > 32 {
                return Err("invalid slice update count");
            }
            updates.extend(
                read(cx, address(&voice[56..]), update_count * 4)?
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&[a, b, c, d]| {
                        (
                            usize::from(u16::from_be_bytes([a, b])),
                            u16::from_be_bytes([c, d]),
                        )
                    }),
            );
        }
        if updates.is_empty() && voice[34] == 0 {
            if voice[8] != 0 {
                let samples = decode_voice::<FRAME>(voice, cx)?;
                self.mix_voice(voice, 0, &[samples; 2], &samples);
            }
            return Ok(());
        }

        let mut updates = updates.into_iter();
        let mut delay = [0_i16; 32];
        let mut delay_at = None;
        let counts = [voice[53], voice[54], voice[55]];
        for (slice, count) in counts.into_iter().enumerate() {
            for (index, value) in updates.by_ref().take(usize::from(count)) {
                let index = if !abi.biquad && index >= 102 {
                    index + 10
                } else {
                    index
                };
                *voice.get_mut(index).ok_or("invalid slice update word")? = value;
            }
            if voice[8] == 0 {
                continue;
            }
            let samples = decode_voice::<32>(voice, cx)?;
            let channels = if voice[34] != 0 {
                let pointer = address(&voice[35..]);
                if delay_at != Some(pointer) {
                    for (sample, word) in delay
                        .iter_mut()
                        .zip(read(cx, pointer, 64)?.as_chunks::<2>().0)
                    {
                        *sample = i16::from_be_bytes(*word);
                    }
                    delay_at = Some(pointer);
                }
                let pairs = std::array::from_fn(|side| {
                    let pos = usize::from(voice[37 + side]).min(32);
                    let target = voice[39 + side].min(32);
                    let position = &mut voice[37 + side];
                    *position = match (*position).cmp(&target) {
                        std::cmp::Ordering::Less => *position + 1,
                        std::cmp::Ordering::Greater => *position - 1,
                        std::cmp::Ordering::Equal => *position,
                    };
                    std::array::from_fn(|i| {
                        let k = i + pos;
                        if k < 32 { delay[k] } else { samples[k - 32] }
                    })
                });
                delay = samples;
                pairs
            } else {
                [samples; 2]
            };

            self.mix_voice(voice, slice * 32, &channels, &samples);
        }
        if let Some(pointer) = delay_at {
            let bytes = delay.map(i16::to_be_bytes);
            write(cx, pointer, bytes.as_flattened())?;
        }
        Ok(())
    }

    fn mix_voice<const N: usize>(
        &mut self,
        voice: &mut [u16; VOICE_WORDS],
        start: usize,
        channels: &[[i16; N]; 2],
        samples: &[i16; N],
    ) {
        const VOLUME_ORDER: [usize; 12] = [0, 1, 8, 2, 3, 9, 4, 5, 10, 6, 7, 11];
        for (channel, (plane, index)) in self.planes.iter_mut().zip(VOLUME_ORDER).enumerate() {
            let volume = voice[10 + index * 2..]
                .first_chunk_mut()
                .expect("voice and mixer lanes have fixed widths");
            if *volume != [0, 0] {
                voice[41 + index] = mix_volume(
                    plane[start..]
                        .first_chunk_mut()
                        .expect("voice and mixer lanes have fixed widths"),
                    &channels[usize::from(channel % 3 == 1)],
                    volume,
                ) as u16;
            }
        }
        if voice[112] != 0 {
            for (bus, plane) in self.remote.iter_mut().enumerate() {
                let volume = voice[114 + 2 * bus..]
                    .first_chunk_mut()
                    .expect("voice and mixer lanes have fixed widths");
                if *volume != [0, 0] {
                    voice[130 + bus] = mix_volume(
                        plane[start..]
                            .first_chunk_mut()
                            .expect("voice and mixer lanes have fixed widths"),
                        samples,
                        volume,
                    ) as u16;
                }
            }
        }
    }

    fn voices(
        &mut self,
        cx: &mut Context<'_>,
        mut pointer: u32,
        abi: Abi,
        note: &mut impl FnMut(String),
    ) -> Result<(), &'static str> {
        let mut visited = BTreeSet::new();
        while pointer != 0 {
            let physical = pointer & cx.main_address_mask();
            if !visited.insert(physical) || visited.len() > 1024 {
                return Err("invalid voice chain");
            }
            let mut transferred = [0; MAX_TRANSFER_WORDS];
            let word_count = abi.stored_words();
            let words = &mut transferred[..word_count];
            for (word, data) in words
                .iter_mut()
                .zip(read(cx, pointer, word_count * 2)?.as_chunks::<2>().0)
            {
                *word = u16::from_be_bytes(*data);
            }
            let next = address(words);
            if address(&words[2..]) & cx.main_address_mask() != physical {
                note("Wii AX invalid voice self pointer".into());
            } else if idle_voice(words, abi) {
                // `render_voice` would leave the voice as it is: store the words read back.
                write(
                    cx,
                    pointer,
                    &transferred.map(u16::to_be_bytes).as_flattened()[..word_count * 2],
                )?;
            } else {
                let mut voice = [0; VOICE_WORDS];
                for (start, stored, length) in abi.stored_runs() {
                    voice[start..start + length].copy_from_slice(&words[stored..stored + length]);
                }
                match self.render_voice(cx, &mut voice, abi) {
                    Ok(()) => {
                        for (start, stored, length) in abi.stored_runs() {
                            words[stored..stored + length]
                                .copy_from_slice(&voice[start..start + length]);
                        }
                        let bytes = transferred.map(u16::to_be_bytes);
                        write(cx, pointer, &bytes.as_flattened()[..abi.stored_words() * 2])?;
                    }
                    Err(reason) => note(format!("Wii AX {reason}")),
                }
            }
            pointer = next;
        }
        Ok(())
    }
}

impl WiiAx {
    pub fn render(
        &mut self,
        abi: Abi,
        cx: &mut Context<'_>,
        pointer: u32,
        length: u16,
        mut note: impl FnMut(String),
    ) -> usize {
        if !abi.valid() {
            note("Wii AX invalid task layout".into());
            return 0;
        }
        if length == 0 || !length.is_multiple_of(4) || length > 0x800 {
            note("Wii AX invalid list length".into());
            return 0;
        }
        let mut mix = Mix {
            planes: [[0; FRAME]; 12],
            remote: [[0; FRAME]; 8],
        };
        let Ok(bytes) = read(cx, pointer, usize::from(length)) else {
            note("Wii AX unmapped list".into());
            return 0;
        };
        let list: Vec<_> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_be_bytes)
            .collect();
        let mut remaining = list.as_slice();
        let mut commands = Vec::new();
        loop {
            let Some((&opcode, rest)) = remaining.split_first() else {
                note("Wii AX missing list end".into());
                return 0;
            };
            let Some((command, count)) = abi.numbering.decode(opcode) else {
                note(format!("Wii AX invalid command {opcode:#04x}"));
                return 0;
            };
            let Some((args, rest)) = rest.split_at_checked(count) else {
                note(format!("Wii AX truncated command {opcode:#04x}"));
                return 0;
            };
            if command == Command::End {
                break;
            }
            commands.push((opcode, command, args));
            remaining = rest;
        }

        let mut syncs = 0;
        for (opcode, command, args) in commands {
            let result = match command {
                Command::SetVoice => {
                    self.voice_list = address(args);
                    Ok(())
                }
                Command::Voices => {
                    let pointer = if args.is_empty() {
                        self.voice_list
                    } else {
                        address(args)
                    };
                    mix.voices(cx, pointer, abi, &mut note)
                }
                _ => self.mix_command(abi, command, args, cx, &mut mix),
            };
            if matches!(command, Command::Output(_)) && abi.sync {
                syncs += 1;
            }
            if let Err(reason) = result {
                note(format!("Wii AX command {opcode:#04x}: {reason}"));
            }
        }
        syncs
    }

    fn mix_command(
        &mut self,
        abi: Abi,
        command: Command,
        args: &[u16],
        cx: &mut Context<'_>,
        mix: &mut Mix,
    ) -> Result<(), &'static str> {
        let planes = &mut mix.planes;
        match command {
            Command::Seed => {
                let values = read(cx, address(args), usize::from(abi.seed_bytes))?;
                *planes = ramp_planes(values);
                mix.remote = if let Some(remote) = values.get(72..120) {
                    ramp_planes(remote)
                } else {
                    [[0; FRAME]; 8]
                };
            }
            Command::Add | Command::SubtractLeft | Command::Split => {
                let split = command == Command::Split;
                let input = read(
                    cx,
                    address(args),
                    if split { 2 * PLANE_BYTES } else { PLANE_BYTES },
                )?;
                for (i, value) in plane_words(input).take(FRAME).enumerate() {
                    match command {
                        Command::Add => {
                            planes[0][i] = planes[0][i].saturating_add(value);
                            planes[1][i] = planes[1][i].saturating_add(value);
                        }
                        Command::SubtractLeft => {
                            planes[0][i] = planes[0][i].saturating_sub(value);
                            planes[1][i] = planes[1][i].saturating_add(value);
                        }
                        _ => planes[0][i] = planes[0][i].saturating_add(value),
                    }
                }
                if split {
                    for (out, value) in planes[1].iter_mut().zip(plane_words(&input[PLANE_BYTES..]))
                    {
                        *out = out.saturating_sub(value);
                    }
                }
            }
            Command::Aux(bus) | Command::AuxDolby(bus) => {
                let surround = matches!(command, Command::AuxDolby(_));
                let send = address(&args[1..]);
                if surround || send != 0 {
                    let values = plane_bytes(planes[bus * 3..][..3].as_flattened());
                    write(cx, send, &values)?;
                }
                if surround {
                    // The two Dolby sends export Aux C's R and S planes.
                    write(cx, address(&args[3..]), &plane_bytes(&planes[9 + bus]))?;
                }
                let gain = args[0];
                let prior = &mut self.aux_volume[bus - 1];
                if surround {
                    for (plane, pair) in [0, 1, 2, 9].into_iter().zip(args[5..].as_chunks::<2>().0)
                    {
                        let source = read(cx, address(pair), PLANE_BYTES)?;
                        return_plane(&mut planes[plane], source, *prior, gain);
                    }
                } else {
                    let source = read(cx, address(&args[3..]), 3 * PLANE_BYTES)?;
                    for (dest, values) in planes[..3]
                        .iter_mut()
                        .zip(source.as_chunks::<PLANE_BYTES>().0)
                    {
                        return_plane(dest, values, *prior, gain);
                    }
                }
                *prior = gain;
            }
            Command::Compressor => self.limiter.apply(&mut planes[..2], args[0], args[1]),
            Command::Output(dolby) => {
                let (gain, args) = if abi.numbering == Numbering::New {
                    (args[0], &args[1..])
                } else {
                    (UNITY, args)
                };
                let surround = address(args);
                write(cx, surround, &plane_bytes(&planes[2]))?;
                if dolby {
                    write(
                        cx,
                        surround.wrapping_add(PLANE_BYTES as u32),
                        &plane_bytes(&planes[9]),
                    )?;
                }
                let stereo: [[u8; 4]; FRAME] = std::array::from_fn(|i| {
                    let volume = ramp(self.output_volume, gain, i);
                    let [a, b] = pcm(apply_gain(planes[1][i], volume)).to_be_bytes();
                    let [c, d] = pcm(apply_gain(planes[0][i], volume)).to_be_bytes();
                    [a, b, c, d]
                });
                self.output_volume = gain;
                write(cx, address(&args[2..]), stereo.as_flattened())?;
            }
            Command::Remote => {
                for (remote, pointer) in args.as_chunks::<2>().0.iter().enumerate() {
                    let [main, aux] = [&mix.remote[remote * 2], &mix.remote[remote * 2 + 1]];
                    let samples: [[u8; 2]; REMOTE_SAMPLES] = std::array::from_fn(|i| {
                        let first = i * FRAME / REMOTE_SAMPLES;
                        let last = (i + 1) * FRAME / REMOTE_SAMPLES;
                        let sum = main[first..last]
                            .iter()
                            .zip(&aux[first..last])
                            .map(|(&main, &aux)| i64::from(main) + i64::from(aux))
                            .sum::<i64>();
                        ((sum / (last - first) as i64).clamp(-32768, 32767) as i16).to_be_bytes()
                    });
                    write(cx, address(pointer), samples.as_flattened())?;
                }
            }
            _ => unreachable!("list flow command"),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
