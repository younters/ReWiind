use super::{LIST, Operation, Probe, SEED, SOURCE, STEREO, SURROUND, UPDATES, VOICE};
use crate::hw::dsp::hle::ax::wii::{Abi, FRAME, Numbering};

const PLANE: u16 = (FRAME * 4) as u16;
const GREETING: u32 = 0xdcd1_0000;
const RESUMED: u32 = 0xdcd1_0001;
const COMPLETION: u32 = 0xdcd1_0002;
const SYNC: u32 = 0xdcd1_0004;

const SEND: u16 = 0x8000;
const EXTRA_SEND: u16 = 0x8800;
const RETURN: u16 = 0xa000;
const REMOTE: [u16; 4] = [0xc000, 0xc100, 0xc200, 0xc300];

fn dma(write: bool, address: impl Into<u32>, bytes: u16) -> Operation {
    Operation::Dma {
        write,
        address: address.into(),
        bytes,
    }
}

fn greeting(bytes: &[u8], destination: u32, start: u32) -> Result<Probe, &'static str> {
    let mut probe = Probe::new(bytes, destination, start).ok_or("instruction range")?;
    probe.bus.main_samples = true;
    probe.bus.ram.resize(0x10000, 0);
    probe.output(GREETING).ok_or("startup mail or interrupt")?;
    if probe.bus.trace != [Operation::Mail(GREETING), Operation::Irq] {
        return Err("startup operations");
    }
    Ok(probe)
}

#[derive(Default)]
struct List {
    words: Vec<u16>,
    operations: Vec<Operation>,
    size: u16,
}

impl List {
    fn command(
        &mut self,
        opcode: u16,
        args: &[u16],
        operations: impl IntoIterator<Item = Operation>,
    ) {
        self.words.push(opcode);
        self.words.extend(args);
        self.operations.extend(operations);
    }

    fn voice(&mut self, numbering: Numbering, bytes: u16, updates: bool) {
        let args = if numbering == Numbering::Old {
            self.command(4, &[0, VOICE as u16], []);
            &[][..]
        } else {
            &[0, VOICE as u16]
        };
        self.command(numbering.opcode(4), args, [dma(false, VOICE, bytes)]);
        if updates {
            self.operations.push(dma(false, UPDATES, 128));
        }
        self.operations.push(dma(true, VOICE, bytes));
    }

    fn output(&mut self, numbering: Numbering, dolby: bool) {
        let args = [0x8000, 0, SURROUND as u16, 0, STEREO as u16];
        self.command(
            numbering.opcode(if dolby { 12 } else { 11 }),
            &args[usize::from(numbering != Numbering::New)..],
            [dma(true, SURROUND, PLANE)],
        );
        if dolby {
            self.operations
                .push(dma(true, SURROUND + u32::from(PLANE), PLANE));
        }
        self.operations.push(dma(true, STEREO, PLANE));
    }

    fn submit(&mut self, numbering: Numbering, probe: &mut Probe) -> Result<bool, &'static str> {
        self.words.push(numbering.opcode(14));
        self.size = (self.words.len() as u16 * 2).next_multiple_of(32);
        self.words.resize(usize::from(self.size) / 2, 0);
        probe.set_words(LIST, &self.words);
        probe.bus.trace.clear();
        probe
            .input(0xbabe_0000 | u32::from(self.size))
            .ok_or("list length mail")?;
        probe.input(LIST).ok_or("list address mail")?;
        probe
            .until(128_000, |bus| bus.irq)
            .ok_or("list reply timeout")?;
        let first = probe.bus.out.take();
        probe.bus.irq = false;
        match first {
            Some(SYNC) => {
                probe
                    .output(COMPLETION)
                    .ok_or("completion mail after sync")?;
                Ok(true)
            }
            Some(COMPLETION) => Ok(false),
            _ => Err("list reply mail or interrupt"),
        }
    }

    fn check_trace(&self, probe: &Probe, sync: bool) -> Result<(), &'static str> {
        let mut expected = vec![dma(false, LIST, self.size)];
        expected.extend(self.operations.iter().cloned());
        if sync {
            expected.extend([Operation::Mail(SYNC), Operation::Irq]);
        }
        expected.extend([Operation::Mail(COMPLETION), Operation::Irq]);
        if probe.bus.trace != expected {
            return Err("list command, transfer or output address");
        }
        Ok(())
    }
}

// Determine the command numbers, the output operand count and the advertised
// transfer lengths from an inactive voice before trying either active layout.
fn discover(mut probe: Probe, numbering: Numbering) -> Result<Abi, &'static str> {
    let mut list = List::default();
    list.command(0, &[0, SEED as u16], []);
    list.voice(numbering, 0, false);
    list.output(numbering, false);
    probe.set_words(VOICE, &[0, 0, 0, VOICE as u16]);
    let sync = list.submit(numbering, &mut probe)?;
    let [
        _,
        Operation::Dma {
            write: false,
            address: SEED,
            bytes: seed_bytes,
        },
        Operation::Dma {
            write: false,
            address: VOICE,
            bytes: voice_bytes,
        },
        ..,
    ] = &probe.bus.trace[..]
    else {
        return Err("seed or voice transfer");
    };
    let abi = Abi {
        numbering,
        voice_bytes: *voice_bytes,
        updates: numbering == Numbering::Old,
        biquad: true,
        seed_bytes: *seed_bytes,
        sync,
    };
    if layouts(abi).all(|candidate| !candidate.valid()) {
        return Err("unsupported voice or seed transfer length");
    }
    list.operations[0] = dma(false, VOICE, abi.voice_bytes);
    list.operations[1] = dma(true, VOICE, abi.voice_bytes);
    list.operations.insert(0, dma(false, SEED, abi.seed_bytes));
    list.check_trace(&probe, sync)?;
    Ok(abi)
}

fn fixture(abi: Abi, request: usize) -> Vec<u16> {
    let mut voice = vec![0; usize::from(abi.voice_bytes).next_multiple_of(4) / 2];
    voice[3] = VOICE as u16;
    voice[4] = 2;
    voice[7] = 1;
    voice[8] = u16::from(request != 0);
    voice[10] = 0x8000;
    let mut set = |index, value| voice[abi.voice_index(index)] = value;
    set(58, 0x7fff);
    set(59, u16::from(request == 3));
    set(60, u16::from(request == 3));
    set(61, 0x000a);
    set(63, SOURCE as u16);
    set(65, SOURCE as u16 + if request < 2 { 511 } else { 39 });
    set(67, SOURCE as u16);
    set(84, 0x0800);
    set(112, u16::from(request == 1));
    set(113, 1);
    set(114, 0x8000);
    if abi.updates && request == 3 {
        voice[53] = 1;
        voice[57] = UPDATES as u16;
    }
    voice
}

// Establish the complete command argument shapes, two output variants, PCM
// routing, end and loop state, and the Remote channel layout in four requests.
fn confirm(mut probe: Probe, abi: Abi) -> Result<(), &'static str> {
    let numbering = abi.numbering;
    probe.set_words(SOURCE * 2, &[4096; 512]);
    probe.set_words(UPDATES, &[10, 0x8000]);
    let mut seeds = [0; 60];
    for (i, seed) in seeds[..36].as_chunks_mut::<3>().0.iter_mut().enumerate() {
        seed[1] = (i as u16 + 1) * 10;
    }
    probe.set_words(SEED, &seeds);
    let returns: Vec<_> = (1..=4)
        .flat_map(|scale| [0, scale * 100].repeat(FRAME))
        .collect();
    probe.set_words(u32::from(RETURN), &returns);
    for request in 0..4 {
        let mut list = List::default();
        let voice = fixture(abi, request);
        probe.set_words(VOICE, &voice);
        list.command(0, &[0, SEED as u16], [dma(false, SEED, abi.seed_bytes)]);
        if request == 0 {
            for (op, pointer, len) in [
                (1, RETURN, PLANE),
                (2, RETURN, PLANE),
                (3, RETURN, 2 * PLANE),
            ] {
                list.command(op, &[0, pointer], [dma(false, pointer, len)]);
            }
        }
        list.voice(numbering, abi.voice_bytes, abi.updates && request == 3);
        if request == 0 {
            for op in 5..=7 {
                list.command(
                    numbering.opcode(op),
                    &[0x8000, 0, SEND, 0, RETURN],
                    [dma(true, SEND, 3 * PLANE), dma(false, RETURN, 3 * PLANE)],
                );
            }
            let returns = [
                RETURN,
                RETURN + PLANE,
                RETURN + 2 * PLANE,
                RETURN + 3 * PLANE,
            ];
            for op in 8..=9 {
                let extra = EXTRA_SEND + (op - 8) * PLANE;
                let mut args = vec![0x8000, 0, SEND, 0, extra];
                args.extend(returns.into_iter().flat_map(|addr| [0, addr]));
                list.command(
                    numbering.opcode(op),
                    &args,
                    [dma(true, SEND, 3 * PLANE), dma(true, extra, PLANE)]
                        .into_iter()
                        .chain(returns.map(|addr| dma(false, addr, PLANE))),
                );
            }
            list.command(numbering.opcode(10), &[32767, 3, 0, RETURN], []);
        }
        list.command(
            numbering.opcode(13),
            &REMOTE
                .into_iter()
                .flat_map(|addr| [0, addr])
                .collect::<Vec<_>>(),
            REMOTE.map(|addr| dma(true, addr, 36)),
        );
        list.output(numbering, request == 0);
        if list.submit(numbering, &mut probe)? != abi.sync {
            return Err("output sync mail");
        }
        list.check_trace(&probe, abi.sync)?;

        let cursor = match request {
            0 | 2 => SOURCE,
            1 => SOURCE + 96,
            _ => SOURCE + 16,
        };
        let back = probe.words(VOICE, voice.len());
        for index in (0..=40).chain(53..68) {
            if !abi.updates && (53..58).contains(&index) {
                continue;
            }
            let i = abi.voice_index(index);
            let expected = match index {
                8 if request == 2 => 0,
                58 if request == 3 => voice[i] + 96,
                67 => cursor as u16,
                _ => voice[i],
            };
            if back[i] != expected {
                return Err("voice running state, volume, envelope or cursor");
            }
        }
        let stereo = probe.words(STEREO, 2 * FRAME);
        for (i, &[right, left]) in stereo.as_chunks::<2>().0.iter().enumerate() {
            let expected = match request {
                0 => 610,
                2 if i >= 40 => 0,
                3 => (4096 * (0x7fff + i as i32)) >> 15,
                _ => 4095,
            };
            if right != if request == 0 { 1020 } else { 0 }
                || (i32::from(left as i16) - expected).abs() > 2
            {
                return Err("stereo sample layout or source scaling");
            }
        }
        let surround = if request == 0 { 1530 } else { 0 };
        if probe
            .words(SURROUND, FRAME * 2)
            .as_chunks::<2>()
            .0
            .iter()
            .any(|&sample| sample != [0, surround])
        {
            return Err("surround sample layout");
        }
        if request == 0 {
            // The handlers reuse DSP scratch between sends. Check the final
            // Dolby plane here and the ordered send addresses in the DMA trace.
            if probe
                .words(SURROUND + u32::from(PLANE), FRAME * 2)
                .as_chunks::<2>()
                .0
                .iter()
                .any(|&sample| sample != [0, 900])
            {
                return Err("Dolby output channel layout");
            }
            probe.set_words(SEED, &[0; 60]);
        }
        for (channel, pointer) in REMOTE.into_iter().enumerate() {
            let expected = if request == 1 && channel == 0 {
                4095
            } else {
                0
            };
            if probe
                .words(u32::from(pointer), 18)
                .into_iter()
                .any(|value| (i32::from(value as i16) - expected).abs() > 2)
            {
                return Err("Remote channel layout or output");
            }
        }

        probe.bus.trace.clear();
        if request == 1 {
            probe.input(0xcdd1_0000).ok_or("resume request")?;
            probe.output(RESUMED).ok_or("resume reply")?;
            if probe.bus.trace != [Operation::Mail(RESUMED), Operation::Irq] {
                return Err("resume operations");
            }
        } else {
            probe.input(0xcdd1_0003).ok_or("continue request")?;
            if !probe.bus.trace.is_empty() {
                return Err("continue operations");
            }
        }
    }
    Ok(())
}

fn layouts(abi: Abi) -> impl Iterator<Item = Abi> {
    [abi.updates, !abi.updates]
        .into_iter()
        .flat_map(move |updates| {
            [true, false].map(|biquad| Abi {
                updates,
                biquad,
                ..abi
            })
        })
}

pub(in crate::hw::dsp::hle) fn wii_ax(
    bytes: &[u8],
    destination: u32,
    start: u32,
) -> Result<Abi, &'static str> {
    let mut reason = "list number or output operands";
    for numbering in [Numbering::New, Numbering::NewFixedVolume, Numbering::Old] {
        let probe = greeting(bytes, destination, start)?;
        let abi = match discover(probe, numbering) {
            Ok(abi) => abi,
            Err(mismatch) => {
                if numbering == Numbering::New {
                    reason = mismatch;
                }
                continue;
            }
        };
        for abi in layouts(abi).filter(|candidate| candidate.valid()) {
            match confirm(greeting(bytes, destination, start)?, abi) {
                Ok(()) => return Ok(abi),
                Err(mismatch) => reason = mismatch,
            }
        }
    }
    Err(reason)
}
