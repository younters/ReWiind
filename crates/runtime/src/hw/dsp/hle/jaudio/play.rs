use super::{AfcFormat, decode_afc, resample, sample_i16};
use crate::hw::Context;
use serde::{Deserialize, Serialize};

const SAMPLES: usize = 80;
const FRONT_LEFT: usize = 0;
const FRONT_RIGHT: usize = 1;
const REAR_LEFT: usize = 2;
const REAR_RIGHT: usize = 3;
const DESTINATIONS: [u16; 10] = [
    0x0d00, 0x0d60, 0x0f40, 0x0ca0, 0x0e80, 0x0ee0, 0x0c00, 0x0c50, 0x0dc0, 0x0e20,
];
type Planes = [[i32; SAMPLES]; DESTINATIONS.len()];

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::hw::dsp) struct JAudio {
    counted: bool,
    count: usize,
    packet: Vec<u32>,
    setup: Vec<i16>,
    afc: [[i16; 2]; 16],
    data: Vec<u16>,
    voices: u16,
    voice_table: u32,
    reverb_table: u32,
    render: Option<Render>,
    #[serde(default)]
    render_suspended: bool,
    #[serde(default)]
    retained_address: u32,
    reverb: [Reverb; 4],
    rear_left: Vec<i32>,
    rear_right: Vec<i32>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Render {
    gain: u16,
    blocks: u8,
    index: u8,
    output: [u32; 2],
    next_group: bool,
    masks: Vec<u16>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Reverb {
    slot: usize,
    history: [i16; 8],
}

struct ReverbWrite {
    slot: usize,
    pointer: u32,
    samples: [i16; SAMPLES],
    length: usize,
}

pub(in crate::hw::dsp) enum Action {
    Nothing,
    Mail(u32),
    Reply { second: u32, final_block: bool },
    Interrupt,
}

impl JAudio {
    pub(in crate::hw::dsp) fn new(counted: bool) -> Self {
        Self {
            counted,
            count: 0,
            packet: Vec::new(),
            setup: vec![0; 640],
            afc: [[0; 2]; 16],
            data: vec![0; 4096],
            voices: 0,
            voice_table: 0,
            reverb_table: 0,
            render: None,
            render_suspended: false,
            retained_address: 0,
            reverb: Default::default(),
            rear_left: vec![0; SAMPLES],
            rear_right: vec![0; SAMPLES],
        }
    }

    pub(in crate::hw::dsp) fn at_request_boundary(&self) -> bool {
        self.count == 0 && self.packet.is_empty() && self.render.is_none()
    }

    pub(in crate::hw::dsp) fn render_suspended(&self) -> bool {
        self.render_suspended
    }

    pub(in crate::hw::dsp) fn suspend_render(&mut self) {
        self.render_suspended = true;
    }

    pub(in crate::hw::dsp) fn prepare_resume(&mut self) {
        self.render_suspended = false;
    }

    pub(in crate::hw::dsp) fn valid_image(&self, counted: bool) -> bool {
        self.counted == counted
            && self.at_request_boundary()
            && self.setup.len() == 640
            && self.data.len() == 4096
            && self.rear_left.len() == SAMPLES
            && self.rear_right.len() == SAMPLES
    }

    pub(in crate::hw::dsp) fn take(
        &mut self,
        mail: u32,
        cx: &mut Context<'_>,
        aux: &[u8],
        mut note: impl FnMut(String),
    ) -> Action {
        if self.render_suspended {
            return Action::Nothing;
        }
        if let Some(mut render) = self.render.take() {
            let ready = if self.counted && render.next_group {
                render.next_group = false;
                let group = (mail >> 16) as usize;
                if let Some(mask) = render.masks.get_mut(group) {
                    *mask = mail as u16;
                    group + 1 == render.masks.len()
                } else {
                    note(format!("JAUDIO group {group} outside voice table"));
                    true
                }
            } else if mail == 0 {
                render.next_group = self.counted && !render.masks.is_empty();
                !render.next_group
            } else {
                note(format!("JAUDIO unexpected sync {mail:#010x}"));
                true
            };
            if !ready {
                self.render = Some(render);
                return Action::Nothing;
            }
            self.block(&render, cx, aux, &mut note);
            render.index += 1;
            let index = render.index;
            let complete = index == render.blocks;
            if !complete {
                for pointer in &mut render.output {
                    *pointer = pointer.wrapping_add((SAMPLES * 2) as u32);
                }
                render.masks.fill(0);
                self.render = Some(render);
            }
            return if self.counted {
                Action::Reply {
                    second: 0xf355_ff00 | u32::from(index),
                    final_block: complete,
                }
            } else {
                Action::Interrupt
            };
        }

        if self.packet.is_empty() && self.count == 0 {
            if self.counted && mail == 0xcdd1_0003 {
                return Action::Nothing;
            }
            if self.counted {
                self.count = usize::from(mail as u16);
                if self.count == 0 {
                    note("JAUDIO sync without render".into());
                }
                return Action::Nothing;
            }
            self.count = match opcode(mail) {
                1 => 5,
                2 | 0x0c => 3,
                _ => 1,
            };
        }
        self.packet.push(mail);
        if self.packet.len() < self.count {
            return Action::Nothing;
        }
        let packet = std::mem::take(&mut self.packet);
        self.count = 0;
        let header = packet[0];
        let op = opcode(header);
        if let Err(reason) = self.command(&packet, cx, aux) {
            note(format!("JAUDIO command {op:#04x}: {reason}"));
        }
        if self.counted {
            if op == 2 && self.render.is_some() {
                return Action::Nothing;
            }
            return Action::Reply {
                second: 0xf355_0000 | (header >> 16),
                final_block: false,
            };
        }
        match op {
            2 => Action::Mail(0x8000_0000 | ((header >> 16) & 0xff)),
            3 => Action::Nothing,
            _ => Action::Mail(0x8000_0062 + 2 * u32::from(op)),
        }
    }

    fn command(
        &mut self,
        packet: &[u32],
        cx: &mut Context<'_>,
        aux: &[u8],
    ) -> Result<(), &'static str> {
        let [header, args @ ..] = packet else {
            return Err("empty packet");
        };
        if *header & 0x8000_0000 == 0 {
            return Err("missing command bit");
        }
        let op = opcode(*header);
        let low = *header as u16;
        match (self.counted, op, args) {
            (_, 0 | 3, []) => {}
            (_, 1, [voices, setup, afc, reverb]) => {
                let setup = read(cx, *setup, if self.counted { 0x500 } else { 0x400 })?.to_vec();
                let afc = read(cx, *afc, 64)?;
                for (dst, word) in self.setup.iter_mut().zip(words(&setup)) {
                    *dst = word as i16;
                }
                for (pair, word) in self.afc.iter_mut().zip(afc.as_chunks::<4>().0) {
                    *pair = [
                        i16::from_be_bytes([word[0], word[1]]),
                        i16::from_be_bytes([word[2], word[3]]),
                    ];
                }
                self.voices = low;
                self.voice_table = *voices;
                self.reverb_table = *reverb;
                self.data.fill(0);
                self.reverb = Default::default();
                self.rear_left.fill(0);
                self.rear_right.fill(0);
            }
            (_, 2, [left, right]) => {
                let blocks = (*header >> 16) as u8;
                if blocks > 0 {
                    self.render = Some(Render {
                        gain: low,
                        blocks,
                        index: 0,
                        output: [*left, *right],
                        next_group: false,
                        masks: vec![0; usize::from(self.voices).div_ceil(16)],
                    });
                }
            }
            (true, 4 | 5, [main, local]) => {
                let first = usize::from(*local as u16);
                let data = self
                    .data
                    .get_mut(first..first + usize::from(low))
                    .ok_or("DSP data range")?;
                if op == 4 {
                    for (dest, value) in
                        data.iter_mut()
                            .zip(words(read(cx, *main, usize::from(low) * 2)?))
                    {
                        *dest = value;
                    }
                } else {
                    write(
                        cx,
                        *main,
                        &data
                            .iter()
                            .flat_map(|v| v.to_be_bytes())
                            .collect::<Vec<_>>(),
                    )?;
                }
            }
            (true, 6, [source, dest]) => {
                let first = (source & 0x7fff_fffe) as usize;
                let input = aux
                    .get(first..first + usize::from(low) * 2)
                    .ok_or("ARAM range")?;
                write(cx, *dest, input)?;
            }
            (true, 7, [a, b]) => {
                let a_words = read(cx, *a, usize::from(low) * 2)?.to_vec();
                let b_words = read(cx, *b, usize::from(low) * 2)?.to_vec();
                write(cx, *a, &b_words)?;
                write(cx, *b, &a_words)?;
            }
            (true, 8, [a, b]) => {
                let bytes = usize::from((*header >> 16) as u8) * 2;
                let gain = i64::from(low as i16);
                let a_words = read(cx, *a, bytes)?.to_vec();
                let sum: Vec<_> = words(&a_words)
                    .zip(words(read(cx, *b, bytes)?))
                    .flat_map(|(x, y)| {
                        sample_i16(i64::from(x as i16) + ((i64::from(y as i16) * gain) >> 16))
                            .to_be_bytes()
                    })
                    .collect();
                write(cx, *a, &sum)?;
            }
            (true, 9, [from, to]) => {
                let bytes = read(cx, *from, usize::from(low) * 2)?.to_vec();
                write(cx, *to, &bytes)?;
            }
            (true, 0x0d, [address]) => self.retained_address = *address,
            (false, 0x0c, [samples, coefficients]) => {
                let mut input = read(cx, *samples, 256)?.to_vec();
                let coef = read(cx, *coefficients, 256)?.to_vec();
                let taps: Vec<_> = words(&coef[..8]).map(|word| word as i16).collect();
                let mut history = [
                    self.data[0] as i16,
                    self.data[1] as i16,
                    self.data[2] as i16,
                    self.data[3] as i16,
                ];
                for word in &mut input.as_chunks_mut::<2>().0[..SAMPLES] {
                    let x = i16::from_be_bytes(*word);
                    let y = sample_i16(
                        (history
                            .iter()
                            .zip(&taps)
                            .map(|(&x, &k)| i64::from(x) * i64::from(k))
                            .sum::<i64>())
                            >> 15,
                    );
                    history = [x, history[0], y, history[2]];
                    *word = y.to_be_bytes();
                }
                for (dest, value) in self.data.iter_mut().zip(history) {
                    *dest = value as u16;
                }
                write(cx, *samples, &input)?;
                write(cx, *coefficients, &coef)?;
            }
            _ => return Err("uncovered command or operand count"),
        }
        Ok(())
    }

    fn block(
        &mut self,
        render: &Render,
        cx: &mut Context<'_>,
        aux: &[u8],
        note: &mut impl FnMut(String),
    ) {
        let mut planes = [[0; SAMPLES]; DESTINATIONS.len()];
        let mut returns = Vec::new();
        if self.reverb_table != 0 {
            for slot in 0..4 {
                match self.read_reverb(slot, cx, &mut planes) {
                    Ok(Some(value)) => returns.push(value),
                    Ok(None) => {}
                    Err(reason) => note(format!("JAUDIO reverb: {reason}")),
                }
            }
        }
        for index in 0..usize::from(self.voices) {
            if self.counted && render.masks[index / 16] & (0x8000 >> (index % 16)) == 0 {
                continue;
            }
            let pointer = self.voice_table.wrapping_add(index as u32 * 0x180);
            let Ok(bytes) = read(cx, pointer, 0x180) else {
                note("JAUDIO unmapped voice block".into());
                break;
            };
            let mut voice = [0; 0xc0];
            for (dst, word) in voice.iter_mut().zip(words(bytes)) {
                *dst = word;
            }
            if voice[0] == 0 || voice[1] != 0 {
                continue;
            }
            match self.voice(&mut voice, cx, aux, &mut planes, note) {
                Ok(()) => {
                    let data: Vec<_> = voice[..0x80]
                        .iter()
                        .flat_map(|word| word.to_be_bytes())
                        .collect();
                    if let Err(reason) = write(cx, pointer, &data) {
                        note(format!("JAUDIO voice writeback: {reason}"));
                    } else if voice[6] == 0
                        && voice[0x80] == 0x21
                        && let Err(reason) = write(
                            cx,
                            pointer.wrapping_add(0x8c * 2),
                            &get32(&voice, 0x8c).to_be_bytes(),
                        )
                    {
                        note(format!("JAUDIO stream base writeback: {reason}"));
                    }
                }
                Err(reason) => note(format!("JAUDIO voice: {reason}")),
            }
        }
        for (channel, (plane, pointer)) in [FRONT_LEFT, FRONT_RIGHT]
            .into_iter()
            .zip(render.output)
            .enumerate()
        {
            let data: Vec<_> = (0..SAMPLES)
                .flat_map(|i| {
                    let left = i64::from(self.rear_left[i]);
                    let right = i64::from(self.rear_right[i]);
                    let cross = match (self.counted, channel) {
                        (false, 0) => left - right / 2,
                        (false, _) => -left + right / 2,
                        (true, 0) => (left * 52 - right * 29) / 64,
                        (true, _) => (-left * 29 + right * 52) / 64,
                    };
                    let sample =
                        i64::from(planes[plane][i]) + i64::from(planes[8 + channel][i]) + cross;
                    sample_i16((sample * i64::from(render.gain)) >> 12).to_be_bytes()
                })
                .collect();
            if let Err(reason) = write(cx, pointer, &data) {
                note(format!("JAUDIO output: {reason}"));
            }
        }
        self.rear_left.copy_from_slice(&planes[REAR_LEFT]);
        self.rear_right.copy_from_slice(&planes[REAR_RIGHT]);
        for ReverbWrite {
            slot,
            pointer,
            samples,
            length,
        } in returns
        {
            let data: Vec<_> = samples
                .iter()
                .zip(&planes[4 + slot % 2])
                .flat_map(|(&sample, &send)| {
                    sample_i16(i64::from(sample) + i64::from(send)).to_be_bytes()
                })
                .collect();
            if let Err(reason) = write(cx, pointer, &data) {
                note(format!("JAUDIO reverb write: {reason}"));
            }
            self.reverb[slot].slot = (self.reverb[slot].slot + 1) % length;
        }
    }

    fn read_reverb(
        &mut self,
        slot: usize,
        cx: &mut Context<'_>,
        planes: &mut Planes,
    ) -> Result<Option<ReverbWrite>, &'static str> {
        let regs: Vec<_> = words(read(
            cx,
            self.reverb_table.wrapping_add(slot as u32 * 32),
            32,
        )?)
        .collect();
        let (flags, length) = (regs[0], usize::from(regs[1]));
        if flags == 0 || length == 0 {
            return Ok(None);
        }
        let state = &mut self.reverb[slot];
        state.slot %= length;
        let pointer = get32(&regs, 2).wrapping_add((state.slot * SAMPLES * 2) as u32);
        let mut raw = [0i16; SAMPLES + 8];
        raw[..8].copy_from_slice(&state.history);
        for (word, value) in raw[8..]
            .iter_mut()
            .zip(words(read(cx, pointer, SAMPLES * 2)?))
        {
            *word = value as i16;
        }
        state.history.copy_from_slice(&raw[SAMPLES..]);
        let fir = |source: &[i16; SAMPLES + 8]| {
            std::array::from_fn(|i| {
                sample_i16(round_q15(
                    source[i..i + 8]
                        .iter()
                        .zip(&regs[8..])
                        .map(|(&x, &coef)| i64::from(x) * i64::from(coef as i16))
                        .sum(),
                ))
            })
        };
        let mut previous = if flags & 1 != 0 {
            fir(&raw)
        } else {
            raw[..SAMPLES].try_into().expect("fixed-width slice")
        };
        for pair in regs[4..8].as_chunks::<2>().0 {
            if let Some(dest) = destination(pair[0]) {
                let gain = i64::from(pair[1] as i16);
                for (out, &sample) in planes[dest].iter_mut().zip(&previous) {
                    *out += round_q15(i64::from(sample) * gain) as i32;
                }
            }
        }
        if flags & 2 != 0 {
            if flags & 1 != 0 {
                raw[..SAMPLES].copy_from_slice(&previous);
            }
            previous = fir(&raw);
        }
        Ok(Some(ReverbWrite {
            slot,
            pointer,
            samples: previous,
            length,
        }))
    }

    fn voice(
        &self,
        voice: &mut [u16; 0xc0],
        cx: &mut Context<'_>,
        aux: &[u8],
        planes: &mut Planes,
        note: &mut impl FnMut(String),
    ) -> Result<(), &'static str> {
        let format = voice[0x80];
        let reset = voice[6] == 0 && std::mem::take(&mut voice[4]) != 0;
        if reset {
            voice[0x32] = 0;
            voice[0x40..0x6a].fill(0);
            voice[5] = 0;
        }
        let mut samples = if voice[6] != 0 {
            [voice[0x33] as i16; SAMPLES]
        } else if matches!(format, 0 | 1 | 3 | 4 | 7 | 0x0a | 0x0b | 0x0c) {
            let mut phase = voice[0x30];
            let pitch = voice[2];
            let samples = std::array::from_fn(|_| {
                let i = usize::from(phase >> 11);
                let table_index = usize::from(phase >> 10);
                phase = phase.wrapping_add(pitch / 2);
                match format {
                    0 => {
                        if i < 16 {
                            -8192
                        } else {
                            8192
                        }
                    }
                    1 => (((i as i16) << 11) >> 11) * 1024,
                    3 => {
                        if i < 24 {
                            -8192
                        } else {
                            8192
                        }
                    }
                    4 => self.setup[256 + 64 + table_index],
                    7 | 0x0a => self.setup[256 + table_index],
                    0x0b => self.setup[256 + 128 + table_index],
                    _ => self.setup[256 + 192 + table_index],
                }
            });
            voice[0x30] = phase;
            samples
        } else {
            self.source(voice, cx, aux, reset)?
        };
        filter(voice, &mut samples);
        voice[0x33] = samples[SAMPLES - 1] as u16;
        if self.counted && voice[0x2c] != 0 {
            let x = usize::from((voice[0x28] >> 8) & 127);
            let y = usize::from(voice[0x28] & 127);
            let table = &self.setup[512..640];
            let current = voice[0x2a] as i16;
            let target = release_target(current, voice[0x2b] as i16, voice[0x85]);
            let positions = [(127 - x, 127 - y), (x, 127 - y), (127 - x, y), (x, y)];
            for (i, (horizontal, depth)) in positions.into_iter().enumerate() {
                let weight = (i64::from(table[horizontal]) * i64::from(table[depth])) >> 15;
                let start = (i64::from(current) * weight) >> 15;
                let end = (i64::from(target) * weight) >> 15;
                mix_route(&mut planes[i], &samples, start, end);
                let reverb = i64::from(voice[0x29] as i16);
                mix_route(
                    &mut planes[4 + i],
                    &samples,
                    (start * reverb) >> 15,
                    (end * reverb) >> 15,
                );
            }
            voice[0x2a] = target as u16;
            if voice[0x85] != 0 && target == 0 {
                voice[1] = 1;
            }
        } else {
            let release = voice[0x85];
            let mut silent = true;
            for route in voice[0x08..0x20].as_chunks_mut::<4>().0 {
                if route[0] == 0 {
                    continue;
                }
                let Some(dest) = destination(route[0]) else {
                    note(format!("JAUDIO destination {:#06x}", route[0]));
                    continue;
                };
                let current = route[2] as i16;
                let target = release_target(current, route[1] as i16, release);
                mix_route(
                    &mut planes[dest],
                    &samples,
                    i64::from(current),
                    i64::from(target),
                );
                route[2] = target as u16;
                silent &= target == 0;
            }
            if release != 0 && silent {
                voice[1] = 1;
            }
        }
        Ok(())
    }

    fn source(
        &self,
        voice: &mut [u16; 0xc0],
        cx: &mut Context<'_>,
        aux: &[u8],
        reset: bool,
    ) -> Result<[i16; SAMPLES], &'static str> {
        let format = voice[0x80];
        if !matches!(format, 0x05 | 0x08 | 0x09 | 0x10 | 0x21) {
            return Err("unknown source format");
        }
        let ratio = voice[2];
        let phase = voice[0x30] & 0xfff;
        let new_samples = (usize::from(phase) + SAMPLES * usize::from(ratio)) >> 12;
        let mut source = Vec::with_capacity(4 + new_samples);
        source.extend(voice[0x3c..0x40].iter().map(|&sample| sample as i16));
        let main = format == 0x21;
        let mut position = if main {
            u32::from(voice[0x34])
        } else {
            get32(voice, 0x34)
        };
        let end = if main {
            u32::from(voice[0x8a])
        } else {
            get32(voice, 0x8a)
        };
        let loop_index = if main { 0 } else { get32(voice, 0x88) };
        let mut base = get32(voice, 0x8c);
        let mut pending = usize::from(voice[0x32]).min(16);
        let mut rolling = [voice[0x67] as i16, voice[0x66] as i16];
        let mut cursor = if reset {
            let offset = match format {
                0x05 => position / 16 * 5,
                0x09 => position / 16 * 9,
                0x08 => position,
                _ => position.wrapping_mul(2),
            };
            base.wrapping_add(offset)
        } else {
            get32(voice, 0x38)
        };
        let mut last_sample = voice[0x3f] as i16;
        let mut ended = false;
        for _ in 0..new_samples {
            if position >= end {
                if voice[0x81] != 0 && loop_index < end {
                    position = loop_index;
                    pending = 0;
                    rolling = [voice[0x82] as i16, voice[0x83] as i16];
                    if main {
                        base = get32(voice, 0x88);
                    }
                } else {
                    ended = true;
                    source.push(if main { last_sample } else { 0 });
                    continue;
                }
            }
            let sample = match format {
                0x08 => {
                    cursor = base.wrapping_add(position);
                    i16::from(*aux.get(cursor as usize).ok_or("PCM8 ARAM range")? as i8) << 8
                }
                0x10 | 0x21 => {
                    cursor = base.wrapping_add(position.wrapping_mul(2));
                    let bytes = if main {
                        read(cx, cursor, 2)?
                    } else {
                        aux.get(cursor as usize..cursor as usize + 2)
                            .ok_or("PCM16 ARAM range")?
                    };
                    i16::from_be_bytes([bytes[0], bytes[1]])
                }
                _ => {
                    let size = if format == 0x09 { 9 } else { 5 };
                    if pending == 0 {
                        cursor = base.wrapping_add((position / 16).wrapping_mul(size as u32));
                        let packet = aux
                            .get(cursor as usize..cursor as usize + size)
                            .ok_or("AFC ARAM range")?;
                        let format = if size == 9 {
                            AfcFormat::FourBit
                        } else {
                            AfcFormat::TwoBit
                        };
                        let decoded = decode_afc(format, packet, &self.afc, &mut rolling)
                            .ok_or("AFC packet")?;
                        for (dest, sample) in voice[0x58..0x68].iter_mut().zip(decoded) {
                            *dest = sample as u16;
                        }
                        pending = 16 - (position as usize % 16);
                        cursor = cursor.wrapping_add(size as u32);
                    }
                    let sample = voice[0x68 - pending] as i16;
                    pending -= 1;
                    sample
                }
            };
            position += 1;
            last_sample = sample;
            source.push(sample);
        }
        if main {
            voice[0x34] = position as u16;
            set32(voice, 0x8c, base);
            cursor = base.wrapping_add(position.wrapping_mul(2));
            ended |= voice[0x81] == 0 && position >= end;
        } else {
            set32(voice, 0x34, position);
        }
        set32(voice, 0x38, cursor);
        set32(voice, 0x3a, end.saturating_sub(position));
        voice[0x36] = end.saturating_sub(position).min(u32::from(u16::MAX)) as u16;
        voice[0x32] = pending as u16;
        if ended {
            voice[1] = 1;
            voice[5] = 1;
        }
        let phases: [[i16; 4]; 64] = self.setup[..256]
            .as_chunks::<4>()
            .0
            .try_into()
            .expect("fixed-width slice");
        let (samples, phase, carried) =
            resample(&source, &phases, phase, ratio).ok_or("resample range")?;
        voice[0x30] = phase;
        for (dest, sample) in voice[0x3c..0x40].iter_mut().zip(carried) {
            *dest = sample as u16;
        }
        Ok(samples)
    }
}

fn filter(voice: &mut [u16; 0xc0], samples: &mut [i16; SAMPLES]) {
    let flags = voice[0x84];
    let taps = usize::from(flags & 31).min(20);
    if taps != 0 {
        let mut history: Vec<_> = voice[0x40..0x40 + taps]
            .iter()
            .map(|&value| value as i16)
            .collect();
        for sample in samples.iter_mut() {
            history.rotate_left(1);
            history[taps - 1] = *sample;
            let sum: i64 = history
                .iter()
                .zip(&voice[0x90..0x90 + taps])
                .map(|(&source, &coefficient)| i64::from(source) * i64::from(coefficient as i16))
                .sum();
            *sample = sample_i16(sum >> 15);
        }
        for (dest, value) in voice[0x40..].iter_mut().zip(history) {
            *dest = value as u16;
        }
    }
    if flags & 32 != 0 && voice[0xa4..0xa8] != [0x7fff, 0, 0, 0] {
        let mut history = [
            voice[0x54] as i16,
            voice[0x55] as i16,
            voice[0x56] as i16,
            voice[0x57] as i16,
        ];
        for sample in samples.iter_mut() {
            let input = *sample;
            let sum: i64 = history
                .iter()
                .zip(&voice[0xa4..0xa8])
                .map(|(&source, &coefficient)| i64::from(source) * i64::from(coefficient as i16))
                .sum();
            *sample = sample_i16(sum >> 15);
            history = [input, history[0], *sample, history[2]];
        }
        for (dest, value) in voice[0x54..].iter_mut().zip(history) {
            *dest = value as u16;
        }
    }
    let coefficient = i64::from(voice[0xa8]);
    if coefficient != 0 {
        let mut previous_out = voice[0x68] as i16;
        let mut previous_in = voice[0x69] as i16;
        for sample in samples.iter_mut() {
            let delta = i64::from(*sample) - i64::from(previous_in);
            previous_in = *sample;
            previous_out = sample_i16(i64::from(previous_out) + ((delta * coefficient) >> 7));
            *sample = previous_out;
        }
        voice[0x68] = previous_out as u16;
        voice[0x69] = previous_in as u16;
    }
}

fn release_target(current: i16, target: i16, release: u16) -> i16 {
    if release == 0 { target } else { current / 2 }
}

fn mix_route(out: &mut [i32; SAMPLES], input: &[i16; SAMPLES], current: i64, target: i64) {
    for (i, (out, &sample)) in out.iter_mut().zip(input).enumerate() {
        let steps = (i.saturating_sub(1) / 2).min(32) as i64;
        let gain = current + (((target - current) * steps) >> 5);
        *out = out.saturating_add(((i64::from(sample) * gain) >> 16) as i32);
    }
}

fn opcode(header: u32) -> u8 {
    ((header >> 24) & 0x7f) as u8
}

fn get32(words: &[u16], i: usize) -> u32 {
    (u32::from(words[i]) << 16) | u32::from(words[i + 1])
}

fn set32(words: &mut [u16], i: usize, value: u32) {
    words[i] = (value >> 16) as u16;
    words[i + 1] = value as u16;
}

fn destination(address: u16) -> Option<usize> {
    DESTINATIONS
        .iter()
        .position(|&candidate| candidate == address)
}

fn round_q15(product: i64) -> i64 {
    (product + 0x3fff + ((product >> 15) & 1)) >> 15
}

fn read<'a>(cx: &'a mut Context<'_>, address: u32, size: usize) -> Result<&'a [u8], &'static str> {
    cx.read_dma_ram(address & cx.main_address_mask(), size)
        .ok_or("unmapped read")
}

fn write(cx: &mut Context<'_>, address: u32, data: &[u8]) -> Result<(), &'static str> {
    cx.write_ram(address & cx.main_address_mask(), data)
        .then_some(())
        .ok_or("unmapped write")
}

fn words(bytes: &[u8]) -> impl Iterator<Item = u16> + '_ {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|word| u16::from_be_bytes(*word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_reset_clears_filter_history_but_preserves_resampler_carry() {
        let mut machine =
            crate::Machine::new(crate::Config::new(crate::Profile::GameCube), crate::NullBus);
        machine.attach_gamecube(
            crate::HardwareConfig::default(),
            vec![],
            None,
            crate::hw::SilentHost,
        );
        let mut voice = [0; 0xc0];
        voice[4] = 1;
        voice[0x3c..0x6a].fill(17);
        voice[0x84] = 32;
        voice[0xa4] = 0x7fff;
        let audio = JAudio::new(false);
        machine.hardware_operation(0, |_, cx| {
            audio
                .voice(
                    &mut voice,
                    cx,
                    &[],
                    &mut [[0; SAMPLES]; DESTINATIONS.len()],
                    &mut |note| panic!("{note}"),
                )
                .unwrap();
        });
        assert_eq!(voice[4], 0);
        assert_eq!(&voice[0x3c..0x40], &[17; 4]);
        assert!(voice[0x40..0x6a].iter().all(|&value| value == 0));

        voice[0x68] = 20;
        voice[0x69] = 10;
        voice[0xa8] = 64;
        let mut samples = [0; SAMPLES];
        samples[..3].copy_from_slice(&[30, 10, -10]);
        filter(&mut voice, &mut samples);
        assert_eq!(samples[..4], [30, 20, 10, 15]);
        assert_eq!(voice[0x68], 15);
        assert_eq!(voice[0x69], 0);
    }

    #[test]
    fn counted_commands_acknowledge_ram_round_trips_and_retain_the_0d_address() {
        let mut machine =
            crate::Machine::new(crate::Config::new(crate::Profile::GameCube), crate::NullBus);
        machine.attach_gamecube(
            crate::HardwareConfig::default(),
            vec![],
            None,
            crate::hw::SilentHost,
        );
        machine.hardware_operation(0, |_, cx| {
            let mut audio = JAudio::new(true);
            audio.data[0x100] = 0xffff;
            audio
                .command(&[0x8100_0000, 0, 0x3000, 0x4000, 0], cx, &[])
                .unwrap();
            assert!(cx.write_ram(0x1000, &[0xde, 0xad, 0xbe, 0xef]));
            for packet in [
                &[0x8400_0002, 0x1000, 0x101][..],
                &[0x8500_0003, 0x2000, 0x100][..],
                &[0x8d12_0000, 0x8000_3210][..],
            ] {
                assert!(matches!(
                    audio.take(packet.len() as u32, cx, &[], |note| panic!("{note}")),
                    Action::Nothing
                ));
                for (i, &mail) in packet.iter().enumerate() {
                    let result = audio.take(mail, cx, &[], |note| panic!("{note}"));
                    if i + 1 == packet.len() {
                        assert!(
                            matches!(result, Action::Reply { second, final_block: false }
                            if second == 0xf355_0000 | packet[0] >> 16)
                        );
                    } else {
                        assert!(matches!(result, Action::Nothing));
                    }
                }
            }
            assert_eq!(
                cx.read_ram(0x2000, 6),
                Some(&[0, 0, 0xde, 0xad, 0xbe, 0xef][..])
            );
            assert_eq!(audio.retained_address, 0x8000_3210);
        });
    }

    #[test]
    fn main_memory_pcm_loops_to_the_new_base_or_holds_its_last_sample() {
        let mut machine =
            crate::Machine::new(crate::Config::new(crate::Profile::GameCube), crate::NullBus);
        machine.attach_gamecube(
            crate::HardwareConfig::default(),
            vec![],
            None,
            crate::hw::SilentHost,
        );
        machine.hardware_operation(0, |_, cx| {
            assert!(cx.write_ram(0x1000, &[0x10, 0, 0x20, 0]));
            assert!(cx.write_ram(0x2000, &[0x30, 0, 0x40, 0]));
            let mut audio = JAudio::new(false);
            for taps in audio.setup[..256].as_chunks_mut::<4>().0 {
                taps[3] = 0x7fff;
            }
            for looping in [false, true] {
                let mut voice = [0; 0xc0];
                voice[2] = 0x1000;
                voice[4] = 1;
                voice[0x3f] = 16;
                voice[0x80] = 0x21;
                voice[0x81] = u16::from(looping);
                voice[0x89] = 0x2000;
                voice[0x8a] = 2;
                voice[0x8d] = 0x1000;
                let samples = audio.source(&mut voice, cx, &[], true).unwrap();
                assert_eq!(samples[..3], [15, 4095, 8191]);
                assert_eq!(voice[0x34], 2);
                assert_eq!(get32(&voice, 0x3a), 0);
                if looping {
                    assert_eq!(get32(&voice, 0x8c), 0x2000);
                    assert_eq!(samples[3..5], [12287, 16383]);
                    assert_eq!(voice[1], 0);
                } else {
                    assert!(samples[3..].iter().all(|&value| value == 8191));
                    assert_eq!(voice[1], 1);
                }
            }
        });
    }

    #[test]
    fn voice_and_reverb_fixture_scales_follow_the_guest_words() {
        let mut planes = [[0; SAMPLES]; DESTINATIONS.len()];
        let mut sound = JAudio::new(false);
        let mut voice = [0; 0xc0];
        voice[0] = 1;
        voice[6] = 1;
        voice[8] = 0xd00;
        voice[9] = 0x4000;
        voice[0x33] = 4096;
        let mut machine =
            crate::Machine::new(crate::Config::new(crate::Profile::GameCube), crate::NullBus);
        machine.attach_gamecube(
            crate::HardwareConfig::default(),
            vec![],
            None,
            crate::hw::SilentHost,
        );
        machine.hardware_operation(0, |_, cx| {
            sound
                .voice(&mut voice, cx, &[], &mut planes, &mut |flag| {
                    panic!("{flag}")
                })
                .unwrap();
            assert_eq!(&planes[0][..7], &[0, 0, 0, 32, 32, 64, 64]);
            assert_eq!(&planes[0][65..], &[1024; 15]);
            assert_eq!(voice[10], 0x4000);

            sound.reverb_table = 0x1000;
            let mut regs: [u16; 16] = [0; 16];
            regs[..8].copy_from_slice(&[1, 1, 0, 0x2000, 0x0d00, 0x4000, 0x0d60, 0xc000]);
            regs[15] = 0x7fff;
            assert!(
                cx.write_ram(
                    0x1000,
                    &regs
                        .into_iter()
                        .flat_map(u16::to_be_bytes)
                        .collect::<Vec<_>>()
                )
            );
            let mut ring = [0i16; 80];
            ring[..4].copy_from_slice(&[1000, -1000, 2000, -2000]);
            assert!(
                cx.write_ram(
                    0x2000,
                    &ring
                        .into_iter()
                        .flat_map(i16::to_be_bytes)
                        .collect::<Vec<_>>()
                )
            );
            planes = [[0; SAMPLES]; DESTINATIONS.len()];
            let result = sound.read_reverb(0, cx, &mut planes).unwrap().unwrap();
            assert_eq!(&result.samples[..5], &[0, 1000, -1000, 2000, -2000]);
            assert_eq!(&planes[0][..5], &[0, 500, -500, 1000, -1000]);
            assert_eq!(&planes[1][..5], &[0, -500, 500, -1000, 1000]);
        });
    }

    #[test]
    fn waveform_tables_step_two_entries_at_measured_pitch() {
        let mut sound = JAudio::new(false);
        for table in 0..4 {
            for index in 0..64 {
                sound.setup[256 + table * 64 + index] =
                    512 * table as i16 + 16 * index as i16 - 512;
            }
        }
        let mut machine =
            crate::Machine::new(crate::Config::new(crate::Profile::GameCube), crate::NullBus);
        machine.attach_gamecube(
            crate::HardwareConfig::default(),
            vec![],
            None,
            crate::hw::SilentHost,
        );
        machine.hardware_operation(0, |_, cx| {
            for (format, first) in [(0x04, 0), (0x07, -256)] {
                let mut voice = [0; 0xc0];
                voice[0] = 1;
                voice[2] = 0x1000;
                voice[0x08..0x0b].copy_from_slice(&[0x0d00, 0x4000, 0x4000]);
                voice[0x80] = format;
                let mut planes = [[0; SAMPLES]; DESTINATIONS.len()];
                sound
                    .voice(&mut voice, cx, &[], &mut planes, &mut |reason| {
                        panic!("{reason}")
                    })
                    .unwrap();
                // Output gain 0x2000 doubles the front-left plane.
                let output = planes[FRONT_LEFT].map(|sample| sample * 2);
                let expected = std::array::from_fn(|i| first + (i % 32) as i32 * 16);
                assert_eq!(output, expected);
                assert_eq!(voice[0x30], 0x8000);
            }
        });
    }

    #[test]
    fn pcm_pitch_and_levels_hold_at_one_and_half_rate() {
        let mut machine =
            crate::Machine::new(crate::Config::new(crate::Profile::GameCube), crate::NullBus);
        machine.attach_gamecube(
            crate::HardwareConfig::default(),
            vec![],
            None,
            crate::hw::SilentHost,
        );
        let mut aram = Vec::new();
        for i in 0..1024 {
            let value =
                (8192.0 * (f64::from(i) * std::f64::consts::TAU / 32.0).sin()).round() as i16;
            aram.extend(value.to_be_bytes());
        }
        for counted in [false, true] {
            let mut audio = JAudio::new(counted);
            // Interpolate between two of the carried source taps.
            for (i, phase) in audio.setup[..256]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .enumerate()
            {
                phase[2] = (32767 - i * 512) as i16;
                phase[3] = (i * 512) as i16;
            }
            for pitch in [0x0800_u16, 0x1000] {
                for initial_level in [0x2000, 0x4000] {
                    let mut voice = [0; 0xc0];
                    voice[0] = 1;
                    voice[2] = pitch;
                    voice[4] = 1;
                    voice[8] = 0x0d00;
                    voice[9] = 0x4000;
                    voice[10] = initial_level;
                    voice[0x80] = 0x10;
                    voice[0x8b] = 1024;
                    let mut output = Vec::new();
                    machine.hardware_operation(0, |_, cx| {
                        for _ in 0..8 {
                            let mut planes = [[0; SAMPLES]; DESTINATIONS.len()];
                            audio
                                .voice(&mut voice, cx, &aram, &mut planes, &mut |flag| {
                                    panic!("{flag}");
                                })
                                .unwrap();
                            assert!(planes[1..].iter().flatten().all(|&sample| sample == 0));
                            output.extend(planes[0].map(|sample| sample * 2));
                            assert_eq!(voice[10], 0x4000);
                        }
                    });
                    let signal = &output[SAMPLES..];
                    let peaks: Vec<_> = signal
                        .windows(3)
                        .enumerate()
                        .filter_map(|(i, x)| {
                            (x[1] >= x[0] && x[1] > x[2] && x[1] > 1000).then_some(i)
                        })
                        .collect();
                    let period =
                        (peaks[peaks.len() - 1] - peaks[0]) as f64 / (peaks.len() - 1) as f64;
                    let expected_period = 32.0 * 4096.0 / f64::from(pitch);
                    assert!((period / expected_period - 1.0).abs() < 0.01);
                    let average_power = signal.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>()
                        / signal.len() as f64;
                    let expected_power = 4096_f64.powi(2) / 2.0;
                    assert!((10.0 * (average_power / expected_power).log10()).abs() < 1.0);
                }
            }
        }
    }

    #[test]
    fn jac_and_counted_render_keep_command_and_sync_mails_separate() {
        let mut machine =
            crate::Machine::new(crate::Config::new(crate::Profile::GameCube), crate::NullBus);
        machine.attach_gamecube(
            crate::HardwareConfig::default(),
            vec![],
            None,
            crate::hw::SilentHost,
        );
        for counted in [false, true] {
            let mut sound = JAudio::new(counted);
            machine.hardware_operation(0, |_, cx| {
                let mut voice = [0_u16; 0xc0];
                voice[0] = 1;
                voice[6] = 1;
                voice[8] = 0xd00;
                voice[9] = 0x4000;
                voice[10] = 0x4000;
                voice[0x33] = 4096;
                let data: Vec<_> = voice.into_iter().flat_map(u16::to_be_bytes).collect();
                assert!(cx.write_ram(0x1000, &data));
                let mut take = |mail| sound.take(mail, cx, &[], |reason| panic!("{reason}"));
                if counted {
                    assert!(matches!(take(5), Action::Nothing));
                }
                for mail in [0x8100_0001, 0x1000, 0x4000, 0x5000] {
                    assert!(matches!(take(mail), Action::Nothing));
                }
                let setup = take(0);
                if counted {
                    assert!(matches!(
                        setup,
                        Action::Reply {
                            second: 0xf355_8100,
                            final_block: false
                        }
                    ));
                    assert!(matches!(take(3), Action::Nothing));
                } else {
                    assert!(matches!(setup, Action::Mail(0x8000_0064)));
                }
                assert!(matches!(take(0x8201_2000), Action::Nothing));
                assert!(matches!(take(0x2000), Action::Nothing));
                let render = take(0x3000);
                if counted {
                    assert!(matches!(render, Action::Nothing));
                    assert!(matches!(take(0), Action::Nothing));
                    assert!(matches!(
                        take(0x8000),
                        Action::Reply {
                            second: 0xf355_ff01,
                            final_block: true
                        }
                    ));
                    assert!(matches!(take(0xcdd1_0003), Action::Nothing));
                } else {
                    assert!(matches!(render, Action::Mail(0x8000_0001)));
                    assert!(matches!(take(0), Action::Interrupt));
                }
                assert!(words(cx.read_ram(0x2000, 160).unwrap()).all(|v| v == 2048));
                assert!(words(cx.read_ram(0x3000, 160).unwrap()).all(|v| v == 0));
                assert_eq!(cx.read_ram(0x1000 + 0x100, 0x80).unwrap(), &data[0x100..]);
            });
        }
    }

    #[test]
    fn afc_packets_with_nonzero_history_are_independently_reproducible() {
        for (format, bits, codes) in [
            (
                AfcFormat::FourBit,
                4,
                vec![0x78, 0x13, 0x42, 0x7e, 0x05, 0x65, 0x10, 0x23],
            ),
            (AfcFormat::TwoBit, 2, vec![0x1b, 0xe4, 0x99, 0x66]),
        ] {
            let mut encoded = vec![0x25];
            encoded.extend(&codes);
            let mut coefficients = [[0; 2]; 16];
            coefficients[5] = [1024, -256];
            let mut history = [80, 35];
            let actual = decode_afc(format, &encoded, &coefficients, &mut history).unwrap();
            let mut expected = [0; 16];
            let mut h1 = 80;
            let mut h2 = 35;
            let codes_per_byte = 8 / bits;
            for (i, sample) in expected.iter_mut().enumerate() {
                let raw = (codes[i / codes_per_byte] >> (8 - bits * (i % codes_per_byte + 1)))
                    as i32
                    & ((1 << bits) - 1);
                let code = if raw >= (1 << (bits - 1)) {
                    raw - (1 << bits)
                } else {
                    raw
                };
                *sample = ((code * 8192 + h1 * 1024 - h2 * 256) >> 11) as i16;
                h2 = h1;
                h1 = i32::from(*sample);
            }
            assert_eq!(actual, expected);
            assert_eq!(history, [expected[15], expected[14]]);
        }
    }
}
