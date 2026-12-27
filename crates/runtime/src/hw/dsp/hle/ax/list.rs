//! One early AX list. Each call services one externally timed transfer.
use super::super::Fallback;
use super::*;
use crate::hw::Context;
use alchemii_accelerator::Memory;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Phase {
    Seed,
    Voice,
    Updates,
    Writeback,
    DelayRead,
    DelayWrite,
    Export(usize),
    Return { bus: usize, chunk: usize },
    ReplaceAuxBHead,
    ReplaceAuxBTail,
    MonoHead,
    MonoTail,
    Final(FinalPublication),
}

pub(in crate::hw::dsp) enum Publication {
    Next(u32),
    Mail,
    Interrupt,
}

#[derive(Serialize, Deserialize)]
pub(in crate::hw::dsp) struct List {
    #[serde(default)]
    pub(in crate::hw::dsp) melee: bool,
    #[serde(default)]
    aux_effects: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    replace_aux_b: bool,
    /// Play audio needs no cycle model (02c §8.2 item 2), so a voice whose timing is outside the
    /// measured shapes is still rendered natively, clocked by the same estimate.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    estimated_timing: bool,
    #[serde(default)]
    used_buffers: std::collections::BTreeSet<u32>,
    #[serde(default)]
    pub(in crate::hw::dsp) scratch: DelayScratch,
    seed: u32,
    voice_address: u32,
    sends: [u32; 3],
    returns: [u32; 3],
    mono: u32,
    surround: u32,
    stereo: u32,
    first_voice: bool,
    #[serde(default)]
    visited: std::collections::BTreeSet<u32>,
    #[serde(with = "fixed")]
    voice: [u16; 96],
    #[serde(with = "planes")]
    planes: Planes,
    #[serde(with = "fixed")]
    input: [u8; 1920],
    phase: Phase,
    pub(in crate::hw::dsp) uncovered: bool,
    pub(in crate::hw::dsp) delayed_voices: u64,
}

mod fixed {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    pub(super) fn serialize<T: Serialize, S: Serializer, const N: usize>(
        value: &[T; N],
        s: S,
    ) -> Result<S::Ok, S::Error> {
        value.as_slice().serialize(s)
    }
    pub(super) fn deserialize<'de, T: Deserialize<'de>, D: Deserializer<'de>, const N: usize>(
        d: D,
    ) -> Result<[T; N], D::Error> {
        Vec::<T>::deserialize(d)?.try_into().map_err(|v: Vec<T>| {
            serde::de::Error::invalid_length(v.len(), &"a fixed-size AX buffer")
        })
    }
}
mod planes {
    use super::{FRAME_SAMPLES, Planes};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    pub(super) fn serialize<S: Serializer>(p: &Planes, s: S) -> Result<S::Ok, S::Error> {
        p.as_flattened().serialize(s)
    }
    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Planes, D::Error> {
        let flat = Vec::<i32>::deserialize(d)?;
        if flat.len() != 9 * FRAME_SAMPLES {
            return Err(serde::de::Error::invalid_length(
                flat.len(),
                &"nine AX planes",
            ));
        }
        Ok(std::array::from_fn(|i| {
            flat.as_chunks::<FRAME_SAMPLES>().0[i]
        }))
    }
}
fn address(words: &[u16]) -> u32 {
    u32::from(words[0]) << 16 | u32::from(words[1])
}

/// A fixed-rate voice far from its end needs no speculative decoding. In
/// five covered slices it can read at most 250 samples. Even ADPCM header
/// skips advance the nibble cursor by fewer than 502 units over those reads.
fn covered_steady_voice(v: &[u16; 96], coefficient_words: usize) -> bool {
    if v[7] != 1
        || v[8] != 0
        || v[0x1b] != 0
        || v[0x22..0x27] != [0; 5]
        || !matches!((v[4], v[0x38]), (0, 0 | 0x0a) | (1, 0))
        || !matches!(v[6], 0 | 8)
        || v[5] > 1
        || (v[4] == 0 && coefficient_words < 512 * (usize::from(v[5]) + 1))
    {
        return false;
    }
    let slice_advance = u64::from(address(&v[0x53..])) * 32;
    let cursor = address(&v[0x3d..]);
    let end = address(&v[0x3b..]);
    (11 * 65536..=50 * 65536).contains(&slice_advance) && end.saturating_sub(cursor) > 502
}

impl List {
    pub(in crate::hw::dsp) fn decode(mut words: &[u16], play: bool) -> Option<Box<Self>> {
        let (0, operands, rest) = command(Revision::Early, words)? else {
            return None;
        };
        let seed = address(operands);
        words = rest;
        let melee = words.first() == Some(&7);
        let mut mono = 0;
        if melee {
            let (_, args, rest) = command(Revision::Early, words)?;
            mono = address(args);
            words = rest;
        }
        let mut voice_address = 0;
        if words.first() == Some(&2) {
            let (_, operands, rest) = command(Revision::Early, words)?;
            let (3, _, rest) = command(Revision::Early, rest)? else {
                return None;
            };
            voice_address = address(operands);
            if voice_address == 0 {
                return None;
            }
            words = rest;
        }
        let mut sends = [0; 3];
        let mut returns = [0; 3];
        if melee && voice_address == 0 {
            return None;
        }
        let aux_effects = !melee || words.first() == Some(&4);
        let mut replace_aux_b = false;
        for bus in 1..=if aux_effects { 2 } else { 0 } {
            let (op, args, rest) = command(Revision::Early, words)?;
            if bus == 2 && !melee && op == 0x10 && play {
                replace_aux_b = true;
            } else if op != bus as u16 + 3 {
                return None;
            }
            sends[bus] = address(args);
            returns[bus - 1] = address(&args[2..]);
            words = rest;
        }
        if !melee {
            let (6, args, rest) = command(Revision::Early, words)? else {
                return None;
            };
            sends[0] = address(args);
            let (0x11, args, rest) = command(Revision::Early, rest)? else {
                return None;
            };
            mono = address(args);
            let (9, args, rest) = command(Revision::Early, rest)? else {
                return None;
            };
            returns[2] = address(args);
            words = rest;
        }
        let (0x0e, args, rest) = command(Revision::Early, words)? else {
            return None;
        };
        let surround = address(args);
        let stereo = address(&args[2..]);
        let (0x0f, _, _) = command(Revision::Early, rest)? else {
            return None;
        };
        Some(Box::new(Self {
            melee,
            aux_effects,
            replace_aux_b,
            estimated_timing: play,
            used_buffers: Default::default(),
            scratch: Default::default(),
            seed,
            voice_address,
            sends,
            returns,
            mono,
            surround,
            stereo,
            first_voice: true,
            visited: Default::default(),
            voice: [0; 96],
            planes: [[0; 160]; 9],
            input: [0; 1920],
            phase: Phase::Seed,
            uncovered: false,
            delayed_voices: 0,
        }))
    }

    /// Inspect the chain at a task boundary. Reads here are private predictions.
    /// Service reads the same addresses again at the DSP's individual DMA cycles.
    pub(in crate::hw::dsp) fn preflight(
        &self,
        cx: &Context<'_>,
        aux: &mut dyn Memory,
        coef: &[u16],
    ) -> Result<(), Fallback> {
        let mask = cx.main_address_mask();
        let read = |addr: u32, size| cx.probe_ram(addr & mask, size).ok_or(Fallback::BadPointer);
        let seeds = read(self.seed, 64)?;
        let active_seeds = seeds[..54]
            .as_chunks::<6>()
            .0
            .iter()
            .filter(|rec| rec[..4] != [0; 4])
            .count();
        if !self.melee && !matches!(active_seeds, 0 | 2) {
            return Err(Fallback::SeedCount);
        }
        for (bus, ptr) in self.sends.into_iter().enumerate() {
            read(ptr, self.send_size(bus))?;
        }
        for (bus, ptr) in self.returns.into_iter().enumerate() {
            read(ptr, self.send_size((bus + 1) % 3))?;
        }
        for ptr in [self.mono, self.surround, self.stereo] {
            read(ptr, 640)?;
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut buffers = std::collections::BTreeSet::new();
        let mut ptr = self.voice_address;
        let mut planes = [[0; FRAME_SAMPLES]; 9];
        while ptr != 0 {
            if !seen.insert(ptr & mask) {
                return Err(Fallback::CyclicVoiceChain);
            }
            let bytes = read(ptr, 192)?;
            let mut v = std::array::from_fn(|i| u16::from_be_bytes(bytes.as_chunks::<2>().0[i]));
            let bytes = read(address(&v[0x27..]), 128)?;
            if self.melee {
                if !measured_melee_voice(&v) {
                    return Err(Fallback::MeleeVoiceOperands);
                }
                if v[0x1b] != 0 {
                    let buffer = address(&v[0x1c..]) & mask;
                    read(buffer, 64)?;
                    Self::reserve_buffer(&mut buffers, buffer)
                        .ok_or(Fallback::AliasedDelayBuffer)?;
                }
                ptr = address(&v);
                continue;
            }
            if covered_steady_voice(&v, coef.len()) {
                ptr = address(&v);
                continue;
            }
            let updates = std::array::from_fn(|i| u16::from_be_bytes(bytes.as_chunks::<2>().0[i]));
            let stats =
                render_timed_voice(&mut planes, &mut v, &updates, aux, coef, seen.len() == 1)
                    .ok_or(Fallback::VoiceOperands)?;
            if stats.delay_seen {
                return Err(Fallback::DelayBeforeList);
            }
            if !stats.covered && !self.estimated_timing {
                return Err(Fallback::VoiceTiming);
            }
            ptr = address(&v);
        }
        Ok(())
    }

    pub(in crate::hw::dsp) fn at(
        cx: &Context<'_>,
        addr: u32,
        size: u16,
        aux: &mut dyn Memory,
        coef: &[u16],
        play: bool,
    ) -> Result<Box<Self>, Fallback> {
        let bytes = cx.probe_ram(addr & cx.main_address_mask(), usize::from(size));
        let list = Self::read(bytes, size, play)?;
        list.preflight(cx, aux, coef)?;
        Ok(list)
    }

    pub(in crate::hw::dsp) fn read(
        bytes: Option<&[u8]>,
        size: u16,
        play: bool,
    ) -> Result<Box<Self>, Fallback> {
        if size == 0 || !size.is_multiple_of(4) {
            return Err(Fallback::ListLength);
        }
        let bytes = bytes.ok_or(Fallback::BadPointer)?;
        let words: Vec<_> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_be_bytes)
            .collect();
        Self::decode(&words, play).ok_or(Fallback::CommandLayout)
    }

    fn reserve_buffer(used: &mut std::collections::BTreeSet<u32>, buffer: u32) -> Option<()> {
        if used
            .range(buffer.saturating_sub(63)..=buffer.saturating_add(63))
            .next()
            .is_some()
        {
            return None;
        }
        used.insert(buffer);
        Some(())
    }

    fn send_size(&self, bus: usize) -> usize {
        if bus == 2 && self.replace_aux_b {
            1280
        } else {
            1920
        }
    }

    pub(in crate::hw::dsp) fn transfer(&self) -> Option<(bool, u32, usize, usize)> {
        Some(match self.phase {
            Phase::Seed => (false, self.seed, 0xe44, 64),
            Phase::Voice => (false, self.voice_address, 0xb80, 192),
            Phase::DelayRead => (false, address(&self.voice[0x1c..]), 0xcc0, 64),
            Phase::DelayWrite => (true, address(&self.voice[0x1c..]), self.scratch.address, 64),
            Phase::Updates => (false, address(&self.voice[0x27..]), 0x3c0, 128),
            Phase::Writeback => (true, self.voice_address, 0xb80, 192),
            Phase::Export(bus) => (
                true,
                self.sends[bus],
                [0, 0x400, 0x7c0][bus],
                self.send_size(bus),
            ),
            Phase::Return { bus, chunk } => (
                false,
                self.returns[bus].wrapping_add((chunk * 192) as u32),
                [0x400, 0x7c0, 0x7c0][bus] + chunk * 96,
                192,
            ),
            Phase::MonoHead => (false, self.mono, 0xe44, 32),
            Phase::MonoTail => (false, self.mono.wrapping_add(32), 0xe54, 608),
            Phase::ReplaceAuxBHead => (false, self.returns[1], 0x7c0, 32),
            Phase::ReplaceAuxBTail => (false, self.returns[1].wrapping_add(32), 0x7d0, 1248),
            Phase::Final(FinalPublication::Surround) => (true, self.surround, 0x280, 640),
            Phase::Final(FinalPublication::Stereo(chunk)) => (
                true,
                self.stereo.wrapping_add((128 * chunk) as u32),
                0x400 + 64 * chunk,
                128,
            ),
            _ => return None,
        })
    }

    pub(in crate::hw::dsp) fn service(
        &mut self,
        cx: &mut Context<'_>,
        aux: &mut dyn Memory,
        coef: &[u16],
    ) -> Option<Publication> {
        let mask = cx.main_address_mask();
        let (cycles, next) = match self.phase {
            Phase::Seed => {
                let bytes = cx.read_dma_ram(self.seed & mask, 64)?.try_into().ok()?;
                self.planes = seed_planes(bytes);
                let nonzero = bytes[..54]
                    .as_chunks::<6>()
                    .0
                    .iter()
                    .filter(|r| r[..4] != [0; 4])
                    .count() as u32;
                self.uncovered |= !self.melee && !matches!(nonzero, 0 | 2);
                let (base, next) = if self.melee {
                    (2976, Phase::MonoHead)
                } else if self.voice_address != 0 {
                    (2974, Phase::Voice)
                } else {
                    (2977, Phase::Export(1))
                };
                (base + 159 * nonzero, next)
            }
            Phase::Voice => {
                if !self.visited.insert(self.voice_address & mask) {
                    return None;
                }
                let bytes = cx.read_dma_ram(self.voice_address & mask, 192)?;
                for (word, bytes) in self.voice.iter_mut().zip(bytes.as_chunks::<2>().0) {
                    *word = u16::from_be_bytes(*bytes);
                }
                if self.melee {
                    if !measured_melee_voice(&self.voice) {
                        return None;
                    }
                    if self.voice[0x1b] != 0 {
                        let buffer = address(&self.voice[0x1c..]) & mask;
                        cx.read_dma_ram(buffer, 64)?;
                        Self::reserve_buffer(&mut self.used_buffers, buffer)?;
                    }
                }
                (31, Phase::Updates)
            }
            Phase::Updates => {
                let bytes = cx.read_dma_ram(address(&self.voice[0x27..]) & mask, 128)?;
                let updates =
                    std::array::from_fn(|i| u16::from_be_bytes(bytes.as_chunks::<2>().0[i]));
                if self.melee && self.voice[0x1b] != 0 {
                    self.phase = Phase::DelayRead;
                    return Some(Publication::Next(46));
                }
                let timing = if self.melee {
                    render_melee_voice(
                        &mut self.planes,
                        &mut self.voice,
                        aux,
                        coef,
                        self.first_voice,
                        [0; 32],
                        &updates,
                    )?
                } else {
                    render_timed_voice(
                        &mut self.planes,
                        &mut self.voice,
                        &updates,
                        aux,
                        coef,
                        self.first_voice,
                    )?
                };
                if let Some(scratch) = timing.scratch {
                    self.scratch = scratch;
                }
                self.uncovered |= !timing.covered && !self.estimated_timing;
                self.delayed_voices += u64::from(timing.delay_seen);
                (timing.cycles - 31, Phase::Writeback)
            }
            Phase::DelayRead => {
                let ptr = address(&self.voice[0x1c..]) & mask;
                let bytes = cx.read_dma_ram(ptr, 64)?;
                let prior =
                    std::array::from_fn(|i| i16::from_be_bytes(bytes.as_chunks::<2>().0[i]));
                let timing = render_melee_voice(
                    &mut self.planes,
                    &mut self.voice,
                    aux,
                    coef,
                    self.first_voice,
                    prior,
                    &[0; 64],
                )?;
                if let Some(scratch) = timing.scratch {
                    self.scratch = scratch;
                }
                (timing.cycles - 31 - 46 - 14, Phase::DelayWrite)
            }
            Phase::DelayWrite => {
                let ptr = address(&self.voice[0x1c..]) & mask;
                let bytes = cx.dma_slice(ptr, 64)?;
                if self.scratch.address == 0 {
                    for (sample, dst) in self.planes[0].iter().zip(bytes.as_chunks_mut::<4>().0) {
                        *dst = sample.to_be_bytes();
                    }
                } else {
                    for (sample, dst) in self.scratch.words.iter().zip(bytes.as_chunks_mut::<2>().0)
                    {
                        *dst = sample.to_be_bytes();
                    }
                }
                (14, Phase::Writeback)
            }
            Phase::Writeback => {
                let bytes = cx.dma_slice(self.voice_address & mask, 192)?;
                for (bytes, word) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(&self.voice) {
                    *bytes = word.to_be_bytes();
                }
                self.voice_address = address(&self.voice);
                self.first_voice = false;
                if self.voice_address != 0 {
                    (15, Phase::Voice)
                } else if self.melee && !self.aux_effects {
                    (36, Phase::Final(FinalPublication::Surround))
                } else {
                    (37, Phase::Export(1))
                }
            }
            Phase::Export(bus) => {
                let size = self.send_size(bus);
                cx.dma_slice(self.sends[bus] & mask, size)?
                    .copy_from_slice(&export_planes(&self.planes, bus)[..size]);
                if bus == 0 {
                    (30, Phase::MonoHead)
                } else if bus == 2 && self.replace_aux_b {
                    (15, Phase::ReplaceAuxBHead)
                } else {
                    (
                        21,
                        Phase::Return {
                            bus: bus - 1,
                            chunk: 0,
                        },
                    )
                }
            }
            Phase::ReplaceAuxBHead => {
                self.input[..32].copy_from_slice(cx.read_dma_ram(self.returns[1] & mask, 32)?);
                (14, Phase::ReplaceAuxBTail)
            }
            Phase::ReplaceAuxBTail => {
                self.input[32..1280].copy_from_slice(
                    cx.read_dma_ram((self.returns[1] & mask).checked_add(32)?, 1248)?,
                );
                for (channel, words) in self.input[..1280].as_chunks::<640>().0.iter().enumerate() {
                    for (sample, word) in words.as_chunks::<4>().0.iter().enumerate() {
                        let value = i32::from_be_bytes(*word);
                        self.planes[6 + channel][sample] = value;
                        let main = &mut self.planes[channel][sample];
                        *main = if channel == 0 {
                            main.checked_add(value)?
                        } else {
                            main.checked_sub(value)?
                        };
                    }
                }
                (1472, Phase::Export(0))
            }
            Phase::Return { bus, chunk } => {
                let offset = 192 * chunk;
                let start = (self.returns[bus] & mask).checked_add(offset as u32)?;
                self.input[offset..offset + 192].copy_from_slice(cx.read_dma_ram(start, 192)?);
                if chunk != 9 {
                    (
                        if chunk == 0 { 30 } else { 218 },
                        Phase::Return {
                            bus,
                            chunk: chunk + 1,
                        },
                    )
                } else {
                    add_return(&mut self.planes, &self.input)?;
                    match bus {
                        0 if self.replace_aux_b => (426, Phase::Export(2)),
                        0 => (428, Phase::Export(2)),
                        1 if !self.melee => (426, Phase::Export(0)),
                        _ => (427, Phase::Final(FinalPublication::Surround)),
                    }
                }
            }
            Phase::MonoHead => {
                self.input[..32].copy_from_slice(cx.read_dma_ram(self.mono & mask, 32)?);
                (15, Phase::MonoTail)
            }
            Phase::MonoTail => {
                self.input[32..640]
                    .copy_from_slice(cx.read_dma_ram((self.mono & mask).checked_add(32)?, 608)?);
                load_main(
                    &mut self.planes,
                    self.input[..640].try_into().ok()?,
                    !self.melee,
                )?;
                if self.melee {
                    (1307, Phase::Voice)
                } else {
                    (1316, Phase::Return { bus: 2, chunk: 0 })
                }
            }
            Phase::Final(phase) => {
                match phase {
                    FinalPublication::Surround => {
                        let bytes = cx.dma_slice(self.surround & mask, 640)?;
                        for (dest, v) in
                            bytes.as_chunks_mut::<4>().0.iter_mut().zip(&self.planes[2])
                        {
                            *dest = v.to_be_bytes();
                        }
                    }
                    FinalPublication::Stereo(i) => {
                        let offset = 128 * i;
                        let bytes =
                            cx.dma_slice((self.stereo & mask).checked_add(offset as u32)?, 128)?;
                        let pcm = stereo_output(&self.planes[0], &self.planes[1]);
                        bytes.copy_from_slice(&pcm[offset..offset + 128]);
                    }
                    FinalPublication::CompletionMail => {
                        self.phase = Phase::Final(FinalPublication::Interrupt);
                        return Some(Publication::Mail);
                    }
                    FinalPublication::Interrupt => return Some(Publication::Interrupt),
                }
                let (cycles, next) = phase.next()?;
                (u32::from(cycles), Phase::Final(next))
            }
        };
        self.phase = next;
        Some(Publication::Next(cycles))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, HardwareConfig, Machine, NullBus, Profile, hw::SilentHost};

    struct NoSource;
    impl Memory for NoSource {
        fn read(&self, _: u32) -> u8 {
            panic!("empty list read a sample")
        }
        fn write(&mut self, _: u32, _: u8) {
            panic!("unexpected sample write")
        }
    }

    #[test]
    fn preflight_rejects_each_unmeasured_voice_shape_without_writing_ram() {
        struct Silence;
        impl Memory for Silence {
            fn read(&self, _: u32) -> u8 {
                0
            }
            fn write(&mut self, _: u32, _: u8) {
                unreachable!()
            }
        }
        let words = [
            0, 0, 0x1000, 2, 0, 0x8000, 3, 4, 0, 0x2000, 0, 0x2000, 5, 0, 0x3000, 0, 0x3000, 6, 0,
            0x4000, 0x11, 0, 0x5000, 9, 0, 0x4000, 0xe, 0, 0x6000, 0, 0x7000, 0xf,
        ];
        let list = List::decode(&words, false).unwrap();
        let play = List::decode(&words, true).unwrap();
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        let core = alchemii_dsp::Core::new();
        machine
            .hardware_operation(0, |_, cx| {
                let mut base = [0u16; 96];
                base[7] = 1;
                base[0x37] = 1;
                base[0x28] = 0x9000;
                base[0x38] = 0x0a;
                base[0x3c] = 0xffff;
                base[0x53] = 1;
                let cases = [
                    (4, 2, Fallback::VoiceTiming),
                    (0x38, 0x19, Fallback::VoiceTiming),
                    (4, 1, Fallback::VoiceTiming),
                    (6, 1, Fallback::VoiceTiming),
                    (6, 2, Fallback::VoiceTiming),
                    (6, 4, Fallback::VoiceTiming),
                    (6, 16, Fallback::VoiceTiming),
                    (5, 2, Fallback::VoiceTiming),
                    (8, 1, Fallback::VoiceTiming),
                    (0x1b, 1, Fallback::DelayBeforeList),
                    (0x53, 0, Fallback::VoiceTiming),
                    (0x53, 2, Fallback::VoiceTiming),
                    (0x22, 3, Fallback::VoiceTiming),
                    (0x3c, 0, Fallback::VoiceTiming),
                    (7, 0, Fallback::VoiceTiming),
                    (1, 0x8000, Fallback::CyclicVoiceChain),
                ];
                for change in std::iter::once(None).chain(cases.into_iter().map(Some)) {
                    let mut v = base;
                    if let Some((index, value, _)) = change {
                        v[index] = value;
                    }
                    let bytes = cx.dma_slice(0x8000, 192).unwrap();
                    for (b, w) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(v) {
                        *b = w.to_be_bytes();
                    }
                    let before = bytes.to_vec();
                    let expected = change.map_or(Ok(()), |(_, _, reason)| Err(reason));
                    assert_eq!(
                        list.preflight(cx, &mut Silence, core.coefficients()),
                        expected,
                        "case {change:?}"
                    );
                    // Play audio takes the estimated timing instead (02c §8.2 item 2).
                    assert_eq!(
                        play.preflight(cx, &mut Silence, core.coefficients()),
                        expected.or_else(|reason| match reason {
                            Fallback::VoiceTiming => Ok(()),
                            other => Err(other),
                        }),
                        "play case {change:?}"
                    );
                    assert_eq!(cx.read_ram(0x8000, 192).unwrap(), before);
                }
                cx.dma_slice(0x1000, 4)
                    .unwrap()
                    .copy_from_slice(&1u32.to_be_bytes());
                assert_eq!(
                    list.preflight(cx, &mut Silence, core.coefficients()),
                    Err(Fallback::SeedCount)
                );
                cx.dma_slice(0x1000, 4).unwrap().fill(0);
                let mut invalid = words;
                invalid[4] = 0x03ff;
                assert_eq!(
                    List::decode(&invalid, false).unwrap().preflight(
                        cx,
                        &mut Silence,
                        core.coefficients()
                    ),
                    Err(Fallback::BadPointer)
                );
            })
            .unwrap();
    }

    #[test]
    fn empty_list_samples_aliased_returns_and_publishes_at_measured_deadlines() {
        let words = [
            0, 0, 0x1000, 4, 0, 0x2000, 0, 0x2000, 5, 0, 0x3000, 0, 0x3000, 6, 0, 0x4000, 0x11, 0,
            0x5000, 9, 0, 0x4000, 0xe, 0, 0x6000, 0, 0x7000, 0xf,
        ];
        let mut list = List::decode(&words, false).unwrap();
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        machine
            .hardware_operation(0, |_, cx| {
                cx.dma_slice(0x1000, 4)
                    .unwrap()
                    .copy_from_slice(&100i32.to_be_bytes());
                cx.dma_slice(0x1006, 4)
                    .unwrap()
                    .copy_from_slice(&200i32.to_be_bytes());
                // Relative to the incoming list address consumption, including both nonzero seeds.
                let mut cycle = 8 + 31;
                let mut stereo = vec![];
                loop {
                    let before = list.phase;
                    match list.service(cx, &mut NoSource, &[]).unwrap() {
                        Publication::Next(n) => {
                            if let Phase::Final(FinalPublication::Stereo(_)) = before {
                                stereo.push(cycle);
                            }
                            cycle += n;
                        }
                        Publication::Mail => {
                            assert_eq!(cycle, 12094 + 318);
                            cycle += 1;
                        }
                        Publication::Interrupt => {
                            assert_eq!(cycle, 12095 + 318);
                            break;
                        }
                    }
                }
                assert_eq!(stereo, [11238, 11446, 11654, 11862, 12070].map(|n| n + 318));
                assert_eq!(cx.read_ram(0x7000, 4).unwrap(), [0, 200, 0, 100]);
                assert!(!list.uncovered);
            })
            .unwrap();
        for opcode in [1, 7, 8, 10, 11, 12, 13, 16] {
            let mut other = words;
            other[3] = opcode;
            assert!(List::decode(&other, false).is_none());
        }
    }

    #[test]
    fn aux_b_replacement_publishes_at_the_exact_dsp_cycles() {
        let words = [
            0, 0, 0x1000, 4, 0, 0x2000, 0, 0x2000, 0x10, 0, 0x3000, 0, 0x3800, 6, 0, 0x4000, 0x11,
            0, 0x5000, 9, 0, 0x4000, 0xe, 0, 0x6000, 0, 0x7000, 0xf,
        ];
        assert!(List::decode(&words, false).is_none());
        let mut list = List::decode(&words, true).unwrap();
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        machine
            .hardware_operation(0, |_, cx| {
                cx.dma_slice(0x3800, 4)
                    .unwrap()
                    .copy_from_slice(&120i32.to_be_bytes());
                cx.dma_slice(0x3a80, 4)
                    .unwrap()
                    .copy_from_slice(&80i32.to_be_bytes());
                let mut cycle = 8 + 31;
                let mut aux_b_dma = Vec::new();
                loop {
                    if let Some((_, address, _, bytes)) = list.transfer()
                        && (0x3000..0x4000).contains(&address)
                    {
                        aux_b_dma.push((cycle, address, bytes));
                    }
                    match list.service(cx, &mut NoSource, &[]).unwrap() {
                        Publication::Next(n) => cycle += n,
                        Publication::Mail => {
                            assert_eq!(cycle, 11372);
                            cycle += 1;
                        }
                        Publication::Interrupt => {
                            assert_eq!(cycle, 11373);
                            break;
                        }
                    }
                }
                assert_eq!(
                    aux_b_dma,
                    [
                        (5237, 0x3000, 1280),
                        (5252, 0x3800, 32),
                        (5266, 0x3820, 1248)
                    ]
                );
                assert_eq!(cx.read_ram(0x7000, 4).unwrap(), [0xff, 0xb0, 0, 120]);
            })
            .unwrap();
    }
}
