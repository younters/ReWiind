use super::*;

struct Trace(u64);

#[derive(Clone, Copy)]
enum StepMode {
    Regular,
    MarkedDry,
    DryPrefix,
}

impl Trace {
    // Stable across Rust versions so the reference traces can be kept in the test.
    fn add(&mut self, value: impl Into<u64>) {
        self.0 = (self.0 ^ value.into()).wrapping_mul(0x100_0000_01b3);
    }

    fn step(&mut self, core: &mut Core, seed: usize, mode: StepMode) {
        let mut bus = SweepBus {
            seed,
            trace: self,
            marked: matches!(mode, StepMode::Regular),
        };
        let event = match mode {
            StepMode::Regular => core.step(&mut bus),
            StepMode::MarkedDry => core.step_dry(&mut bus, |_, bus| bus.marked = true).0,
            StepMode::DryPrefix => {
                let (completed, _, event, _) =
                    core.run_iram_prefix(&mut bus, 1, core.pc(), |_: &Core| true);
                if completed == 0 {
                    core.step_dry(&mut bus, |_, bus| bus.marked = true).0
                } else {
                    event
                }
            }
        };
        if matches!(event, Event::Halted | Event::Rom { .. }) {
            assert!(bus.marked, "stopping events need a pre-step mark");
        }
        match event {
            Event::None => self.add(0_u8),
            Event::Halted => self.add(1_u8),
            Event::Rom { address } => {
                self.add(2_u8);
                self.add(address);
            }
            Event::Unassigned { address, word } => {
                self.add(3_u8);
                self.add(address);
                self.add(word);
            }
            Event::StackRange { register } => {
                self.add(4_u8);
                self.add(register);
            }
        }
        self.add(core.pc);
        self.add(core.pending);
        self.add(core.defer_exception);
        self.add(core.loop_atomic);
        self.add(core.range_event.map_or(256, u16::from));
        for register in 0..32 {
            self.add(core.regs.raw(register));
        }
        for stack in core.regs.stacks {
            self.add(stack.len);
            for (value, caller) in stack.words.into_iter().zip(stack.call_sites) {
                self.add(value);
                self.add(caller.map_or(0x1_0000, u32::from));
            }
        }
        self.add(core.undo.len() as u64);
        for &(address, old) in &core.undo {
            self.add(address);
            self.add(old);
            self.add(core.dmem[usize::from(address)]);
        }
    }
}

struct SweepBus<'a> {
    seed: usize,
    trace: &'a mut Trace,
    marked: bool,
}

impl Bus for SweepBus<'_> {
    fn read_register(&mut self, address: u16) -> u16 {
        assert!(self.marked, "bus access needs a pre-step mark");
        let value = address.rotate_left(5) ^ (self.seed as u16).wrapping_mul(0xde1c);
        self.trace.add(0x10_u8);
        self.trace.add(address);
        self.trace.add(value);
        value
    }

    fn write_register(&mut self, address: u16, value: u16) {
        assert!(self.marked, "bus access needs a pre-step mark");
        self.trace.add(0x11_u8);
        self.trace.add(address);
        self.trace.add(value);
    }

    fn dma(&mut self, length: u16, _: &mut [u16], _: &mut [u16]) {
        assert!(self.marked, "bus access needs a pre-step mark");
        self.trace.add(0x12_u8);
        self.trace.add(length);
    }

    fn take_interrupts(&mut self) -> u8 {
        [0, 8, 16, 32][self.seed]
    }

    fn dma_changes_instruction_memory(&self) -> bool {
        false
    }
}

fn seed_core(seed: usize, page: usize) -> Core {
    let mut random = 0x261c_81a7_u32 ^ (seed as u32 * 0xb3_9141);
    let mut next = || {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (random >> 16) as u16
    };
    let mut core = Core::new();
    for (index, pair) in core
        .instruction_memory_mut()
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .enumerate()
    {
        *pair = [(page * 2048 + index) as u16, next()];
    }
    for value in core.data_memory_mut() {
        *value = next();
    }
    for register in 0..32 {
        core.set_register(register, next());
    }
    core.regs.ar = match seed {
        0 => [0, 1, 0x0fff, 0x0180],
        1 => [0x003f, 0x1041, 0x17ff, 0xffcb],
        2 => [0xff50, 0xffff, 0x0ffe, 0xfffc],
        _ => [0x0f00, 0x17ff, 0xffb0, 0x8020],
    };
    core.regs.wr = match seed {
        0 => [0xffff; 4],
        1 => [0x003f, 0x00fe, 0x00ff, 0xffff],
        2 => [0xffff, 0, 1, 0x0100],
        _ => [0x0080, 0x2000, 0x0033, 0x000e],
    };
    core.regs.ix = [0, 0xfffe, 0x7fff, 0x8000];
    core.regs.stacks = [Stack::default(); 4];
    for (index, stack) in core.regs.stacks.iter_mut().enumerate() {
        for depth in 0..seed {
            stack.push(index, next(), (index == 0).then_some(depth as u16));
        }
    }
    core.set_status([0x0000, 0x4009, 0xe230, 0xa0c6][seed]);
    core.set_accumulator(
        0,
        [0x1_1234_5678, -0x80_0000_0000, -0x1_8000_0003, 0x7fff_ffff][seed],
    );
    core.set_accumulator(
        1,
        [-0x1_1234_9876, 0x7f_ffff_ffff, 0x8000_ffff, -0x7fff_0000][seed],
    );
    core
}

#[test]
fn every_opcode_matches_the_reference_in_four_seeded_states() {
    // Produced with the interpreter before the dispatch optimizations.
    const REFERENCE: [u64; 4] = [
        0xeba1_96cd_ea3b_ac69,
        0x4c18_58e6_a075_a07d,
        0x1218_efc5_6004_64b0,
        0x9bcb_283c_c21c_d682,
    ];
    for mode in [StepMode::Regular, StepMode::MarkedDry, StepMode::DryPrefix] {
        let actual = std::array::from_fn(|seed| {
            let mut trace = Trace(0xcbf2_9ce4_8422_2325);
            // One opcode and a possible operand per two-word slot of IMEM.
            for page in 0..32 {
                let mut core = seed_core(seed, page);
                for index in 0..2048 {
                    core.set_pc(index * 2);
                    let trial = core.begin_trial();
                    trace.add(core.imem.words()[usize::from(index * 2)]);
                    trace.step(&mut core, seed, mode);
                    core.end_trial(trial);
                }
            }
            trace.0
        });
        assert_eq!(actual, REFERENCE);
    }
}
