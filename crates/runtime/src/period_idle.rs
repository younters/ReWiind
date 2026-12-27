//! Exact skips of a periodic wait that passes through calls, stores, `mtmsr` and `rfi`
//! (spec 05 section 5).
//!
//! A guest can wait by returning from interrupt to the same place again and again, for
//! example a context switch that keeps choosing the context it just saved while a delay
//! runs out. Each round saves and restores registers, unlinks and relinks memory and
//! toggles MSR bits, so the emitter's idle test sees no loop. This
//! module proves such a wait on a copy of the CPU with a read-only view of the machine and lets the round write RAM through an overlay: the round is proved
//! when it comes back to the instruction it started at with every register and every byte
//! it wrote exactly as they were. Ordinary execution then repeats the round unchanged until
//! something from outside the CPU changes the machine, so whole rounds are retired up to
//! the cycle before the next event, the decrementer or the run deadline.
//!
//! A round may read the lower time base (the clock-dependent waits of section 5). The
//! proof follows each value read as the time base plus a constant through additions and
//! subtractions of other values, and records each comparison of such a value with one that
//! does not depend on the clock. Everything else the value could reach (memory, the carry,
//! an address, a register left at the end of the round) fails the proof. Since the time
//! base only counts up, each comparison keeps its outcome up to a tick computed from the
//! cycle model, and the skip ends before the first round in which any comparison would
//! change. Rounds before it take the same path and end in the same state.
//!
//! The proof reads and writes ordinary RAM only, not the decrementer or a device (but see
//! below), takes no exception, does no floating-point arithmetic and leaves the address translation
//! alone. Every instruction costs `cycles_per_instruction`, as in ordinary execution. The
//! stores of a skipped round are replayed once, with the values memory already holds, so
//! what a store leaves besides its bytes (dirty pages for the DSP, reservations, watched
//! blocks) is as ordinary execution leaves it. Nothing is skipped while an interrupt is
//! pending, a report samples PCs, or a per-instruction observation is active.
//!
//! Direct Play functions look for such waits after an `rfi` they continue past.
//!
//! Translated code that keeps reading the same value from a DSP mailbox or the DSP control
//! register looks for one too, at the next return from a call (spec 05 section 5, "Device
//! polls through a call"). Those reads have no effect, so a round may make them, and the skip
//! ends before the time up to which only the CPU can change the registers
//! (`Chipset::steady_until`). When nothing fixes that time, there is no proof to try.
//!
//! When that proof fails, a second one follows the time through nothing at all (spec 05
//! section 5, "Timed polls in play mode"). It runs one round on the copy with both halves of
//! the time base readable, and lets a general-purpose register end the round changed when
//! the round never reads what the register held at its start. It then runs the last round
//! that fits before the next event, at that round's own time. When both rounds take the
//! same path, store to the same places and restore the same state, the rounds between them
//! are retired and the machine is left as the last one leaves it. When they do not, a
//! nearer round is tried.
#![cfg_attr(not(feature = "play-layout"), allow(dead_code))]

use crate::{Machine, ppc};
use ppc::{
    Access, Alu, Assign, Cache, Cpu, Error, Op, Result, Special, State, Store, TransferKind, Value,
};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// The longest round the proof follows.
const MAX_INSTRUCTIONS: u32 = 4096;
/// Returns to the same place, each soon after the last, before a proof is tried.
const STREAK: u32 = 8;
/// The same for a device poll whose last wait was skipped.
const KNOWN_STREAK: u32 = 2;
/// Cycles before a failed proof is tried again; doubled on each failure up to the maximum.
const FIRST_BACKOFF: u64 = 1 << 16;
const MAX_BACKOFF: u64 = 1 << 24;
/// A proof is tried only when this many of the last gaps fit before the next event.
const ROOM_GAPS: u64 = 16;
const UNPROVEN: Error = Error::Fault(ppc::ILLEGAL);
/// MSR[LE], little-endian mode.
const MSR_LE: u32 = 1;
/// MSR bits that choose how addresses translate; the proof leaves them as they are.
const TRANSLATION: u32 = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_PR | ppc::MSR_IP | MSR_LE;
const TIME_BASE_LOWER: u16 = 268;
const TIME_BASE_UPPER: u16 = 269;
/// Rounds run on the copy, after the first, to find how far a timed poll goes on unchanged.
const MAX_PROBES: u32 = 6;

/// Rounds of periodic waits retired without running them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeriodIdleStats {
    /// Proofs tried.
    pub proofs: u64,
    /// Proofs that failed.
    pub failures: u64,
    /// Skips made after a proof.
    pub skips: u64,
    /// Rounds retired by those skips.
    pub rounds: u64,
    /// Guest instructions retired by those skips.
    pub instructions: u64,
    /// The skips made by the timed-poll proof.
    pub timed_skips: u64,
    /// Rounds that proof ran on the copy to choose where its skips end.
    pub probes: u64,
    /// Skips of a wait that polls a device register.
    pub poll_skips: u64,
    /// Device polls left alone because nothing says when the register may change.
    pub poll_refusals: u64,
}

impl PeriodIdleStats {
    /// The `--stats` line.
    pub fn summary(&self) -> String {
        format!(
            "period_idle_proofs={} period_idle_failures={} period_idle_skips={} \
             period_idle_rounds={} period_idle_instructions={} \
             period_idle_timed_skips={} period_idle_probes={} \
             period_idle_poll_skips={} period_idle_poll_refusals={}",
            self.proofs,
            self.failures,
            self.skips,
            self.rounds,
            self.instructions,
            self.timed_skips,
            self.probes,
            self.poll_skips,
            self.poll_refusals
        )
    }
}

/// What makes a wait worth a proof.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sign {
    /// An `rfi` keeps returning to the same place.
    Return,
    /// The same device register is read again and again.
    Poll,
}

/// One sign of a wait: where it was last seen, and when to try a proof again.
#[derive(Clone, Default)]
struct Watch {
    /// The `rfi` and where it went, or the register read and its value.
    place: (u32, u32),
    time: u64,
    gap: u64,
    streak: u32,
    retry_at: u64,
    backoff: u64,
}

impl Watch {
    /// The sign was seen at `place`: whether it came soon after the last one there.
    #[inline]
    fn seen(&mut self, place: (u32, u32), time: u64, longest: u64) -> bool {
        let gap = time.wrapping_sub(self.time);
        let again = self.place == place && gap <= longest;
        if again {
            self.streak = self.streak.saturating_add(1);
            self.gap = gap;
        } else {
            self.streak = 0;
        }
        self.place = place;
        self.time = time;
        again
    }
}

/// The signs of a wait seen so far, and what came of them.
#[derive(Clone, Default)]
pub(crate) struct PeriodIdle {
    returns: Watch,
    polls: Watch,
    /// The last skip after an `rfi` needed the timed-poll proof, so try that one first.
    timed: bool,
    /// The last device poll was skipped, so the next at that register needs fewer reads.
    known: bool,
    /// A device poll waits for the next return from a call to try its proof.
    due: bool,
    pub(crate) stats: PeriodIdleStats,
}

impl PeriodIdle {
    /// Forget the returns counted so far and any backoff, keeping the statistics, after
    /// the machine's state was replaced.
    pub(crate) fn reset(&mut self) {
        *self = Self {
            stats: self.stats,
            ..Self::default()
        };
    }

    fn watch(&mut self, sign: Sign) -> &mut Watch {
        match sign {
            Sign::Return => &mut self.returns,
            Sign::Poll => &mut self.polls,
        }
    }

    /// A proof failed or a skip was refused: try again after a longer wait.
    fn back_off(&mut self, sign: Sign, time: u64) {
        self.stats.failures += 1;
        let watch = self.watch(sign);
        watch.backoff = (watch.backoff * 2).clamp(FIRST_BACKOFF, MAX_BACKOFF);
        watch.retry_at = time.saturating_add(watch.backoff);
    }
}

/// A value read from the lower time base: how many instructions of the round ran before
/// the read, and the value the read returned in the proved round.
#[derive(Clone, Copy)]
struct Reading {
    executed: u32,
    value: u32,
}

/// A register that holds `reading`'s value plus `offset`.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Clocked {
    reading: usize,
    offset: u32,
}

/// A comparison of a clocked value with `other`, a value that does not depend on the clock.
struct Comparison {
    value: Clocked,
    other: u32,
    signed: bool,
}

/// Physical addresses as hash keys: they are not chosen to collide.
#[derive(Default)]
struct AddressHasher(u64);

impl Hasher for AddressHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u32(byte.into());
        }
    }
    fn write_u32(&mut self, value: u32) {
        self.0 = (self.0 ^ u64::from(value)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.0 ^= self.0 >> 32;
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

/// The path of a round: each instruction and where it was.
type Path = Vec<(u32, Op)>;

/// What a wait's proof lets the machine do.
struct Skip {
    /// Instructions in each round.
    count: u32,
    rounds: u64,
    /// The stores of a round.
    stores: Vec<Access>,
    /// The general-purpose registers after the last round.
    gpr: [u32; 32],
    /// Rounds after the skip before another proof is worth trying.
    settle: u64,
}

struct Proof<'a> {
    machine: &'a Machine,
    cpu: Cpu,
    /// Cycles from the machine's time to the start of this round.
    ahead: u64,
    /// This is the timed-poll proof: time reads are plain values.
    timed: bool,
    /// General-purpose registers read before the round changed them, and those it changed.
    live: u32,
    changed: u32,
    /// What the round wrote, by the physical address of the aligned word: the bytes, and a
    /// mask of those written.
    written: HashMap<u32, (u32, u32), BuildHasherDefault<AddressHasher>>,
    stores: Vec<Access>,
    executed: u32,
    clocked: [Option<Clocked>; 32],
    readings: Vec<Reading>,
    comparisons: Vec<Comparison>,
    /// The device registers the round read hold their values before this time.
    steady: u64,
}

/// The general-purpose registers `op` reads, or `None` for an operation the proof does not
/// follow a clocked value through.
fn gpr_reads(op: &Op) -> Option<u32> {
    let value = |value: Value| match value {
        Value::Reg(reg) => 1u32 << reg,
        Value::Imm(_) | Value::Carry => 0,
    };
    let address =
        |address: ppc::Address| address.base.map_or(0, |reg| 1u32 << reg) | value(address.offset);
    Some(match *op {
        Op::Assign(assign) => value(assign.a) | value(assign.b),
        Op::Compare { a, b, .. } | Op::Trap { a, b, .. } => value(a) | value(b),
        Op::Rotate {
            dst,
            src,
            shift,
            insert,
            ..
        } => (1 << src) | value(shift) | if insert { 1 << dst } else { 0 },
        Op::Memory(transfer) => {
            let stored = match transfer.kind {
                _ if !transfer.store => 0,
                TransferKind::Multiple => u32::MAX << transfer.register,
                TransferKind::String(_) => u32::MAX,
                TransferKind::Float(_)
                | TransferKind::FloatInteger
                | TransferKind::Quantized { .. } => 0,
                _ => 1 << transfer.register,
            };
            address(transfer.address) | stored
        }
        Op::Cache { address: at, .. } => address(at),
        Op::Special {
            reg,
            special,
            write,
        } => match special {
            _ if write => 1 << reg,
            Special::SegmentIndirect(index) => 1 << index,
            _ => 0,
        },
        Op::Branch(_)
        | Op::CrBit { .. }
        | Op::CrField { .. }
        | Op::SystemCall
        | Op::ReturnFromInterrupt
        | Op::InstructionSync
        | Op::Noop { .. }
        | Op::Illegal
        | Op::Unsupported(_) => 0,
        Op::Float(_) => return None,
    })
}

impl<'a> Proof<'a> {
    /// A round that starts `ahead` cycles from now, after `sync_clock`.
    fn new(machine: &'a Machine, ahead: u64, timed: bool) -> Self {
        Self {
            machine,
            cpu: machine.cpu.clone(),
            ahead,
            timed,
            live: 0,
            changed: 0,
            written: HashMap::with_capacity_and_hasher(256, BuildHasherDefault::default()),
            stores: Vec::with_capacity(256),
            executed: 0,
            clocked: [None; 32],
            readings: Vec::new(),
            comparisons: Vec::new(),
            steady: u64::MAX,
        }
    }

    fn step(&mut self) -> Result<()> {
        let op = self.machine.idle_cached_op(self.cpu.pc).ok_or(UNPROVEN)?;
        self.step_op(&op)
    }

    /// Run `op`, the instruction at the PC.
    fn step_op(&mut self, op: &Op) -> Result<()> {
        match op {
            Op::Cache {
                kind: Cache::Touch, ..
            } => {}
            // Arithmetic may run with the play relaxations in ordinary execution; a cache
            // operation may change memory or code.
            Op::Cache { .. }
            | Op::Float(_)
            | Op::SystemCall
            | Op::Trap { .. }
            | Op::Illegal
            | Op::Unsupported(_) => return Err(UNPROVEN),
            Op::Memory(transfer)
                if matches!(
                    transfer.kind,
                    TransferKind::Reserve
                        | TransferKind::Conditional
                        | TransferKind::External
                        | TransferKind::Quantized { .. }
                        | TransferKind::FloatInteger
                        | TransferKind::Float(4)
                ) =>
            {
                return Err(UNPROVEN);
            }
            Op::Special {
                special: Special::Segment(_) | Special::SegmentIndirect(_),
                write: true,
                ..
            } => return Err(UNPROVEN),
            _ => {}
        }
        let reads = gpr_reads(op).ok_or(UNPROVEN)?;
        if self.timed {
            self.live |= reads & !self.changed;
            let before = self.cpu.gpr;
            ppc::evaluate(self, op)?;
            self.changed |= changed_registers(&before, &self.cpu.gpr);
            return self.finish_step();
        }
        let reads_clocked =
            (0..32).any(|reg| reads & (1 << reg) != 0 && self.clocked[reg].is_some());
        let before = self.cpu.gpr;
        let computed = if reads_clocked {
            self.clocked_step(op)?
        } else {
            ppc::evaluate(self, op)?;
            None
        };
        // A register the operation changed no longer holds a clocked value unless the
        // operation computed one. One it wrote with the same value keeps its mark, which
        // only makes the proof stricter.
        for (reg, old) in before.into_iter().enumerate() {
            if self.cpu.gpr[reg] != old {
                self.clocked[reg] = None;
            }
        }
        if let Some((reg, value)) = computed {
            self.clocked[reg] = Some(value);
        }
        if let Op::Special {
            reg,
            special: Special::Spr(TIME_BASE_LOWER),
            write: false,
        } = *op
        {
            self.readings.push(Reading {
                executed: self.executed,
                value: self.cpu.gpr[usize::from(reg)],
            });
            self.clocked[usize::from(reg)] = Some(Clocked {
                reading: self.readings.len() - 1,
                offset: 0,
            });
        }
        self.finish_step()
    }

    fn finish_step(&mut self) -> Result<()> {
        self.executed += 1;
        if (self.cpu.msr ^ self.machine.cpu.msr) & TRANSLATION != 0 {
            return Err(UNPROVEN);
        }
        Ok(())
    }

    /// What the register `value` names holds, when that is a clocked value.
    fn clocked_value(&self, value: Value) -> Option<Clocked> {
        match value {
            Value::Reg(reg) => self.clocked[usize::from(reg)],
            Value::Imm(_) | Value::Carry => None,
        }
    }

    /// Run `op`, which reads a clocked value: an addition or subtraction that yields one,
    /// or a comparison with a value that does not depend on the clock. Returns the register
    /// and clocked value the operation computed.
    fn clocked_step(&mut self, op: &Op) -> Result<Option<(usize, Clocked)>> {
        match *op {
            Op::Compare { a, b, signed, .. } => {
                let (value, other) = match (self.clocked_value(a), self.clocked_value(b)) {
                    (Some(value), None) => (value, b.get(&self.cpu)),
                    (None, Some(value)) => (value, a.get(&self.cpu)),
                    _ => return Err(UNPROVEN),
                };
                self.comparisons.push(Comparison {
                    value,
                    other,
                    signed,
                });
                ppc::evaluate(self, op)?;
                Ok(None)
            }
            Op::Assign(Assign {
                op: alu,
                dst,
                a,
                b,
                carry_in: false,
                carry_out: false,
                overflow: false,
                record,
            }) => {
                // `Sub` computes b - a.
                let mark = match (alu, self.clocked_value(a), self.clocked_value(b)) {
                    (Alu::Add, Some(mark), None) | (Alu::Add, None, Some(mark)) => Some(mark),
                    (Alu::Sub, None, Some(mark)) => Some(mark),
                    (Alu::Or, Some(mark), None) if b == Value::Imm(0) => Some(mark),
                    (Alu::Or, Some(mark), Some(_)) if a == b => Some(mark),
                    // The clock cancels out.
                    (Alu::Sub, Some(first), Some(second)) if first.reading == second.reading => {
                        None
                    }
                    _ => return Err(UNPROVEN),
                };
                ppc::evaluate(self, op)?;
                let Some(mark) = mark else {
                    return Ok(None);
                };
                let value = self.cpu.gpr[usize::from(dst)];
                let clocked = Clocked {
                    reading: mark.reading,
                    offset: value.wrapping_sub(self.readings[mark.reading].value),
                };
                if record {
                    self.comparisons.push(Comparison {
                        value: clocked,
                        other: 0,
                        signed: true,
                    });
                }
                Ok(Some((usize::from(dst), clocked)))
            }
            _ => Err(UNPROVEN),
        }
    }

    /// Run until the CPU is back at `start` with nothing changed; the round's length.
    fn round(&mut self, start: &Cpu) -> Result<u32> {
        for count in 1..=MAX_INSTRUCTIONS {
            self.step()?;
            if self.cpu.pc == start.pc
                && self.cpu == *start
                && self.clocked.iter().all(Option::is_none)
                && self.unchanged()
            {
                return Ok(count);
            }
        }
        Err(UNPROVEN)
    }

    /// The CPU is back at the machine's state, except for general-purpose registers whose
    /// value at the start of the round nothing read, and memory is unchanged.
    fn restored(&self) -> bool {
        let start = &self.machine.cpu;
        if self.cpu.pc != start.pc {
            return false;
        }
        let differ = changed_registers(&start.gpr, &self.cpu.gpr);
        if differ & self.live != 0 || !self.unchanged() {
            return false;
        }
        if differ == 0 {
            return self.cpu == *start;
        }
        let mut end = self.cpu.clone();
        end.gpr = start.gpr;
        end == *start
    }

    /// Run a round of a timed poll and return its path.
    fn timed_round(&mut self) -> Result<Path> {
        let mut path = Path::with_capacity(512);
        while self.executed < MAX_INSTRUCTIONS {
            let pc = self.cpu.pc;
            let op = self.machine.idle_cached_op(pc).ok_or(UNPROVEN)?;
            self.step_op(&op)?;
            path.push((pc, op));
            if self.restored() {
                return Ok(path);
            }
        }
        Err(UNPROVEN)
    }

    /// Run a later round of a timed poll: whether it takes `path` and restores the state.
    fn repeats(&mut self, path: &Path, stores: &[Access]) -> bool {
        path.iter()
            .all(|(pc, op)| self.cpu.pc == *pc && self.step_op(op).is_ok())
            && self.restored()
            && self.stores == stores
    }

    fn unchanged(&self) -> bool {
        self.written.iter().all(|(&word, &(bytes, mask))| {
            self.machine
                .ram_backing(word, 4)
                .and_then(|now| now.try_into().ok())
                .is_some_and(|now| (u32::from_be_bytes(now) ^ bytes) & mask == 0)
        })
    }

    fn ram(&self, access: Access, store: bool) -> Result<u32> {
        self.machine.period_ram(access, store).ok_or(UNPROVEN)
    }

    /// The part of `room` cycles from now in which the device registers the round read keep
    /// their values.
    fn room(&self, room: u64) -> u64 {
        room.min(
            self.steady
                .saturating_sub(1)
                .saturating_sub(self.machine.time),
        )
    }

    /// How many rounds of `round` cycles from now, the proved one first, keep every
    /// comparison's outcome.
    fn rounds_on_time(&self, round: u64) -> u64 {
        let machine = self.machine;
        let bus = u128::from(machine.config.bus_hz);
        let divisor = 4 * u128::from(machine.config.core_hz);
        let cost = u128::from(machine.config.cycles_per_instruction);
        let fraction = machine.fraction;
        let mut rounds = u64::MAX;
        for comparison in &self.comparisons {
            let reading = self.readings[comparison.value.reading];
            let value = reading.value.wrapping_add(comparison.value.offset);
            // Ticks the value can count up before the outcome changes: it reaches `other`,
            // or wraps at the top of its range.
            let (value, other, top) = if comparison.signed {
                let value = i64::from(value as i32);
                (
                    value,
                    i64::from(comparison.other as i32),
                    i64::from(i32::MAX),
                )
            } else {
                let value = i64::from(value);
                (value, i64::from(comparison.other), i64::from(u32::MAX))
            };
            let ticks = match value.cmp(&other) {
                std::cmp::Ordering::Less => other - value,
                std::cmp::Ordering::Equal => 1,
                std::cmp::Ordering::Greater => top - value + 1,
            } as u128;
            // The read in round j sees the ticks of `fraction + (j * round + at) * bus`,
            // and keeps the outcome while they stay below the proved round's plus `ticks`.
            let at = u128::from(reading.executed) * cost;
            let seen = (fraction + at * bus) / divisor;
            let limit = (seen + ticks) * divisor - fraction - at * bus;
            let keep = limit.div_ceil(u128::from(round) * bus);
            rounds = rounds.min(keep.min(u128::from(u64::MAX)) as u64);
        }
        rounds
    }
}

/// The aligned words that `width` bytes at `physical` touch, each with how far left its bits
/// move to line up with the big-endian value of those bytes.
fn words(physical: u32, width: u32) -> impl Iterator<Item = (u32, i32)> {
    let end = physical + width;
    (physical & !3..end)
        .step_by(4)
        .map(move |word| (word, 8 * (end as i32 - (word as i32 + 4))))
}

/// `value` moved left by `shift`, or right when it is negative.
fn align(value: u64, shift: i32) -> u64 {
    if shift >= 0 {
        value << shift
    } else {
        value >> -shift
    }
}

/// The registers in which `before` and `after` differ.
fn changed_registers(before: &[u32; 32], after: &[u32; 32]) -> u32 {
    if before == after {
        return 0;
    }
    before
        .iter()
        .zip(after)
        .enumerate()
        .fold(0, |mask, (reg, (before, after))| {
            mask | u32::from(before != after) << reg
        })
}

impl State for Proof<'_> {
    fn cpu(&mut self) -> &mut Cpu {
        &mut self.cpu
    }

    fn load(&mut self, access: Access) -> Result<u64> {
        if let Some((value, until)) = self.machine.steady_device_load(access) {
            self.steady = self.steady.min(until);
            return Ok(value);
        }
        let physical = self.ram(access, false)?;
        let bytes = self
            .machine
            .ram_backing(physical, usize::from(access.width))
            .ok_or(UNPROVEN)?;
        let value = bytes
            .iter()
            .fold(0, |value, &byte| (value << 8) | u64::from(byte));
        let width = u32::from(access.width);
        let all = u64::MAX >> (64 - 8 * width);
        Ok(words(physical, width).fold(value, |value, (word, shift)| {
            self.written.get(&word).map_or(value, |&(bytes, mask)| {
                let mask = align(mask.into(), shift) & all;
                (value & !mask) | (align(bytes.into(), shift) & mask)
            })
        }))
    }

    fn store(&mut self, store: Store) -> Result<()> {
        let physical = self.ram(store.access, true)?;
        let width = u32::from(store.access.width);
        let all = u64::MAX >> (64 - 8 * width);
        for (word, shift) in words(physical, width) {
            let mask = align(all, -shift) as u32;
            let entry = self.written.entry(word).or_default();
            entry.0 = (entry.0 & !mask) | (align(store.value, -shift) as u32 & mask);
            entry.1 |= mask;
        }
        self.stores.push(store.access);
        Ok(())
    }

    fn check(&mut self, access: Access, write: bool) -> Result<()> {
        self.ram(access, write).map(|_| ())
    }

    fn read_spr(&mut self, register: u16) -> Result<u32> {
        if self.timed && matches!(register, TIME_BASE_LOWER | TIME_BASE_UPPER) {
            let config = &self.machine.config;
            let cycles =
                self.ahead + u64::from(self.executed) * u64::from(config.cycles_per_instruction);
            let ticks = (self.machine.fraction + u128::from(cycles) * u128::from(config.bus_hz))
                / (4 * u128::from(config.core_hz));
            let time = self.machine.tb.wrapping_add(ticks as u64);
            return Ok(if register == TIME_BASE_LOWER {
                time as u32
            } else {
                (time >> 32) as u32
            });
        }
        if register == TIME_BASE_LOWER {
            if self.machine.config.bus_hz == 0 {
                return Err(UNPROVEN);
            }
            // As at the start of this instruction in ordinary execution.
            return Ok(self.machine.region_time_base(self.executed) as u32);
        }
        self.machine
            .plain_register(register, self.cpu.msr)
            .ok_or(UNPROVEN)?;
        Ok(match register {
            1 => self.cpu.xer,
            8 => self.cpu.lr,
            9 => self.cpu.ctr,
            _ => self.cpu.spr[usize::from(register)],
        })
    }

    fn write_spr(&mut self, register: u16, value: u32) -> Result<()> {
        let mask = self
            .machine
            .plain_register(register, self.cpu.msr)
            .ok_or(UNPROVEN)?;
        let value = value & mask;
        match register {
            1 => self.cpu.xer = value,
            8 => self.cpu.lr = value,
            9 => self.cpu.ctr = value,
            _ => self.cpu.spr[usize::from(register)] = value,
        }
        Ok(())
    }

    fn check_cache_store_translation(&self, _: u32) -> Result<()> {
        Err(UNPROVEN)
    }
    fn check_cache_zero(&self, _: u32) -> Result<()> {
        Err(UNPROVEN)
    }
    fn reserve(&mut self, _: u32) -> Result<()> {
        Err(UNPROVEN)
    }
    fn conditional_store(&mut self, _: Store) -> Result<bool> {
        Err(UNPROVEN)
    }
    fn invalidate(&mut self, _: u32) -> Result<()> {
        Err(UNPROVEN)
    }
}

impl Machine {
    pub(crate) fn idle_cached_op(&self, address: u32) -> Option<Op> {
        let physical = self.instruction_address(address).ok()?;
        let line = physical & !31;
        let cached = &self.line_cache[((line >> 5) as usize) & crate::LINE_CACHE_MASK];
        if let Some(cached) = cached.as_ref().filter(|cached| cached.line == line) {
            return Some(cached.ops[((physical & 31) / 4) as usize].clone());
        }
        let bytes = self.instructions.get(&line)?;
        let offset = (physical & 28) as usize;
        let word = u32::from_be_bytes(bytes[offset..offset + 4].try_into().ok()?);
        Some(ppc::lower(word))
    }

    /// After an `rfi` at `pc` retired to `target` in translated code: count returns to the
    /// same place that come soon after each other, and try a proof when they keep coming.
    #[inline]
    pub(crate) fn note_period_rfi(&mut self, deadline: u64, pc: u32, target: u32) {
        let longest = u64::from(MAX_INSTRUCTIONS) * u64::from(self.config.cycles_per_instruction);
        let state = &mut self.period_idle;
        if !state.returns.seen((pc, target), self.time, longest) {
            state.timed = false;
        }
        if state.returns.streak >= STREAK && self.time >= state.returns.retry_at {
            self.prove_period(deadline, Sign::Return, true);
            self.period_idle.returns.time = self.time;
        }
    }

    /// Translated code read the device register at `address` at `time`, without any effect:
    /// count reads of the same `value` there that come soon after each other. When they keep
    /// coming, the next return from a call, where the CPU state is complete, tries a proof
    /// (`skip_device_poll`).
    #[inline]
    pub(crate) fn note_device_poll(&mut self, address: u32, value: u32, time: u64) {
        let longest = u64::from(MAX_INSTRUCTIONS) * u64::from(self.config.cycles_per_instruction);
        let state = &mut self.period_idle;
        if state.polls.place.0 != address {
            state.known = false;
        }
        state.polls.seen((address, value), time, longest);
        let streak = if state.known { KNOWN_STREAK } else { STREAK };
        // Something else may refresh the limits before a call returns, so ask again now and
        // then while the poll goes on.
        if state.polls.streak >= streak
            && time >= state.polls.retry_at
            && (!state.due || state.polls.streak.is_multiple_of(STREAK))
        {
            state.due = true;
            self.limits_dirty = true;
        }
    }

    /// Whether `note_device_poll` asked for a proof.
    #[inline]
    pub(crate) fn device_poll_due(&self) -> bool {
        self.period_idle.due
    }

    /// At a return from a call with the whole CPU state stored: try to skip the device poll
    /// the program is in.
    pub(crate) fn skip_device_poll(&mut self, deadline: u64) {
        self.period_idle.due = false;
        let steady = self
            .hardware
            .as_ref()
            .is_some_and(|hw| hw.steady_until().is_some());
        if !steady {
            self.period_idle.stats.poll_refusals += 1;
            self.period_idle.polls.retry_at = self.time.saturating_add(FIRST_BACKOFF);
            return;
        }
        let before = self.time;
        self.prove_period(deadline, Sign::Poll, false);
        if self.time != before {
            self.period_idle.known = true;
            self.period_idle.stats.poll_skips += 1;
            // The poll goes on after the skip only if the register still reads the same.
            self.period_idle.polls.time = self.time;
            self.period_idle.polls.streak = 0;
        }
    }

    /// The exact proof: how far the wait may be skipped, or `None` when it is not proved.
    fn exact_skip(&self, room: u64) -> Option<Skip> {
        let mut proof = Proof::new(self, 0, false);
        let count = proof.round(&self.cpu).ok()?;
        let round = u64::from(count) * u64::from(self.config.cycles_per_instruction);
        Some(Skip {
            count,
            rounds: (proof.room(room) / round).min(proof.rounds_on_time(round)),
            stores: proof.stores,
            gpr: self.cpu.gpr,
            settle: 0,
        })
    }

    /// The proof for a timed poll in play mode, and the rounds run after the first.
    fn timed_skip(&self, room: u64) -> Option<(Skip, u64)> {
        let mut first = Proof::new(self, 0, true);
        let path = first.timed_round().ok()?;
        let room = first.room(room);
        let count = first.executed;
        let round = u64::from(count) * u64::from(self.config.cycles_per_instruction);
        let mut skip = Skip {
            count,
            rounds: (room / round).min(1),
            stores: first.stores,
            gpr: first.cpu.gpr,
            settle: 0,
        };
        // The wait goes on unchanged through `skip.rounds` rounds and not through `fails`.
        let mut fails = room / round + 1;
        let mut probes = 0;
        let mut rounds = room / round;
        while rounds > skip.rounds && probes < u64::from(MAX_PROBES) {
            probes += 1;
            let mut last = Proof::new(self, (rounds - 1) * round, true);
            if last.repeats(&path, &skip.stores) {
                skip.rounds = rounds;
                skip.gpr = last.cpu.gpr;
            } else {
                fails = rounds;
            }
            rounds = skip.rounds + (fails - skip.rounds) / 2;
        }
        if fails <= room / round {
            skip.settle = fails - skip.rounds + 1;
        }
        Some((skip, probes))
    }

    /// Try to skip the wait that starts at the PC; `sign` is what gave it away, and `timed`
    /// allows the timed-poll proof.
    #[cold]
    #[inline(never)]
    fn prove_period(&mut self, deadline: u64, sign: Sign, timed: bool) {
        if self.coverage.is_some()
            || self.stop_pc.is_some()
            || self.handler_entry.is_some()
            || self.stop.is_some()
            || self.resets
            || self.yielded
            || self.render_backpressure
            || self.hardware_schedule_dirty
            || self.report_samples()
        {
            return;
        }
        self.sync_clock();
        // The round may enable interrupts, so none may be pending whatever MSR[EE] is now.
        if self.external
            || self.decrementer_pending
            || self
                .hardware
                .as_ref()
                .is_some_and(crate::hw::Chipset::interrupt)
        {
            return;
        }
        let until = self
            .next_idle_event()
            .min(self.decrementer_due())
            .min(deadline);
        let room = until.saturating_sub(1).saturating_sub(self.time);
        if room < self.period_idle.watch(sign).gap.saturating_mul(ROOM_GAPS) {
            if sign == Sign::Poll {
                self.period_idle.polls.retry_at = until;
            }
            return;
        }
        self.period_idle.stats.proofs += 1;
        let exact = if timed && self.period_idle.timed {
            None
        } else {
            self.exact_skip(room)
        };
        if sign == Sign::Return {
            self.period_idle.timed = false;
        }
        let skip = match exact {
            Some(skip) => Some(skip),
            None if timed => self.timed_skip(room).map(|(skip, probes)| {
                self.period_idle.timed = true;
                self.period_idle.stats.probes += probes;
                skip
            }),
            None => None,
        };
        let Some(Skip {
            count,
            rounds,
            mut stores,
            gpr,
            settle,
        }) = skip
        else {
            self.period_idle.back_off(sign, self.time);
            return;
        };
        let round = u64::from(count) * u64::from(self.config.cycles_per_instruction);
        self.period_idle.watch(sign).backoff = 0;
        if rounds == 0 {
            // Proved, but not a whole round fits: look again later rather than at the next
            // return.
            self.period_idle.watch(sign).retry_at = self.time.saturating_add(FIRST_BACKOFF);
            return;
        }
        // What the round's stores leave besides their bytes, as ordinary execution leaves it.
        // Every store is checked before any is replayed or the clock moves; one that no longer
        // goes to plain RAM refuses the skip with the machine unchanged.
        stores.sort_unstable_by_key(|access| (access.address, access.width));
        stores.dedup();
        let mut replay = Vec::with_capacity(stores.len());
        for access in stores {
            let value = self
                .period_ram(access, true)
                .and_then(|physical| self.ram_backing(physical, usize::from(access.width)))
                .map(|bytes| {
                    bytes
                        .iter()
                        .fold(0, |value, &byte| (value << 8) | u64::from(byte))
                });
            let Some(value) = value else {
                debug_assert!(false, "a proved store goes to RAM");
                self.period_idle.back_off(sign, self.time);
                return;
            };
            replay.push(Store { access, value });
        }
        // A checked store writes the bytes RAM already holds, which the next round of ordinary
        // execution writes again before anything outside the CPU runs; stop before the skip if
        // one fails all the same.
        for store in replay {
            if State::store(self, store).is_err() {
                debug_assert!(false, "a checked store goes to RAM");
                self.period_idle.back_off(sign, self.time);
                return;
            }
        }
        let cycles = rounds * round;
        self.cpu.gpr = gpr;
        self.time += cycles;
        if sign == Sign::Poll {
            // Less than a round is left before `until`.
            self.period_idle.polls.retry_at = until;
        } else if settle != 0 {
            self.period_idle.returns.retry_at = self.time.saturating_add(settle * round);
        }
        self.translated += rounds * u64::from(count);
        let stats = &mut self.period_idle.stats;
        stats.skips += 1;
        stats.timed_skips += u64::from(timed && self.period_idle.timed);
        stats.rounds += rounds;
        stats.instructions += rounds * u64::from(count);
        self.advance_clock(cycles);
        self.refresh_execution_limits(deadline);
    }

    /// Rounds of periodic waits retired without running them.
    pub fn period_idle_stats(&self) -> PeriodIdleStats {
        self.period_idle.stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, Event, NullBus, Profile, Stop};

    const START: u32 = 0x4000;
    const DONE: u32 = 0x402c;
    const NOP: u32 = 0x6000_0000;
    /// The word the round writes away and back.
    const WORD: u32 = 0x7000;
    const DEVICE: u32 = 0x0c00_3000;

    /// A delay that waits for the time base to pass r30, each round writing a word away and
    /// back and returning from interrupt to its start. `patch` replaces words of the program
    /// and `setup` adjusts the machine before it runs.
    fn machine(patch: &[(u32, u32)], setup: &dyn Fn(&mut Machine)) -> Machine {
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        for &(pc, word) in [
            (START, 0x7c6c_42e6u32), // mftb r3
            (0x4004, 0x7c1e_1851),   // sub. r0,r3,r30
            (0x4008, 0x4080_0024),   // bge DONE
            (0x400c, 0x90a6_0000),   // stw r5,0(r6)
            (0x4010, 0x9086_0000),   // stw r4,0(r6)
            (0x4014, NOP),
            (0x4018, 0x7d1a_03a6), // mtsrr0 r8
            (0x401c, 0x7d3b_03a6), // mtsrr1 r9
            (0x4020, 0x3860_0000), // li r3,0
            (0x4024, 0x3800_0000), // li r0,0
            (0x4028, 0x4c00_0064), // rfi
            (DONE, 0x7d4c_42e6),   // mftb r10
            (0x4030, 0x4800_0000), // b .
            (WORD, 0x1122_3344),
        ]
        .iter()
        .chain(patch)
        {
            machine.write_physical(pc, &word.to_be_bytes()).unwrap();
        }
        let cpu = &mut machine.cpu;
        cpu.pc = START;
        cpu.msr = ppc::MSR_RI;
        cpu.cr = 0x8000_0000;
        cpu.gpr[4] = 0x1122_3344;
        cpu.gpr[5] = 7;
        cpu.gpr[6] = WORD;
        cpu.gpr[8] = START;
        cpu.gpr[9] = ppc::MSR_RI;
        cpu.gpr[11] = WORD;
        cpu.gpr[30] = 3_000;
        cpu.spr[22] = 0x7fff_ffff;
        cpu.spr[26] = START;
        cpu.spr[27] = ppc::MSR_RI;
        setup(&mut machine);
        machine
    }

    struct Pair {
        plain: Machine,
        skipping: Machine,
        /// The first cycle the skip had to stop before: the next event, the decrementer or
        /// the deadline.
        until: u64,
        /// Time and time base right after the proof.
        skipped_to: (u64, u64),
    }

    /// Run both machines to the start of a round after a few rounds, apply `before` to each,
    /// let `skipping` try a proof there, and run both to `end`.
    fn run_pair(
        patch: &[(u32, u32)],
        setup: &dyn Fn(&mut Machine),
        before: &dyn Fn(&mut Machine),
        end: u64,
    ) -> Pair {
        let mut plain = machine(patch, setup);
        let mut skipping = machine(patch, setup);
        let mut until = [0; 2];
        for (machine, until) in [&mut plain, &mut skipping].into_iter().zip(&mut until) {
            assert_eq!(machine.run(95), Stop::Budget);
            while machine.cpu.pc != START {
                assert_eq!(machine.run(1), Stop::Budget);
            }
            before(machine);
            *until = machine.next_idle_event().min(machine.decrementer_due());
        }
        assert_eq!(plain.time, skipping.time);
        assert_eq!(until[0], until[1]);
        let deadline = skipping.time + 1_000_000;
        skipping.prove_period(deadline, Sign::Return, false);
        let skipped_to = (skipping.time, skipping.tb);
        for machine in [&mut plain, &mut skipping] {
            let left = end - machine.time;
            assert_eq!(machine.run(left), Stop::Budget);
        }
        Pair {
            plain,
            skipping,
            until: until[1].min(deadline),
            skipped_to,
        }
    }

    impl Pair {
        /// Both machines end in the same state.
        fn assert_same(&self) {
            let (plain, skipping) = (&self.plain, &self.skipping);
            assert_eq!(plain.cpu, skipping.cpu);
            assert_eq!((plain.time, plain.tb), (skipping.time, skipping.tb));
            assert_eq!(plain.fraction, skipping.fraction);
            assert_eq!(plain.reservation, skipping.reservation);
            assert_eq!(plain.decrementer_pending, skipping.decrementer_pending);
            assert_eq!(plain.external, skipping.external);
            assert_eq!(plain.mem1[0x7000..0x7004], skipping.mem1[0x7000..0x7004]);
        }

        /// The skip made one proof and retired whole rounds; the cycles of one round.
        fn assert_skipped(&self) -> u64 {
            let stats = self.skipping.period_idle_stats();
            assert_eq!((stats.proofs, stats.failures, stats.skips), (1, 0, 1));
            assert!(stats.rounds > 100, "{stats:?}");
            let cost = u64::from(self.skipping.config.cycles_per_instruction);
            stats.instructions / stats.rounds * cost
        }

        /// The proof was tried and refused, and nothing was skipped.
        fn assert_refused(&self) {
            let stats = self.skipping.period_idle_stats();
            assert_eq!((stats.proofs, stats.failures, stats.skips), (1, 1, 0));
            self.assert_same();
        }

        /// The skip ended at the last round boundary before `until`.
        fn assert_stopped_before_until(&self, round: u64) {
            let (time, _) = self.skipped_to;
            assert!(time < self.until, "{time} {}", self.until);
            assert!(time + round >= self.until, "{time} {round} {}", self.until);
        }
    }

    fn nothing(_: &mut Machine) {}

    #[test]
    fn skips_a_clocked_context_switch_wait_exactly() {
        let pair = run_pair(&[], &nothing, &nothing, 60_000);
        pair.assert_skipped();
        assert!(pair.skipping.period_idle_stats().rounds > 3_000);
        assert_eq!(pair.plain.cpu.pc, 0x4030);
        assert_ne!(pair.plain.cpu.gpr[10], 0);
        pair.assert_same();
    }

    #[test]
    fn refuses_a_round_that_changes_memory() {
        // Without the store back, the word holds its first value again at the proof, so
        // the round changes it.
        let pair = run_pair(
            &[(0x4010, NOP)],
            &nothing,
            &|machine| {
                let word = 0x1122_3344u32.to_be_bytes();
                machine.write_physical(WORD, &word).unwrap();
            },
            60_000,
        );
        pair.assert_refused();
    }

    #[test]
    fn skips_an_unsigned_wait_up_to_the_time_base_wrap_exactly() {
        // Wait while the lower time base stays at or above r30 unsigned, which it leaves
        // only by wrapping.
        let patch = [
            (0x4004, 0x7c03_f040), // cmplw r3,r30
            (0x4008, 0x4180_0024), // blt DONE
        ];
        let pair = run_pair(
            &patch,
            &|machine| {
                machine.tb = 0xffff_f000;
                machine.cpu.gpr[30] = 0x100;
            },
            &nothing,
            80_000,
        );
        pair.assert_skipped();
        // The skip stopped at most at the wrap: the last round it retired read the time base
        // less than a tick earlier, before the wrap, and the next round reads it after.
        let (_, tb) = pair.skipped_to;
        assert!((0xffff_ff00..=0x1_0000_0000).contains(&tb), "{tb:#x}");
        let plain = &pair.plain;
        assert_eq!(plain.cpu.pc, 0x4030);
        assert_eq!(plain.tb >> 32, 1);
        assert!(plain.cpu.gpr[3] < 0x100);
        assert!(plain.cpu.gpr[10] < 0x100 && plain.cpu.gpr[10] >= plain.cpu.gpr[3]);
        assert_eq!(plain.cpu.gpr[10], pair.skipping.cpu.gpr[10]);
        pair.assert_same();
    }

    #[test]
    fn stops_a_skip_before_a_scheduled_event_exactly() {
        let pair = run_pair(
            &[],
            &|machine| machine.schedule(20_000, Event::External(true)),
            &nothing,
            60_000,
        );
        let round = pair.assert_skipped();
        assert_eq!(pair.until, 20_000);
        pair.assert_stopped_before_until(round);
        assert!(pair.plain.external);
        assert_eq!(pair.plain.cpu.pc, 0x4030);
        pair.assert_same();
    }

    #[test]
    fn stops_a_skip_before_the_decrementer_exactly() {
        let pair = run_pair(
            &[],
            &|machine| machine.cpu.spr[22] = 1_500,
            &nothing,
            60_000,
        );
        let round = pair.assert_skipped();
        // Well before the time comparison changes, at about 36,000 cycles.
        assert!(pair.until < 20_000, "{}", pair.until);
        pair.assert_stopped_before_until(round);
        assert!(pair.plain.decrementer_pending);
        assert_eq!(pair.plain.cpu.pc, 0x4030);
        pair.assert_same();
    }

    #[test]
    fn refuses_a_load_from_a_device() {
        let patch = [(0x4014, 0x80eb_0000)]; // lwz r7,0(r11)
        // The same load from RAM is proved.
        run_pair(&patch, &nothing, &nothing, 60_000).assert_skipped();
        let pair = run_pair(
            &patch,
            &|machine| machine.cpu.gpr[11] = DEVICE,
            &nothing,
            60_000,
        );
        pair.assert_refused();
    }

    #[test]
    fn refuses_a_store_into_the_reserved_granule() {
        let pair = run_pair(
            &[],
            &nothing,
            &|machine| machine.reservation = Some(WORD),
            60_000,
        );
        pair.assert_refused();
        assert_eq!(pair.plain.reservation, None);
    }

    #[test]
    fn refuses_a_read_of_the_upper_time_base() {
        let pair = run_pair(&[(0x4014, 0x7ced_42e6)], &nothing, &nothing, 60_000); // mftbu r7
        pair.assert_refused();
    }

    /// A poll with a time limit that returns from interrupt each round: it reads the 64-bit
    /// time base, divides the ticks since r30 by r12 bit by bit, and leaves when the quotient
    /// reaches r16, the word at r18 is not positive or the byte at r20 is set. The remainder
    /// stays in r15, which each round clears first.
    const POLL: [u32; 34] = [
        0x7c6d_42e6, // mftbu r3
        0x7cec_42e6, // mftb r7
        0x7c4d_42e6, // mftbu r2
        0x7c03_1000, // cmpw r3,r2
        0x4082_fff0, // bne 0x4000
        0x7cfe_3850, // subf r7,r30,r7
        0x39e0_0000, // li r15,0
        0x3800_0000, // li r0,0
        0x7da9_03a6, // mtctr r13
        0x55ef_083c, // slwi r15,r15,1
        0x50ef_0ffe, // rlwimi r15,r7,1,31,31
        0x54e7_083c, // slwi r7,r7,1
        0x5400_083c, // slwi r0,r0,1
        0x7c0f_6040, // cmplw r15,r12
        0x4180_000c, // blt 0x4044
        0x7dec_7850, // subf r15,r12,r15
        0x3000_0001, // addic r0,r0,1
        0x4200_ffe0, // bdnz 0x4024
        0x7c00_8040, // cmplw r0,r16
        0x4080_0034, // bge 0x4080
        0x8232_0000, // lwz r17,0(r18)
        0x2c11_0000, // cmpwi r17,0
        0x4081_0028, // ble 0x4080
        0x8a74_0000, // lbz r19,0(r20)
        0x2c13_0000, // cmpwi r19,0
        0x4082_001c, // bne 0x4080
        0x90a6_0000, // stw r5,0(r6)
        0x9086_0000, // stw r4,0(r6)
        NOP,
        0x7d1a_03a6, // mtsrr0 r8
        0x7d3b_03a6, // mtsrr1 r9
        0x4c00_0064, // rfi
        0x7d4c_42e6, // mftb r10
        0x4800_0000, // b .
    ];
    const COUNTER: u32 = 0x7100;
    const FLAG: u32 = 0x7104;
    /// The guest time between two events of the polls below.
    const EVENTS: u64 = 50_000;
    const POLL_END: u64 = 800_000;

    fn poll(patch: &[(u32, u32)], setup: &dyn Fn(&mut Machine)) -> Machine {
        let mut words: Vec<_> = (START..).step_by(4).zip(POLL).collect();
        words.extend([(COUNTER, 1), (FLAG, 0)]);
        words.extend(patch);
        machine(&words, &|machine| {
            let cpu = &mut machine.cpu;
            cpu.gpr[30] = 0;
            cpu.gpr[12] = 3_000; // ticks in a unit
            cpu.gpr[13] = 32;
            cpu.gpr[16] = 1_000;
            cpu.gpr[18] = COUNTER;
            cpu.gpr[20] = FLAG;
            setup(machine);
        })
    }

    /// Run the poll plain and with timed proofs at its start, stopping both at every
    /// multiple of `EVENTS`, where `event` may change the machine.
    fn poll_pair(
        patch: &[(u32, u32)],
        setup: &dyn Fn(&mut Machine),
        event: &dyn Fn(&mut Machine, u64),
    ) -> (Machine, Machine) {
        let mut plain = poll(patch, setup);
        let mut skipping = poll(patch, setup);
        for index in 1..=POLL_END / EVENTS {
            let until = index * EVENTS;
            assert_eq!(plain.run(until - plain.time), Stop::Budget);
            while skipping.time < until {
                let state = &skipping.period_idle;
                if skipping.cpu.pc == START && skipping.time >= state.returns.retry_at {
                    skipping.prove_period(until, Sign::Return, true);
                }
                assert_eq!(skipping.run(1), Stop::Budget);
            }
            assert_eq!(plain.time, skipping.time);
            event(&mut plain, index);
            event(&mut skipping, index);
        }
        (plain, skipping)
    }

    fn assert_poll_same(plain: &Machine, skipping: &Machine) {
        assert_eq!(plain.cpu, skipping.cpu);
        assert_eq!((plain.time, plain.tb), (skipping.time, skipping.tb));
        assert_eq!(plain.fraction, skipping.fraction);
        assert_eq!(plain.mem1[0x7000..0x7200], skipping.mem1[0x7000..0x7200]);
    }

    #[test]
    fn the_copy_reads_back_what_it_wrote() {
        let mut machine = machine(&[], &nothing);
        let bytes: Vec<u8> = (0..32).collect();
        machine.write_physical(WORD, &bytes).unwrap();
        let mut expected = bytes.clone();
        let mut proof = Proof::new(&machine, 0, true);
        assert!(proof.unchanged());
        let access = |at: usize, width: usize| Access {
            address: WORD + at as u32,
            width: width as u8,
        };
        for (step, (at, width)) in [(4, 4), (9, 1), (14, 4), (17, 2), (21, 8), (0, 8), (3, 2)]
            .into_iter()
            .enumerate()
        {
            let value = 0x8192_a3b4_c5d6_e7f8u64.rotate_left(8 * step as u32);
            let value = value >> (64 - 8 * width);
            let store = Store {
                access: access(at, width),
                value,
            };
            State::store(&mut proof, store).unwrap();
            expected[at..at + width].copy_from_slice(&value.to_be_bytes()[8 - width..]);
            for width in [1, 2, 4, 8] {
                for at in 0..=32 - width {
                    let value = expected[at..at + width]
                        .iter()
                        .fold(0, |value, &byte| (value << 8) | u64::from(byte));
                    assert_eq!(State::load(&mut proof, access(at, width)).unwrap(), value);
                }
            }
        }
        assert!(!proof.unchanged());
        for (at, &byte) in bytes.iter().enumerate() {
            let store = Store {
                access: access(at, 1),
                value: byte.into(),
            };
            State::store(&mut proof, store).unwrap();
        }
        assert!(proof.unchanged());
    }

    const POLL_DONE: u32 = 0x4084;

    #[test]
    fn a_timed_poll_leaves_when_it_would_have() {
        type EventFn = &'static dyn Fn(&mut Machine, u64);
        let exits: [(&str, u32, EventFn); 4] = [
            ("no exit", 1_000, &|_, _| {}),
            ("time limit", 15, &|_, _| {}),
            ("counter", 1_000, &|machine, index| {
                if index == 11 {
                    machine.write_physical(COUNTER, &[0; 4]).unwrap();
                }
            }),
            ("flag", 1_000, &|machine, index| {
                if index == 11 {
                    machine.write_physical(FLAG, &[1]).unwrap();
                }
            }),
        ];
        for (name, limit, event) in exits {
            let (plain, skipping) = poll_pair(&[], &|machine| machine.cpu.gpr[16] = limit, event);
            assert_eq!(plain.cpu.pc == POLL_DONE, name != "no exit", "{name}");
            assert_poll_same(&plain, &skipping);
            let stats = skipping.period_idle_stats();
            assert!(stats.timed_skips > 5, "{name}: {stats:?}");
            assert!(stats.rounds > 1_000, "{name}: {stats:?}");
        }
    }

    #[test]
    fn a_timed_poll_that_changes_something_is_not_skipped() {
        let refused = |patch: &[(u32, u32)]| {
            let (plain, skipping) = poll_pair(patch, &nothing, &|_, _| {});
            let stats = skipping.period_idle_stats();
            assert!(stats.proofs > 0);
            assert_eq!(
                (stats.failures, stats.skips),
                (stats.proofs, 0),
                "{stats:?}"
            );
            assert_poll_same(&plain, &skipping);
        };
        let nop = 0x4070;
        refused(&[(nop, 0x3ad6_0001)]); // addi r22,r22,1: carried from round to round
        refused(&[(nop, 0x91f2_0008)]); // stw r15,8(r18): the remainder, kept in memory
    }

    /// A poll that leaves when a bit of the time base is set. A skip never ends in a round
    /// that would leave, so it can only miss a bit that was set and clear again within it.
    #[test]
    fn a_poll_on_a_time_base_bit_misses_only_short_pulses() {
        let leave_on = |bit: u32| {
            [
                (0x4014, 0x70e7_0000 | bit), // andi. r7,r7,bit
                (0x4018, 0x4082_0068),       // bne 0x4080
                (0x401c, 0x4800_004c),       // b 0x4068
            ]
        };
        // An event comes every 50,000 cycles, or about 4,167 ticks; the bit is set for 8,192.
        let (plain, skipping) = poll_pair(&leave_on(0x2000), &nothing, &|_, _| {});
        assert_eq!(plain.cpu.pc, POLL_DONE);
        assert!(skipping.period_idle_stats().timed_skips > 0);
        assert_poll_same(&plain, &skipping);
        // Set for 1,024 ticks: the skip may pass it, and a later interval catches it.
        let (plain, skipping) = poll_pair(&leave_on(0x400), &nothing, &|_, _| {});
        assert_eq!((plain.cpu.pc, skipping.cpu.pc), (POLL_DONE, POLL_DONE));
        let late = skipping.cpu.gpr[10] - plain.cpu.gpr[10];
        assert!(late <= 3 * 4_167, "{late}");
    }

    /// A wait that calls a function to read a device register until the DSP takes the CPU's
    /// mail: `bl` reads the halfword at r6, and the caller tests its top bit.
    const MAIL: [u32; 11] = [
        0x4800_0021, // bl 0x4020
        0x2c03_0000, // cmpwi r3,0
        NOP,
        0x4082_fff4, // bne 0x4000
        0x7d4c_42e6, // mftb r10
        0x4800_0000, // b .
        NOP,
        NOP,
        0xa006_0000, // lhz r0,0(r6)
        0x5403_8ffe, // rlwinm r3,r0,17,31,31
        0x4e80_0020, // blr
    ];
    const MAIL_NOP: u32 = 0x4008;
    const MAIL_DONE: u32 = 0x4014;

    fn mail(patch: &[(u32, u32)], register: u32, taken: u64) -> Machine {
        let mut words: Vec<_> = (START..).step_by(4).zip(MAIL).collect();
        words.extend(patch);
        let mut machine = machine(&words, &|machine| {
            let cpu = &mut machine.cpu;
            cpu.msr = ppc::MSR_RI | ppc::MSR_DR;
            cpu.spr[536] = 0x8000_01ff;
            cpu.spr[537] = 2;
            cpu.spr[538] = 0xc000_1fff;
            cpu.spr[539] = 0x2a;
            cpu.gpr[6] = register;
            cpu.gpr[11] = 0x8000_0000 + WORD;
        });
        machine.attach_gamecube(
            crate::HardwareConfig::default(),
            Vec::new(),
            None,
            crate::hw::SilentHost,
        );
        machine.hardware.as_mut().unwrap().mail_taken_at(taken);
        machine.refresh_hardware_schedule();
        machine.refresh_limits(u64::MAX);
        machine
    }

    /// Run the wait for the mail plain and with a proof at the start of the round nearest
    /// `from`, both to `end`. Returns the machines and the time after the proof.
    fn mail_pair(patch: &[(u32, u32)], register: u32, taken: u64) -> (Machine, Machine, u64) {
        let mut plain = mail(patch, register, taken);
        let mut skipping = mail(patch, register, taken);
        for machine in [&mut plain, &mut skipping] {
            assert_eq!(machine.run(200), Stop::Budget);
            for _ in 0..100 {
                if machine.cpu.pc == START {
                    break;
                }
                assert_eq!(machine.run(1), Stop::Budget);
            }
            let cpu = &machine.cpu;
            assert_eq!(cpu.pc, START, "{:x?} {:x?}", cpu.gpr, &cpu.spr[18..28]);
        }
        assert_eq!(plain.time, skipping.time);
        skipping.refresh_limits(u64::MAX);
        skipping.skip_device_poll(u64::MAX);
        let after = skipping.time;
        for machine in [&mut plain, &mut skipping] {
            assert_eq!(machine.run(40_000 - machine.time), Stop::Budget);
        }
        assert_eq!(plain.cpu, skipping.cpu);
        assert_eq!((plain.time, plain.tb), (skipping.time, skipping.tb));
        assert_eq!(plain.fraction, skipping.fraction);
        assert_eq!(plain.mem1[0x7000..0x7200], skipping.mem1[0x7000..0x7200]);
        (plain, skipping, after)
    }

    const MAILBOX: u32 = 0xcc00_5000;

    /// The mail is taken at every cycle of the first two rounds after the proof, of rounds in
    /// the middle and of the last ones: the wait ends at the same cycle as without the skip.
    #[test]
    fn a_mail_poll_leaves_when_it_would_have() {
        let (_, skipping, after) = mail_pair(&[], MAILBOX, 20_000);
        let stats = skipping.period_idle_stats();
        assert_eq!((stats.proofs, stats.failures), (1, 0), "{stats:?}");
        assert_eq!(stats.poll_skips, 1);
        let round =
            stats.instructions / stats.rounds * u64::from(skipping.config.cycles_per_instruction);
        let start = after - stats.rounds * round;
        assert!(after < 20_000 && after + round >= 20_000);
        assert_eq!(skipping.cpu.pc, MAIL_DONE);
        let (mut skips, mut left) = (0, std::collections::BTreeSet::new());
        for taken in (start + 1..=start + 2 * round)
            .chain(start + 15 * round..=start + 20 * round)
            .chain(start + 700 * round..=start + 702 * round)
        {
            let (plain, skipping, after) = mail_pair(&[], MAILBOX, taken);
            assert_eq!(plain.cpu.pc, MAIL_DONE, "{taken}");
            assert!(after < taken, "{after} {taken}");
            skips += skipping.period_idle_stats().poll_skips;
            left.insert(plain.cpu.gpr[10]);
        }
        assert!(skips > 5 * round, "{skips}");
        assert!(left.len() > 5);
    }

    /// The request for a proof survives a refresh of the limits that no call return made, and
    /// a call return answers it.
    #[cfg(feature = "play-layout")]
    #[test]
    fn a_device_poll_asks_again_after_a_lost_request() {
        let mut machine = mail(&[], MAILBOX, 20_000);
        assert_eq!(machine.run(200), Stop::Budget);
        machine.refresh_execution_limits(u64::MAX);
        let read = |machine: &mut Machine, count: u32| {
            for _ in 0..count {
                machine.note_device_poll(MAILBOX, 0x80f3, machine.time);
            }
        };
        read(&mut machine, STREAK);
        assert!(!machine.limits_dirty);
        read(&mut machine, 1);
        assert!(machine.limits_dirty && machine.device_poll_due());
        machine.refresh_execution_limits(u64::MAX);
        assert!(!machine.limits_dirty);
        read(&mut machine, STREAK);
        assert!(machine.limits_dirty);
        while machine.cpu.pc != START && machine.time < 1_000 {
            machine.run(1);
        }
        let (before, guard) = (machine.time, machine.call_guard());
        assert!(machine.call_can_continue(u64::MAX, guard));
        assert!(machine.time > before && machine.time < 20_000);
        assert!(!machine.limits_dirty && !machine.device_poll_due());
        let stats = machine.period_idle_stats();
        assert_eq!((stats.poll_skips, stats.poll_refusals), (1, 0));
    }

    #[test]
    fn a_mail_poll_with_an_effect_is_not_skipped() {
        let refused = |patch: &[(u32, u32)], register| {
            // b 0x4000: wait on whatever the register reads.
            let patch: Vec<_> = patch
                .iter()
                .copied()
                .chain([(0x400c, 0x4bff_fff4)])
                .collect();
            let (_, skipping, _) = mail_pair(&patch, register, 20_000);
            let stats = skipping.period_idle_stats();
            assert_eq!((stats.proofs, stats.failures, stats.skips), (1, 1, 0));
        };
        // The low half of the mail from the DSP: a read takes the mail.
        refused(&[], MAILBOX + 6);
        // A register of another device.
        refused(&[], 0xcc00_2000);
        // A store to a device register in the round, and one that changes memory.
        refused(&[(MAIL_NOP, 0xb0a6_0012)], MAILBOX); // sth r5,18(r6)
        refused(&[(MAIL_NOP, 0x7d4c_42e6)], MAILBOX); // mftb r10
        // The same round with a store that changes nothing is skipped.
        let same = [(MAIL_NOP, 0x908b_0000)]; // stw r4,0(r11)
        let (_, skipping, _) = mail_pair(&same, MAILBOX, 20_000);
        assert_eq!(skipping.period_idle_stats().poll_skips, 1);
    }

    #[test]
    fn a_poll_is_refused_while_its_end_is_not_fixed() {
        use crate::hw::Chipset;
        let states = Chipset::steady_states();
        assert_eq!(states, [Some(u64::MAX), None, None, Some(9_000), None]);
        let allowed: Vec<_> = (0x0c00_0000..0x0c01_0000)
            .flat_map(|address| [1, 2, 4, 8].map(|width| (address, width)))
            .filter(|&(address, width)| Chipset::is_steady(address, width))
            .collect();
        let dsp = 0x0c00_5000;
        let listed = [(0, 2), (0, 4), (2, 2), (4, 2), (10, 2)];
        assert_eq!(allowed, listed.map(|(offset, width)| (dsp + offset, width)));
    }
}
