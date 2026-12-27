use super::hle::{Fallback, Selection};
use super::{Context, DSP_IRQ, Dsp, DspUpload, HALT, PENDING, Program, SwitchUpload};
use alchemii_accelerator::{Accelerator, Memory};
use alchemii_dsp::{
    Bus, CALL_STACK_DEPTH, Core, EdgeFilter, Event, Mark, PollInputs, RomRoutine, Trial,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
};

pub(super) const PERIOD: u64 = 6;
const CHECKPOINT: u64 = 4096;
// Longest dry run when looking for the next step the CPU could see.
const HORIZON_STEPS: u32 = 4096;
const MIN_HORIZON_STEPS: u32 = 128;
// Steps between the points of a dry run at which a sync can adopt part of it.
const CHECKPOINT_STEPS: u32 = 128;
// Host statistics of dry runs (`--stats`): runs, steps, syncs that stepped, syncs that
// reached a horizon found from their first step, and the steps such syncs covered.
static DRY: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

fn count(index: usize, amount: u64) {
    DRY[index].fetch_add(amount, std::sync::atomic::Ordering::Relaxed);
}

/// Dry-run statistics: runs, steps, syncs, syncs that reached their horizon, steps they covered.
pub fn dry_statistics() -> [u64; 5] {
    std::array::from_fn(|i| DRY[i].load(std::sync::atomic::Ordering::Relaxed))
}

const DSCR: u16 = 0xffc9;
const DSPA: u16 = 0xffcd;
const DSMAH: u16 = 0xffce;
const DSMAL: u16 = 0xffcf;
const DIRQ: u16 = 0xfffb;
const DMBH: u16 = 0xfffc;
const DMBL: u16 = 0xfffd;
const CMBH: u16 = 0xfffe;
const CMBL: u16 = 0xffff;

pub(super) fn next_cycle(time: u64) -> Option<u64> {
    (time - time % PERIOD).checked_add(PERIOD)
}

#[derive(Default, Serialize, Deserialize)]
#[cfg_attr(feature = "desktop", derive(Clone))]
pub(crate) struct DspExecution {
    instructions: u64,
    skipped: u64,
    pub(super) cpu_mail_sent: u64,
    pub(super) cpu_mail_taken: u64,
    pub(super) dsp_mail_sent: u64,
    pub(super) dsp_mail_taken: u64,
    pub(super) cpu_interrupts_sent: u64,
    pub(super) cpu_interrupts_taken: u64,
    pub(super) dsp_interrupts_sent: u64,
    pub(super) dsp_interrupts_cleared: u64,
    unmapped_dma: u64,
    unassigned: BTreeMap<u16, u16>,
    stack_range: BTreeSet<u8>,
    irom: BTreeMap<u16, RomVisit>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    missing_irom: BTreeMap<u16, u64>,
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "desktop", derive(Clone))]
struct RomVisit {
    count: u64,
    first_cycle: u64,
    caller: Option<u16>,
    call_stack: Vec<u16>,
    registers: [u16; 32],
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Registers {
    accelerator: Accelerator,
    dma_control: u16,
    dsp_address: u16,
    main_high: u16,
    main_low: u16,
    out_high: u16,
    stored: BTreeMap<u16, u16>,
}

// Only the IFX fields the speculative bus can change. Other stored registers are
// read through the write journal and the original map.
struct DryRegisters {
    accelerator: Accelerator,
    dma_control: u16,
    dsp_address: u16,
    main_high: u16,
    main_low: u16,
    out_high: u16,
}

impl From<&Registers> for DryRegisters {
    fn from(regs: &Registers) -> Self {
        Self {
            accelerator: regs.accelerator.clone(),
            dma_control: regs.dma_control,
            dsp_address: regs.dsp_address,
            main_high: regs.main_high,
            main_low: regs.main_low,
            out_high: regs.out_high,
        }
    }
}

impl DryRegisters {
    fn scalar_mut(&mut self, address: u16) -> Option<&mut u16> {
        match address {
            DSCR => Some(&mut self.dma_control),
            DSPA => Some(&mut self.dsp_address),
            DSMAH => Some(&mut self.main_high),
            DSMAL => Some(&mut self.main_low),
            DMBH => Some(&mut self.out_high),
            _ => None,
        }
    }

    fn adopt(self, regs: &mut Registers, writes: &[IfxWrite]) {
        regs.accelerator = self.accelerator;
        regs.dma_control = self.dma_control;
        regs.dsp_address = self.dsp_address;
        regs.main_high = self.main_high;
        regs.main_low = self.main_low;
        regs.out_high = self.out_high;
        for write in writes {
            if !matches!(write.address, DSCR | DSPA | DSMAH | DSMAL | DMBH) {
                regs.stored.insert(write.address, write.value);
            }
        }
    }
}

struct SampleMemory<'a, 'b> {
    watch: Option<&'a super::history::SampleWatch>,
    aux: &'a mut [u8],
    cx: RefCell<&'a mut Context<'b>>,
    wii: bool,
}

impl<'a, 'b> SampleMemory<'a, 'b> {
    fn new(
        aux: &'a mut [u8],
        watch: Option<&'a super::history::SampleWatch>,
        cx: &'a mut Context<'b>,
    ) -> Self {
        Self {
            watch,
            aux,
            wii: !cx.mem2.is_empty(),
            cx: RefCell::new(cx),
        }
    }
}

impl Memory for SampleMemory<'_, '_> {
    fn read(&self, address: u32) -> u8 {
        if let Some(watch) = self.watch {
            watch.read(address as usize);
        }
        if self.wii {
            self.cx
                .borrow_mut()
                .read_dma_ram(address, 1)
                .map_or(0, |bytes| bytes[0])
        } else {
            self.aux.get(address as usize).copied().unwrap_or(0)
        }
    }

    fn write(&mut self, address: u32, value: u8) {
        let cx = self.cx.get_mut();
        if !self.wii {
            if let Some(byte) = self.aux.get_mut(address as usize) {
                *byte = value;
                cx.memory_changes
                    .mark(super::quantum::Bank::Aux, address as usize, 1);
            }
        } else {
            cx.write_ram(address, &[value]);
        }
    }
}

struct ArmOnly<'a>(&'a [u8]);

impl Memory for ArmOnly<'_> {
    fn read(&self, address: u32) -> u8 {
        self.0.get(address as usize).copied().unwrap_or(0)
    }

    fn write(&mut self, _: u32, _: u8) {
        unreachable!("dry runs stop before accelerator memory writes");
    }
}

struct AxSource<'a> {
    bytes: &'a [u8],
    range: std::cell::Cell<(usize, usize)>,
}
impl Memory for AxSource<'_> {
    fn read(&self, address: u32) -> u8 {
        let address = address as usize;
        let (min, max) = self.range.get();
        self.range.set((min.min(address), max.max(address)));
        self.bytes.get(address).copied().unwrap_or(0)
    }
    fn write(&mut self, _: u32, _: u8) {
        unreachable!("AX voice decoding reads samples");
    }
}

// The bus of a dry run: register state is a copy, and anything a real step would do that the
// CPU could see, or that depends on what the CPU may change, marks the step as a hazard.
struct DryBus<'a> {
    registers: DryRegisters,
    stored: &'a BTreeMap<u16, u16>,
    aux: &'a [u8],
    wii: bool,
    cpu_mail_high: u16,
    cpu_mail_low: u16,
    dsp_mail_high: u16,
    dsp_mail_low: u16,
    raised: u8,
    hazard: bool,
    writes: &'a mut Vec<IfxWrite>,
    marked_writes: usize,
    accelerator_mutations: u32,
    marked_accelerator: Option<Accelerator>,
    marked_raised: u8,
}

impl DryBus<'_> {
    fn mutate_accelerator(&mut self) {
        self.accelerator_mutations += 1;
        if self.marked_accelerator.is_none() {
            self.marked_accelerator = Some(self.registers.accelerator.clone());
        }
    }

    fn mark(&mut self) {
        self.marked_writes = self.writes.len();
        self.marked_accelerator = None;
        self.marked_raised = self.raised;
    }

    fn rewind(&mut self) {
        for write in self.writes[self.marked_writes..].iter().rev() {
            if let Some(scalar) = self.registers.scalar_mut(write.address) {
                *scalar = write.old.expect("scalar registers always have a value");
            }
        }
        self.writes.truncate(self.marked_writes);
        if let Some(accelerator) = self.marked_accelerator.take() {
            self.registers.accelerator = accelerator;
        }
        self.raised = self.marked_raised;
        self.hazard = false;
    }

    fn stored_value(&self, address: u16) -> Option<u16> {
        self.writes
            .iter()
            .rev()
            .find(|write| write.address == address)
            .map(|write| write.value)
            .or_else(|| self.stored.get(&address).copied())
    }

    fn writes_restored(&self, from: usize) -> bool {
        let mut seen = [0_u64; 4];
        for &IfxWrite { address, old, .. } in &self.writes[from..] {
            let index = usize::from(address & 0xff);
            let bits = &mut seen[index / 64];
            let bit = 1 << (index % 64);
            if *bits & bit == 0 && self.stored_value(address) != old {
                return false;
            }
            *bits |= bit;
        }
        true
    }
}

/// Pending dry-run prefix (spec 05 section 4). While it is open, the core is at `to` and
/// `next_step` still points to `from`. Commit the prefix or restore `trial` before using
/// the core. Its register changes and bookkeeping remain separate until commit.
pub(super) struct Adoptable {
    from: u64,
    to: u64,
    registers: DryRegisters,
    trial: Trial,
}

pub(super) struct DryScratch {
    writes: Vec<IfxWrite>,
    log: DryLog,
    // Points within the pending prefix, in order, for a sync that comes before its end.
    checkpoints: Vec<Checkpoint>,
    wait_phase: Option<WaitPhase>,
    horizon_budget: u32,
}

impl Default for DryScratch {
    fn default() -> Self {
        Self {
            writes: Vec::new(),
            log: DryLog::default(),
            checkpoints: Vec::new(),
            wait_phase: None,
            horizon_budget: HORIZON_STEPS,
        }
    }
}

// The trial state at a slot boundary inside a dry run. The steps before it ran exactly as a
// sync would run them, so a sync that reaches it can adopt them.
struct Checkpoint {
    cycle: u64,
    core: Mark,
    log: DryLogMark,
    writes: usize,
    accelerator: Accelerator,
}

impl Checkpoint {
    fn new(core: &Core, bus: &DryBus<'_>, log: &DryLog, cycle: u64) -> Self {
        Self {
            cycle,
            core: core.trial_mark(),
            log: log.mark(),
            writes: bus.writes.len(),
            accelerator: bus.registers.accelerator.clone(),
        }
    }
}

impl DryScratch {
    fn reduce_budget(&mut self, adopt: &Adoptable, time: u64) {
        let elapsed_slots = time.saturating_sub(adopt.from) / PERIOD + 1;
        let desired =
            (2 * elapsed_slots).clamp(u64::from(MIN_HORIZON_STEPS), u64::from(HORIZON_STEPS));
        self.horizon_budget = self.horizon_budget.min(desired as u32);
    }

    fn increase_budget(&mut self) {
        self.horizon_budget = (2 * self.horizon_budget).min(HORIZON_STEPS);
    }
}

#[derive(Clone, Copy)]
enum WaitPhase {
    Head,
    Remainder { tail: u64 },
}

// Doubles as the overlay for reads of stored registers. An absent old value is
// distinct from a zero when proving a recurrence.
struct IfxWrite {
    address: u16,
    old: Option<u16>,
    value: u16,
}

struct DryRomVisit {
    first_cycle: u64,
    caller: Option<u16>,
    stack: [u16; CALL_STACK_DEPTH],
    stack_len: usize,
    registers: [u16; 32],
}

impl DryRomVisit {
    fn new(core: &Core, first_cycle: u64) -> Self {
        let words = core.call_stack_words();
        let mut stack = [0; CALL_STACK_DEPTH];
        stack[..words.len()].copy_from_slice(words);
        Self {
            first_cycle,
            caller: core.caller(),
            stack,
            stack_len: words.len(),
            registers: std::array::from_fn(|index| core.register(index as u8)),
        }
    }

    fn into_visit(self) -> RomVisit {
        RomVisit {
            count: 0,
            first_cycle: self.first_cycle,
            caller: self.caller,
            call_stack: self.stack[..self.stack_len].to_vec(),
            registers: self.registers,
        }
    }
}

#[derive(Default)]
struct DryLog {
    interrupts_taken: u64,
    // ROM entries visited, with the visit record for an address not seen before.
    rom: Vec<(u16, Option<DryRomVisit>)>,
    events: Vec<Event>,
}

#[derive(Clone, Copy, Default)]
struct DryLogMark {
    interrupts: u64,
    rom: usize,
    events: usize,
}

impl DryLog {
    fn mark(&self) -> DryLogMark {
        DryLogMark {
            interrupts: self.interrupts_taken,
            rom: self.rom.len(),
            events: self.events.len(),
        }
    }

    fn rewind(&mut self, mark: DryLogMark) {
        self.interrupts_taken = mark.interrupts;
        self.rom.truncate(mark.rom);
        self.events.truncate(mark.events);
    }
}

/// A period in DSP slots, usable at any phase from `start` until invalidation.
#[derive(Clone, Copy)]
pub(super) struct Recurrence {
    start: u64,
    period: u64,
}

#[derive(Default)]
struct QuantumRecurrence {
    mark: Option<QuantumMark>,
    last_edge_epoch: u64,
    back_edges: u64,
    window: u64,
}

struct QuantumMark {
    pc: u16,
    state: Trial,
    cycle: u64,
    instructions: u64,
}

impl QuantumRecurrence {
    // Brent's checkpoints on the sequence of backward-edge targets. A periodic
    // sequence of PCs has at least one such edge per period.
    fn backward_edge(
        &mut self,
        core: &mut Core,
        cycle: u64,
        instructions: u64,
        side_effect_epoch: u64,
    ) -> Option<Recurrence> {
        // Skip snapshots while the bus is active on each pass through a loop.
        if std::mem::replace(&mut self.last_edge_epoch, side_effect_epoch) != side_effect_epoch {
            if self.mark.take().is_some() {
                core.stop_watching_data_writes();
            }
            return None;
        }
        let pc = core.pc();
        if let Some(mark) = &self.mark
            && !core.data_write_watch_overflowed()
        {
            if pc == mark.pc {
                let period = instructions - mark.instructions;
                if cycle - mark.cycle == period * PERIOD
                    && core.state_snapshot() == mark.state
                    && core.watched_data_restored()
                {
                    return Some(Recurrence {
                        start: cycle,
                        period,
                    });
                }
            }
            self.back_edges += 1;
            if self.back_edges < self.window {
                return None;
            }
            self.window *= 2;
        } else {
            // Start a fresh search after activity, even late in a long quantum.
            self.window = 1;
        }
        self.back_edges = 0;
        self.mark = Some(QuantumMark {
            pc,
            state: core.state_snapshot(),
            cycle,
            instructions,
        });
        core.watch_data_writes();
        None
    }
}

struct RecurrenceMark {
    pc: u16,
    cycle: u64,
    steps: u32,
    core: Mark,
    log: DryLogMark,
    writes: usize,
    accelerator_mutations: u32,
    raised: u8,
}

impl RecurrenceMark {
    fn new(core: &Core, bus: &DryBus<'_>, log: &DryLog, cycle: u64, steps: u32) -> Self {
        Self {
            pc: core.pc(),
            cycle,
            steps,
            core: core.trial_mark(),
            log: log.mark(),
            writes: bus.writes.len(),
            accelerator_mutations: bus.accelerator_mutations,
            raised: bus.raised,
        }
    }

    fn repeats(&self, core: &Core, bus: &DryBus<'_>, log: &DryLog, cycle: u64, steps: u32) -> bool {
        cycle - self.cycle == u64::from(steps - self.steps) * PERIOD
            && log.rom.len() == self.log.rom
            && log.events.len() == self.log.events
            && log.interrupts_taken == self.log.interrupts
            // Accelerator writes can change its state. Streaming reads can also raise
            // internal interrupts, so require that neither occurred in the period.
            && bus.accelerator_mutations == self.accelerator_mutations
            && bus.raised == self.raised
            && core.trial_matches(&self.core)
            && bus.writes_restored(self.writes)
    }
}

// What one dry-run step did.
// The edges at which a trial's prefix stops: a possible repeat of the recent sample
// (equal processor state at its PC), or the edge that is the next sample. It counts
// the others.
struct TrialEdges<'a> {
    recent: Option<(u16, &'a Mark)>,
    back_edges: &'a mut u32,
    next_sample: u32,
}

impl EdgeFilter for TrialEdges<'_> {
    #[inline]
    fn stop(&mut self, core: &Core) -> bool {
        if self
            .recent
            .is_some_and(|(pc, mark)| core.pc() == pc && core.state_matches(mark))
            || *self.back_edges + 1 == self.next_sample
        {
            return true;
        }
        *self.back_edges += 1;
        false
    }

    // Repeats of a one-slot loop pass until the next sample. At the PC of the recent
    // sample, the state after a repeat can equal the sample's only if its loop counter
    // does, so the repeats stop before the one that leaves the sample's counter.
    #[inline]
    fn passable(&mut self, core: &Core, repeats: u32) -> u32 {
        let mut passable = repeats.min(self.next_sample - *self.back_edges - 1);
        if let Some((pc, mark)) = self.recent
            && core.pc() == pc
        {
            let equal_after = u32::from(core.loop_counter().wrapping_sub(mark.loop_counter()));
            if equal_after != 0 && equal_after <= passable {
                passable = equal_after - 1;
            }
        }
        passable
    }

    #[inline]
    fn passed(&mut self, edges: u32) {
        *self.back_edges += edges;
    }
}

// Stops at every edge, or at none.
struct AllEdges(bool);

impl EdgeFilter for AllEdges {
    #[inline]
    fn stop(&mut self, _: &Core) -> bool {
        self.0
    }

    #[inline]
    fn passable(&mut self, _: &Core, repeats: u32) -> u32 {
        if self.0 { 0 } else { repeats }
    }
}

enum DryStep {
    Done,
    // A step a sync would treat differently from the dry run (it is to be undone).
    Stop,
    // No usable prefix, for example when the cycle count overflows.
    Abort,
}

impl Bus for DryBus<'_> {
    fn read_register(&mut self, address: u16) -> u16 {
        let regs = &self.registers;
        match address {
            DSCR => regs.dma_control,
            DSPA => regs.dsp_address,
            DSMAH => regs.main_high,
            DSMAL => regs.main_low,
            DIRQ | 0xffcb => 0,
            CMBH => self.cpu_mail_high,
            DMBH => self.dsp_mail_high,
            DMBL => self.dsp_mail_low,
            CMBL => {
                // A pending mailbox read consumes the mail on the device bus.
                self.hazard |= self.cpu_mail_high & PENDING != 0;
                self.cpu_mail_low
            }
            _ if Accelerator::owns(address) => {
                if Accelerator::touches_memory_on_read(address) {
                    if self.wii {
                        // Samples come from main memory, which the CPU may write meanwhile.
                        self.hazard = true;
                        return 0;
                    }
                    self.mutate_accelerator();
                }
                let (value, overflow) =
                    self.registers.accelerator.read(address, &ArmOnly(self.aux));
                if let Some(overflow) = overflow {
                    self.raised |= 1 << overflow.level();
                }
                value
            }
            _ => self.stored_value(address).unwrap_or(0),
        }
    }

    fn write_register(&mut self, address: u16, value: u16) {
        match address {
            CMBH | CMBL => return,
            DMBL => {
                self.hazard = true;
                return;
            }
            DIRQ => {
                self.hazard |= value & 1 != 0;
                return;
            }
            _ if Accelerator::owns(address) => {
                if Accelerator::touches_memory_on_write(address) {
                    self.hazard = true;
                    return;
                }
                self.mutate_accelerator();
                self.registers
                    .accelerator
                    .write(address, value, &mut ArmOnly(self.aux));
                return;
            }
            _ => {}
        }
        let value = match address {
            DSCR => value & !4,
            DMBH => value & !PENDING,
            _ => value,
        };
        let old = if let Some(scalar) = self.registers.scalar_mut(address) {
            Some(std::mem::replace(scalar, value))
        } else {
            self.stored_value(address)
        };
        self.writes.push(IfxWrite {
            address,
            old,
            value,
        });
    }

    fn take_interrupts(&mut self) -> u8 {
        std::mem::take(&mut self.raised)
    }

    fn dma(&mut self, _: u16, _: &mut [u16], _: &mut [u16]) {
        self.hazard = true;
    }

    fn dma_changes_instruction_memory(&self) -> bool {
        false
    }
}

struct DeviceBus<'a, 'b, const QUANTUM: bool> {
    dsp: &'a mut Dsp,
    cx: &'a mut Context<'b>,
    raised: u8,
    side_effect_epoch: &'a mut u64,
}

impl<const QUANTUM: bool> Bus for DeviceBus<'_, '_, QUANTUM> {
    fn read_register(&mut self, address: u16) -> u16 {
        let regs = &mut self.dsp.registers;
        match address {
            DSCR => regs.dma_control,
            DSPA => regs.dsp_address,
            DSMAH => regs.main_high,
            DSMAL => regs.main_low,
            DIRQ | 0xffcb => 0,
            DMBH => self.dsp.dsp_mail_high(),
            DMBL => self.dsp.dsp_mail_low(),
            CMBH => {
                if let Some(count) = self.dsp.arriving_at_poll.take() {
                    let reason = if count > 0 {
                        Fallback::DelayDuringList
                    } else if self.dsp.uncovered_access {
                        Fallback::DspInterface
                    } else {
                        Fallback::UncoveredTiming
                    };
                    self.dsp.handoff(reason, self.cx.time, count);
                }
                self.dsp.cpu_mail_high()
            }
            CMBL => {
                if let Some(mail) = self.dsp.to_dsp.take() {
                    if QUANTUM {
                        *self.side_effect_epoch += 1;
                    }
                    self.dsp.invalidate_horizon();
                    self.dsp.execution.cpu_mail_taken += 1;
                    mail as u16
                } else {
                    self.dsp.to_low
                }
            }
            _ if Accelerator::owns(address) => {
                if QUANTUM {
                    *self.side_effect_epoch += 1;
                }
                let memory =
                    SampleMemory::new(&mut self.dsp.aux, self.dsp.sample_watch.as_ref(), self.cx);
                let (value, overflow) = regs.accelerator.read(address, &memory);
                if let Some(overflow) = overflow {
                    self.raised |= 1 << overflow.level();
                }
                value
            }
            _ => regs.stored.get(&address).copied().unwrap_or(0),
        }
    }

    fn write_register(&mut self, address: u16, value: u16) {
        if QUANTUM {
            *self.side_effect_epoch += 1;
        }
        let regs = &mut self.dsp.registers;
        match address {
            DSCR => regs.dma_control = value & !4,
            DSPA => regs.dsp_address = value,
            DSMAH => regs.main_high = value,
            DSMAL => regs.main_low = value,
            DMBH => regs.out_high = value & !PENDING,
            DMBL => {
                let mail = (u32::from(regs.out_high) << 16) | u32::from(value);
                self.dsp.send_mail(mail);
            }
            DIRQ => {
                if value & 1 != 0 {
                    self.dsp.signal_cpu();
                }
            }
            CMBH | CMBL => {}
            _ if Accelerator::owns(address) => {
                let mut memory =
                    SampleMemory::new(&mut self.dsp.aux, self.dsp.sample_watch.as_ref(), self.cx);
                if let Some(overflow) = regs.accelerator.write(address, value, &mut memory) {
                    self.raised |= 1 << overflow.level();
                }
            }
            _ => {
                regs.stored.insert(address, value);
            }
        }
    }

    fn take_interrupts(&mut self) -> u8 {
        std::mem::take(&mut self.raised)
    }

    fn dma(&mut self, length: u16, instructions: &mut [u16], data: &mut [u16]) {
        if QUANTUM {
            *self.side_effect_epoch += 1;
        }
        if self.dma_changes_instruction_memory() {
            self.dsp.dry_scratch.horizon_budget = HORIZON_STEPS;
        }
        let regs = &self.dsp.registers;
        let address = (u32::from(regs.main_high) << 16) | u32::from(regs.main_low);
        let words = if regs.dma_control & 2 != 0 {
            instructions
        } else {
            data
        };
        self.dsp.transfer_words(
            self.cx,
            address,
            regs.dsp_address,
            length,
            words,
            regs.dma_control & 1 != 0,
        );
    }

    fn dma_changes_instruction_memory(&self) -> bool {
        self.dsp.registers.dma_control & 3 == 2
    }
}

impl Dsp {
    pub(super) fn reify_at(&mut self, time: u64, hz: u32) {
        if let Some(h) = self.history.take() {
            self.invalidate_horizon();
            let replay = h.recover(time, hz);
            // CPU-visible mail has already been published or drained. Recover
            // only the private core, without rolling back the live mailboxes.
            self.core = replay.core;
            self.registers = replay.registers;
            self.next_step = replay.next_step;
            self.wait_period = replay.wait_period;
            self.wait_counts_as_execution = replay.wait_counts_as_execution;
            self.dry_scratch.wait_phase = replay.dry_scratch.wait_phase;
        }
    }
    pub(in crate::hw) fn record_hle_drain(&mut self, time: u64) {
        self.mail_high_stored = false;
        if let Some(h) = &mut self.history {
            h.drain(time);
        }
    }

    fn transfer_words(
        &mut self,
        cx: &mut Context<'_>,
        address: u32,
        offset: u16,
        length: u16,
        words: &mut [u16],
        to_main: bool,
    ) -> usize {
        if let Some(inputs) = &mut self.replay_inputs {
            return super::history::replay_transfer(
                inputs, cx, address, offset, length, words, to_main,
            );
        }
        let address = address & cx.main_address_mask();
        let offset = usize::from(offset);
        let length = usize::from(length).next_multiple_of(4);
        let ram_len = cx.ram_tail(address).map_or(0, <[u8]>::len);
        let size = length
            .min(words.len().saturating_sub(offset) * 2)
            .min(ram_len & !1);
        if size != length {
            self.execution.unmapped_dma += 1;
            if self.execution.unmapped_dma == 1 {
                cx.host.log(&format!("DSP DMA crossed memory at main {address:#010x}, DSP {offset:#06x}, length {length}"));
            }
        }
        if size == 0 {
            return 0;
        }
        let words = &mut words[offset..offset + size / 2];
        if to_main {
            let destination = cx
                .dma_slice(address, size)
                .expect("DMA size is within main memory")
                .as_chunks_mut::<2>()
                .0;
            for (&word, bytes) in words.iter().zip(destination) {
                *bytes = word.to_be_bytes();
            }
        } else {
            let source = cx
                .read_dma_ram(address, size)
                .expect("DMA size is within main memory")
                .as_chunks::<2>()
                .0;
            for (word, &bytes) in words.iter_mut().zip(source) {
                *word = u16::from_be_bytes(bytes);
            }
        }
        if !to_main && let Some(h) = &mut self.history {
            h.sample(cx, address, offset, size, false);
        }
        if self.native_allowed && offset == 0xc00 && !to_main {
            match super::hle::ax::list::List::decode(words, self.play_audio) {
                Some(mut list) => {
                    list.scratch = self.delay_scratch.unwrap_or_default();
                    self.native_list = Some(list);
                }
                None => {
                    self.handoff(Fallback::CommandLayout, cx.time, 0);
                }
            }
        }
        size
    }

    pub(super) fn switch_program(&mut self, core: &mut Core, cx: &mut Context<'_>) {
        self.load_switched_program(core, core.program_switch(), cx);
    }

    pub(super) fn load_switched_program(
        &mut self,
        core: &mut Core,
        request: alchemii_dsp::ProgramSwitch,
        cx: &mut Context<'_>,
    ) {
        let instruction_bytes_copied = self.transfer_words(
            cx,
            request.instruction_source,
            request.instruction_destination,
            request.instruction_bytes,
            core.instruction_memory_mut(),
            false,
        );
        let data_bytes_copied = self.transfer_words(
            cx,
            request.data_source,
            request.data_destination,
            request.data_bytes,
            core.data_memory_mut(),
            false,
        );
        let mut digest = Sha256::new();
        if instruction_bytes_copied != 0 {
            let address = request.instruction_source & cx.main_address_mask();
            digest.update(
                cx.read_ram(address, instruction_bytes_copied)
                    .expect("copied instructions are within main memory"),
            );
        }
        self.record_upload(
            DspUpload {
                length: u32::from(request.instruction_bytes),
                sha256: digest
                    .finalize()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect(),
                destination: u32::from(request.instruction_destination),
                start: u32::from(request.start),
                switch: Some(SwitchUpload {
                    cycle: cx.time,
                    instruction_bytes_copied,
                    data_length: request.data_bytes,
                    data_destination: request.data_destination,
                    data_bytes_copied,
                }),
                audio_hle: None,
            },
            request.instruction_source,
            (request.data_source, data_bytes_copied),
            cx,
        );
        self.dry_scratch.horizon_budget = HORIZON_STEPS;
        core.resume_switched_program(request.start);
    }

    pub(super) fn waiting_for_native_mail(&self) -> bool {
        use super::hle::ax::inbox::Inbox;
        matches!(
            self.inbox,
            Some((Inbox::Task | Inbox::Size | Inbox::Address(_), _))
        ) && self.to_dsp.is_none()
    }

    pub(super) fn running_program(&self) -> bool {
        matches!(self.program, Program::Executing)
            && self.reset_until.is_none()
            && self.control & HALT == 0
    }

    fn can_interrupt_cpu(&self, pi_dsp_enabled: bool) -> bool {
        pi_dsp_enabled && self.control & (DSP_IRQ | (DSP_IRQ << 1)) == DSP_IRQ << 1
    }

    /// While the DSP may interrupt the CPU, it is due at the first step whose effects the CPU
    /// could see; until then its steps run in one batch with the same results as one at a time.
    #[inline]
    pub(in crate::hw) fn processor_deadline(
        &mut self,
        pi_dsp_enabled: bool,
        wii: bool,
        device_event: u64,
    ) -> Option<u64> {
        if let Some(fast) = &self.fast {
            return fast.deadline();
        }
        let step = self.next_step?;
        // The interpreter services the PPC at its 4096-cycle checkpoints while
        // polling an empty mailbox. Decrementer delivery observes those boundaries.
        // In Play mode, decrementer and event deadlines are already tracked directly,
        // so an idle wait loop needs no periodic 4096-cycle wakeups.
        if self.waiting_for_native_mail() {
            return (!self.play_audio)
                .then(|| step.checked_next_multiple_of(CHECKPOINT))
                .flatten();
        }
        if self.native_list.is_some() || self.inbox.is_some() || self.arriving_at_poll.is_some() {
            return Some(step);
        }
        if self.wait_period.is_none() && self.can_interrupt_cpu(pi_dsp_enabled) {
            Some(if self.stepwise {
                step
            } else {
                match self.horizon {
                    Some(horizon) if horizon >= step => horizon,
                    // Reaching the tail still changes how the scheduler counts and batches
                    // slots. Keep that deadline, even if no bus effect is possible before it.
                    _ => match self.dry_scratch.wait_phase {
                        Some(WaitPhase::Remainder { tail }) if tail >= step => tail,
                        _ => self.find_horizon(step, wii, device_event),
                    },
                }
            })
        } else if self.play_audio && self.wait_period.is_some() {
            None
        } else {
            step.checked_next_multiple_of(CHECKPOINT)
        }
    }

    /// Whether each step is due at its own cycle rather than at a checkpoint.
    pub(in crate::hw) fn stepped_with_cpu(&self, pi_dsp_enabled: bool) -> bool {
        self.fast.is_none()
            && !self.waiting_for_native_mail()
            && self.next_step.is_some()
            && self.wait_period.is_none()
            && self.can_interrupt_cpu(pi_dsp_enabled)
    }

    /// A native publication may be many instructions away. While working on a
    /// list the DSP still supplies PPC interrupt boundaries every six core cycles.
    pub(in crate::hw) fn next_cpu_slot(&self, time: u64) -> Option<u64> {
        let step = self.next_step?;
        if self.native_list.is_some() || self.inbox.is_some() {
            Some(step.min(next_cycle(time).unwrap_or(u64::MAX)))
        } else {
            Some(step)
        }
    }

    pub(in crate::hw) fn next_step(&self) -> Option<u64> {
        self.next_step
    }

    /// Before the stopping slot, a pending trial cannot change the PI cause
    /// or any CPU-visible mailbox or control bit. A pure poll can use those
    /// registers without cutting the trial short. A consuming read still syncs.
    pub(in crate::hw) fn poll_needs_sync(&self, time: u64, pi_dsp_enabled: bool) -> bool {
        self.next_step.is_some_and(|step| step <= time)
            && !(self.can_interrupt_cpu(pi_dsp_enabled)
                && self.adoptable.as_ref().is_some_and(|adopt| time < adopt.to))
    }

    /// Forgets the horizon after a change to DSP state or to anything a step reads.
    pub(in crate::hw) fn invalidate_horizon(&mut self) {
        self.rollback_trial();
        self.horizon = None;
        self.recurrence = None;
        self.dry_scratch.wait_phase = None;
        // Reset completion and loader mail handling invalidate before resuming execution.
        if !self.running_program() {
            self.dry_scratch.horizon_budget = HORIZON_STEPS;
        }
    }

    fn rollback_trial(&mut self) {
        if let Some(adopt) = self.adoptable.take() {
            self.core
                .as_mut()
                .expect("a pending DSP trial owns a core")
                .end_trial(adopt.trial);
        }
    }

    // Steps before the horizon run exactly as the dry run did, so the horizon stays valid
    // until the DSP reaches it or its state or inputs change from outside.
    #[cold]
    fn find_horizon(&mut self, step: u64, wii: bool, device_event: u64) -> u64 {
        // Device service synchronizes the DSP before touching the bus. A trial
        // beyond that time would have to roll back even without a CPU access.
        let slots = device_event.saturating_sub(step) / PERIOD + 1;
        let budget = slots.min(u64::from(self.dry_scratch.horizon_budget)) as u32;
        let horizon = self.dry_run(step, wii, budget).unwrap_or(step);
        self.horizon = Some(horizon);
        self.horizon_from = Some(step);
        horizon
    }

    // Steps the processor from `step` in a reversible trial and returns the cycle of
    // the first step that could do something the CPU sees before its next access to the DSP:
    // an interrupt request, DMA, mail, a recognised wait (which changes how later steps are
    // scheduled), a ROM routine other than mixing, a halt, or on the Wii a sample read from
    // main memory. A proven recurrence has no such step until an input changes. Steps
    // before the horizon touch only state that the CPU reaches through registers, which
    // bring the DSP up to date first.
    fn dry_run(&mut self, step: u64, wii: bool, budget: u32) -> Option<u64> {
        self.rollback_trial();
        let cpu_mail_high = self.cpu_mail_high();
        let dsp_mail_high = self.dsp_mail_high();
        let dsp_mail_low = self.dsp_mail_low();
        let core = self.core.as_mut()?;
        let DryScratch {
            writes,
            log,
            checkpoints,
            ..
        } = &mut self.dry_scratch;
        writes.clear();
        log.rewind(DryLogMark::default());
        checkpoints.clear();
        let mut bus = DryBus {
            registers: DryRegisters::from(&self.registers),
            stored: &self.registers.stored,
            aux: &self.aux,
            wii,
            cpu_mail_high,
            cpu_mail_low: self.to_low,
            dsp_mail_high,
            dsp_mail_low,
            raised: 0,
            hazard: false,
            writes,
            marked_writes: 0,
            accelerator_mutations: 0,
            marked_accelerator: None,
            marked_raised: 0,
        };
        // Keep an executed prefix open until sync commits or rolls it back.
        let trial = core.begin_trial();
        let mut steps = 0;
        // Only the CPU can raise level 7. The dry bus raises internal accelerator
        // exceptions, so a trial without level 7 pending can't take it later.
        let result = if core.pending(7) {
            Self::trial_steps::<true>(
                core,
                &mut bus,
                &self.execution.irom,
                log,
                checkpoints,
                step,
                &mut steps,
                budget,
            )
        } else {
            Self::trial_steps::<false>(
                core,
                &mut bus,
                &self.execution.irom,
                log,
                checkpoints,
                step,
                &mut steps,
                budget,
            )
        };
        if let Some((to, _)) = result
            && to > step
        {
            self.adoptable = Some(Adoptable {
                from: step,
                to,
                registers: bus.registers,
                trial,
            });
        } else {
            core.end_trial(trial);
        }
        count(0, 1);
        count(1, steps);
        let (to, period) = result?;
        self.recurrence = period.map(|period| Recurrence { start: to, period });
        if period.is_some() {
            self.dry_scratch.increase_budget();
        }
        Some(if period.is_some() { u64::MAX } else { to })
    }

    // Steps the processor from `step` until the first step a sync would treat differently
    // from the dry run, or until a period is proven. Returns the cycle and state to adopt,
    // plus the period in slots if execution from that point repeats.
    #[allow(clippy::too_many_arguments)]
    fn trial_steps<const MAY_TAKE_EXTERNAL: bool>(
        core: &mut Core,
        bus: &mut DryBus<'_>,
        known_rom: &BTreeMap<u16, RomVisit>,
        log: &mut DryLog,
        checkpoints: &mut Vec<Checkpoint>,
        step: u64,
        steps: &mut u64,
        budget: u32,
    ) -> Option<(u64, Option<u64>)> {
        let mut cycle = step;
        let first = RecurrenceMark::new(core, bus, log, cycle, 0);
        let mut recent = None::<RecurrenceMark>;
        // Keep the initial state and sample backward-edge targets at increasing intervals.
        // Every finite cycle of PCs crosses at least one backward edge (`next_pc <= prev_pc`),
        // so once a sample is in the loop and held for a full period it must repeat.
        let mut back_edges = 0_u32;
        let mut next_sample = 1_u32;
        let mut completed = 0;
        // A prefix that stopped before a slot it cannot run leaves that slot to the next pass.
        let mut step_next = false;
        let mut next_checkpoint = CHECKPOINT_STEPS;
        while completed < budget {
            if completed >= next_checkpoint {
                checkpoints.push(Checkpoint::new(core, bus, log, cycle));
                next_checkpoint = completed + CHECKPOINT_STEPS;
            }
            let (ran, prev_pc, event, stopped) = if MAY_TAKE_EXTERNAL || step_next {
                (0, core.pc(), Event::None, false)
            } else {
                let available = (u64::MAX - cycle) / PERIOD;
                let limit =
                    u64::from(budget.min(next_checkpoint) - completed).min(available) as u32;
                // Count backward edges in the prefix. Stop only at one the code below
                // must inspect: a possible repeat of the recent sample, or the next sample.
                core.run_iram_prefix(
                    bus,
                    limit,
                    first.pc,
                    TrialEdges {
                        recent: recent.as_ref().map(|mark| (mark.pc, &mark.core)),
                        back_edges: &mut back_edges,
                        next_sample,
                    },
                )
            };
            step_next = ran != 0 && stopped;
            let prev_pc = if ran != 0 {
                cycle += u64::from(ran) * PERIOD;
                completed += ran;
                match event {
                    Event::None if !bus.hazard => {}
                    Event::Unassigned { .. } | Event::StackRange { .. } if !bus.hazard => {
                        log.events.push(event);
                    }
                    _ => {
                        // An unexpected stop in an unmarked prefix cannot be rewound alone.
                        *steps = u64::from(completed);
                        return None;
                    }
                }
                prev_pc
            } else {
                let prev_pc = core.pc();
                completed += 1;
                match Self::dry_step::<MAY_TAKE_EXTERNAL>(
                    core, bus, known_rom, log, &mut cycle, prev_pc,
                ) {
                    DryStep::Done => {}
                    DryStep::Abort => {
                        *steps = u64::from(completed);
                        return None;
                    }
                    DryStep::Stop => {
                        *steps = u64::from(completed);
                        return Some((cycle, None));
                    }
                }
                prev_pc
            };
            // A prefix stops before an unrunnable slot only after a slot that was not an
            // edge, or after an edge it already counted.
            if step_next {
                continue;
            }
            let next_pc = core.pc();
            let backward = next_pc <= prev_pc;
            // Before the first backward edge, the PC is strictly increasing.
            // After it, a forward edge can return to the entry from below.
            if !backward && (back_edges == 0 || next_pc != first.pc) {
                continue;
            }
            if next_pc == first.pc && first.repeats(core, bus, log, cycle, completed) {
                *steps = u64::from(completed);
                log.rewind(first.log);
                return Some((first.cycle, Some(u64::from(completed))));
            }
            if backward {
                if let Some(repeat_mark) = &recent
                    && next_pc == repeat_mark.pc
                    && repeat_mark.repeats(core, bus, log, cycle, completed)
                {
                    // The state at the end of a period is also the state at its start. Keep
                    // that state for adoption, but replay only the prefix's bookkeeping.
                    *steps = u64::from(completed);
                    log.rewind(repeat_mark.log);
                    return Some((
                        repeat_mark.cycle,
                        Some(u64::from(completed - repeat_mark.steps)),
                    ));
                }
                back_edges += 1;
                if back_edges == next_sample {
                    recent = Some(RecurrenceMark::new(core, bus, log, cycle, completed));
                    next_sample = next_sample.saturating_mul(2);
                }
            }
        }
        // The prefix covers [step, cycle). The DSP is due at cycle, so stopping
        // a trial here only changes when another prefix is looked for.
        *steps = u64::from(budget);
        Some((cycle, None))
    }

    // One dry-run step, with the bookkeeping a sync would do for it.
    #[inline]
    fn dry_step<const MAY_TAKE_EXTERNAL: bool>(
        core: &mut Core,
        bus: &mut DryBus<'_>,
        known_rom: &BTreeMap<u16, RomVisit>,
        log: &mut DryLog,
        cycle: &mut u64,
        pc: u16,
    ) -> DryStep {
        if (0x8000..=0x8fff).contains(&pc) {
            return Self::dry_rom_step::<MAY_TAKE_EXTERNAL>(core, bus, known_rom, log, cycle);
        }
        Self::dry_instruction::<MAY_TAKE_EXTERNAL>(core, bus, log, cycle, pc)
    }

    #[inline]
    fn dry_instruction<const MAY_TAKE_EXTERNAL: bool>(
        core: &mut Core,
        bus: &mut DryBus<'_>,
        log: &mut DryLog,
        cycle: &mut u64,
        pc: u16,
    ) -> DryStep {
        let external_pending = MAY_TAKE_EXTERNAL && core.pending(7);
        let mut mark = None;
        let (event, is_poll_branch) = core.step_dry(bus, |core, bus| {
            bus.mark();
            mark = Some((core.trial_mark(), log.mark()));
        });
        let result = if bus.hazard {
            DryStep::Stop
        } else if event != Event::None {
            Self::finish_dry_event(core, log, cycle, event, external_pending)
        } else if is_poll_branch && core.pc() <= pc && Self::dry_poll_wait(core, bus, pc) {
            DryStep::Stop
        } else {
            if external_pending && !core.pending(7) {
                log.interrupts_taken += 1;
            }
            Self::advance_dry_cycle(cycle, 1)
        };
        if matches!(result, DryStep::Stop) {
            debug_assert!(
                mark.is_some(),
                "a stopping DSP slot must have a pre-step mark"
            );
            let Some((core_mark, log_mark)) = mark else {
                // Discard the whole trial if the decoded classification missed a stop.
                return DryStep::Abort;
            };
            core.rewind(&core_mark);
            bus.rewind();
            log.rewind(log_mark);
        }
        result
    }

    #[cold]
    fn dry_poll_wait(core: &mut Core, bus: &DryBus<'_>, pc: u16) -> bool {
        core.poll_period(pc, || PollInputs {
            cpu_mail_high: bus.cpu_mail_high,
            dsp_mail_high: bus.dsp_mail_high,
            dma_control: bus.registers.dma_control,
            aram_dma_mask: bus.stored_value(0xffef).unwrap_or(0),
        })
        .is_some()
    }

    #[cold]
    fn finish_dry_event(
        core: &mut Core,
        log: &mut DryLog,
        cycle: &mut u64,
        event: Event,
        external_pending: bool,
    ) -> DryStep {
        let mut slots = 1;
        match event {
            Event::None => {}
            Event::Rom { address } => match RomRoutine::at(address) {
                Some(
                    routine @ (RomRoutine::MixOne
                    | RomRoutine::MixTwo
                    | RomRoutine::MixOneRamp
                    | RomRoutine::MixTwoRamp),
                ) => {
                    core.mix(routine);
                    core.rom_return();
                    slots = u64::from(routine.instructions());
                }
                _ => {
                    return DryStep::Stop;
                }
            },
            Event::Halted => {
                return DryStep::Stop;
            }
            Event::Unassigned { .. } | Event::StackRange { .. } => {
                log.events.push(event);
            }
        }
        if external_pending && !core.pending(7) {
            log.interrupts_taken += 1;
        }
        Self::advance_dry_cycle(cycle, slots)
    }

    #[inline]
    fn advance_dry_cycle(cycle: &mut u64, slots: u64) -> DryStep {
        match cycle.checked_add(slots * PERIOD) {
            Some(next) => *cycle = next,
            None => return DryStep::Abort,
        }
        DryStep::Done
    }

    #[cold]
    fn dry_rom_step<const MAY_TAKE_EXTERNAL: bool>(
        core: &mut Core,
        bus: &mut DryBus<'_>,
        known_rom: &BTreeMap<u16, RomVisit>,
        log: &mut DryLog,
        cycle: &mut u64,
    ) -> DryStep {
        let pc = core.pc();
        // A first visit is recorded before the step, just as it is during sync.
        let visit = Self::dry_rom_visit(core, known_rom, log, *cycle);
        let result = Self::dry_instruction::<MAY_TAKE_EXTERNAL>(core, bus, log, cycle, pc);
        if !matches!(result, DryStep::Stop)
            && let Some(visit) = visit
        {
            log.rom.push(visit);
        }
        result
    }

    fn dry_rom_visit(
        core: &Core,
        known_rom: &BTreeMap<u16, RomVisit>,
        log: &DryLog,
        cycle: u64,
    ) -> Option<(u16, Option<DryRomVisit>)> {
        let address = core.instruction_address()?;
        let first = (!known_rom.contains_key(&address)
            && !log.rom.iter().any(|(seen, _)| *seen == address))
        .then(|| DryRomVisit::new(core, cycle));
        Some((address, first))
    }

    #[cfg(feature = "desktop")]
    pub(in crate::hw) fn execution_report(
        &self,
        time: u64,
        pi_dsp_enabled: bool,
    ) -> std::borrow::Cow<'_, DspExecution> {
        use std::borrow::Cow;

        // A capture can end between checkpoints. Include pending slots only
        // where the old scheduler would have retired them one at a time.
        if self.fast.is_none()
            && self.wait_counts_as_execution
            && self.can_interrupt_cpu(pi_dsp_enabled)
            && let Some(cycle) = self.next_step.filter(|&cycle| cycle <= time)
        {
            let mut execution = self.execution.clone();
            execution.instructions += (time - cycle) / PERIOD + 1;
            Cow::Owned(execution)
        } else {
            Cow::Borrowed(&self.execution)
        }
    }

    pub(in crate::hw) fn poll_change(&self) -> Option<u64> {
        match &self.fast {
            Some(fast) => fast.deadline(),
            None => self.next_step,
        }
    }

    // A halt or entry to the loader can affect scheduled events besides the next step.
    #[inline]
    pub(in crate::hw) fn sync(&mut self, cx: &mut Context<'_>) -> bool {
        self.fast.is_none() && self.sync_steps::<false>(cx, || false).0
    }

    #[inline]
    pub(super) fn sync_steps<const QUANTUM: bool>(
        &mut self,
        cx: &mut Context<'_>,
        cancelled: impl Fn() -> bool,
    ) -> (bool, Option<u64>) {
        if !QUANTUM
            && self.recurrence.is_none()
            && let Some(adopt) = &self.adoptable
            && cx.time < adopt.to - PERIOD
        {
            self.dry_scratch.reduce_budget(adopt, cx.time);
        }
        let Some(cycle) = self.next_step.filter(|&cycle| cycle <= cx.time) else {
            return (false, None);
        };
        if self.waiting_for_native_mail() {
            self.next_step = next_cycle(cx.time);
            return (false, None);
        }
        if !QUANTUM && let Some(period) = self.wait_period {
            self.rollback_trial();
            self.start_sync(cx, cycle);
            let Some(next) = self.retire_wait(cycle, cx.time, u64::from(period)) else {
                cx.host.dsp_work(false);
                return (false, None);
            };
            return self.sync_due::<QUANTUM>(next, cx, cancelled);
        }
        let adoptable = self
            .adoptable
            .as_ref()
            .filter(|adopt| adopt.from == cycle && self.wait_period.is_none())
            .filter(|_| self.running_program());
        let can_adopt = adoptable.is_some_and(|adopt| adopt.to - PERIOD <= cx.time);
        // A sync before the end of the prefix adopts it up to the last checkpoint it reached.
        let checkpoint = !can_adopt
            && adoptable.is_some()
            && self
                .dry_scratch
                .checkpoints
                .first()
                .is_some_and(|checkpoint| checkpoint.cycle - PERIOD <= cx.time);
        if !can_adopt && !checkpoint {
            self.rollback_trial();
        }
        if self.core.is_none() {
            return (false, None);
        }
        if !QUANTUM {
            self.start_sync(cx, cycle);
        }
        let cycle = if can_adopt {
            self.commit_dry_prefix(cx)
        } else if checkpoint {
            self.commit_dry_checkpoint(cx)
        } else {
            cycle
        };
        if cycle > cx.time {
            self.next_step = Some(cycle);
            cx.host.dsp_work(false);
            return (false, None);
        }
        self.sync_due::<QUANTUM>(cycle, cx, cancelled)
    }

    fn commit_dry_prefix(&mut self, cx: &mut Context<'_>) -> u64 {
        let adopt = self.adoptable.take().expect("a prefix is ready to adopt");
        if self.recurrence.is_none() {
            self.dry_scratch.increase_budget();
        }
        self.core
            .as_mut()
            .expect("a pending DSP trial owns a core")
            .commit_trial();
        let scratch = &mut self.dry_scratch;
        adopt.registers.adopt(&mut self.registers, &scratch.writes);
        // Each retired instruction, including ROM mixing slots, advances one period.
        self.execution.instructions += (adopt.to - adopt.from) / PERIOD;
        Self::replay(&mut self.execution, &mut scratch.log, cx);
        adopt.to
    }

    // Adopts the pending prefix up to its last checkpoint at or before the sync time,
    // as if the sync had stepped those slots. The adaptive budget stays reduced.
    fn commit_dry_checkpoint(&mut self, cx: &mut Context<'_>) -> u64 {
        let adopt = self.adoptable.take().expect("a prefix is ready to adopt");
        let scratch = &mut self.dry_scratch;
        let reached = scratch
            .checkpoints
            .partition_point(|checkpoint| checkpoint.cycle - PERIOD <= cx.time);
        scratch.checkpoints.truncate(reached);
        let checkpoint = scratch
            .checkpoints
            .pop()
            .expect("the sync reaches a checkpoint");
        let core = self.core.as_mut().expect("a pending DSP trial owns a core");
        core.rewind(&checkpoint.core);
        core.commit_trial();
        let mut registers = adopt.registers;
        for write in scratch.writes[checkpoint.writes..].iter().rev() {
            if let Some(scalar) = registers.scalar_mut(write.address) {
                *scalar = write.old.expect("scalar registers always have a value");
            }
        }
        scratch.writes.truncate(checkpoint.writes);
        registers.accelerator = checkpoint.accelerator;
        registers.adopt(&mut self.registers, &scratch.writes);
        self.execution.instructions += (checkpoint.cycle - adopt.from) / PERIOD;
        scratch.log.rewind(checkpoint.log);
        Self::replay(&mut self.execution, &mut scratch.log, cx);
        checkpoint.cycle
    }

    #[inline]
    fn start_sync(&self, cx: &mut Context<'_>, cycle: u64) {
        count(2, 1);
        if let (Some(horizon), Some(from)) = (self.horizon, self.horizon_from)
            && from == cycle
            && horizon > cycle
            && cx.time >= horizon
        {
            count(3, 1);
            count(4, (horizon - cycle) / PERIOD);
        }
        cx.host.dsp_work(true);
    }

    fn sync_due<const QUANTUM: bool>(
        &mut self,
        mut cycle: u64,
        cx: &mut Context<'_>,
        cancelled: impl Fn() -> bool,
    ) -> (bool, Option<u64>) {
        let target = cx.time;
        let Some(mut core) = self.core.take() else {
            if !QUANTUM {
                cx.host.dsp_work(false);
            }
            return (false, None);
        };
        let mut reschedule = false;
        let mut switch_at = None;
        let mut cancel_at = cycle;
        let mut detector = QuantumRecurrence::default();
        let mut quantum_recurrence = None;
        let mut side_effect_epoch = 0;
        let mut step_next = false;
        // A CPU register write may clear the wait even if it changed none of the
        // polled inputs. At the head, defer to wait_period for retirement accounting.
        if self.wait_period.is_none()
            && matches!(self.dry_scratch.wait_phase, Some(WaitPhase::Head))
        {
            self.dry_scratch.wait_phase = None;
        }
        loop {
            // Bound teardown latency without resetting the detector at checkpoints.
            if QUANTUM && cycle >= cancel_at {
                if cancelled() {
                    self.next_step = Some(cycle);
                    break;
                }
                cancel_at = cycle.saturating_add(4096 * PERIOD);
            }
            if let Some(period) = self.wait_period {
                let Some(next) = self.retire_wait(cycle, target, u64::from(period)) else {
                    break;
                };
                cycle = next;
            }
            if let Some((inbox, _)) = self.inbox {
                use super::hle::ax::inbox::Inbox;
                cx.time = cycle;
                match inbox {
                    Inbox::Dma(address, length) => {
                        let address = address & cx.main_address_mask();
                        let bytes = cx.read_dma_ram(address, usize::from(length));
                        let mut list = match super::hle::ax::list::List::read(
                            bytes,
                            length,
                            self.play_audio,
                        ) {
                            Ok(list) => list,
                            Err(reason) => {
                                self.reify_at(cycle - 1, cx.hz);
                                core = self.core.take().expect("DSP core was restored");
                                self.handoff(reason, cycle, 0);
                                continue;
                            }
                        };
                        let size = usize::from(length);
                        self.history
                            .as_mut()
                            .expect("checkpoint history initialized")
                            .sample(cx, address, 0xc00, size, false);
                        list.scratch = self.delay_scratch.unwrap_or_default();
                        self.native_list = Some(list);
                        self.inbox = None;
                        cycle += 31 * PERIOD;
                    }
                    kind => {
                        let pending = self
                            .to_dsp
                            .expect("scheduled native consumption has a mail");
                        let mut fallback = match kind {
                            Inbox::Task if pending != 0xcdd10003 => Some(Fallback::UnsupportedTask),
                            Inbox::Size if pending >> 16 != 0xbabe => Some(Fallback::UnknownMail),
                            _ => None,
                        };
                        if let Inbox::Address(len) = kind {
                            fallback = super::hle::ax::list::List::at(
                                cx,
                                pending,
                                len,
                                &mut ArmOnly(&self.aux),
                                core.coefficients(),
                                self.play_audio,
                            )
                            .err();
                        }
                        if let Some(reason) = fallback {
                            self.reify_at(cycle - 1, cx.hz);
                            core = self.core.take().expect("DSP core was restored");
                            self.handoff(reason, cycle, 0);
                            continue;
                        }
                        let mail = self.to_dsp.take().expect("pending CPU mail");
                        self.execution.cpu_mail_taken += 1;
                        let next = match kind {
                            Inbox::Task => {
                                assert_eq!(mail, 0xcdd10003);
                                Inbox::Size
                            }
                            Inbox::Size => {
                                assert_eq!(mail >> 16, 0xbabe);
                                Inbox::Address(mail as u16)
                            }
                            Inbox::Address(n) => Inbox::Dma(mail, n),
                            _ => unreachable!(),
                        };
                        self.inbox = Some((next, cycle));
                        if matches!(next, Inbox::Dma(..)) {
                            cycle += 8 * PERIOD;
                        } else {
                            self.next_step = next_cycle(target);
                            break;
                        }
                    }
                }
                if cycle > target {
                    self.next_step = Some(cycle);
                    break;
                }
                continue;
            }
            if let Some(list) = &mut self.native_list {
                use super::hle::ax::list::Publication;
                cx.time = cycle;
                let dma = list.transfer();
                let mut source = AxSource {
                    bytes: &self.aux,
                    range: std::cell::Cell::new((usize::MAX, 0)),
                };
                let Some(result) = list.service(cx, &mut source, core.coefficients()) else {
                    self.reify_at(cycle - 1, cx.hz);
                    core = self.core.take().expect("exact AX continuation");
                    self.handoff(Fallback::UnsupportedTransfer, cycle, 0);
                    continue;
                };
                if let Some((false, addr, local, size)) = dma
                    && let Some(h) = &mut self.history
                {
                    h.sample(cx, addr, local, size, !list.melee);
                }
                let (min, max) = source.range.get();
                self.source_range = (min <= max).then_some((min, max));
                let slots = match result {
                    Publication::Next(slots) => slots,
                    Publication::Mail => {
                        self.send_mail(0x5cd10002);
                        1
                    }
                    Publication::Interrupt => {
                        self.delay_scratch = Some(list.scratch);
                        let delayed = list.delayed_voices;
                        let handoff = list.uncovered || self.uncovered_access;
                        if let Some(selection) = self.audio_selection() {
                            selection.complete_block();
                        }
                        self.signal_cpu();
                        if handoff {
                            self.reify_at(cycle, cx.hz);
                            if let Some(recovered) = self.core.take() {
                                core = recovered;
                            }
                            self.arriving_at_poll = Some(delayed);
                            self.leave_native();
                            match self.next_step {
                                Some(next) if next <= target => {
                                    cycle = next;
                                    continue;
                                }
                                _ => break,
                            }
                        } else {
                            if self
                                .history
                                .as_ref()
                                .is_some_and(|history| history.needs_checkpoint(cycle, cx.hz))
                            {
                                self.history = self
                                    .history
                                    .take()
                                    .map(|journal| journal.checkpoint(cycle, cx.hz));
                            }
                            self.native_list = None;
                            self.inbox = Some((super::hle::ax::inbox::Inbox::Task, cycle));
                            self.next_step = next_cycle(target);
                            break;
                        }
                    }
                };
                cycle += PERIOD * u64::from(slots);
                if cycle > target {
                    self.next_step = Some(cycle);
                    break;
                }
                continue;
            }
            let recurrence = if QUANTUM {
                quantum_recurrence
            } else {
                self.recurrence
            };
            if let Some(recurrence) = recurrence.filter(|repeat| {
                cycle >= repeat.start && target - cycle >= (repeat.period - 1) * PERIOD
            }) {
                // Advancing a whole period leaves the current phase and state intact.
                let slots = (target - cycle) / PERIOD + 1;
                let retired = slots / recurrence.period * recurrence.period;
                self.execution.instructions += retired;
                let Some(next) = retired
                    .checked_mul(PERIOD)
                    .and_then(|elapsed| cycle.checked_add(elapsed))
                else {
                    self.next_step = None;
                    break;
                };
                cycle = next;
                if cycle > target {
                    self.next_step = Some(cycle);
                    break;
                }
            }
            let external_pending = core.pending(7);
            // Only whole retired periods (which keep the state) can run before the slot at
            // which the last prefix stopped, so it would stop there again at once.
            let (ran, pc, event, stopped) = if !QUANTUM && !external_pending && !step_next {
                let slots = ((target - cycle) / PERIOD + 1).min(u64::from(u32::MAX)) as u32;
                // Only a polling jump, which a prefix never runs, can start a wait at a
                // backward edge. Stop at edges only to end a wait phase or retire periods.
                let stop_at_edges =
                    self.dry_scratch.wait_phase.is_some() || self.recurrence.is_some();
                core.run_iram_prefix(
                    &mut DeviceBus::<QUANTUM> {
                        dsp: self,
                        cx,
                        raised: 0,
                        side_effect_epoch: &mut side_effect_epoch,
                    },
                    slots,
                    u16::MAX,
                    AllEdges(stop_at_edges),
                )
            } else {
                (0, core.pc(), Event::None, false)
            };
            step_next = ran != 0 && stopped;
            let event = if ran == 0 {
                cx.time = cycle;
                if (0x8000..=0x8fff).contains(&pc)
                    && let Some(address) = core.instruction_address()
                {
                    self.record_rom(address, &core, cx);
                    if QUANTUM {
                        side_effect_epoch += 1;
                    }
                }
                core.step(&mut DeviceBus::<QUANTUM> {
                    dsp: self,
                    cx,
                    raised: 0,
                    side_effect_epoch: &mut side_effect_epoch,
                })
            } else {
                // No instruction in the batch touched the device bus. Account
                // for its last instruction below, including any event it raised.
                self.execution.instructions += u64::from(ran - 1);
                cycle += u64::from(ran - 1) * PERIOD;
                cx.time = cycle;
                event
            };
            let external_taken = external_pending && !core.pending(7);
            if external_taken {
                self.execution.cpu_interrupts_taken += 1;
            }
            if QUANTUM && (external_taken || event != Event::None) {
                side_effect_epoch += 1;
            }
            if QUANTUM && matches!(event, Event::Rom { .. }) {
                core.stop_watching_data_writes();
            }
            if !matches!(event, Event::Rom { .. }) {
                self.execution.instructions += 1;
            }
            let mut slots = 1;
            match event {
                Event::None => {
                    if core.pc() <= pc {
                        self.dry_scratch.wait_phase = None;
                        if let Some(period) = core.poll_period(pc, || self.poll_inputs()) {
                            self.wait_period = Some(period.instructions);
                            self.wait_counts_as_execution = period.includes_clr;
                            if QUANTUM {
                                side_effect_epoch += 1;
                                core.stop_watching_data_writes();
                            } else {
                                self.dry_scratch.wait_phase = Some(WaitPhase::Head);
                            }
                        }
                    }
                }
                Event::Halted => {
                    self.control |= HALT;
                    reschedule = true;
                }
                Event::Rom { address } => match RomRoutine::at(address) {
                    Some(RomRoutine::Loader) => {
                        self.enter_loader();
                        if !QUANTUM {
                            self.schedule_program(cx);
                        }
                        reschedule = true;
                    }
                    Some(RomRoutine::SwitchProgram) if QUANTUM => {
                        switch_at = Some(cycle);
                        break;
                    }
                    Some(RomRoutine::SwitchProgram) => {
                        self.switch_program(&mut core, cx);
                        if self.play_program.is_some() {
                            reschedule = true;
                            break;
                        }
                    }
                    Some(routine) => {
                        core.mix(routine);
                        core.rom_return();
                        slots = u64::from(routine.instructions());
                        self.execution.instructions += slots;
                    }
                    None => {
                        *self.execution.missing_irom.entry(address).or_default() += 1;
                        self.program = Program::Stopped;
                    }
                },
                Event::Unassigned { address, word } => {
                    if let std::collections::btree_map::Entry::Vacant(entry) =
                        self.execution.unassigned.entry(word)
                    {
                        entry.insert(address);
                        cx.host.log(&format!(
                            "DSP unassigned word {word:#06x} at {address:#06x}"
                        ));
                    }
                }
                Event::StackRange { register } => {
                    if self.execution.stack_range.insert(register) {
                        cx.host
                            .log(&format!("DSP stack register {register} wrapped"));
                    }
                }
            }
            if let Some(list) = &self.native_list
                && let Err(reason) =
                    list.preflight(cx, &mut ArmOnly(&self.aux), core.coefficients())
            {
                self.handoff(reason, cycle, 0);
            }
            if self.native_list.is_some() {
                if self.history.is_none() {
                    self.history = Some(Box::new(super::history::History::new(self, &core, cycle)));
                    if let Some(selection) = self.audio_selection() {
                        selection.activate();
                    }
                }
                slots = 31;
                self.recurrence = None;
                self.dry_scratch.wait_phase = None;
            }
            let next = cycle.checked_add(slots * PERIOD);
            if let Some(next) = next
                && next <= target
                && (matches!(
                    event,
                    Event::None | Event::Unassigned { .. } | Event::StackRange { .. }
                ) || self.running_program())
            {
                if QUANTUM
                    && core.pc() <= pc
                    && self.wait_period.is_none()
                    && quantum_recurrence.is_none()
                {
                    // The worker's inputs stay fixed until the boundary. Equal core
                    // and DMEM state with no bus or reporting effects proves that
                    // whole periods can retire without executing their steps.
                    quantum_recurrence = detector.backward_edge(
                        &mut core,
                        next,
                        self.execution.instructions,
                        side_effect_epoch,
                    );
                    if quantum_recurrence.is_some() {
                        core.stop_watching_data_writes();
                    }
                }
                cycle = next;
            } else {
                self.next_step = if self.running_program() { next } else { None };
                break;
            }
        }
        cx.time = target;
        if QUANTUM {
            core.stop_watching_data_writes();
        } else {
            cx.host.dsp_work(false);
        }
        self.core = Some(core);
        (reschedule, switch_at)
    }

    /// Advance a proven register poll without handing the quantum to the executor.
    /// The partial tail reads the same frozen registers as the repeated periods.
    pub(super) fn retire_quantum_wait(&mut self, end: u64) -> bool {
        let (Some(period), Some(step)) = (self.wait_period, self.next_step) else {
            return false;
        };
        if step > end {
            return false;
        }
        if let Some(tail) = self.retire_wait(step, end, u64::from(period)) {
            let mut inputs = self.poll_inputs();
            let core = self.core.as_mut().expect("a DSP wait owns the core");
            let slots = (end - tail) / PERIOD + 1;
            for _ in 0..slots {
                let event = core.step(&mut inputs);
                debug_assert!(matches!(event, Event::None));
            }
            self.execution.instructions += slots;
            self.next_step = tail.checked_add(slots * PERIOD);
        }
        true
    }

    // Leave a whole-period wait in place. Only a partial period needs the core.
    #[inline]
    fn retire_wait(&mut self, cycle: u64, target: u64, period: u64) -> Option<u64> {
        let slots = (target - cycle) / PERIOD + 1;
        let remainder = slots % period;
        let skipped = slots - remainder;
        if self.wait_counts_as_execution {
            self.execution.instructions += skipped;
        } else {
            self.execution.skipped += skipped;
        }
        if remainder == 0 {
            let last = cycle + (slots - 1) * PERIOD;
            self.next_step = last.checked_add(PERIOD);
            return None;
        }
        let next = cycle + skipped * PERIOD;
        // A wait loaded from a save has no phase proof until its next taken tail.
        if matches!(self.dry_scratch.wait_phase, Some(WaitPhase::Head)) {
            self.dry_scratch.wait_phase = next
                .checked_add((period - 1) * PERIOD)
                .map(|tail| WaitPhase::Remainder { tail });
        }
        self.clear_wait();
        Some(next)
    }

    // The bookkeeping a sync does for each step, for steps taken from a dry run.
    fn replay(execution: &mut DspExecution, log: &mut DryLog, cx: &mut Context<'_>) {
        execution.cpu_interrupts_taken += log.interrupts_taken;
        for (address, first) in log.rom.drain(..) {
            let entry = match first {
                Some(first) => execution
                    .irom
                    .entry(address)
                    .or_insert_with(|| first.into_visit()),
                None => execution
                    .irom
                    .get_mut(&address)
                    .expect("a dry run records the first visit of each ROM address"),
            };
            entry.count += 1;
        }
        for event in log.events.drain(..) {
            match event {
                Event::Unassigned { address, word } => {
                    if let std::collections::btree_map::Entry::Vacant(entry) =
                        execution.unassigned.entry(word)
                    {
                        entry.insert(address);
                        cx.host.log(&format!(
                            "DSP unassigned word {word:#06x} at {address:#06x}"
                        ));
                    }
                }
                Event::StackRange { register } if execution.stack_range.insert(register) => {
                    cx.host
                        .log(&format!("DSP stack register {register} wrapped"));
                }
                _ => {}
            }
        }
    }

    fn poll_inputs(&self) -> PollInputs {
        PollInputs {
            cpu_mail_high: self.cpu_mail_high(),
            dsp_mail_high: self.dsp_mail_high(),
            dma_control: self.registers.dma_control,
            aram_dma_mask: self.registers.stored.get(&0xffef).copied().unwrap_or(0),
        }
    }

    fn cpu_mail_high(&self) -> u16 {
        match self.to_dsp {
            Some(mail) => (mail >> 16) as u16 | PENDING,
            None => self.to_high & !PENDING,
        }
    }

    fn record_rom(&mut self, address: u16, core: &Core, cx: &mut Context<'_>) {
        let entry = self.execution.irom.entry(address).or_insert_with(|| {
            let stack = core.call_stack();
            let registers = std::array::from_fn(|index| core.register(index as u8));
            if !core.has_irom() && RomRoutine::at(address).is_none() {
                cx.host.log(&format!("DSP stopped at missing IROM {address:#06x}, registers {registers:04x?}, call stack {stack:04x?}"));
            }
            RomVisit {
                count: 0,
                first_cycle: cx.time,
                caller: core.caller(),
                call_stack: stack,
                registers,
            }
        });
        entry.count += 1;
    }
}

impl crate::hw::Chipset {
    pub(crate) fn restore_dsp_run_options(
        &mut self,
        current: &Self,
        time: u64,
        hz: u32,
    ) -> Result<bool, String> {
        let d = &mut self.dsp_interface;
        let current = &current.dsp_interface;
        if d.play_program.is_some() && !current.play_audio {
            return Err("save has an active native play DSP task; restore with play-audio".into());
        }

        d.play_audio = current.play_audio;
        d.configured_rom = current.configured_rom;
        let strict = current.audio_hle.is_some() && !current.play_audio;
        let timed_play = current.play_audio
            && d.play_program.is_none()
            && d.uploads
                .last()
                .and_then(|u| u.audio_hle.as_ref())
                .is_some_and(Selection::is_early_ax);
        let reschedule = !strict && !timed_play && d.history.is_some();
        if !strict && !timed_play {
            d.reify_at(time, hz);
            d.leave_native();
            if d.play_program.is_none()
                && let Some(selection) = d.audio_selection()
            {
                selection.pause_native();
            }
        }
        if strict {
            d.request_audio_hle();
        } else if current.play_audio {
            d.audio_hle.get_or_insert_with(Default::default);
        } else {
            d.audio_hle = None;
        }
        Ok(reschedule)
    }

    /// Prepares the DSP core and its private AX state for serialization.
    pub(crate) fn reify_snapshot(&mut self, time: u64, hz: u32) {
        let d = &mut self.dsp_interface;
        if d.native_list.is_some()
            && let Some(history) = d.history.take()
        {
            let canonical = history.recover(time, hz);
            d.history = Some(Box::new(super::history::History::from_state(
                canonical, time,
            )));
        } else if d.history.is_some() {
            d.reify_at(time, hz);
            d.inbox = None;
            if let Some(selection) = d.audio_selection() {
                selection.pause_native();
            }
        }
    }

    /// Exposes the core at its scheduled step before saving or changing execution modes.
    pub(crate) fn rollback_dsp_trial(&mut self) {
        self.dsp_interface.rollback_trial();
        self.dsp_interface.dry_scratch.wait_phase = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, HardwareConfig, Machine, NullBus, Profile, hw::SilentHost};

    fn dry_processor(program: &[u16]) -> Dsp {
        let mut core = Core::new();
        core.instruction_memory_mut()[..program.len()].copy_from_slice(program);
        Dsp {
            core: Some(Box::new(core)),
            program: Program::Executing,
            next_step: Some(PERIOD),
            control: DSP_IRQ << 1,
            ..Dsp::default()
        }
    }

    #[test]
    fn wii_accelerator_registers_only_resolve_copies_when_reading_sample_memory() {
        use crate::gfx::copy::CopyRows;
        use crate::rendering::{Command, Copy, CopyPixels, Range, Rect, Sink};

        const SOURCE: u32 = 0x1000_4000;
        struct Readback;
        impl Sink for Readback {
            fn submit(&mut self, _: Command) {}

            fn read_copy(&mut self, range: Range) -> Option<CopyPixels> {
                assert_eq!(range.address, SOURCE);
                Some(CopyPixels {
                    size: [8, 4],
                    rgba: vec![0x7e; 8 * 4 * 4],
                })
            }
        }

        let mut machine = Machine::new(Config::new(Profile::Wii), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        machine.set_render_sink(crate::RenderMode::External, Readback);
        machine.hardware_operation(0, |_, cx| {
            let mut output = cx.render_output.take().unwrap();
            let copy = Copy {
                pending_ram: true,
                state: alchemii_gx::State::from_register_words(
                    &[0; alchemii_gx::State::REGISTER_SNAPSHOT_WORDS],
                )
                .unwrap(),
                control: 1 << 4,
                rect: Rect {
                    x: 0,
                    y: 0,
                    width: 8,
                    height: 4,
                },
                destination: SOURCE,
                stride: 32,
                range: Some(Range {
                    address: SOURCE,
                    bytes: 32,
                    generation: 1,
                }),
            };
            output.track_copy(&copy, CopyRows { last: 0, bytes: 32 }, cx);
            *cx.render_output = Some(output);

            let mut bus = DeviceBus::<false> {
                dsp: &mut Dsp::default(),
                cx,
                raised: 0,
                side_effect_epoch: &mut 0,
            };
            bus.write_register(0xffd1, 1); // Raw eight-bit sample.
            bus.write_register(0xffd8, (SOURCE >> 16) as u16);
            bus.write_register(0xffd9, SOURCE as u16);
            assert_eq!(bus.read_register(0xffd1), 1);
            assert!(
                bus.cx
                    .render_output
                    .as_ref()
                    .unwrap()
                    .may_have_copy_line(SOURCE, 1)
            );
            assert_eq!(bus.read_register(0xffd3), 0x7e);
            assert!(
                !bus.cx
                    .render_output
                    .as_ref()
                    .unwrap()
                    .may_have_copy_line(SOURCE, 1)
            );
        });
    }

    #[test]
    fn device_deadline_bounds_trial_and_retires_its_last_slot() {
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);

        for offset in 0..PERIOD {
            let mut dsp = dry_processor(&[
                0x0098, 0x1234, // LRI AX0L
                0x00f8, 0x0040, // Store AX0L in DMEM
                0,      // A further private slot
                0x16fb, 1,      // Assert the interrupt
                0x0021, // HALT
            ]);
            let event = 2 * PERIOD + offset;
            assert_eq!(dsp.processor_deadline(true, false, event), Some(3 * PERIOD));
            assert!(!dsp.poll_needs_sync(event, true));
            assert!(dsp.poll_needs_sync(event, false));
            assert!(dsp.poll_needs_sync(3 * PERIOD, true));

            machine
                .hardware_operation(event, |_, cx| dsp.sync(cx))
                .expect("the test has console hardware");
            assert!(dsp.adoptable.is_none());
            assert_eq!(dsp.next_step(), Some(3 * PERIOD));
            assert_eq!(dsp.execution.instructions, 2);
            assert_eq!(dsp.core.as_deref().unwrap().data_memory()[0x40], 0x1234);
            assert!(!dsp.interrupt());

            let next = dsp.processor_deadline(true, false, u64::MAX).unwrap();
            assert!(next <= 4 * PERIOD);
            machine
                .hardware_operation(3 * PERIOD, |_, cx| dsp.sync(cx))
                .expect("the test has console hardware");
            assert!(!dsp.interrupt());
            assert_eq!(
                dsp.processor_deadline(true, false, u64::MAX),
                Some(4 * PERIOD)
            );
            machine
                .hardware_operation(4 * PERIOD, |_, cx| dsp.sync(cx))
                .expect("the test has console hardware");
            assert!(dsp.interrupt());
        }
    }

    #[test]
    fn boxed_core_matches_legacy_save_field() {
        #[derive(Serialize)]
        struct LegacyCore {
            core: Option<Core>,
        }

        let mut active = dry_processor(&[0x94c3, 0x0021]);
        active
            .core
            .as_mut()
            .expect("the processor has a core")
            .set_accumulator(0, 0x12_3456_789a);
        for dsp in [Dsp::default(), active] {
            let saved = serde_json::to_value(&dsp).expect("DSP state serializes");
            let legacy = serde_json::to_value(LegacyCore {
                core: dsp.core.as_deref().cloned(),
            })
            .expect("legacy DSP core serializes");
            assert_eq!(saved["core"], legacy["core"]);
            let restored: Dsp = serde_json::from_value(saved).expect("DSP state restores");
            assert_eq!(restored.core, dsp.core);
        }
    }

    #[test]
    #[ignore]
    fn benchmark_dry_horizon() {
        const RUNS: u64 = 500_000;
        for prefix in [47, 250] {
            let mut program = vec![0x94c3; prefix]; // MULAC with a parallel load.
            program.extend([0x16fd, 0xabcd]); // Visible DSP mail.
            let mut dsp = dry_processor(&program);
            let started = std::time::Instant::now();
            for _ in 0..RUNS {
                dsp.invalidate_horizon();
                let deadline =
                    std::hint::black_box(&mut dsp).processor_deadline(true, false, u64::MAX);
                assert_eq!(deadline, Some((prefix as u64 + 1) * PERIOD));
            }
            println!(
                "{prefix}-step prefix: {:.0} dry steps/second",
                (prefix as u64 + 1) as f64 * RUNS as f64 / started.elapsed().as_secs_f64()
            );
        }
    }

    #[test]
    #[ignore]
    fn benchmark_dry_horizon_early_cpu_access() {
        const RUNS: u64 = 20_000;
        const SLOTS: u64 = 24;
        let mut dsp = dry_processor(&[0x7600, 0x029f, 0]); // INC $ac0, JMP 0
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        machine
            .hardware_operation(0, |_, cx| {
                let started = std::time::Instant::now();
                for access in 1..=RUNS {
                    let deadline =
                        std::hint::black_box(&mut dsp).processor_deadline(true, false, u64::MAX);
                    cx.time = access * SLOTS * PERIOD;
                    assert!(deadline.is_some_and(|cycle| cycle > cx.time));
                    dsp.sync(cx);
                    dsp.invalidate_horizon();
                    dsp.to_high = access as u16;
                }
                println!(
                    "early CPU access: {:.0} accesses/second",
                    RUNS as f64 / started.elapsed().as_secs_f64()
                );
            })
            .expect("the test has console hardware");
        assert_eq!(dsp.execution.instructions, RUNS * SLOTS);
    }

    #[test]
    #[ignore]
    fn benchmark_single_step_sync() {
        const SYNCS: u64 = 5_000_000;
        let mut dsp = dry_processor(&[0x0008, 0x029f, 0]); // IAR AR0, JMP 0
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        machine
            .hardware_operation(0, |_, cx| {
                let started = std::time::Instant::now();
                for slot in 1..=SYNCS {
                    cx.time = slot * PERIOD;
                    std::hint::black_box(&mut dsp).sync(cx);
                }
                println!(
                    "single-step sync: {:.1} ns/sync",
                    started.elapsed().as_secs_f64() * 1e9 / SYNCS as f64
                );
            })
            .expect("the test has console hardware");
        assert_eq!(dsp.execution.instructions, SYNCS);
    }

    #[test]
    #[ignore]
    fn benchmark_wait_loop_sync() {
        const SYNCS: u64 = 5_000_000;
        const SLOTS: u64 = 500;
        let mut dsp = dry_processor(&[0, 0, 0, 0, 0x029f, 0]);
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        machine
            .hardware_operation(5 * PERIOD, |_, cx| {
                dsp.sync(cx);
                assert_eq!(dsp.wait_period, Some(5));
                let started = std::time::Instant::now();
                for sync in 1..=SYNCS {
                    cx.time = (5 + sync * SLOTS) * PERIOD;
                    std::hint::black_box(&mut dsp).sync(cx);
                }
                println!(
                    "wait-loop sync: {:.1} ns/sync",
                    started.elapsed().as_secs_f64() * 1e9 / SYNCS as f64
                );
            })
            .expect("the test has console hardware");
        assert_eq!(dsp.execution.instructions, 5);
        assert_eq!(dsp.execution.skipped, SYNCS * SLOTS);
    }

    fn run_static_wait(dsp: &mut Dsp, machine: &mut Machine, target: u64, retain_phase: bool) {
        while let Some(deadline) = dsp
            .processor_deadline(true, false, u64::MAX)
            .filter(|&at| at <= target)
        {
            machine
                .hardware_operation(deadline, |_, cx| dsp.sync(cx))
                .expect("the test has console hardware");
            if !retain_phase {
                dsp.dry_scratch.wait_phase = None;
            }
        }
    }

    #[test]
    fn static_wait_phase_matches_fresh_trials_at_capture_boundaries() {
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        for first in [0, 0x8100] {
            let [mut retained, mut fresh] = [(); 2].map(|_| {
                dry_processor(&[first, 0, 0, 0, 0x029f, 0]) // 5-slot wait
            });
            for time in [4095, 4096, 4098, 4109, 4110, 4116, 8192, 12_288, 40_965] {
                run_static_wait(&mut retained, &mut machine, time, true);
                run_static_wait(&mut fresh, &mut machine, time, false);
                assert_eq!(
                    retained.processor_deadline(true, false, u64::MAX),
                    fresh.processor_deadline(true, false, u64::MAX)
                );
                retained.rollback_trial();
                fresh.rollback_trial();
                assert_eq!(retained.next_step(), fresh.next_step());
                assert_eq!(retained.core, fresh.core);
                assert_eq!(
                    retained.execution.instructions,
                    fresh.execution.instructions
                );
                assert_eq!(retained.execution.skipped, fresh.execution.skipped);
                #[cfg(feature = "desktop")]
                for pi_enabled in [false, true] {
                    assert_eq!(
                        serde_json::to_value(retained.execution_report(time, pi_enabled)).unwrap(),
                        serde_json::to_value(fresh.execution_report(time, pi_enabled)).unwrap()
                    );
                }
                if time == CHECKPOINT {
                    assert_eq!(retained.next_step(), Some(4098));
                    assert_eq!(
                        retained.processor_deadline(true, false, u64::MAX),
                        Some(4110)
                    );
                    assert_eq!(
                        (retained.execution.instructions, retained.execution.skipped),
                        if first == 0 { (7, 675) } else { (682, 0) }
                    );
                }
            }
        }
    }

    #[test]
    #[ignore]
    fn benchmark_static_wait_checkpoints() {
        const CHECKPOINTS: u64 = 100_000;
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        for retain_phase in [false, true] {
            let mut dsp = dry_processor(&[0, 0, 0, 0, 0x029f, 0]);
            let started = std::time::Instant::now();
            let before = dry_statistics();
            run_static_wait(
                &mut dsp,
                &mut machine,
                CHECKPOINTS * CHECKPOINT,
                retain_phase,
            );
            let elapsed = started.elapsed();
            let after = dry_statistics();
            println!(
                "retain_phase={retain_phase} elapsed={elapsed:?} dry_runs={} dry_steps={} syncs={} instructions={} skipped={}",
                after[0] - before[0],
                after[1] - before[1],
                after[2] - before[2],
                dsp.execution.instructions,
                dsp.execution.skipped,
            );
        }
    }

    #[test]
    fn dry_trial_accepts_inert_mailbox_and_irq_accesses() {
        let mut dsp = dry_processor(&[
            0x00d8, CMBL, // Read the empty CPU mailbox.
            0x00d9, DMBL, // Read the pending DSP mailbox without consuming it.
            0x16fc, 0xabcd, // Stage the high half for the next outgoing mail.
            0x16fb, 2, // Leave the CPU interrupt line alone.
            0x16fd, 0xbeef, // Publish the next outgoing mail.
        ]);
        dsp.to_low = 0x4321;
        dsp.from_dsp.push_back(0x1234_5678);
        assert_eq!(
            dsp.processor_deadline(true, false, u64::MAX),
            Some(5 * PERIOD)
        );
        let adopt = dsp
            .adoptable
            .as_ref()
            .expect("inert accesses form a prefix");
        assert_eq!(adopt.registers.out_high, 0x2bcd);
        let core = dsp.core.as_ref().expect("the trial retains the core");
        assert_eq!(core.register(24), 0x4321);
        assert_eq!(core.register(25), 0x5678);

        dsp.invalidate_horizon();
        dsp.to_dsp = Some(0x1);
        assert_eq!(dsp.processor_deadline(true, false, u64::MAX), Some(PERIOD));
        assert!(dsp.adoptable.is_none());
    }

    #[test]
    fn wii_dry_trial_keeps_accelerator_register_accesses_before_a_raw_read() {
        let mut dsp = dry_processor(&[
            0x16df, 0x1234, // write ACIN
            0x00d8, 0xffdf, // read ACIN
            0x00f8, 0x0040, // store in DMEM
            0x00d8, 0xffd3, // RAW read must wait for the real Wii memory bus
        ]);
        assert_eq!(
            dsp.processor_deadline(true, true, u64::MAX),
            Some(4 * PERIOD)
        );
        let adopt = dsp
            .adoptable
            .as_ref()
            .expect("trial runs up to the RAW read");
        assert_eq!(adopt.to, 4 * PERIOD);
        assert_eq!(dsp.next_step(), Some(PERIOD));
        let core = dsp
            .core
            .as_ref()
            .expect("trial retains its speculative core");
        assert_eq!(core.pc(), 6);
        assert_eq!(core.data_memory()[0x40], 0x1234);

        dsp.rollback_trial();
        let core = dsp.core.as_ref().expect("rollback keeps the core");
        assert_eq!(core.pc(), 0);
        assert_eq!(core.data_memory()[0x40], 0);
    }

    #[test]
    fn wait_only_quantum_steps_the_partial_tail() {
        let mut dsp = dry_processor(&[0x0000, 0x0000, 0x029f, 0]);
        // Two whole periods and two instructions of the next.
        dsp.wait_period = Some(3);
        assert!(dsp.retire_quantum_wait(8 * PERIOD));
        assert_eq!(dsp.next_step(), Some(9 * PERIOD));
        assert_eq!(dsp.wait_period, None);
        assert_eq!(dsp.execution.skipped, 6);
        assert_eq!(dsp.execution.instructions, 2);
        assert_eq!(dsp.core.as_ref().unwrap().pc(), 2);
    }

    #[test]
    fn quantum_recurrence_finishes_before_a_third_cancellation_check() {
        let mut dsp = dry_processor(&[
            0x0098, 0x1234, // LRI AX0L, 0x1234
            0x02bf, 6, // CALL the scratch write subroutine
            0x029f, 2, // JMP back to CALL
            0x00f8, 0x0040, // write the temporary value
            0x00e0, 0x0040, // restore DMEM from AR0
            0x02df, // RET
        ]);
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        let slots = 810_003;
        let checks = std::cell::Cell::new(0);
        machine
            .hardware_operation(slots * PERIOD, |_, cx| {
                dsp.sync_steps::<true>(cx, || {
                    checks.set(checks.get() + 1);
                    checks.get() >= 3
                })
            })
            .expect("the test has console hardware");
        assert!((1..=2).contains(&checks.get()));
        assert_eq!(dsp.next_step(), Some((slots + 1) * PERIOD));
        assert_eq!(dsp.execution.instructions, slots);
        assert_eq!(dsp.execution.skipped, 0);
        let core = dsp.core.as_ref().expect("the quantum returns its core");
        assert_eq!(core.pc(), 8);
        assert_eq!(core.register(24), 0x1234);
        assert_eq!(core.data_memory()[0x40], 0x1234); // the tail stops mid-subroutine
    }

    #[test]
    fn quantum_recurrence_does_not_skip_repeated_mail_writes() {
        let mut dsp = dry_processor(&[0x16fd, 0xabcd, 0x029f, 0]); // send mail, JMP
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        let iterations = 100;
        machine
            .hardware_operation(2 * PERIOD * iterations, |_, cx| {
                dsp.sync_steps::<true>(cx, || false)
            })
            .expect("the test has console hardware");
        assert_eq!(dsp.execution.instructions, 2 * iterations);
        assert_eq!(dsp.execution.dsp_mail_sent, iterations);
        assert_eq!(dsp.from_dsp.len() as u64, iterations);
    }

    #[test]
    fn adaptive_budget_matches_full_trials_and_recovers_after_early_syncs() {
        let program = [
            0x1108, 8, // outer BLOOPI #8
            0x11ff, 7, // inner BLOOPI #255
            0x7600, 0x7600, 0x7600, 0x7600, // INC $ac0
            0,      // outer loop end
            0x02bf, 13, 0x029f, 9, 0x02df, // CALL, JMP, RET
        ];
        let mut adaptive = dry_processor(&program);
        let mut full = dry_processor(&program);
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);

        for access in 1..=8 {
            let time = access * 24 * PERIOD + 1;
            full.dry_scratch.horizon_budget = HORIZON_STEPS;
            for dsp in [&mut adaptive, &mut full] {
                assert!(
                    dsp.processor_deadline(true, false, u64::MAX)
                        .is_some_and(|at| at > time)
                );
                machine
                    .hardware_operation(time, |_, cx| dsp.sync(cx))
                    .expect("the test has console hardware");
                dsp.invalidate_horizon(); // a CPU write changes a trial input
                dsp.to_high = access as u16;
            }
            assert_eq!(adaptive.dry_scratch.horizon_budget, MIN_HORIZON_STEPS);
            assert_eq!(adaptive.next_step, full.next_step);
            assert_eq!(adaptive.core, full.core);
            assert_eq!(adaptive.execution.instructions, full.execution.instructions);
        }

        let saved = serde_json::to_value(&adaptive).expect("the DSP serializes");
        let restored: Dsp = serde_json::from_value(saved).expect("the DSP restores");
        assert_eq!(restored.dry_scratch.horizon_budget, HORIZON_STEPS);
        assert_eq!(restored.core, adaptive.core);

        let from = adaptive.next_step.expect("the DSP is running");
        let first_horizon = from + u64::from(MIN_HORIZON_STEPS) * PERIOD;
        assert_eq!(
            adaptive.processor_deadline(true, false, u64::MAX),
            Some(first_horizon)
        );
        machine
            .hardware_operation(first_horizon, |_, cx| adaptive.sync(cx))
            .expect("the test has console hardware");
        assert_eq!(adaptive.next_step, Some(first_horizon + PERIOD));
        assert_eq!(adaptive.dry_scratch.horizon_budget, 2 * MIN_HORIZON_STEPS);

        let target = 50_003;
        for dsp in [&mut adaptive, &mut full] {
            while let Some(deadline) = dsp
                .processor_deadline(true, false, u64::MAX)
                .filter(|&at| at <= target)
            {
                machine
                    .hardware_operation(deadline, |_, cx| dsp.sync(cx))
                    .expect("the test has console hardware");
            }
            assert_eq!(dsp.recurrence.expect("the call loop repeats").period, 3);
            machine
                .hardware_operation(target, |_, cx| dsp.sync(cx))
                .expect("the test has console hardware");
        }
        assert_eq!(adaptive.dry_scratch.horizon_budget, HORIZON_STEPS);
        assert_eq!(
            serde_json::to_value(adaptive).expect("the DSP serializes"),
            serde_json::to_value(full).expect("the DSP serializes"),
        );
    }

    #[test]
    fn trials_and_long_syncs_match_single_steps_through_loops_and_ifx_reads() {
        let program = [
            0x1114, 9, // BLOOPI #20, ending at 9
            0x00d8, DSPA,   // LR $ax0.l, @DSPA: an inert IFX read heads the body
            0x1005, // LOOPI #5
            0x7600, // INC $ac0, a one-slot backward edge per repeat
            0x00f8, 0x0040, // SR @0x0040, $ax0.l
            0x0000, // NOP
            0x7600, // INC $ac0 at the outer loop end
            0x16cd, 3, // SI @DSPA, #3
            0x00d8, DSPA,   // LR $ax0.l, @DSPA heads the final loop
            0x0000, // NOP
            0x029f, 12, // JMP 12, an edge into an IFX read
        ];
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        let target = 3000 * PERIOD + 1;

        let mut trials = dry_processor(&program);
        while let Some(deadline) = trials
            .processor_deadline(true, false, u64::MAX)
            .filter(|&at| at <= target)
        {
            machine
                .hardware_operation(deadline, |_, cx| trials.sync(cx))
                .expect("the test has console hardware");
        }
        assert!(trials.recurrence.is_some(), "the final loop repeats");
        let mut stepped = dry_processor(&program);
        stepped.stepwise = true;
        while let Some(step) = stepped
            .processor_deadline(true, false, u64::MAX)
            .filter(|&at| at <= target)
        {
            machine
                .hardware_operation(step, |_, cx| stepped.sync(cx))
                .expect("the test has console hardware");
        }
        let mut long = dry_processor(&program);
        for dsp in [&mut trials, &mut stepped, &mut long] {
            machine
                .hardware_operation(target, |_, cx| dsp.sync(cx))
                .expect("the test has console hardware");
        }
        assert_eq!(long.execution.instructions, 3000);
        let core = long.core.as_deref().expect("the DSP has a core");
        assert_eq!(core.accumulator(0), 20 * 6);
        assert_eq!(core.data_memory()[0x40], 0);
        let long = serde_json::to_value(long).expect("the DSP serializes");
        assert_eq!(
            serde_json::to_value(trials).expect("the DSP serializes"),
            long
        );
        assert_eq!(
            serde_json::to_value(stepped).expect("the DSP serializes"),
            long
        );
    }

    #[test]
    fn early_syncs_adopt_trials_up_to_a_checkpoint() {
        let program = [
            0x11c8, 13, // BLOOPI #200, ending at 13
            0x00fc, DSPA, // SR @DSPA, $ac0.l
            0x00fc, 0xffdf, // SR @ACIN, $ac0.l
            0x00fc, 0xffef, // SR to an IFX register that is only stored
            0x1003, // LOOPI #3
            0x7600, // INC $ac0
            0x00fc, 0x0040, // SR @0x0040, $ac0.l
            0x0000, // NOP
            0x7600, // INC $ac0 at the loop end
            0x029f, 14, // JMP 14
        ];
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        let target = 2500 * PERIOD + 1;
        // Syncs that land on a checkpoint leave the adopted state for the comparison;
        // the others step the slots after it.
        for stride in [256 * PERIOD, 301 * PERIOD + 7] {
            early_syncs_match_single_steps(&program, &mut machine, stride, target);
        }
    }

    fn early_syncs_match_single_steps(
        program: &[u16],
        machine: &mut Machine,
        stride: u64,
        target: u64,
    ) {
        let mut early = dry_processor(program);
        let mut stepped = dry_processor(program);
        stepped.stepwise = true;
        let mut partial = 0;
        let mut time = 0;
        while time < target {
            time = (time + stride).min(target);
            if early
                .processor_deadline(true, false, u64::MAX)
                .is_some_and(|deadline| deadline > time)
                && early.adoptable.as_ref().is_some_and(|adopt| {
                    adopt.to - PERIOD > time
                        && early
                            .dry_scratch
                            .checkpoints
                            .first()
                            .is_some_and(|checkpoint| checkpoint.cycle - PERIOD <= time)
                })
            {
                partial += 1;
            }
            machine
                .hardware_operation(time, |_, cx| early.sync(cx))
                .expect("the test has console hardware");
            assert!(early.adoptable.is_none());
            early.invalidate_horizon(); // as after a CPU write to the DSP

            while let Some(step) = stepped
                .processor_deadline(true, false, u64::MAX)
                .filter(|&at| at <= time)
            {
                machine
                    .hardware_operation(step, |_, cx| stepped.sync(cx))
                    .expect("the test has console hardware");
            }
            machine
                .hardware_operation(time, |_, cx| stepped.sync(cx))
                .expect("the test has console hardware");
            assert_eq!(early.next_step, stepped.next_step);
            assert_eq!(
                serde_json::to_value(&early).expect("the DSP serializes"),
                serde_json::to_value(&stepped).expect("the DSP serializes"),
            );
        }
        assert!(partial >= 3, "only {partial} syncs adopted part of a trial");
        let execution = &stepped.execution;
        assert_eq!(execution.instructions + execution.skipped, 2500);
    }

    #[test]
    fn dry_recurrence_starts_at_the_initial_state() {
        let mut dsp = dry_processor(&[0x02bf, 4, 0x029f, 0, 0x02df]); // CALL, JMP, RET
        assert_eq!(
            dsp.processor_deadline(true, false, u64::MAX),
            Some(u64::MAX)
        );
        let repeat = dsp.recurrence.expect("the call loop repeats");
        assert_eq!((repeat.start, repeat.period), (PERIOD, 3));
        assert!(dsp.adoptable.is_none());

        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        let target = PERIOD * 100_000 + 1;
        machine
            .hardware_operation(target, |_, cx| dsp.sync(cx))
            .expect("the test has console hardware");
        assert_eq!(dsp.next_step(), Some(PERIOD * 100_001));
        assert_eq!(dsp.execution.instructions, 100_000);
        assert_eq!(dsp.execution.skipped, 0);
        assert_eq!(dsp.core.as_deref().map(Core::pc), Some(4)); // one trailing CALL
        assert_eq!(
            dsp.processor_deadline(true, false, u64::MAX),
            Some(u64::MAX)
        );
        assert_eq!(dsp.horizon_from, Some(PERIOD));

        #[cfg(feature = "desktop")]
        {
            let report = dsp.execution_report(target, true);
            assert_eq!(report.instructions, 100_000);
            assert_eq!(report.skipped, 0);
        }
    }

    #[test]
    fn dry_recurrence_returns_to_its_entry_on_a_forward_edge() {
        let mut dsp = dry_processor(&[0x02bf, 4, 0x029f, 0, 0x02df]); // CALL, JMP, RET
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        machine
            .hardware_operation(PERIOD, |_, cx| dsp.sync(cx))
            .expect("the test has console hardware");

        // Start the trial at RET. It returns to this state via the forward CALL.
        assert_eq!(dsp.core.as_deref().map(Core::pc), Some(4));
        assert_eq!(
            dsp.processor_deadline(true, false, u64::MAX),
            Some(u64::MAX)
        );
        let repeat = dsp.recurrence.expect("the call loop repeats");
        assert_eq!((repeat.start, repeat.period), (2 * PERIOD, 3));
        assert!(dsp.adoptable.is_none());
    }

    #[test]
    fn dry_recurrence_adopts_prefix_and_matches_restored_writes() {
        let mut dsp = dry_processor(&[
            0x0098, 0x1234, // prefix: LRI $ax0.l, #0x1234
            0x16cd, 0x4321, // change DSPA
            0x16cd, 0, // restore DSPA
            0x00f8, 0x0040, // change DMEM
            0x00e0, 0x0040, // restore DMEM from $ar0
            0x029f, 2,
        ]);
        assert_eq!(
            dsp.processor_deadline(true, false, u64::MAX),
            Some(u64::MAX)
        );
        let repeat = dsp.recurrence.expect("the writes leave no net change");
        assert_eq!(repeat.period, 5);
        assert!(repeat.start > PERIOD);
        let adopt = dsp.adoptable.as_ref().expect("the prefix can be adopted");
        assert_eq!(adopt.to, repeat.start);
        let target = adopt.to;
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        machine
            .hardware_operation(target, |_, cx| dsp.sync(cx))
            .expect("the test has console hardware");
        assert_eq!(dsp.execution.instructions, target / PERIOD);
        assert!(dsp.adoptable.is_none());
    }

    #[test]
    fn dry_recurrence_defers_to_static_polling() {
        let mut dsp = dry_processor(&[0x00de, CMBH, 0x02c0, PENDING, 0x029c, 0]);
        assert_eq!(
            dsp.processor_deadline(true, false, u64::MAX),
            Some(3 * PERIOD)
        );
        assert!(dsp.recurrence.is_none());
    }

    // A random program biased towards straight runs inside loops, with parallel loads
    // and stores, calls, conditional jumps and IFX accesses, ending in a jump back.
    fn random_program(random: &mut impl FnMut() -> u16, include_load_loops: bool) -> Vec<u16> {
        let length = 96;
        let mut program = Vec::new();
        while program.len() < length - 2 {
            let here = program.len() as u16;
            let ahead =
                |random: &mut dyn FnMut() -> u16| (here + 2 + random() % 10).min(length as u16 - 3);
            match random() % 100 {
                0..=49 => program.push(0x3000 + random() % 0xd000),
                50..=57 => program.push(random() % 0x3000),
                58..=64 => {
                    let end = ahead(random);
                    program.extend([0x1100 | (random() % 6), end]);
                }
                65..=67 => program.push(0x1000 | (random() % 6)),
                68..=71 => program.extend([0x0290 | (random() % 16), random() % length as u16]),
                72..=73 => program.extend([0x02b0 | (random() % 16), ahead(random)]),
                74 => program.push(0x02d0 | (random() % 16)),
                75..=78 => program.extend([0x00d8, DSPA]),
                79..=81 => program.extend([0x00fc, [DSPA, 0xffef, 0xffdf][random() as usize % 3]]),
                82..=85 => program.extend([0x0080 | (random() % 4), random() % 0x1000]),
                86..=87 => program.extend([
                    0x0088 | (random() % 4),
                    [0x00ff, 0x003f, 0xffff][random() as usize % 3],
                ]),
                // A one-slot loop around a load through an address register.
                88..=93 if include_load_loops => {
                    let count = match random() % 3 {
                        0 => 0x1000 | (random() % 256),
                        1 => 0x0040 | (0x18 + random() % 4),
                        _ => 0x0040 | (random() % 4),
                    };
                    let body = match random() % 3 {
                        0 => {
                            0x1800
                                | (random() % 4) << 7
                                | (random() % 4) << 5
                                | (0x18 + random() % 8)
                        }
                        1 => 0x0210 | (random() % 2) << 8 | (random() % 16),
                        _ => 0x3000 + random() % 0xd000,
                    };
                    program.extend([count, body]);
                }
                _ => program.push(0),
            }
        }
        program.truncate(length - 2);
        program.extend([0x029f, 0]);
        program
    }

    // Every repeat that `passable` lets pass is one `stop` would let pass, and it stops
    // just before the repeat that matches the recent sample or is the next sample.
    #[test]
    fn trial_edges_pass_exactly_the_repeats_stop_would_pass() {
        struct Quiet;
        impl Bus for Quiet {
            fn read_register(&mut self, _: u16) -> u16 {
                0
            }
            fn write_register(&mut self, _: u16, _: u16) {}
        }
        for count in [3_u16, 9, 40] {
            for (sample_at, next_sample, back_edges) in [
                (1, 1 << 20, 5),
                (2, 1 << 20, 0),
                (count - 2, 64, 60),
                (1, 9, 0),
            ] {
                // LOOPI count; CLR15; JMP 0: every pass through the loop has equal states
                // at equal counts.
                let mut core = Core::new();
                core.instruction_memory_mut()[..4].copy_from_slice(&[
                    0x1000 | count,
                    0x8e00,
                    0x029f,
                    0,
                ]);
                core.start(0);
                let _trial = core.begin_trial();
                let mut bus = Quiet;
                // Into the loop, then to the edge after `sample_at` repeats.
                for _ in 0..=sample_at {
                    core.step(&mut bus);
                }
                assert_eq!(core.pc(), 1);
                let mark = core.trial_mark();
                // On to the second pass, at the edge after its first repeat.
                for _ in 0..u32::from(count - sample_at) + 3 {
                    core.step(&mut bus);
                }
                assert_eq!(core.pc(), 1);
                let repeats = u32::from(core.loop_counter().wrapping_sub(1));
                let mut edges = back_edges;
                let passable = TrialEdges {
                    recent: Some((1, &mark)),
                    back_edges: &mut edges,
                    next_sample,
                }
                .passable(&core, repeats);
                for repeat in 1..=repeats {
                    core.step(&mut bus);
                    let mut edges = back_edges + repeat - 1;
                    let stops = TrialEdges {
                        recent: Some((1, &mark)),
                        back_edges: &mut edges,
                        next_sample,
                    }
                    .stop(&core);
                    assert_eq!(
                        stops,
                        repeat == passable + 1,
                        "count {count}, sample {sample_at}, repeat {repeat}, passable {passable}"
                    );
                    if stops {
                        break;
                    }
                }
            }
        }
    }

    // Trials pass the repeats of one-slot loops in batches. Where a repeat restores the
    // state of a sample taken inside such a loop, the trial must find the recurrence at
    // the same repeat as one that sees every edge, and adopt the same prefix.
    #[test]
    fn one_slot_loop_recurrences_match_the_reference_interpreter() {
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        let mut cases = 0;
        for count in [2, 3, 5, 17, 40, 100, 255] {
            for body in [
                0x8e00, // CLR15: the same state after every repeat but the count
                0x1b5e, // SRRI @ar2, $ac0.m: a fill that wraps around a ring
                0x8b00, // SET15
            ] {
                for tail in [&[][..], &[0x8100][..], &[0x1b5e, 0x0000][..]] {
                    let mut program = vec![0x1000 | count, body];
                    program.extend(tail);
                    program.extend([0x029f, 0]);
                    let mut compiled = dry_processor(&program);
                    let core = compiled.core.as_deref_mut().expect("the DSP has a core");
                    core.set_register(2, 0x0100);
                    core.set_register(10, [0x0000, 0x0003, 0x001f][count as usize % 3]);
                    let mut reference = dry_processor(&[]);
                    reference.core = compiled.core.clone();
                    let core = reference.core.as_deref_mut().expect("the DSP has a core");
                    core.set_reference_prefix(true);
                    for time in (1..40).map(|n| n * 97 * PERIOD) {
                        let deadlines = [&mut compiled, &mut reference]
                            .map(|dsp| dsp.processor_deadline(true, false, u64::MAX));
                        assert_eq!(deadlines[0], deadlines[1], "{program:x?} at {time}");
                        let shape = |dsp: &Dsp| {
                            (
                                dsp.recurrence.map(|repeat| (repeat.start, repeat.period)),
                                dsp.adoptable.as_ref().map(|adopt| (adopt.from, adopt.to)),
                                dsp.horizon,
                            )
                        };
                        assert_eq!(
                            shape(&compiled),
                            shape(&reference),
                            "{program:x?} at {time}"
                        );
                        cases += usize::from(compiled.recurrence.is_some());
                        for dsp in [&mut compiled, &mut reference] {
                            machine
                                .hardware_operation(time, |_, cx| dsp.sync(cx))
                                .expect("the test has console hardware");
                        }
                        assert_eq!(
                            serde_json::to_value(&compiled).expect("the DSP serializes"),
                            serde_json::to_value(&reference).expect("the DSP serializes"),
                            "{program:x?} at {time}"
                        );
                    }
                }
            }
        }
        assert!(cases >= 100, "only {cases} trials found a recurrence");
    }

    // Prefixes run straight runs in one pass. The same processor with prefixes that step
    // every slot through the interpreter must reach the same state at every sync, both
    // through trials (adopted whole, up to a checkpoint, or rolled back) and stepwise.
    #[test]
    fn random_programs_match_the_reference_interpreter_through_trials_and_syncs() {
        let mut machines = consoles::<4>();
        let mut state = 0x2545_f491_u32;
        let mut random = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 8) as u16
        };
        let (mut adopted, mut partial) = (0, 0);
        for case in 0..600 {
            let program = random_program(&mut random, false);
            let mut compiled = dry_processor(&program);
            let wrapping = [0x00ff, 0x003f, 0xffff, 0x0fff][case % 4];
            let start: u16 = [0x0010, 0x0f80, 0xfef0, 0x0400][case / 4 % 4];
            let data: Vec<u16> = (0..4096).map(|_| random()).collect();
            let core = compiled.core.as_deref_mut().expect("the DSP has a core");
            core.data_memory_mut().copy_from_slice(&data);
            for n in 0..4 {
                core.set_register(n, start.wrapping_add(n.into()));
                core.set_register(8 + n, wrapping);
                core.set_register(4 + n, random() % 5);
            }
            let mut reference = dry_processor(&[]);
            reference.core = compiled.core.clone();
            let core = reference.core.as_deref_mut().expect("the DSP has a core");
            core.set_reference_prefix(true);
            let mut compiled_steps = dry_processor(&[]);
            compiled_steps.core = compiled.core.clone();
            compiled_steps.stepwise = true;
            let mut reference_steps = dry_processor(&[]);
            reference_steps.core = reference.core.clone();
            reference_steps.stepwise = true;
            let target = 3000 * PERIOD;
            let mut time = 0;
            while time < target {
                time = (time + PERIOD * u64::from(1 + random() % 300)).min(target);
                let invalidate = random() % 4 == 0;
                if let Some(adopt) = &compiled.adoptable {
                    if adopt.to - PERIOD <= time {
                        adopted += 1;
                    } else if compiled
                        .dry_scratch
                        .checkpoints
                        .first()
                        .is_some_and(|checkpoint| checkpoint.cycle - PERIOD <= time)
                    {
                        partial += 1;
                    }
                }
                for (dsp, machine) in [
                    &mut compiled,
                    &mut reference,
                    &mut compiled_steps,
                    &mut reference_steps,
                ]
                .into_iter()
                .zip(machines.iter_mut())
                {
                    while let Some(step) = dsp
                        .processor_deadline(true, false, u64::MAX)
                        .filter(|&at| at <= time)
                    {
                        machine
                            .hardware_operation(step, |_, cx| dsp.sync(cx))
                            .expect("the test has console hardware");
                    }
                    machine
                        .hardware_operation(time, |_, cx| dsp.sync(cx))
                        .expect("the test has console hardware");
                    if invalidate {
                        dsp.invalidate_horizon();
                    }
                    // Start the next trial before the next sync, as the scheduler does.
                    let _ = dsp.processor_deadline(true, false, u64::MAX);
                }
                assert_eq!(
                    serde_json::to_value(&compiled).expect("the DSP serializes"),
                    serde_json::to_value(&reference).expect("the DSP serializes"),
                    "case {case} at {time}: trials"
                );
                assert_eq!(
                    serde_json::to_value(&compiled_steps).expect("the DSP serializes"),
                    serde_json::to_value(&reference_steps).expect("the DSP serializes"),
                    "case {case} at {time}: single steps"
                );
            }
        }
        assert!(
            adopted >= 800 && partial >= 300,
            "only {adopted} trials were adopted whole and {partial} up to a checkpoint"
        );
    }

    // Each processor gets its own console so that DMA by one cannot affect another.
    fn consoles<const N: usize>() -> [Machine; N] {
        std::array::from_fn(|_| {
            let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
            machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
            machine
        })
    }

    // Counts a sync at `time` that adopts a pending trial whole or up to a checkpoint.
    fn count_adoption(dsp: &Dsp, time: u64, adopted: &mut u32, partial: &mut u32) {
        let Some(adopt) = dsp
            .adoptable
            .as_ref()
            .filter(|_| dsp.next_step.is_some_and(|step| step <= time))
        else {
            return;
        };
        if adopt.to - PERIOD <= time {
            *adopted += 1;
        } else if dsp
            .dry_scratch
            .checkpoints
            .first()
            .is_some_and(|checkpoint| checkpoint.cycle - PERIOD <= time)
        {
            *partial += 1;
        }
    }

    // The processor as the scheduler sees it: a pending trial is not yet part of its
    // state (`Adoptable`), so it is rolled back on a copy of the core.
    fn scheduled_state(dsp: &mut Dsp) -> serde_json::Value {
        let mut core = dsp.core.clone();
        if let Some(adopt) = &dsp.adoptable {
            let core = core.as_deref_mut().expect("a pending trial owns a core");
            core.end_trial(adopt.trial);
        }
        std::mem::swap(&mut dsp.core, &mut core);
        let state = serde_json::to_value(&*dsp).expect("the DSP serializes");
        std::mem::swap(&mut dsp.core, &mut core);
        state
    }

    // Syncs a processor with trials and one that steps singly at the same times, each
    // followed by an invalidation where `syncs` says so, and compares them after each.
    // Returns the syncs that adopted a whole trial and those that adopted part of one.
    fn trials_match_single_steps(
        machines: &mut [Machine; 2],
        [mut trials, mut steps]: [Dsp; 2],
        mut syncs: impl FnMut() -> Option<(u64, bool)>,
        at: &str,
    ) -> (u32, u32) {
        assert!(steps.stepwise && steps.adoptable.is_none());
        let (mut adopted, mut partial) = (0, 0);
        while let Some((time, invalidate)) = syncs() {
            for (dsp, machine) in [&mut trials, &mut steps]
                .into_iter()
                .zip(machines.iter_mut())
            {
                // Sync at each deadline up to the time, as the scheduler does, then at it.
                loop {
                    let deadline = dsp
                        .processor_deadline(true, false, u64::MAX)
                        .filter(|&at| at <= time);
                    let at = deadline.unwrap_or(time);
                    count_adoption(dsp, at, &mut adopted, &mut partial);
                    machine
                        .hardware_operation(at, |_, cx| dsp.sync(cx))
                        .expect("the test has console hardware");
                    if deadline.is_none() {
                        break;
                    }
                }
                if invalidate {
                    dsp.invalidate_horizon();
                }
            }
            // The scheduler starts the next trial before the next sync.
            let _ = trials.processor_deadline(true, false, u64::MAX);
            assert_eq!(trials.next_step, steps.next_step, "{at} at {time}");
            let (left, right) = (scheduled_state(&mut trials), scheduled_state(&mut steps));
            if left != right {
                let mut differences = Vec::new();
                json_differences(&left, &right, String::new(), &mut differences);
                panic!(
                    "{at} at {time} ({} slots) differs with trials: {}",
                    time / PERIOD,
                    differences.join(", ")
                );
            }
        }
        (adopted, partial)
    }

    fn json_differences(
        left: &serde_json::Value,
        right: &serde_json::Value,
        path: String,
        differences: &mut Vec<String>,
    ) {
        use serde_json::Value;
        match (left, right) {
            (Value::Object(left), Value::Object(right)) => {
                for (key, value) in left {
                    let other = right.get(key).unwrap_or(&Value::Null);
                    json_differences(value, other, format!("{path}.{key}"), differences);
                }
            }
            (Value::Array(left), Value::Array(right)) if left.len() == right.len() => {
                for (index, (value, other)) in left.iter().zip(right).enumerate() {
                    json_differences(value, other, format!("{path}[{index}]"), differences);
                }
            }
            _ if left != right => differences.push(format!("{path}: {left} vs {right}")),
            _ => {}
        }
    }

    // Random programs with random data and address registers, synced at random times.
    fn random_trials_match_single_steps(
        seed: u32,
        cases: usize,
        reference_prefix: bool,
    ) -> (u32, u32) {
        let mut machines = consoles();
        let mut state = seed;
        let mut random = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 8) as u16
        };
        let (mut adopted, mut partial) = (0, 0);
        for case in 0..cases {
            let program = random_program(&mut random, true);
            let mut trials = dry_processor(&program);
            let wrapping = [0x00ff, 0x003f, 0xffff, 0x0fff, 0][case % 5];
            let start: u16 = [0x0010, 0x0f80, 0xfef0, 0x0400, 0xffc0, 0xff00][case / 5 % 6];
            let data: Vec<u16> = (0..4096).map(|_| random()).collect();
            let core = trials.core.as_deref_mut().expect("the DSP has a core");
            core.set_reference_prefix(reference_prefix);
            core.data_memory_mut().copy_from_slice(&data);
            for n in 0..4 {
                core.set_register(n, start.wrapping_add(n.into()));
                core.set_register(8 + n, wrapping);
                core.set_register(4 + n, random() % 5);
                core.set_register(0x18 + n, random() % 300);
            }
            let mut steps = dry_processor(&[]);
            steps.core = trials.core.clone();
            steps.stepwise = true;
            let target = 3000 * PERIOD;
            let mut time = 0;
            let (whole, part) = trials_match_single_steps(
                &mut machines,
                [trials, steps],
                || {
                    (time < target).then(|| {
                        time = (time + PERIOD * u64::from(1 + random() % 300)).min(target);
                        (time, random() % 4 == 0)
                    })
                },
                &format!("reference_prefix={reference_prefix}, seed {seed:#x}, case {case}"),
            );
            adopted += whole;
            partial += part;
        }
        (adopted, partial)
    }

    #[test]
    fn random_programs_match_single_steps_through_trials() {
        for reference_prefix in [true, false] {
            for seed in [0x2545_f491, 0x9e37_79b9, 0x6a09_e667, 0xbb67_ae85] {
                let (adopted, partial) =
                    random_trials_match_single_steps(seed, 1000, reference_prefix);
                assert!(
                    adopted >= 3000 && partial >= 2000,
                    "reference_prefix={reference_prefix}, seed {seed:#x}: only {adopted} trials were adopted whole and {partial} up to a checkpoint"
                );
            }
        }
    }

    // LOOP $ax0.l around LRRN $ac0.m, @$ar2 (a one-slot loop loading through an address
    // register), then a jump back to the loop.
    const ONE_SLOT_LOAD_LOOP: [u16; 4] = [0x0058, 0x19de, 0x029f, 0];

    fn one_slot_load_loop(count: u16, start: u16, wrapping: u16) -> Dsp {
        let mut dsp = dry_processor(&ONE_SLOT_LOAD_LOOP);
        let core = dsp.core.as_deref_mut().expect("the DSP has a core");
        core.set_register(2, start);
        core.set_register(6, 3);
        core.set_register(10, wrapping);
        core.set_register(0x18, count);
        for (address, word) in core.data_memory_mut().iter_mut().enumerate() {
            *word = (address as u16).wrapping_mul(0x9e37);
        }
        dsp
    }

    // A sync 120 slots into a pending trial of the loop rolls it back (it reached no
    // checkpoint), steps those slots, and the next trial starts at once. While that trial
    // is pending, the core is at its end, but the processor is not: its next step and
    // retired count are still at the start, and the sync that comes adopts the trial
    // whole, up to a checkpoint, or not at all. A comparison of a processor with a
    // pending trial must therefore roll the trial back; then it matches single steps.
    #[test]
    fn a_pending_trial_in_a_one_slot_loop_is_not_yet_processor_state() {
        let mut machines = consoles();
        let mut trials = one_slot_load_loop(50000, 0x0010, 0xffff);
        let mut steps = one_slot_load_loop(50000, 0x0010, 0xffff);
        steps.stepwise = true;
        let horizon = trials.processor_deadline(true, false, u64::MAX);
        assert_eq!(horizon, Some((1 + u64::from(HORIZON_STEPS)) * PERIOD));
        let time = 120 * PERIOD;
        for (dsp, machine) in [&mut trials, &mut steps]
            .into_iter()
            .zip(machines.iter_mut())
        {
            while let Some(step) = dsp
                .processor_deadline(true, false, u64::MAX)
                .filter(|&at| at <= time)
            {
                machine
                    .hardware_operation(step, |_, cx| dsp.sync(cx))
                    .expect("the test has console hardware");
            }
            machine
                .hardware_operation(time, |_, cx| dsp.sync(cx))
                .expect("the test has console hardware");
            dsp.invalidate_horizon();
        }
        let _ = trials.processor_deadline(true, false, u64::MAX);
        let adopt = trials
            .adoptable
            .as_ref()
            .expect("the next trial is pending");
        let slots = (adopt.to - adopt.from) / PERIOD;
        assert_eq!((adopt.from, slots), (121 * PERIOD, 240));
        let (ahead, stepped) = (
            trials.core.as_deref().expect("the DSP has a core"),
            steps.core.as_deref().expect("the DSP has a core"),
        );
        assert_eq!(trials.execution.instructions, 120);
        assert_eq!(steps.execution.instructions, 120);
        assert_eq!(
            ahead.register(2),
            stepped.register(2).wrapping_add(3 * slots as u16)
        );
        assert_eq!(ahead.register(0x0f), stepped.register(0x0f) - slots as u16);
        // Serialized as is, the processor with the trial seems to have run ahead.
        assert_ne!(
            serde_json::to_value(&trials).expect("the DSP serializes"),
            serde_json::to_value(&steps).expect("the DSP serializes"),
        );
        assert_eq!(scheduled_state(&mut trials), scheduled_state(&mut steps));
        // The next sync adopts the trial up to its checkpoint and a later one adopts the
        // following trial whole.
        let mut syncs = [(251, true), (600, false), (777, true), (3000, false)].into_iter();
        let (adopted, partial) = trials_match_single_steps(
            &mut machines,
            [trials, steps],
            || {
                syncs
                    .next()
                    .map(|(slots, invalidate)| (slots * PERIOD, invalidate))
            },
            "after the pending trial",
        );
        assert_eq!((adopted, partial), (4, 2));
    }

    // The loop with syncs at every offset up to 300 slots, through address registers
    // that stay in memory or reach IFX registers, with counts around a checkpoint.
    #[test]
    fn one_slot_load_loop_matches_single_steps_at_every_sync_offset() {
        let mut machines = consoles();
        let (mut adopted, mut partial) = (0, 0);
        for count in [1000_u16, 128, 3] {
            for (start, wrapping) in [(0x0010_u16, 0xffff_u16), (0xfef0, 0x00ff), (0xffc8, 0)] {
                for stride in 1..300 {
                    let trials = one_slot_load_loop(count, start, wrapping);
                    let mut steps = one_slot_load_loop(count, start, wrapping);
                    steps.stepwise = true;
                    let mut time = 0;
                    let mut syncs = 0;
                    let (whole, part) = trials_match_single_steps(
                        &mut machines,
                        [trials, steps],
                        || {
                            syncs += 1;
                            (time < 1500 * PERIOD).then(|| {
                                time += stride * PERIOD;
                                (time, syncs % 3 == 0)
                            })
                        },
                        &format!("count {count} start {start:#x} stride {stride}"),
                    );
                    adopted += whole;
                    partial += part;
                }
            }
        }
        assert!(
            adopted >= 250 && partial >= 2500,
            "only {adopted} trials were adopted whole and {partial} up to a checkpoint"
        );
    }
}
