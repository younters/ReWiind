// Straight runs (`run_iram_prefix`) against the interpreter stepping every slot
// (`set_reference_prefix`) over random and adversarial programs. Both sides start
// from equal cores and buses, and after every call the whole core (registers, stacks, PC,
// exception state, memories and the trial's undo log), the result, the states the edge
// filter saw and the bus traces must be equal.

use super::*;

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }

    fn word(&mut self) -> u16 {
        self.next() as u16
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct TraceBus {
    seed: u16,
    trace: Vec<(u8, u16, u16)>,
    interrupts: u8,
    dma_writes_imem: bool,
}

impl Bus for TraceBus {
    fn read_register(&mut self, address: u16) -> u16 {
        let value = address.rotate_left(3) ^ self.seed ^ self.trace.len() as u16;
        self.trace.push((0, address, value));
        value
    }

    fn write_register(&mut self, address: u16, value: u16) {
        self.trace.push((1, address, value));
    }

    fn dma(&mut self, length: u16, instructions: &mut [u16], data: &mut [u16]) {
        self.trace.push((2, length, 0));
        // Rewrite a few instruction words: the program modifies itself.
        if self.dma_writes_imem {
            let start = usize::from(length) % 200;
            for (index, word) in instructions[start..start + 8].iter_mut().enumerate() {
                *word = data[(start + index) % 4096] ^ 0x5a5a;
            }
        }
    }

    fn dma_changes_instruction_memory(&self) -> bool {
        self.dma_writes_imem
    }

    fn take_interrupts(&mut self) -> u8 {
        std::mem::take(&mut self.interrupts)
    }
}

// A word biased towards what makes straight runs and their ends interesting.
fn program_word(random: &mut Random, program: &mut Vec<u16>, length: u16) {
    let target = |random: &mut Random| random.below(u64::from(length)) as u16;
    match random.below(100) {
        // Arithmetic with parallel loads, stores and moves.
        0..=44 => program.push(0x3000 + random.below(0xd000) as u16),
        // Anything else of groups 0 to 2, including moves through the stack registers.
        45..=56 => program.push(random.below(0x3000) as u16),
        57..=62 => program.extend([0x0290 | random.below(16) as u16, target(random)]),
        63..=65 => program.extend([0x02b0 | random.below(16) as u16, target(random)]),
        66..=67 => program.push(0x02d0 | random.below(16) as u16),
        // BLOOPI and LOOPI with small counts, ending a few words ahead.
        68..=73 => {
            let end = program.len() as u16 + 2 + random.below(12) as u16;
            program.extend([0x1100 | random.below(5) as u16, end.min(length - 1)]);
        }
        74..=76 => program.push(0x1000 | random.below(5) as u16),
        // BLOOP and LOOP by register.
        77..=78 => {
            let end = program.len() as u16 + 2 + random.below(12) as u16;
            program.extend([0x0060 | random.below(32) as u16, end.min(length - 1)]);
        }
        79 => program.push(0x0040 | random.below(32) as u16),
        80..=81 => program.push(0x0270 | random.below(16) as u16),
        // Moves to and from the stack registers.
        82..=84 => {
            let stack = 12 + random.below(4) as u16;
            let other = random.below(32) as u16;
            program.push(if random.chance(50) {
                0x1c00 | (stack << 5) | other
            } else {
                0x1c00 | (other << 5) | stack
            });
        }
        // Direct IFX accesses, including DMA starts.
        85..=86 => program.extend([
            0x00e0 | random.below(32) as u16,
            0xff00 | random.word() & 0xff,
        ]),
        87 => program.extend([0x16cb, random.word()]),
        88 => program.extend([
            0x00c0 | random.below(32) as u16,
            0xff00 | random.word() & 0xff,
        ]),
        // Short loads and stores, which reach IFX when the page is 0xff.
        89..=91 => program.push(0x2000 + random.below(0x1000) as u16),
        // Register loads that move address registers near IFX.
        92..=94 => program.extend([
            0x0080 | random.below(4) as u16,
            0xfef0 + random.below(32) as u16,
        ]),
        95 => program.push(0x0021),
        _ => program.push(0),
    }
}

fn random_core(random: &mut Random) -> Core {
    let mut core = Core::new();
    let length = [24, 64, 256][random.below(3) as usize];
    let mut program = Vec::new();
    while program.len() < length {
        program_word(random, &mut program, length as u16);
    }
    program.truncate(length);
    core.instruction_memory_mut()[..length].copy_from_slice(&program);
    if random.chance(30) {
        // Code up to the end of IRAM, where runs leave decoded memory.
        let tail = 4096 - 16;
        for index in 0..16 {
            core.instruction_memory_mut()[tail + index] = 0x3000 + random.below(0xd000) as u16;
        }
    }
    for value in core.data_memory_mut() {
        *value = random.word();
    }
    for register in 0..32 {
        if !(12..=15).contains(&register) {
            core.set_register(register, random.word());
        }
    }
    for n in 0..4 {
        core.regs.ar[n] = match random.below(4) {
            0 => random.below(0x1000) as u16,
            1 => 0xff00 - random.below(24) as u16,
            2 => 0xff00 + random.below(8) as u16,
            _ => random.word(),
        };
        core.regs.wr[n] = match random.below(3) {
            0 => 0xffff,
            1 => (1 << random.below(16)) - 1,
            _ => random.word(),
        };
        core.regs.ix[n] = match random.below(3) {
            0 => 0,
            1 => (random.below(5) as u16).wrapping_sub(2),
            _ => random.word(),
        };
    }
    core.regs.config = match random.below(3) {
        0 => 0xff,
        1 => 0,
        _ => random.word() as u8,
    };
    // Exceptions stay disabled unless a case enables them.
    core.regs.sr = random.word() & !0x0a00;
    core.regs.stacks = [Stack::default(); 4];
    // Start some cases inside a loop whose end is somewhere in the program.
    if random.chance(30) {
        let start = random.below(length as u64) as u16;
        let end = start + random.below(16) as u16;
        core.push_stack(0, start);
        core.push_stack(2, end);
        core.push_stack(3, 1 + random.below(4) as u16);
        core.loop_atomic = random.chance(20);
    }
    core.pc = random.below(length as u64) as u16;
    core.decode_instruction_memory();
    core
}

// What the calls covered, to show the cases reach what they are meant to test.
#[derive(Default, Debug)]
struct Coverage {
    calls: u64,
    slots: u64,
    // Calls that ran more than one slot.
    multiple: u64,
    // Calls that ran slots and then stopped before an IFX access, halt or polling jump.
    stopped_after_slots: u64,
    // Calls that ended at the entry, at an edge or with an event.
    ended: u64,
    edges: u64,
}

impl Coverage {
    fn add(&mut self, (ran, _, _, stopped): (u32, u16, Event, bool), limit: u32, edges: u64) {
        self.calls += 1;
        self.slots += u64::from(ran);
        self.multiple += u64::from(ran > 1);
        self.stopped_after_slots += u64::from(stopped && ran > 0);
        self.ended += u64::from(!stopped && ran < limit);
        self.edges += edges;
    }

    #[track_caller]
    fn check(&self, minimum: u64) {
        println!("{self:?}");
        assert!(
            self.multiple >= minimum
                && self.stopped_after_slots >= minimum / 10
                && self.ended >= minimum
                && self.edges >= minimum
                && self.slots >= 10 * minimum,
            "too little coverage: {self:?}"
        );
    }
}

struct Side {
    core: Core,
    bus: TraceBus,
    // The state at every edge the filter saw.
    edges: Vec<(u16, Trial)>,
    // Every edge, including those a batching filter let pass unseen.
    edge_count: u64,
    // Edges let pass unseen.
    batched: u64,
}

// Stops at every `every`th edge. With `batching`, it lets the repeats of a one-slot
// loop before the next such edge pass unseen (or two thirds of them, with `fewer`).
struct Counting<'a> {
    stops: &'a mut Vec<(u16, Trial)>,
    count: &'a mut u64,
    batched: &'a mut u64,
    every: u64,
    fewer: bool,
}

impl EdgeFilter for Counting<'_> {
    fn stop(&mut self, core: &Core) -> bool {
        *self.count += 1;
        let stop = (*self.count).is_multiple_of(self.every);
        if stop {
            self.stops.push((core.pc, core.state_snapshot()));
        }
        stop
    }

    fn passable(&mut self, _: &Core, repeats: u32) -> u32 {
        let before_stop = self.every - 1 - *self.count % self.every;
        let passable = u64::from(repeats).min(before_stop) as u32;
        if self.fewer {
            passable * 2 / 3
        } else {
            passable
        }
    }

    fn passed(&mut self, edges: u32) {
        *self.count += u64::from(edges);
        *self.batched += u64::from(edges);
    }
}

impl Side {
    // Runs a prefix with a filter that stops at every `every`th edge and either sees
    // every edge or, with `batching`, lets loop repeats pass unseen. The reference
    // interpreter never batches, so a batching filter shows on one side only.
    fn prefix(
        &mut self,
        compiled: bool,
        limit: u32,
        entry: u16,
        every: usize,
        batching: Option<bool>,
    ) -> (u32, u16, Event, bool) {
        self.core.set_reference_prefix(!compiled);
        let result = if let Some(fewer) = batching {
            let filter = Counting {
                stops: &mut self.edges,
                count: &mut self.edge_count,
                batched: &mut self.batched,
                every: every as u64,
                fewer,
            };
            self.core
                .run_iram_prefix(&mut self.bus, limit, entry, filter)
        } else {
            let (edges, count) = (&mut self.edges, &mut self.edge_count);
            let filter = |core: &Core| {
                *count += 1;
                edges.push((core.pc, core.state_snapshot()));
                count.is_multiple_of(every as u64)
            };
            self.core
                .run_iram_prefix(&mut self.bus, limit, entry, filter)
        };
        self.core.set_reference_prefix(false);
        result
    }

    fn step(&mut self) -> Event {
        self.core.step(&mut self.bus)
    }
}

#[track_caller]
fn assert_same(compiled: &Side, interpreted: &Side, context: &str) {
    let (a, b) = (&compiled.core, &interpreted.core);
    assert_eq!(a.pc, b.pc, "PC {context}");
    assert!(a.regs == b.regs, "registers {context}");
    assert!(a.state_snapshot() == b.state_snapshot(), "state {context}");
    assert!(a.dmem == b.dmem, "DMEM {context}");
    assert!(a.undo == b.undo, "trial writes {context}");
    assert!(a == b, "core {context}");
    assert_eq!(compiled.bus, interpreted.bus, "bus {context}");
    assert_eq!(
        compiled.edge_count, interpreted.edge_count,
        "edge count {context}"
    );
    assert!(
        compiled.edges.len() == interpreted.edges.len()
            && compiled
                .edges
                .iter()
                .zip(&interpreted.edges)
                .all(|(x, y)| x.0 == y.0 && x.1 == y.1),
        "edges {context}"
    );
}

fn run_case(seed: u64, coverage: &mut Coverage) -> u64 {
    let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let core = random_core(&mut random);
    let bus = TraceBus {
        seed: random.word(),
        trace: Vec::new(),
        interrupts: 0,
        dma_writes_imem: random.chance(50),
    };
    let mut compiled = Side {
        core: core.clone(),
        bus: bus.clone(),
        edges: Vec::new(),
        edge_count: 0,
        batched: 0,
    };
    let mut interpreted = Side {
        core,
        bus,
        edges: Vec::new(),
        edge_count: 0,
        batched: 0,
    };
    if random.chance(50) {
        compiled.core.begin_trial();
        interpreted.core.begin_trial();
    }
    let length = 256;
    for call in 0..300 {
        let limit = match random.below(5) {
            0 => 1,
            1 => 1 + random.below(4) as u32,
            2 => 128,
            3 => 4096,
            _ => 1 + random.below(64) as u32,
        };
        let entry = match random.below(3) {
            0 => u16::MAX,
            1 => compiled.core.pc,
            _ => random.below(length) as u16,
        };
        let batching = match random.below(3) {
            0 => None,
            1 => Some(false),
            _ => Some(true),
        };
        let every = if batching.is_some() {
            1 + random.below(300) as usize
        } else {
            1 + random.below(4) as usize
        };
        let context = format!("seed {seed} call {call} limit {limit} entry {entry:#x}");
        let edges = compiled.edge_count;
        let result = compiled.prefix(true, limit, entry, every, batching);
        let expected = interpreted.prefix(false, limit, entry, every, batching);
        assert_eq!(result, expected, "result {context}");
        assert_same(&compiled, &interpreted, &context);
        coverage.add(result, limit, compiled.edge_count - edges);
        let (ran, _, event, stopped) = result;
        if ran == 0 || stopped || event != Event::None || random.chance(10) {
            assert_eq!(compiled.step(), interpreted.step(), "step {context}");
            assert_same(&compiled, &interpreted, &format!("step after {context}"));
        }
        if compiled.core.pc >= 0x1000 && compiled.core.pc < 0x8000 || random.chance(2) {
            let pc = random.below(length) as u16;
            compiled.core.pc = pc;
            interpreted.core.pc = pc;
        }
        match random.below(40) {
            // An interrupt from the bus or the CPU, sometimes enabled.
            0 => {
                let level = [3, 4, 5, 7][random.below(4) as usize];
                compiled.core.raise(level);
                interpreted.core.raise(level);
            }
            1 => {
                let interrupts = [8, 16, 32, 128][random.below(4) as usize];
                compiled.bus.interrupts = interrupts;
                interpreted.bus.interrupts = interrupts;
            }
            2 => {
                let enable = random.word() & 0x0a00;
                compiled.core.regs.sr |= enable;
                interpreted.core.regs.sr |= enable;
            }
            // The CPU or a DMA rewrites instruction memory between calls.
            3 => {
                let address = random.below(length) as usize;
                let word = 0x3000 + random.below(0xd000) as u16;
                compiled.core.instruction_memory_mut()[address] = word;
                interpreted.core.instruction_memory_mut()[address] = word;
                // Leave some decodes to the next step, where a prefix runs nothing.
                if random.chance(50) {
                    compiled.core.decode_instruction_memory();
                    interpreted.core.decode_instruction_memory();
                }
            }
            _ => {}
        }
    }
    compiled.batched
}

#[test]
fn straight_runs_match_the_interpreter_on_random_programs() {
    let mut coverage = Coverage::default();
    let mut batched = 0;
    for seed in 0..3000 {
        batched += run_case(seed, &mut coverage);
    }
    coverage.check(100_000);
    assert!(batched >= 100_000, "only {batched} edges passed in batches");
}

// After every number of slots from a state, not just where calls happen to end.
#[test]
fn straight_runs_match_the_interpreter_after_every_slot() {
    let mut coverage = Coverage::default();
    for seed in 0..300_u64 {
        let mut random = Random(seed.wrapping_mul(0x2545_f491_4f6c_dd1d) | 1);
        let core = random_core(&mut random);
        let bus = TraceBus {
            seed: random.word(),
            trace: Vec::new(),
            interrupts: 0,
            dma_writes_imem: false,
        };
        let entry = if random.chance(50) { u16::MAX } else { core.pc };
        for limit in 1..=200 {
            let mut compiled = Side {
                core: core.clone(),
                bus: bus.clone(),
                edges: Vec::new(),
                edge_count: 0,
                batched: 0,
            };
            let mut interpreted = Side {
                core: core.clone(),
                bus: bus.clone(),
                edges: Vec::new(),
                edge_count: 0,
                batched: 0,
            };
            compiled.core.begin_trial();
            interpreted.core.begin_trial();
            let context = format!("seed {seed} limit {limit}");
            let batching = [None, Some(false)][limit as usize % 2];
            let result = compiled.prefix(true, limit, entry, 1_000_000, batching);
            assert_eq!(
                result,
                interpreted.prefix(false, limit, entry, 1_000_000, batching),
                "result {context}"
            );
            assert_same(&compiled, &interpreted, &context);
            coverage.add(result, limit, compiled.edge_count);
        }
    }
    coverage.check(10_000);
}

// Adversarial shapes: a loop whose end is the second word of a two-word instruction,
// an entry inside a two-word instruction, nested BLOOPs ending together and apart, and
// runs whose address registers reach IFX part of the way through.
#[test]
fn straight_runs_match_the_interpreter_on_edge_shapes() {
    let mut coverage = Coverage::default();
    let programs: [&[u16]; 6] = [
        // BLOOPI 3 ending on the operand of an LRI inside a straight run.
        &[0x1103, 5, 0x8100, 0x4c00, 0x0081, 0x1234, 0x7c00, 0x029f, 0],
        // Nested BLOOPI with the same end, then different ends.
        &[
            0x1102, 6, 0x1103, 6, 0x4c00, 0xf2c0, 0x5c18, 0x1102, 12, 0x1103, 11, 0x4c00, 0x7c00,
            0x029f, 0,
        ],
        // LOOPI repeating one straight instruction, then a straight run.
        &[0x1004, 0xf2c0, 0x4c00, 0x7c00, 0x029f, 0],
        // Loads through ar0 that walk into IFX.
        &[0x0080, 0xfefc, 0x1103, 6, 0x1918, 0xf2c0, 0x4c00, 0x029f, 2],
        // Short loads with the page switched to 0xff part of the way.
        &[
            0x2010, 0x4c00, 0x0092, 0x00ff, 0x2011, 0x4c00, 0x0092, 0x0000, 0x029f, 0,
        ],
        // A run ending at the last word of IRAM is placed by the test.
        &[0x029f, 0x0ffc],
    ];
    for (index, program) in programs.iter().enumerate() {
        for seed in 0..64 {
            let mut random = Random((seed * 31 + index as u64 + 1) * 0x9e37_79b9);
            let mut core = random_core(&mut random);
            let words = core.instruction_memory_mut();
            words[..0x100].fill(0);
            words[..program.len()].copy_from_slice(program);
            words[0xffc..].copy_from_slice(&[0x4c00, 0xf2c0, 0x5c18, 0x0081]);
            core.regs.stacks = [Stack::default(); 4];
            core.loop_atomic = false;
            core.pc = 0;
            core.regs.wr = [0xffff; 4];
            core.decode_instruction_memory();
            let bus = TraceBus {
                seed: random.word(),
                trace: Vec::new(),
                interrupts: 0,
                dma_writes_imem: false,
            };
            let mut compiled = Side {
                core: core.clone(),
                bus: bus.clone(),
                edges: Vec::new(),
                edge_count: 0,
                batched: 0,
            };
            let mut interpreted = Side {
                core,
                bus,
                edges: Vec::new(),
                edge_count: 0,
                batched: 0,
            };
            for call in 0..200 {
                let limit = 1 + random.below(40) as u32;
                let entry = if call % 3 == 0 {
                    1 + random.below(8) as u16
                } else {
                    u16::MAX
                };
                let context = format!("program {index} seed {seed} call {call}");
                let edges = compiled.edge_count;
                let batching = [None, Some(false), Some(true)][call % 3];
                let every = if batching.is_some() { 7 } else { 3 };
                let result = compiled.prefix(true, limit, entry, every, batching);
                assert_eq!(
                    result,
                    interpreted.prefix(false, limit, entry, every, batching),
                    "result {context}"
                );
                assert_same(&compiled, &interpreted, &context);
                coverage.add(result, limit, compiled.edge_count - edges);
                let (ran, _, _, stopped) = result;
                if ran == 0 || stopped {
                    assert_eq!(compiled.step(), interpreted.step(), "step {context}");
                    assert_same(&compiled, &interpreted, &context);
                }
                if compiled.core.pc >= 0x1000 {
                    compiled.core.pc = 0;
                    interpreted.core.pc = 0;
                }
            }
        }
    }
    coverage.check(10_000);
}
