//! Interpreter for the audio DSP instruction set.
#![forbid(unsafe_code)]

use execute::InstructionMemory;
use serde::{Deserialize, Deserializer, Serialize};
mod execute;
#[cfg(test)]
mod opcode_sweep;
mod polling;
#[cfg(test)]
mod prefix_equivalence;
mod rom;
pub use polling::{PollInputs, PollPeriod};
pub use rom::{ProgramSwitch, RomRoutine};
const MASK: i64 = (1_i64 << 40) - 1;
const SIGN: i64 = 1_i64 << 39;
/// Maximum number of return addresses in the DSP call stack.
pub const CALL_STACK_DEPTH: usize = 8;
const STACK_DEPTHS: [u8; 4] = [CALL_STACK_DEPTH as u8, 4, 4, 4];
/// Decides at each backward edge of `Core::run_iram_prefix` whether the prefix stops
/// there. A closure that takes the core serves as one that sees every edge.
pub trait EdgeFilter {
    /// Called at a backward edge with the state after its slot; true stops the prefix.
    fn stop(&mut self, core: &Core) -> bool;

    /// The prefix is at the start of a loop of one slot, which repeats only changing
    /// the loop counter (`Core::loop_counter`), one less after each repeat. Returns
    /// how many of the next `repeats` repeats `stop` would let pass, so that the prefix
    /// can run them without calling it. `passed` then counts those that ran.
    fn passable(&mut self, _core: &Core, _repeats: u32) -> u32 {
        0
    }

    /// Accounts for `edges` repeats that passed as `passable` allowed.
    fn passed(&mut self, _edges: u32) {}
}

impl<F: FnMut(&Core) -> bool> EdgeFilter for F {
    #[inline(always)]
    fn stop(&mut self, core: &Core) -> bool {
        self(core)
    }
}

/// Data-space hardware registers are accessed through this interface.
pub trait Bus {
    fn read_register(&mut self, address: u16) -> u16;
    fn write_register(&mut self, address: u16, value: u16);

    fn dma(&mut self, length: u16, _instructions: &mut [u16], _data: &mut [u16]) {
        self.write_register(0xffcb, length);
    }

    /// Whether the next DMA may write instruction memory. A bus with unknown
    /// DMA behavior must keep the conservative default.
    fn dma_changes_instruction_memory(&self) -> bool {
        true
    }

    fn take_interrupts(&mut self) -> u8 {
        0
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Stack {
    words: [u16; CALL_STACK_DEPTH],
    #[serde(default)]
    call_sites: [Option<u16>; CALL_STACK_DEPTH],
    len: u8,
}
impl Stack {
    #[inline]
    fn top(&self) -> u16 {
        self.len.checked_sub(1).map_or(0, |_| self.words[0])
    }
    #[inline]
    fn replace(&mut self, value: u16) {
        self.words[0] = value;
        self.call_sites[0] = None;
        self.len = self.len.max(1);
    }
    #[inline]
    fn push(&mut self, index: usize, value: u16, call_site: Option<u16>) -> bool {
        let depth = STACK_DEPTHS[index];
        let overflow = self.len == depth;
        let count = if overflow { depth - 1 } else { self.len };
        let mut i = count as usize;
        while i != 0 {
            self.words[i] = self.words[i - 1];
            self.call_sites[i] = self.call_sites[i - 1];
            i -= 1;
        }
        self.words[0] = value;
        self.call_sites[0] = call_site;
        self.len = (count + 1).min(depth);
        overflow
    }
    #[inline]
    fn pop(&mut self) -> (u16, bool) {
        if self.len == 0 {
            return (0, true);
        }
        let value = self.words[0];
        let mut i = 1;
        while i < self.len as usize {
            self.words[i - 1] = self.words[i];
            self.call_sites[i - 1] = self.call_sites[i];
            i += 1;
        }
        self.len -= 1;
        self.words[self.len as usize] = 0;
        self.call_sites[self.len as usize] = None;
        (value, false)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Registers {
    ar: [u16; 4],
    ix: [u16; 4],
    wr: [u16; 4],
    stacks: [Stack; 4],
    ac: [i64; 2],
    config: u8,
    sr: u16,
    prod_l: u16,
    prod_m1: u16,
    prod_h: u8,
    prod_m2: u16,
    ax_l: [u16; 2],
    ax_h: [u16; 2],
}
impl Registers {
    fn new() -> Self {
        Self {
            ar: [0; 4],
            ix: [0; 4],
            wr: [0xFFFF; 4],
            stacks: [Stack::default(); 4],
            ac: [0; 2],
            config: 0xFF,
            sr: 0,
            prod_l: 0,
            prod_m1: 0,
            prod_h: 0,
            prod_m2: 0,
            ax_l: [0; 2],
            ax_h: [0; 2],
        }
    }
    #[inline(always)]
    fn raw(&self, index: u8) -> u16 {
        match index {
            0..=3 => self.ar[index as usize],
            4..=7 => self.ix[index as usize - 4],
            8..=11 => self.wr[index as usize - 8],
            12..=15 => self.stacks[index as usize - 12].top(),
            16 | 17 | 24..=31 => accumulator_raw(&self.ac, &self.ax_l, &self.ax_h, index),
            18 => self.config as u16,
            19 => self.sr & !0x0100,
            20 => self.prod_l,
            21 => self.prod_m1,
            22 => self.prod_h as u16,
            23 => self.prod_m2,
            _ => 0,
        }
    }
    #[inline(always)]
    fn put_raw(&mut self, index: u8, value: u16) {
        match index {
            0..=3 => self.ar[index as usize] = value,
            4..=7 => self.ix[index as usize - 4] = value,
            8..=11 => self.wr[index as usize - 8] = value,
            12..=15 => self.stacks[index as usize - 12].replace(value),
            16 | 17 => {
                let n = (index - 16) as usize;
                self.ac[n] =
                    wrap((self.ac[n] & !(0xFF_i64 << 32)) | (((value & 0xFF) as i64) << 32));
            }
            18 => self.config = value as u8,
            19 => self.sr = value & !0x0100,
            20 => self.prod_l = value,
            21 => self.prod_m1 = value,
            22 => self.prod_h = value as u8,
            23 => self.prod_m2 = value,
            24 | 25 => self.ax_l[(index - 24) as usize] = value,
            26 | 27 => self.ax_h[(index - 26) as usize] = value,
            28 | 29 => {
                let n = (index - 28) as usize;
                self.ac[n] = wrap((self.ac[n] & !0xFFFF) | value as i64);
            }
            30 | 31 => {
                let n = (index - 30) as usize;
                self.ac[n] = wrap((self.ac[n] & !(0xFFFF_i64 << 16)) | ((value as i64) << 16));
            }
            _ => {}
        }
    }
    #[inline]
    fn product(&self) -> i64 {
        let middle = self.prod_m1 as u32 + self.prod_m2 as u32;
        signed(((self.prod_h as i64) << 32) + ((middle as i64) << 16) + self.prod_l as i64)
    }
    #[inline]
    fn set_product(&mut self, value: i64) {
        let value = wrap(value);
        self.prod_l = (value & 0xFFFF) as u16;
        self.prod_m1 = ((value >> 16) & 0xFFFF) as u16;
        self.prod_h = ((value >> 32) & 0xFF) as u8;
        self.prod_m2 = 0;
    }
}
#[inline(always)]
fn accumulator_raw(ac: &[i64; 2], ax_l: &[u16; 2], ax_h: &[u16; 2], index: u8) -> u16 {
    match index {
        16 | 17 => {
            let h = ((ac[(index - 16) as usize] >> 32) & 0xFF) as u16;
            if h & 0x80 != 0 { h | 0xFF00 } else { h }
        }
        24 | 25 => ax_l[(index - 24) as usize],
        26 | 27 => ax_h[(index - 26) as usize],
        28 | 29 => (ac[(index - 28) as usize] & 0xFFFF) as u16,
        30 | 31 => ((ac[(index - 30) as usize] >> 16) & 0xFFFF) as u16,
        _ => 0,
    }
}
fn deserialize_registers<'de, D>(deserializer: D) -> Result<Registers, D::Error>
where
    D: Deserializer<'de>,
{
    let mut registers = Registers::deserialize(deserializer)?;
    for (index, stack) in registers.stacks.iter_mut().enumerate() {
        stack.len = stack.len.min(STACK_DEPTHS[index]);
    }
    for accumulator in &mut registers.ac {
        *accumulator = wrap(*accumulator);
    }
    Ok(registers)
}
/// Result of one execution step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    None,
    Halted,
    Rom { address: u16 },
    Unassigned { address: u16, word: u16 },
    StackRange { register: u8 },
}
/// Complete processor state. Instruction, data, coefficient, and optional IROM contents are saved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Core {
    #[serde(deserialize_with = "deserialize_registers")]
    regs: Registers,
    pc: u16,
    pending: u8,
    imem: InstructionMemory,
    dmem: Vec<u16>,
    coef: Vec<u16>,
    irom: Option<InstructionMemory>,
    defer_exception: bool,
    loop_atomic: bool,
    range_event: Option<u8>,
    // Data memory words overwritten during a trial, with their old values.
    #[serde(skip)]
    undo: Vec<(u16, u16)>,
    #[serde(skip)]
    write_tracking: WriteTracking,
    // Prefixes step every slot through the interpreter (`set_reference_prefix`).
    #[serde(skip)]
    reference_prefix: bool,
}

const WATCHED_WRITES: usize = 16;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum WriteTracking {
    #[default]
    None,
    Trial,
    Watch {
        writes: [(u16, u16); WATCHED_WRITES],
        count: usize,
    },
}

#[cold]
fn record_watched_write(
    writes: &mut [(u16, u16); WATCHED_WRITES],
    count: &mut usize,
    address: u16,
    old: u16,
) {
    if let Some(entry) = writes.get_mut(*count) {
        *entry = (address, old);
        *count += 1;
    } else {
        *count = WATCHED_WRITES + 1;
    }
}

/// Processor state outside its memories, for trial rewind or exact comparison.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Trial {
    regs: Registers,
    pc: u16,
    pending: u8,
    defer_exception: bool,
    loop_atomic: bool,
    range_event: Option<u8>,
}

/// A point within a trial (`Core::trial_mark`).
pub struct Mark {
    state: Trial,
    undo: usize,
}

impl Mark {
    /// `Core::loop_counter` at the mark.
    #[inline]
    pub fn loop_counter(&self) -> u16 {
        self.state.regs.stacks[3].words[0]
    }
}

/// The effect of a trial's steps (`Core::trial_outcome`), to apply with `Core::adopt`.
pub struct Outcome {
    state: Trial,
    writes: Vec<(u16, u16)>,
}

impl Default for Core {
    fn default() -> Self {
        Self::new()
    }
}
impl Core {
    pub fn new() -> Self {
        let mut coef = vec![0_u16; 2048];
        for table in 0..4 {
            for phase in 0..128 {
                let offset = table * 512 + phase * 4;
                coef[offset + 1] = ((32767 * (128 - phase) + 64) / 128) as u16;
                coef[offset + 2] = ((32767 * phase + 64) / 128) as u16;
            }
        }
        Self {
            regs: Registers::new(),
            pc: 0,
            pending: 0,
            imem: InstructionMemory::new(vec![0; 4096]),
            dmem: vec![0; 4096],
            coef,
            irom: None,
            defer_exception: false,
            loop_atomic: false,
            range_event: None,
            undo: Vec::new(),
            write_tracking: WriteTracking::None,
            reference_prefix: false,
        }
    }

    /// Starts steps that `end_trial` will undo. They must not write instruction memory, which
    /// only DMA does; a trial's bus stops before DMA.
    pub fn begin_trial(&mut self) -> Trial {
        self.undo.clear();
        self.write_tracking = WriteTracking::Trial;
        self.state_snapshot()
    }

    /// The state during a trial, to `rewind` to later in the same trial.
    #[inline]
    pub fn trial_mark(&self) -> Mark {
        Mark {
            state: self.state_snapshot(),
            undo: self.undo.len(),
        }
    }

    /// Checks whether a trial returned to the processor and data memory state at `mark`.
    /// As with rewind, the mark must come from the current trial.
    #[inline]
    pub fn trial_matches(&self, mark: &Mark) -> bool {
        if !self.state_matches(mark) {
            return false;
        }
        let writes = &self.undo[mark.undo..];
        writes.is_empty() || self.trial_memory_matches(writes)
    }

    /// The counter of the innermost loop, as the top of the loop counter stack would be
    /// if the stack is not empty.
    #[inline]
    pub fn loop_counter(&self) -> u16 {
        self.regs.stacks[3].words[0]
    }

    /// Checks only the processor state outside data memory against `mark`,
    /// a necessary condition of `trial_matches`.
    #[inline]
    pub fn state_matches(&self, mark: &Mark) -> bool {
        let state = &mark.state;
        self.pc == state.pc
            && self.pending == state.pending
            && self.defer_exception == state.defer_exception
            && self.loop_atomic == state.loop_atomic
            && self.range_event == state.range_event
            && self.regs.ac == state.regs.ac
            && self.regs.sr == state.regs.sr
            && self.regs == state.regs
    }

    #[cold]
    fn trial_memory_matches(&self, writes: &[(u16, u16)]) -> bool {
        // The first undo entry for each address is its value at the mark.
        let mut seen = [0_u64; 4096 / 64];
        for &(address, value) in writes {
            let address = usize::from(address);
            let bits = &mut seen[address / 64];
            let bit = 1 << (address % 64);
            if *bits & bit == 0 && self.dmem[address] != value {
                return false;
            }
            *bits |= bit;
        }
        true
    }

    /// Undoes the trial's steps after `mark`.
    pub fn rewind(&mut self, mark: &Mark) {
        for &(address, value) in self.undo[mark.undo..].iter().rev() {
            self.dmem[usize::from(address)] = value;
        }
        self.undo.truncate(mark.undo);
        self.set_state(mark.state);
    }

    /// What the trial's steps so far did: the state now and the data memory words written.
    pub fn trial_outcome(&self) -> Outcome {
        Outcome {
            state: self.state_snapshot(),
            writes: self.trial_writes().collect(),
        }
    }

    /// Captures the current trial using the outcome's existing write buffer.
    pub fn update_trial_outcome(&self, outcome: &mut Outcome) {
        outcome.state = self.state_snapshot();
        outcome.writes.clear();
        outcome.writes.extend(self.trial_writes());
    }

    fn trial_writes(&self) -> impl ExactSizeIterator<Item = (u16, u16)> + '_ {
        self.undo
            .iter()
            .map(|&(address, _)| (address, self.dmem[usize::from(address)]))
    }

    /// Applies a trial's outcome to the state the trial started from, as if its steps ran.
    pub fn adopt(&mut self, outcome: &Outcome) {
        for &(address, value) in &outcome.writes {
            self.dmem[usize::from(address)] = value;
        }
        self.set_state(outcome.state);
    }

    /// Starts or resets a bounded record of interpreter DMEM writes.
    #[inline]
    pub fn watch_data_writes(&mut self) {
        self.write_tracking = WriteTracking::Watch {
            writes: [(0, 0); WATCHED_WRITES],
            count: 0,
        };
    }

    /// Stops tracking interpreter DMEM writes.
    #[inline]
    pub fn stop_watching_data_writes(&mut self) {
        self.write_tracking = WriteTracking::None;
    }

    /// Whether the current DMEM write watch has exceeded its capacity.
    #[inline]
    pub fn data_write_watch_overflowed(&self) -> bool {
        matches!(self.write_tracking, WriteTracking::Watch { count, .. } if count > WATCHED_WRITES)
    }

    /// Whether interpreter DMEM writes returned all touched words to their values at the watch.
    /// The caller must exclude bulk memory changes (such as DMA) since starting the watch.
    pub fn watched_data_restored(&self) -> bool {
        let WriteTracking::Watch { writes, count } = &self.write_tracking else {
            return false;
        };
        let Some(writes) = writes.get(..*count) else {
            return false;
        };
        writes.iter().enumerate().all(|(i, &(address, old))| {
            self.dmem[usize::from(address)] == old
                || writes[..i].iter().any(|&(earlier, _)| earlier == address)
        })
    }

    #[inline(always)]
    fn write_dmem(&mut self, address: u16, value: u16) {
        if let Some(word) = self.dmem.get_mut(usize::from(address)) {
            match &mut self.write_tracking {
                WriteTracking::None => {}
                WriteTracking::Trial => self.undo.push((address, *word)),
                WriteTracking::Watch { writes, count } => {
                    record_watched_write(writes, count, address, *word);
                }
            }
            *word = value;
        }
    }

    /// Captures the processor state outside its memories for an exact comparison.
    #[inline]
    pub fn state_snapshot(&self) -> Trial {
        Trial {
            regs: self.regs,
            pc: self.pc,
            pending: self.pending,
            defer_exception: self.defer_exception,
            loop_atomic: self.loop_atomic,
            range_event: self.range_event,
        }
    }

    fn set_state(&mut self, state: Trial) {
        self.regs = state.regs;
        self.pc = state.pc;
        self.pending = state.pending;
        self.defer_exception = state.defer_exception;
        self.loop_atomic = state.loop_atomic;
        self.range_event = state.range_event;
    }

    /// Restores the state saved by `begin_trial`, including every data memory word written.
    pub fn end_trial(&mut self, trial: Trial) {
        for &(address, value) in self.undo.iter().rev() {
            self.dmem[usize::from(address)] = value;
        }
        self.commit_trial();
        self.set_state(trial);
    }

    /// Keeps the trial's current processor and data memory state and stops tracking writes.
    pub fn commit_trial(&mut self) {
        debug_assert!(matches!(self.write_tracking, WriteTracking::Trial));
        self.undo.clear();
        self.write_tracking = WriteTracking::None;
    }
    pub fn start(&mut self, address: u16) {
        self.imem.polling.clear();
        self.regs = Registers::new();
        self.pc = address;
        self.pending = 0;
        self.defer_exception = false;
        self.loop_atomic = false;
        self.range_event = None;
    }
    pub fn raise(&mut self, level: u8) {
        if matches!(level, 3..=5 | 7) {
            self.pending |= 1 << level;
        }
    }
    #[inline]
    pub fn pending(&self, level: u8) -> bool {
        matches!(level, 3..=5 | 7) && self.pending & (1 << level) != 0
    }
    #[inline]
    pub fn pc(&self) -> u16 {
        self.pc
    }
    pub fn set_pc(&mut self, pc: u16) {
        self.pc = pc;
    }
    pub fn register(&self, index: u8) -> u16 {
        self.regs.raw(index)
    }
    pub fn set_register(&mut self, index: u8, value: u16) {
        self.regs.put_raw(index, value);
    }
    pub fn accumulator(&self, index: usize) -> i64 {
        self.regs.ac.get(index).copied().map_or(0, signed)
    }
    pub fn set_accumulator(&mut self, index: usize, value: i64) {
        if let Some(accumulator) = self.regs.ac.get_mut(index) {
            *accumulator = wrap(value);
        }
    }
    #[inline]
    pub fn product(&self) -> i64 {
        self.regs.product()
    }
    pub fn status(&self) -> u16 {
        self.regs.sr & !0x0100
    }
    pub fn set_status(&mut self, value: u16) {
        self.regs.sr = value & !0x0100;
    }
    pub fn instruction_memory(&self) -> &[u16] {
        self.imem.words()
    }
    pub fn instruction_memory_mut(&mut self) -> &mut [u16] {
        self.imem.words_mut()
    }
    pub fn data_memory(&self) -> &[u16] {
        &self.dmem
    }
    pub fn data_memory_mut(&mut self) -> &mut [u16] {
        &mut self.dmem
    }
    pub fn load_irom(&mut self, words: &[u16]) -> bool {
        if words.len() != 4096 {
            return false;
        }
        self.irom = Some(InstructionMemory::new(words.to_vec()));
        true
    }
    /// The active coefficient ROM, including the configured reference tables.
    pub fn coefficients(&self) -> &[u16] {
        &self.coef
    }

    pub fn load_coefficients(&mut self, words: &[u16]) -> bool {
        if words.len() != 2048 {
            return false;
        }
        self.coef = words.to_vec();
        true
    }
    pub fn valid_state(&self) -> bool {
        self.imem.words().len() == 4096
            && self.dmem.len() == 4096
            && self.coef.len() == 2048
            && self
                .irom
                .as_ref()
                .is_none_or(|rom| rom.words().len() == 4096)
            && self.pending & !0xb8 == 0
    }
    pub fn has_irom(&self) -> bool {
        self.irom.is_some()
    }
    pub fn call_stack(&self) -> Vec<u16> {
        self.call_stack_words().to_vec()
    }

    /// Return addresses from newest to oldest, borrowed from the core.
    pub fn call_stack_words(&self) -> &[u16] {
        let stack = &self.regs.stacks[0];
        &stack.words[..usize::from(stack.len).min(CALL_STACK_DEPTH)]
    }
    pub fn caller(&self) -> Option<u16> {
        let stack = &self.regs.stacks[0];
        stack.call_sites[..usize::from(stack.len)]
            .iter()
            .flatten()
            .copied()
            .next()
    }
    #[inline(always)]
    fn read_register(&mut self, index: u8) -> u16 {
        if (12..=15).contains(&index) {
            let stack = index - 12;
            let (value, underflow) = self.regs.stacks[stack as usize].pop();
            if underflow {
                self.range(index);
            }
            value
        } else {
            self.regs.raw(index)
        }
    }
    #[inline(always)]
    fn write_register(&mut self, index: u8, value: u16) {
        if (12..=15).contains(&index) {
            let stack = index - 12;
            if self.regs.stacks[stack as usize].push(stack as usize, value, None) {
                self.range(index);
            }
        } else if matches!(index, 30 | 31) && self.regs.sr & 0x4000 != 0 {
            let n = (index - 30) as usize;
            self.regs.ac[n] = wrap(((value as i16) as i64) << 16);
        } else {
            self.regs.put_raw(index, value);
        }
    }
    #[inline(always)]
    fn read_saturating(&mut self, index: u8) -> u16 {
        match index {
            30 | 31 => saturating_middle(self.regs.ac[usize::from(index - 30)], self.regs.sr),
            _ => self.read_register(index),
        }
    }
    fn push_stack(&mut self, stack: usize, value: u16) {
        if self.regs.stacks[stack].push(stack, value, None) {
            self.range(12 + stack as u8);
        }
    }
    fn push_call(&mut self, address: u16) {
        if self.regs.stacks[0].push(0, self.pc, Some(address)) {
            self.range(12);
        }
    }
    #[inline]
    fn pop_stack(&mut self, stack: usize) -> u16 {
        let (value, underflow) = self.regs.stacks[stack].pop();
        if underflow {
            self.range(12 + stack as u8);
        }
        value
    }
    #[cold]
    fn range(&mut self, register: u8) {
        if self.range_event.is_none() {
            self.range_event = Some(register);
        }
    }
    #[inline]
    fn step_address(&self, register: usize, step: i32) -> u16 {
        ring_step(self.regs.ar[register], self.regs.wr[register], step)
    }
    #[inline(always)]
    fn update_address(&mut self, register: usize, step: i32) {
        self.regs.ar[register] = self.step_address(register, step);
    }
}
#[inline]
fn wrap(value: i64) -> i64 {
    value & MASK
}
#[inline]
fn signed(value: i64) -> i64 {
    (value << 24) >> 24
}
#[inline(always)]
fn saturating_middle(accumulator: i64, status: u16) -> u16 {
    if status & 0x4000 != 0 && above_s32(accumulator) {
        if accumulator & SIGN != 0 {
            0x8000
        } else {
            0x7fff
        }
    } else {
        (accumulator >> 16) as u16
    }
}
fn above_s32(value: i64) -> bool {
    signed(value) != ((value & 0xFFFF_FFFF) as u32 as i32) as i64
}
fn set_bit(word: &mut u16, bit: u8, value: bool) {
    *word = (*word & !(1 << bit)) | ((value as u16) << bit);
}
#[inline]
fn value_flags(value: i64, above: bool) -> u16 {
    let top_bits_match = (value ^ (value << 1)) & (1 << 31) == 0;
    let negative = value & SIGN != 0;
    let zero = wrap(value) == 0;
    (u16::from(top_bits_match) << 5)
        | (u16::from(above) << 4)
        | (u16::from(negative) << 3)
        | (u16::from(zero) << 2)
}
#[inline]
fn common_flags(regs: &mut Registers, value: i64, above: bool) {
    regs.sr = (regs.sr & !0x003c) | value_flags(value, above);
}
#[inline(always)]
fn arithmetic_flags(regs: &mut Registers, a: i64, b: i64, result: i64, subtract: bool) {
    let (ua, ub, ur) = ((wrap(a)) as u64, (wrap(b)) as u64, (wrap(result)) as u64);
    let carry = if subtract {
        ua >= ur
    } else {
        ua + ub > MASK as u64
    };
    let overflow = if subtract {
        (a ^ b) & (a ^ result) & SIGN != 0
    } else {
        (!(a ^ b)) & (a ^ result) & SIGN != 0
    };
    regs.sr = (regs.sr & !0x003f)
        | value_flags(result, above_s32(result))
        | (u16::from(overflow) << 7)
        | (u16::from(overflow) << 1)
        | u16::from(carry);
}
#[inline]
fn plain_flags(regs: &mut Registers, value: i64) {
    regs.sr = (regs.sr & !0x003f) | value_flags(value, above_s32(value));
}
fn logic_flags(regs: &mut Registers, accumulator: usize, middle: u16) {
    set_bit(
        &mut regs.sr,
        5,
        middle & 0xC000 == 0 || middle & 0xC000 == 0xC000,
    );
    set_bit(&mut regs.sr, 4, above_s32(regs.ac[accumulator]));
    set_bit(&mut regs.sr, 3, middle & 0x8000 != 0);
    set_bit(&mut regs.sr, 2, middle == 0);
    regs.sr &= !0x0003;
}
fn half_flags(regs: &mut Registers, value: u16) {
    set_bit(
        &mut regs.sr,
        5,
        value & 0xC000 == 0 || value & 0xC000 == 0xC000,
    );
    set_bit(&mut regs.sr, 4, false);
    set_bit(&mut regs.sr, 3, value & 0x8000 != 0);
    set_bit(&mut regs.sr, 2, value == 0);
    regs.sr &= !0x0003;
}
fn round_low(value: i64) -> i64 {
    let value = wrap(value);
    if value & 0xFFFF == 0x8000 && value & 0x10000 == 0 {
        value & !0xFFFF
    } else {
        wrap(value + 0x8000) & !0xFFFF
    }
}
fn shift(value: i64, amount: i32, logical: bool) -> i64 {
    if amount >= 0 {
        if amount >= 40 {
            0
        } else {
            wrap(value << amount)
        }
    } else {
        let count = amount.unsigned_abs();
        if count >= 40 {
            if !logical && value & SIGN != 0 {
                MASK
            } else {
                0
            }
        } else if logical {
            ((wrap(value) as u64) >> count) as i64
        } else {
            wrap(signed(value) >> count)
        }
    }
}
fn dynamic_amount(value: u16) -> i32 {
    if value & 0x3F == 0 {
        0
    } else {
        (((value & 0x7F) ^ 0x40) as i32) - 0x40
    }
}
#[inline(always)]
fn ring_step(address: u16, wrapping: u16, step: i32) -> u16 {
    if wrapping == 0xFFFF {
        return address.wrapping_add(step as u16);
    }
    let width = wrapping as i32 + 1;
    let size = 1_i32 << (u16::BITS - wrapping.leading_zeros()).max(1);
    let base = address as i32 & !(size - 1);
    let old = address as i32;
    let mut new = old + step;
    let in_ring = old <= base + wrapping as i32;
    let adjust = if in_ring {
        new < base || new > base + wrapping as i32
    } else {
        new < base || new >= base + size
    };
    if adjust {
        if new < base {
            new += width
        } else {
            new -= width
        }
    }
    new as u16
}
#[inline(always)]
fn condition(status: u16, code: u16) -> bool {
    let bit = |n| status & (1_u16 << n) != 0_u16;
    match code & 15 {
        0 => bit(1) == bit(3),
        1 => bit(1) != bit(3),
        2 => bit(1) == bit(3) && !bit(2),
        3 => bit(1) != bit(3) || bit(2),
        4 => !bit(2),
        5 => bit(2),
        6 => !bit(0),
        7 => bit(0),
        8 => !bit(4),
        9 => bit(4),
        10 => (bit(4) || bit(5)) && !bit(2),
        11 => (!bit(4) && !bit(5)) || bit(2),
        12 => !bit(6),
        13 => bit(6),
        14 => bit(1),
        _ => true,
    }
}
const fn instruction_len(word: u16) -> u16 {
    let two = matches!(word, 0x0060..=0x009F | 0x00C0..=0x00FF | 0x1100..=0x11FF | 0x1600..=0x16FF)
        || matches!(word & 0xFFF0, 0x0290 | 0x02B0)
        || (word & 0xFE1F == 0x0200 && word & 0x00E0 <= 0x00C0);
    1 + two as u16
}
