//! Observe a prospective audio program in private memory before any native
//! publications. The requests use project-owned PCM, not a title's input.

use super::AudioProgram;
mod wii;
use alchemii_accelerator::{Accelerator, Memory};
use alchemii_dsp::{Bus, Core, Event, RomRoutine};
use std::collections::BTreeMap;
pub(super) use wii::wii_ax;

const LIST: u32 = 0x1000;
const SEED: u32 = 0x2000;
const VOICE: u32 = 0x3000;
const UPDATES: u32 = 0x4000;
const SURROUND: u32 = 0x5000;
const STEREO: u32 = 0x6000;
const SOURCE: u32 = 0x0100;

#[derive(Clone, PartialEq, Debug)]
enum Operation {
    Mail(u32),
    Irq,
    Dma {
        write: bool,
        address: u32,
        bytes: u16,
    },
}

#[derive(Default)]
struct Samples(Vec<u8>);

impl Memory for Samples {
    fn read(&self, address: u32) -> u8 {
        self.0.get(address as usize).copied().unwrap_or(0)
    }

    fn write(&mut self, address: u32, value: u8) {
        if let Some(byte) = self.0.get_mut(address as usize) {
            *byte = value;
        }
    }
}

struct SampleRam<'a>(&'a [u8]);

impl Memory for SampleRam<'_> {
    fn read(&self, address: u32) -> u8 {
        self.0.get(address as usize).copied().unwrap_or(0)
    }

    fn write(&mut self, _: u32, _: u8) {
        unreachable!("read-only probe memory")
    }
}

struct Probe {
    core: Core,
    bus: ProbeBus,
}

struct ProbeBus {
    regs: BTreeMap<u16, u16>,
    ram: Vec<u8>,
    aram: Samples,
    main_samples: bool,
    accelerator: Accelerator,
    pending: Option<u32>,
    last_high: u16,
    last_low: u16,
    out: Option<u32>,
    irq: bool,
    raised: u8,
    trace: Vec<Operation>,
    failed: bool,
}

impl Bus for ProbeBus {
    fn read_register(&mut self, address: u16) -> u16 {
        match address {
            0xfffb | 0xffcb => 0,
            0xfffc => self
                .out
                .map_or(self.regs.get(&address).copied().unwrap_or(0), |mail| {
                    (mail >> 16) as u16 | 0x8000
                }),
            0xfffd => self
                .out
                .map_or(self.regs.get(&address).copied().unwrap_or(0), |mail| {
                    mail as u16
                }),
            0xfffe => self.last_high | if self.pending.is_some() { 0x8000 } else { 0 },
            0xffff => {
                if let Some(mail) = self.pending.take() {
                    self.last_low = mail as u16;
                }
                self.last_low
            }
            _ if Accelerator::owns(address) => {
                let memory = if self.main_samples {
                    &SampleRam(&self.ram) as &dyn Memory
                } else {
                    &self.aram as &dyn Memory
                };
                let (value, overflow) = self.accelerator.read(address, memory);
                if let Some(overflow) = overflow {
                    self.raised |= 1 << overflow.level();
                }
                value
            }
            _ => self.regs.get(&address).copied().unwrap_or(0),
        }
    }

    fn write_register(&mut self, address: u16, value: u16) {
        match address {
            0xfffb => {
                if value & 1 != 0 {
                    self.irq = true;
                    self.trace.push(Operation::Irq);
                }
            }
            0xfffd => {
                let high = self.regs.get(&0xfffc).copied().unwrap_or(0);
                let mail = (u32::from(high) << 16 | u32::from(value)) | 0x8000_0000;
                self.failed |= self.out.replace(mail).is_some();
                self.trace.push(Operation::Mail(mail));
            }
            0xfffc => {
                self.regs.insert(address, value & 0x7fff);
            }
            0xffc9 => {
                self.regs.insert(address, value & !4);
            }
            _ if Accelerator::owns(address) => {
                // Audio probes never write samples. Reject a Wii upload that
                // would modify an address outside its advertised DMA outputs.
                if self.main_samples && Accelerator::touches_memory_on_write(address) {
                    self.failed = true;
                    return;
                }
                if let Some(overflow) = self.accelerator.write(address, value, &mut self.aram) {
                    self.raised |= 1 << overflow.level();
                }
            }
            _ => {
                self.regs.insert(address, value);
            }
        }
    }

    fn take_interrupts(&mut self) -> u8 {
        std::mem::take(&mut self.raised)
    }

    fn dma(&mut self, length: u16, _: &mut [u16], data: &mut [u16]) {
        let control = self.read_register(0xffc9);
        let first = usize::from(self.read_register(0xffcd));
        let address =
            u32::from(self.read_register(0xffce)) << 16 | u32::from(self.read_register(0xffcf));
        let address = address
            & if self.main_samples {
                0x1fff_ffff
            } else {
                0x03ff_ffff
            };
        let bytes = usize::from(length).next_multiple_of(4);
        let write = control & 1 != 0;
        if control & 2 != 0 {
            self.failed = true;
            return;
        }
        let Some(ram) = self.ram.get_mut(address as usize..address as usize + bytes) else {
            self.failed = true;
            return;
        };
        let Some(data) = data.get_mut(first..first + bytes / 2) else {
            self.failed = true;
            return;
        };
        if self.main_samples && self.trace.len() >= 128 {
            self.failed = true;
            return;
        }
        self.trace.push(Operation::Dma {
            write,
            address,
            bytes: length,
        });
        for (word, bytes) in data.iter_mut().zip(ram.as_chunks_mut::<2>().0) {
            if write {
                *bytes = word.to_be_bytes();
            } else {
                *word = u16::from_be_bytes(*bytes);
            }
        }
    }
}

impl Probe {
    fn new(bytes: &[u8], destination: u32, start: u32) -> Option<Self> {
        let mut core = Core::new();
        let start = u16::try_from(start).ok()?;
        let destination = usize::try_from(destination).ok()?;
        let instructions = core.instruction_memory_mut();
        let (words, []) = bytes.as_chunks::<2>() else {
            return None;
        };
        for (dest, &word) in instructions
            .get_mut(destination..destination.checked_add(words.len())?)?
            .iter_mut()
            .zip(words)
        {
            *dest = u16::from_be_bytes(word);
        }
        core.start(start);
        Some(Self {
            core,
            bus: ProbeBus {
                regs: BTreeMap::new(),
                ram: vec![0; 0x8000],
                aram: Samples(vec![0; 0x2000]),
                main_samples: false,
                accelerator: Default::default(),
                pending: None,
                last_high: 0,
                last_low: 0,
                out: None,
                irq: false,
                raised: 0,
                trace: Vec::new(),
                failed: false,
            },
        })
    }

    fn until(&mut self, limit: usize, condition: impl Fn(&ProbeBus) -> bool) -> Option<()> {
        for _ in 0..limit {
            if self.bus.failed {
                return None;
            }
            if condition(&self.bus) {
                return Some(());
            }
            match self.core.step(&mut self.bus) {
                Event::None => {}
                Event::Rom { address } => match RomRoutine::at(address)? {
                    RomRoutine::Loader | RomRoutine::SwitchProgram => return None,
                    routine => {
                        self.core.mix(routine);
                        self.core.rom_return();
                    }
                },
                _ => return None,
            }
        }
        None
    }

    fn input(&mut self, word: u32) -> Option<()> {
        self.bus.last_high = (word >> 16) as u16 & 0x7fff;
        if self.bus.pending.replace(word).is_some() {
            return None;
        }
        self.until(32_768, |bus| bus.pending.is_none())
    }

    fn next_mail(&mut self) -> Option<u32> {
        self.until(128_000, |bus| bus.out.is_some())?;
        self.bus.out.take()
    }

    fn signal(&mut self, word: u32) -> Option<()> {
        self.core.raise(7);
        self.input(word)
    }

    fn output(&mut self, word: u32) -> Option<()> {
        self.until(128_000, |bus| bus.irq)?;
        (!std::mem::take(&mut self.bus.failed) && self.bus.out.take() == Some(word))
            .then_some(())?;
        self.bus.irq = false;
        Some(())
    }

    fn set_words(&mut self, address: u32, words: &[u16]) {
        for (bytes, &word) in self.bus.ram[address as usize..]
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(words)
        {
            *bytes = word.to_be_bytes();
        }
    }

    fn words(&self, address: u32, count: usize) -> Vec<u16> {
        self.bus.ram[address as usize..]
            .as_chunks::<2>()
            .0
            .iter()
            .take(count)
            .map(|bytes| u16::from_be_bytes(*bytes))
            .collect()
    }
}

pub(super) fn ax(bytes: &[u8], destination: u32, start: u32) -> Option<AudioProgram> {
    let mut probe = Probe::new(bytes, destination, start)?;
    probe.output(0xdcd1_0000)?;
    if probe.bus.trace != [Operation::Mail(0xdcd1_0000), Operation::Irq] {
        return None;
    }
    // Distinguish the revisions from their observed voice DMA footprint,
    // then predict the active and empty outputs of the remaining requests.
    let list = [
        0,
        0,
        SEED as u16,
        2,
        0,
        VOICE as u16,
        3,
        0x0e,
        0,
        SURROUND as u16,
        0,
        STEREO as u16,
        0x0f,
    ];
    probe.set_words(LIST, &list);
    let mut voice = [0; 98];
    voice[3] = VOICE as u16;
    voice[0x28] = UPDATES as u16;
    voice[0x38] = 0x0a;
    let mut family = None;
    for request in 0..4 {
        probe.bus.trace.clear();
        let active = request != 0;
        if active {
            voice[4] = 2;
            voice[6] = if family == Some(AudioProgram::LaterAx) {
                1
            } else {
                0
            };
            voice[7] = 1;
            voice[9] = 0x8000;
            voice[0x32] = 0x7fff;
            voice[0x3a] = SOURCE as u16;
            voice[0x3c] = SOURCE as u16 + if request == 3 { 31 } else { 511 };
            voice[0x3e] = SOURCE as u16;
            voice[0x4f] = 0x0800;
            voice[0x37] = u16::from(request == 3);
            for index in 0..512 {
                let offset = (SOURCE as usize + index) * 2;
                let sample = if index % 2 == 0 { 4096 } else { -4096_i16 };
                probe.bus.aram.0[offset..offset + 2].copy_from_slice(&sample.to_be_bytes());
            }
        }
        probe.set_words(VOICE, &voice);
        probe.input(0xbabe_0020)?;
        probe.input(LIST)?;
        probe.output(0xdcd1_0002)?;
        let voice_bytes = match probe.bus.trace.get(2)? {
            Operation::Dma {
                write: false,
                address: VOICE,
                bytes,
            } => *bytes,
            _ => return None,
        };
        let current = match voice_bytes {
            192 => AudioProgram::EarlyAx,
            196 => AudioProgram::LaterAx,
            _ => return None,
        };
        if family.is_some_and(|prior| prior != current) {
            return None;
        }
        family = Some(current);
        let dma = |write, address, bytes| Operation::Dma {
            write,
            address,
            bytes,
        };
        let mut predicted = vec![
            dma(false, LIST, 32),
            dma(false, SEED, 64),
            dma(false, VOICE, voice_bytes),
            dma(false, UPDATES, 128),
            dma(true, VOICE, voice_bytes),
            dma(true, SURROUND, 640),
        ];
        predicted.extend((0..5).map(|i| dma(true, STEREO + 128 * i, 128)));
        predicted.extend([Operation::Mail(0xdcd1_0002), Operation::Irq]);
        if probe.bus.trace != predicted {
            return None;
        }
        let result = probe.words(VOICE, usize::from(voice_bytes / 2));
        for index in [
            0, 1, 2, 3, 6, 7, 8, 9, 0x0a, 0x32, 0x33, 0x37, 0x38, 0x39, 0x3a, 0x3b, 0x3c,
        ] {
            if result[index] != voice[index] {
                return None;
            }
        }
        let cursor = match request {
            0 => 0,
            3 => SOURCE,
            _ => SOURCE + 160,
        };
        if result[0x3d] != 0 || u32::from(result[0x3e]) != cursor {
            return None;
        }
        let stereo = probe.words(STEREO, 320);
        for (index, pair) in stereo.as_chunks::<2>().0.iter().enumerate() {
            let expected = if !active {
                0
            } else if index % 2 == 0 {
                4095
            } else {
                -4096
            };
            if pair[0] != 0 || (i32::from(pair[1] as i16) - expected).abs() > 2 {
                return None;
            }
        }
        if probe.words(SURROUND, 320).iter().any(|&sample| sample != 0) {
            return None;
        }
        probe.input(0xcdd1_0003)?;
    }
    family
}

pub(super) fn jaudio(bytes: &[u8], destination: u32, start: u32) -> Option<AudioProgram> {
    const TABLES: u32 = 0x1800;
    const AFC: u32 = 0x2200;
    const LEFT: u32 = 0x5000;
    const RIGHT: u32 = 0x5800;

    let mut probe = Probe::new(bytes, destination, start)?;
    let greeting = probe.next_mail()?;
    let counted = match greeting {
        0x8888_1111 if probe.bus.trace == [Operation::Mail(greeting)] => false,
        0xdcd1_0000 => {
            probe.until(128, |bus| bus.irq)?;
            probe.bus.irq = false;
            if probe.next_mail()? != 0xf355_1111
                || probe.bus.trace
                    != [
                        Operation::Mail(greeting),
                        Operation::Irq,
                        Operation::Mail(0xf355_1111),
                    ]
            {
                return None;
            }
            true
        }
        _ => return None,
    };
    let dma = |write, address, bytes| Operation::Dma {
        write,
        address,
        bytes,
    };
    probe.bus.trace.clear();
    if counted {
        probe.signal(5)?;
    }
    for mail in [0x8100_0001, VOICE, TABLES, AFC, 0] {
        probe.input(mail)?;
    }
    let mut setup_trace = vec![
        dma(false, TABLES, if counted { 0x500 } else { 0x400 }),
        dma(false, AFC, 64),
    ];
    if counted {
        probe.output(0xdcd1_0004)?;
        if probe.next_mail()? != 0xf355_8100 {
            return None;
        }
        setup_trace.extend([
            Operation::Mail(0xdcd1_0004),
            Operation::Irq,
            Operation::Mail(0xf355_8100),
        ]);
    } else {
        if probe.next_mail()? != 0x8000_0064 {
            return None;
        }
        setup_trace.push(Operation::Mail(0x8000_0064));
    }
    if probe.bus.trace != setup_trace {
        return None;
    }
    for request in 0..4 {
        let mut voice = [0; 0xc0];
        voice[0] = u16::from(request != 0);
        voice[1] = u16::from(request == 3);
        voice[6] = 1;
        voice[0x33] = 4096;
        voice[8] = if request == 2 { 0x0d60 } else { 0x0d00 };
        voice[9] = 0x4000;
        voice[10] = 0x4000;
        probe.set_words(VOICE, &voice);
        probe.set_words(LEFT, &[0x5555; 80]);
        probe.set_words(RIGHT, &[0x5555; 80]);
        probe.bus.trace.clear();
        if counted {
            probe.signal(3)?;
        }
        for mail in [0x8201_2000, LEFT, RIGHT] {
            probe.input(mail)?;
        }
        let mut predicted = Vec::new();
        if counted {
            probe.signal(0)?;
            probe.input(0x8000)?;
        } else {
            if probe.next_mail()? != 0x8000_0001 {
                return None;
            }
            predicted.push(Operation::Mail(0x8000_0001));
            probe.input(0)?;
        }
        predicted.push(dma(false, 0, 128));
        predicted.push(dma(false, VOICE, 0x180));
        if matches!(request, 1 | 2) {
            predicted.push(dma(true, VOICE, 0x100));
        }
        if counted {
            probe.output(0xdcd1_0004)?;
            if probe.next_mail()? != 0xf355_ff01 {
                return None;
            }
            predicted.extend([
                Operation::Mail(0xdcd1_0004),
                Operation::Irq,
                Operation::Mail(0xf355_ff01),
            ]);
        } else {
            predicted.push(Operation::Irq);
        }
        predicted.extend([dma(true, LEFT, 160), dma(true, RIGHT, 160)]);
        if counted {
            probe.output(0xdcd1_0005)?;
            predicted.extend([Operation::Mail(0xdcd1_0005), Operation::Irq]);
            probe.input(0xcdd1_0003)?;
        } else {
            probe.until(128_000, |bus| bus.trace.len() >= predicted.len())?;
            probe.bus.irq = false;
        }
        if probe.bus.trace != predicted {
            return None;
        }
        let voice_back = probe.words(VOICE, voice.len());
        if voice_back != voice
            || probe.words(LEFT, 80).into_iter().any(|sample| {
                (i32::from(sample as i16) - if request == 1 { 2048 } else { 0 }).abs() > 2
            })
            || probe.words(RIGHT, 80).into_iter().any(|sample| {
                (i32::from(sample as i16) - if request == 2 { 2048 } else { 0 }).abs() > 2
            })
        {
            return None;
        }
    }
    Some(if counted {
        AudioProgram::MarioKartDoubleDash
    } else {
        AudioProgram::LuigisMansion
    })
}
