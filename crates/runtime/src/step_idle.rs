//! Exact skips of a wait whose state moves by a fixed step (spec 05 section 5, "Waits that
//! move by a fixed step").
//!
//! A guest can wait in a loop that keeps a clock: each round adds the time since the last round
//! to a counter in RAM and compares the counter with a limit. No round leaves the machine as it
//! was, so the proofs of `period_idle` refuse it. But a *group* of rounds that lasts a whole
//! number of time base ticks sees the clock at the same point between two ticks as the group
//! before, so whatever is computed from differences of the clock repeats, and every word the
//! group changes moves by the same step each time.
//!
//! The proof runs one group twice on a copy of the CPU with a read-only view of the machine.
//! The first walk gives each word its step, the difference over the group. The second carries
//! every value as an *expression*: the value a word had at the start of the group, or the time
//! base there, plus a constant, together with its step from group to group. Values that move
//! may be copied, added to a constant, subtracted from one another, stored and loaded as whole
//! words, and compared. Anything else done with one fails the proof. When the state at the end
//! of the group is the state at its start moved by one step, the same holds for every later
//! group by induction, for as long as each comparison and carry of a moving value has the
//! outcome it had. That number of groups follows from the values and their steps.
//!
//! The expressions also say which start values the path depends on, so a proof is kept and used
//! again while the code, the mapping, the point between two ticks, the registers and those
//! words are the same; the limits are worked out again from the values at hand.
//!
//! The evaluator that proves is not the code that runs: built code may round differently. A
//! proof is therefore used only after one group has run and left what it predicts.
use crate::{Machine, ppc};
use ppc::{
    Access, Alu, Assign, Cache, Cpu, Error, FloatOp, Op, Result, Special, State, Store,
    TransferKind, Value,
};
use std::cmp::Ordering;
use std::collections::HashMap;

/// The longest round looked at, and the longest group.
const MAX_ROUND: u64 = 4096;
const MAX_GROUP: u64 = 1 << 16;
/// Arrivals with the same registers before a proof is tried.
const STREAK: u32 = 8;
/// Arrivals before a kept proof is looked for where one served before.
const KNOWN_STREAK: u32 = 2;
/// Arrivals in a row that did not repeat before looking pauses, and for how many cycles: under
/// one percent of a field. Code that leads back to JIT code tens of thousands of times in a
/// field then pays one comparison for most of them.
const MISSES: u32 = 8;
const PAUSE: u64 = 1 << 16;
const FIRST_BACKOFF: u64 = 1 << 16;
const MAX_BACKOFF: u64 = 1 << 28;
const KEPT: usize = 16;
const PLACES: usize = 64;
const UNPROVEN: Error = Error::Fault(ppc::ILLEGAL);

/// Why a proof failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Refusal {
    /// An instruction that is not remembered, or one the walk does not follow.
    Instruction,
    /// An access that is not to ordinary RAM.
    Device,
    /// A register other than the plain ones and the time base.
    Register,
    /// The MSR changed.
    Msr,
    /// A moving value was used for more than the walk can follow.
    Moving,
    /// The group did not end where it started, or not with the start state moved by a step.
    State,
    /// The group is too long.
    Length,
    /// The group ran and left something else.
    Prediction,
}
const REFUSALS: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StepIdleStats {
    /// Arrivals with nothing changed since the last ones.
    pub arrivals: u64,
    pub proofs: u64,
    pub refused: [u64; REFUSALS],
    /// Skips by a proof made for an earlier wait or place in it.
    pub skips: u64,
    pub groups: u64,
    pub instructions: u64,
    /// Skips that end before an event, and before a comparison could change.
    pub at_event: u64,
    pub at_limit: u64,
    /// Kept proofs that did not hold: code or mapping, registers, fixed words.
    pub stale: [u64; 3],
    pub checked: u64,
}

impl StepIdleStats {
    /// The `--stats` line.
    pub fn summary(&self) -> String {
        format!(
            "step_idle_arrivals={} step_idle_proofs={} step_idle_refused={:?} step_idle_skips={} \
             step_idle_groups={} step_idle_instructions={} step_idle_at_event={} \
             step_idle_at_limit={} step_idle_stale={:?} step_idle_checked={}",
            self.arrivals,
            self.proofs,
            self.refused,
            self.skips,
            self.groups,
            self.instructions,
            self.at_event,
            self.at_limit,
            self.stale,
            self.checked
        )
    }
}

/// What an expression starts from: nothing, the lower time base at the start of the group, or
/// the start value of an input word.
type Base = u16;
const FIXED: Base = 0;
const CLOCK: Base = 1;
const INPUT: Base = 2;

/// How a value depends on the start of the group and on the group's number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Kind {
    base: Base,
    step: u32,
}

const PLAIN: Kind = Kind {
    base: FIXED,
    step: 0,
};

/// `base + offset + step * group`.
#[derive(Clone, Copy, Debug)]
struct Expression {
    kind: Kind,
    offset: u32,
}

/// A word read before the group wrote it.
#[derive(Clone, Copy, Debug)]
struct Input {
    word: u32,
    value: u32,
    step: u32,
    /// The path depends on the value itself.
    fixed: bool,
}

/// An outcome that must stay as it was.
#[derive(Clone, Copy, Debug)]
enum Check {
    Compare {
        a: Expression,
        b: Expression,
        signed: bool,
        order: Ordering,
    },
    /// Whether `a + b + carry` carries out.
    Carry {
        a: Expression,
        b: Expression,
        carry: u32,
        out: bool,
    },
}

/// A word the group wrote: the bytes, a mask of those written, and what the word is made of.
#[derive(Clone, Copy)]
struct Cell {
    value: u32,
    mask: u32,
    kind: Kind,
}

#[derive(Clone, Copy)]
struct Written {
    word: u32,
    mask: u32,
    end: Expression,
}

#[derive(Clone, Copy)]
struct Line {
    physical: u32,
    version: u32,
}

/// A proved group and what it holds for.
struct Kept {
    pc: u32,
    /// Cycles of a round, the point between two ticks, and how far apart the points are that
    /// rounds come by.
    round: u64,
    fraction: u128,
    apart: u128,
    mapping: u64,
    lines: Vec<Line>,
    /// Registers used, and the CPU as it was at both ends of the group.
    gprs: u32,
    /// By half of a pair: a double leaves the second one alone.
    fprs: [u32; 2],
    /// Condition bits used, and whether the count register is.
    cr: u32,
    ctr: bool,
    sprs: Vec<u16>,
    cpu: Box<Cpu>,
    inputs: Vec<Input>,
    clock: u64,
    upper: bool,
    /// Pairs of start values whose difference the path depends on.
    ties: Vec<(Base, Base, u32)>,
    checks: Vec<Check>,
    accesses: Vec<(Access, u32, bool)>,
    written: Vec<Written>,
    instructions: u32,
    cycles: u64,
    ticks: u32,
    /// A group has run and left what this predicts.
    seen: bool,
    used: u64,
}

/// What the machine must look like at a coming arrival.
struct Prediction {
    time: u64,
    pc: u32,
    cpu: Box<Cpu>,
    words: Vec<(u32, u32, u32)>,
    kept: usize,
    checking: bool,
}

/// The place whose arrivals are counted, and the proofs kept.
#[derive(Default)]
pub(crate) struct StepIdle {
    /// Arrivals before this time are not looked at.
    wake: u64,
    pc: u32,
    time: u64,
    gap: u64,
    streak: u32,
    misses: u32,
    gpr: [u32; 32],
    /// Nothing can be skipped before this time.
    quiet: u64,
    /// The place of the last skip, where fewer arrivals do.
    known: u32,
    refused: Vec<(u32, u64, u64)>,
    kept: Vec<Kept>,
    prediction: Option<Prediction>,
    checking: Option<bool>,
    off: Option<bool>,
    pub(crate) stats: StepIdleStats,
}

impl StepIdle {
    pub(crate) fn reset(&mut self) {
        *self = Self {
            stats: self.stats,
            checking: self.checking,
            off: self.off,
            ..Self::default()
        };
    }

    fn miss(&mut self, time: u64) {
        self.misses += 1;
        // A predicted arrival has to be seen.
        if self.misses >= MISSES && self.prediction.as_ref().is_none_or(|p| p.time < time) {
            self.misses = 0;
            self.wake = time.saturating_add(PAUSE);
        }
    }

    fn refuse(&mut self, pc: u32, time: u64, why: Refusal) {
        self.stats.refused[why as usize] += 1;
        self.refused.resize(PLACES, (0, 0, 0));
        let place = &mut self.refused[pc as usize / 4 % PLACES];
        let wait = if place.0 == pc {
            (place.2 * 2).clamp(FIRST_BACKOFF, MAX_BACKOFF)
        } else {
            FIRST_BACKOFF
        };
        *place = (pc, time.saturating_add(wait), wait);
    }

    fn refused_until(&self, pc: u32) -> u64 {
        match self.refused.get(pc as usize / 4 % PLACES) {
            Some(place) if place.0 == pc => place.1,
            _ => 0,
        }
    }
}

fn step_after(value: i64, step: i64, low: i64, high: i64) -> u64 {
    match step.cmp(&0) {
        Ordering::Equal => u64::MAX,
        Ordering::Greater => ((high - value) / step + 1) as u64,
        Ordering::Less => ((value - low) / -step + 1) as u64,
    }
}

/// How many groups, this one first, `difference` keeps its sign when it moves by `step`.
fn same_sign(difference: i64, step: i64) -> u64 {
    match (difference.cmp(&0), step.cmp(&0)) {
        (_, Ordering::Equal) => u64::MAX,
        (Ordering::Equal, _) => 1,
        (Ordering::Less, Ordering::Greater) => (-difference).div_ceil_(step),
        (Ordering::Greater, Ordering::Less) => difference.div_ceil_(-step),
        _ => u64::MAX,
    }
}

trait DivCeil {
    fn div_ceil_(self, by: i64) -> u64;
}
impl DivCeil for i64 {
    fn div_ceil_(self, by: i64) -> u64 {
        (self as u64).div_ceil(by as u64)
    }
}

impl Check {
    /// How many groups, this one first, have the recorded outcome.
    fn holds(&self, value: impl Fn(Base) -> u32) -> u64 {
        let at = |e: &Expression| value(e.kind.base).wrapping_add(e.offset);
        let step = |e: &Expression| i64::from(e.kind.step as i32);
        match self {
            Self::Compare {
                a,
                b,
                signed,
                order,
            } => {
                let wide = |v: u32| {
                    if *signed {
                        i64::from(v as i32)
                    } else {
                        i64::from(v)
                    }
                };
                let (low, high) = if *signed {
                    (i64::from(i32::MIN), i64::from(i32::MAX))
                } else {
                    (0, i64::from(u32::MAX))
                };
                let (x, y) = (wide(at(a)), wide(at(b)));
                if x.cmp(&y) != *order {
                    return 0;
                }
                step_after(x, step(a), low, high)
                    .min(step_after(y, step(b), low, high))
                    .min(same_sign(x - y, step(a) - step(b)))
            }
            Self::Carry { a, b, carry, out } => {
                let high = i64::from(u32::MAX);
                let (x, y) = (i64::from(at(a)), i64::from(at(b)));
                // Positive when it carries, negative when it does not, never zero.
                let over = 2 * (x + y + i64::from(*carry) - (1 << 32)) + 1;
                if (over > 0) != *out {
                    return 0;
                }
                step_after(x, step(a), 0, high)
                    .min(step_after(y, step(b), 0, high))
                    .min(same_sign(over, 2 * (step(a) + step(b))))
            }
        }
    }
}

/// General-purpose registers `op` reads and writes, or `None` for one the walk refuses.
fn gprs(op: &Op) -> Option<(u32, u32)> {
    let value = |value: Value| match value {
        Value::Reg(reg) => 1u32 << reg,
        Value::Imm(_) | Value::Carry => 0,
    };
    let address =
        |address: ppc::Address| address.base.map_or(0, |reg| 1u32 << reg) | value(address.offset);
    Some(match *op {
        Op::Assign(assign) => (value(assign.a) | value(assign.b), 1 << assign.dst),
        Op::Compare { a, b, .. } => (value(a) | value(b), 0),
        Op::Rotate {
            dst,
            src,
            shift,
            insert,
            ..
        } => (
            (1 << src) | value(shift) | if insert { 1 << dst } else { 0 },
            1 << dst,
        ),
        Op::Memory(transfer) => {
            let data = match transfer.kind {
                TransferKind::Unsigned(_) | TransferKind::SignedHalf | TransferKind::Reverse(_) => {
                    1 << transfer.register
                }
                TransferKind::Multiple => u32::MAX << transfer.register,
                TransferKind::Float(8) => 0,
                TransferKind::Float(4) if !transfer.store => 0,
                _ => return None,
            };
            let update = if transfer.update {
                1 << transfer.address.base?
            } else {
                0
            };
            let at = address(transfer.address);
            if transfer.store {
                (at | data, update)
            } else {
                (at, data | update)
            }
        }
        Op::Cache {
            kind: Cache::Touch, ..
        }
        | Op::CrBit { .. }
        | Op::CrField { .. }
        | Op::InstructionSync
        | Op::Noop { .. }
        | Op::Branch(_) => (0, 0),
        Op::Special {
            reg,
            special: Special::Spr(_) | Special::Msr | Special::Cr | Special::CrMask(_),
            write,
        } => {
            if write {
                (1 << reg, 0)
            } else {
                (0, 1 << reg)
            }
        }
        // Built code may leave the status of an operation unrecorded, so nothing may use it.
        Op::Float(float) => match float.op {
            FloatOp::ReadStatus
            | FloatOp::WriteStatus(_)
            | FloatOp::SetStatusBit(_)
            | FloatOp::MoveStatusField
            | FloatOp::StatusImmediate => return None,
            _ if float.record => return None,
            _ => (0, 0),
        },
        _ => return None,
    })
}

/// Whether `op` neither reads nor writes the second half of a register.
fn first_half_only(op: &ppc::Float) -> bool {
    op.precision == ppc::Precision::Double
        && matches!(
            op.op,
            FloatOp::Add
                | FloatOp::Sub
                | FloatOp::Mul
                | FloatOp::Div
                | FloatOp::Madd
                | FloatOp::Msub
                | FloatOp::Nmadd
                | FloatOp::Nmsub
                | FloatOp::Abs
                | FloatOp::Neg
                | FloatOp::Nabs
                | FloatOp::Move
                | FloatOp::Select
                | FloatOp::Round
                | FloatOp::Convert(_)
                | FloatOp::Compare { lane: 0, .. }
        )
}

/// Condition register bits `op` may read or write.
fn condition_bits(op: &Op) -> u32 {
    let field = |field: u8| 0xf000_0000u32 >> (4 * (field & 7));
    match *op {
        Op::Assign(Assign { record, .. }) | Op::Rotate { record, .. } => {
            if record {
                field(0)
            } else {
                0
            }
        }
        Op::Compare { field: to, .. } => field(to),
        Op::Branch(branch) if branch.options & 16 != 0 => 0,
        Op::Branch(branch) => field(branch.condition / 4),
        Op::Float(ppc::Float {
            op: FloatOp::Compare { .. },
            dst,
            ..
        }) => field(dst / 4),
        Op::Float(_) | Op::Memory(_) | Op::Cache { .. } | Op::InstructionSync | Op::Noop { .. } => {
            0
        }
        Op::Special {
            special: Special::Spr(_) | Special::Msr,
            ..
        } => 0,
        _ => u32::MAX,
    }
}

/// Status bits that describe the last result only: FR, FI and FPRF. The walk refuses every
/// instruction that reads them.
const LAST_RESULT: u32 = 0x0007_f000;

struct Walk<'a> {
    machine: &'a Machine,
    cpu: Cpu,
    executed: u32,
    /// Ticks of the time base in a group.
    ticks: u32,
    /// The step of each word over a group, from the first walk; none during it.
    steps: Option<&'a HashMap<u32, u32>>,
    kinds: [Kind; 32],
    /// Registers read before they were written, or written.
    used: u32,
    fprs: [u32; 2],
    cr: u32,
    ctr: bool,
    sprs: Vec<u16>,
    clock: bool,
    upper: bool,
    cells: HashMap<u32, Cell>,
    inputs: Vec<Input>,
    input_at: HashMap<u32, usize>,
    ties: Vec<(Base, Base, u32)>,
    checks: Vec<Check>,
    lines: Vec<Line>,
    accesses: HashMap<(u32, u8, bool), u32>,
    /// The words an instruction loaded, and what it stores.
    loaded: Vec<Kind>,
    storing: Vec<Kind>,
    refusal: Refusal,
}

impl<'a> Walk<'a> {
    fn new(machine: &'a Machine, ticks: u32, steps: Option<&'a HashMap<u32, u32>>) -> Self {
        Self {
            machine,
            cpu: machine.cpu.clone(),
            executed: 0,
            ticks,
            steps,
            kinds: [PLAIN; 32],
            used: 0,
            fprs: [0; 2],
            cr: 0,
            ctr: false,
            sprs: Vec::new(),
            clock: false,
            upper: false,
            cells: HashMap::with_capacity(128),
            inputs: Vec::with_capacity(64),
            input_at: HashMap::with_capacity(64),
            ties: Vec::new(),
            checks: Vec::new(),
            lines: Vec::with_capacity(64),
            accesses: HashMap::with_capacity(128),
            loaded: Vec::new(),
            storing: Vec::new(),
            refusal: Refusal::Instruction,
        }
    }

    fn no<T>(&mut self, why: Refusal) -> Result<T> {
        self.refusal = why;
        Err(UNPROVEN)
    }

    /// The path depends on the value itself.
    fn fix(&mut self, kind: Kind) -> Result<()> {
        if self.steps.is_none() {
            return Ok(());
        }
        if kind.step != 0 || kind.base == CLOCK {
            return self.no(Refusal::Moving);
        }
        if kind.base >= INPUT {
            self.inputs[usize::from(kind.base - INPUT)].fixed = true;
        }
        Ok(())
    }

    fn base_value(&self, base: Base) -> u32 {
        match base {
            FIXED => 0,
            CLOCK => self.machine.tb as u32,
            input => self.inputs[usize::from(input - INPUT)].value,
        }
    }

    fn expression(&self, value: u32, kind: Kind) -> Expression {
        Expression {
            kind,
            offset: value.wrapping_sub(self.base_value(kind.base)),
        }
    }

    /// The path depends on how far apart two moving start values are.
    fn tie(&mut self, a: Base, b: Base) {
        let apart = self.base_value(a).wrapping_sub(self.base_value(b));
        if a != b && !self.ties.contains(&(a, b, apart)) {
            self.ties.push((a, b, apart));
        }
    }

    fn operand(&self, value: Value) -> (u32, Kind) {
        let kind = match value {
            Value::Reg(reg) => self.kinds[usize::from(reg)],
            _ => PLAIN,
        };
        (value.get(&self.cpu), kind)
    }

    /// What an addition or subtraction leaves in its register.
    fn sum(&mut self, op: Assign) -> Result<Kind> {
        let ((a, mut ka), (b, mut kb)) = (self.operand(op.a), self.operand(op.b));
        if ka == PLAIN && kb == PLAIN {
            return Ok(PLAIN);
        }
        let copy = !op.carry_in && !op.carry_out && !op.overflow;
        match op.op {
            Alu::Or if copy && (op.a == op.b || b == 0 && kb == PLAIN) => {
                return Ok(ka);
            }
            Alu::Add | Alu::Sub if !op.overflow => {}
            _ => {
                self.fix(ka)?;
                self.fix(kb)?;
                return Ok(PLAIN);
            }
        }
        let sub = op.op == Alu::Sub;
        let carry = if op.carry_in {
            u32::from(self.cpu.xer & ppc::XER_CA != 0)
        } else {
            u32::from(sub)
        };
        // One fixed value and one that moves: the fixed one is a constant.
        if ka != PLAIN && kb != PLAIN && !(sub && ka.step == kb.step && ka.step != 0) {
            if sub && ka.base == kb.base && ka.step == kb.step {
                return self.difference(op, (a, ka), (b, kb), carry);
            }
            if ka.step == 0 {
                self.fix(ka)?;
                ka = PLAIN;
            }
            if kb.step == 0 {
                self.fix(kb)?;
                kb = PLAIN;
            }
        }
        match (ka == PLAIN, kb == PLAIN) {
            (true, true) => Ok(PLAIN),
            (false, false) if sub => self.difference(op, (a, ka), (b, kb), carry),
            (false, true) if sub => {
                self.fix(ka)?;
                Ok(PLAIN)
            }
            (false, false) => self.no(Refusal::Moving),
            (plain, _) => {
                let kind = if plain { kb } else { ka };
                if op.carry_out {
                    let a = self.expression(if sub { !a } else { a }, ka);
                    let b = self.expression(b, kb);
                    let out = u64::from(a_value(self, a))
                        + u64::from(a_value(self, b))
                        + u64::from(carry)
                        > u64::from(u32::MAX);
                    self.checks.push(Check::Carry { a, b, carry, out });
                }
                Ok(kind)
            }
        }
    }

    /// `b - a` of two values that move together.
    fn difference(
        &mut self,
        op: Assign,
        (a, ka): (u32, Kind),
        (b, kb): (u32, Kind),
        carry: u32,
    ) -> Result<Kind> {
        if ka.step != kb.step {
            return self.no(Refusal::Moving);
        }
        if op.carry_out {
            if carry != 1 {
                return self.no(Refusal::Moving);
            }
            self.compare((a, ka), (b, kb), false);
        }
        self.tie(ka.base, kb.base);
        Ok(PLAIN)
    }

    fn compare(&mut self, (a, ka): (u32, Kind), (b, kb): (u32, Kind), signed: bool) {
        if ka == PLAIN && kb == PLAIN {
            return;
        }
        let order = if signed {
            (a as i32).cmp(&(b as i32))
        } else {
            a.cmp(&b)
        };
        let (a, b) = (self.expression(a, ka), self.expression(b, kb));
        self.checks.push(Check::Compare {
            a,
            b,
            signed,
            order,
        });
    }

    fn step(&mut self) -> Result<()> {
        let pc = self.cpu.pc;
        let Ok(physical) = self.machine.instruction_address(pc) else {
            return self.no(Refusal::Instruction);
        };
        let Some(op) = self.machine.idle_cached_op(pc) else {
            return self.no(Refusal::Instruction);
        };
        let line = physical & !31;
        if self.steps.is_some() && !self.lines.iter().rev().any(|l| l.physical == line) {
            self.lines.push(Line {
                physical: line,
                version: self.machine.line_version(line),
            });
        }
        let Some((reads, writes)) = gprs(&op) else {
            return self.no(Refusal::Instruction);
        };
        let msr = self.cpu.msr;
        self.cr |= condition_bits(&op);
        if let Op::Branch(branch) = op {
            self.ctr |= branch.options & 4 == 0 || branch.target == ppc::Target::Count;
        }
        let mut result = PLAIN;
        self.loaded.clear();
        self.storing.clear();
        match op {
            Op::Assign(assign) => {
                result = self.sum(assign)?;
            }
            Op::Compare { a, b, signed, .. } => {
                let (a, b) = (self.operand(a), self.operand(b));
                self.compare(a, b, signed);
            }
            Op::Memory(transfer) => {
                let mut address = transfer.address.base.map_or(0, |reg| 1u32 << reg);
                if let Value::Reg(reg) = transfer.address.offset {
                    address |= 1 << reg;
                }
                self.fix_registers(address)?;
                if transfer.store {
                    match transfer.kind {
                        TransferKind::Unsigned(4) => {
                            self.storing
                                .push(self.kinds[usize::from(transfer.register)]);
                        }
                        TransferKind::Multiple => self
                            .storing
                            .extend(&self.kinds[usize::from(transfer.register)..]),
                        _ => self.fix_registers(reads & !address)?,
                    }
                }
                if matches!(transfer.kind, TransferKind::Float(_)) {
                    self.fprs[0] |= 1 << transfer.register;
                    if transfer.kind != TransferKind::Float(8) {
                        self.fprs[1] |= 1 << transfer.register;
                    }
                }
            }
            Op::Float(float) => {
                let mut registers = 1 << float.a | 1 << float.b | 1 << float.c;
                if !matches!(float.op, FloatOp::Compare { .. }) {
                    registers |= 1 << float.dst;
                }
                self.fprs[0] |= registers;
                if !first_half_only(&float) {
                    self.fprs[1] |= registers;
                }
            }
            _ => self.fix_registers(reads)?,
        }
        let fpscr = self.cpu.fpscr;
        self.storing.reverse();
        ppc::evaluate(self, &op)?;
        self.cpu.fpscr = fpscr;
        if self.cpu.msr != msr {
            return self.no(Refusal::Msr);
        }
        if let Op::Assign(Assign { record: true, .. }) = op
            && result != PLAIN
        {
            let Op::Assign(Assign { dst, .. }) = op else {
                unreachable!()
            };
            self.compare((self.cpu.gpr[usize::from(dst)], result), (0, PLAIN), true);
        }
        self.used |= reads | writes;
        for (reg, kind) in self.kinds.iter_mut().enumerate() {
            if writes & 1 << reg != 0 {
                *kind = result;
            }
        }
        if !self.loaded.is_empty() {
            let loaded = std::mem::take(&mut self.loaded);
            match op {
                Op::Memory(ppc::Transfer {
                    kind: TransferKind::Unsigned(4),
                    register,
                    ..
                }) if loaded.len() == 1 => self.kinds[usize::from(register)] = loaded[0],
                Op::Memory(ppc::Transfer {
                    kind: TransferKind::Multiple,
                    register,
                    ..
                }) if loaded.len() == 32 - usize::from(register) => {
                    self.kinds[usize::from(register)..].copy_from_slice(&loaded);
                }
                _ => {
                    for &kind in &loaded {
                        self.fix(kind)?;
                    }
                }
            }
            self.loaded = loaded;
        }
        if let Op::Special {
            reg,
            special: Special::Spr(268),
            write: false,
        } = op
        {
            self.clock = true;
            self.kinds[usize::from(reg)] = Kind {
                base: CLOCK,
                step: self.ticks,
            };
        }
        self.executed += 1;
        Ok(())
    }

    fn fix_registers(&mut self, registers: u32) -> Result<()> {
        for reg in 0..32 {
            if registers & 1 << reg != 0 {
                self.fix(self.kinds[reg])?;
            }
        }
        Ok(())
    }

    /// Run `count` instructions, which must lead back to the start.
    fn group(&mut self, count: u32) -> Result<()> {
        while self.executed < count {
            self.step()?;
        }
        let start = &self.machine.cpu;
        if self.cpu != *start {
            return self.no(Refusal::State);
        }
        Ok(())
    }

    fn word(&self, word: u32) -> Option<u32> {
        let bytes = self.machine.ram_backing(word, 4)?;
        Some(u32::from_be_bytes(bytes.try_into().ok()?))
    }

    fn place(&mut self, access: Access, store: bool) -> Result<u32> {
        let key = (access.address, access.width, store);
        if let Some(&physical) = self.accesses.get(&key) {
            return Ok(physical);
        }
        let Some(physical) = self.machine.period_ram(access, store) else {
            return self.no(Refusal::Device);
        };
        self.accesses.insert(key, physical);
        Ok(physical)
    }

    /// The start value of `word`, which nothing has written yet.
    fn input(&mut self, word: u32) -> Result<(u32, Kind)> {
        let at = match self.input_at.get(&word) {
            Some(&at) => at,
            None => {
                let Some(value) = self.word(word) else {
                    return self.no(Refusal::Device);
                };
                let step = self
                    .steps
                    .and_then(|steps| steps.get(&word).copied())
                    .unwrap_or(0);
                self.inputs.push(Input {
                    word,
                    value,
                    step,
                    fixed: false,
                });
                self.input_at.insert(word, self.inputs.len() - 1);
                self.inputs.len() - 1
            }
        };
        let Ok(base) = Base::try_from(at + usize::from(INPUT)) else {
            return self.no(Refusal::Length);
        };
        let input = self.inputs[at];
        let kind = Kind {
            base,
            step: input.step,
        };
        Ok((input.value, kind))
    }

    /// The word as the group sees it now.
    fn current(&mut self, word: u32) -> Result<(u32, Kind)> {
        match self.cells.get(&word).copied() {
            Some(cell) if cell.mask == u32::MAX => Ok((cell.value, cell.kind)),
            Some(cell) => {
                let (value, kind) = self.input(word)?;
                self.fix(kind)?;
                Ok((value & !cell.mask | cell.value, PLAIN))
            }
            None => self.input(word),
        }
    }

    /// The end of the group is the start moved by a step: the words the next groups need.
    fn finish(&mut self) -> Result<Vec<Written>> {
        self.fix_registers(self.used)?;
        let mut cells: Vec<_> = self.cells.iter().map(|(&w, &c)| (w, c)).collect();
        cells.sort_unstable_by_key(|&(word, _)| word);
        for &(word, cell) in &cells {
            let Some(&at) = self.input_at.get(&word) else {
                continue;
            };
            let input = self.inputs[at];
            let base = INPUT + at as Base;
            let moved = input.value.wrapping_add(input.step);
            if (moved ^ cell.value) & cell.mask != 0
                || cell.kind.step != input.step
                || cell.mask != u32::MAX && input.step != 0
            {
                return self.no(Refusal::State);
            }
            if cell.kind.base != base {
                if input.step == 0 {
                    self.fix(Kind { base, step: 0 })?;
                    self.fix(cell.kind)?;
                } else {
                    self.tie(base, cell.kind.base);
                }
            }
        }
        Ok(cells
            .into_iter()
            .map(|(word, cell)| Written {
                word,
                mask: cell.mask,
                end: self.expression(cell.value, cell.kind),
            })
            .collect())
    }
}

fn a_value(walk: &Walk<'_>, e: Expression) -> u32 {
    walk.base_value(e.kind.base).wrapping_add(e.offset)
}

impl State for Walk<'_> {
    fn cpu(&mut self) -> &mut Cpu {
        &mut self.cpu
    }

    fn load(&mut self, access: Access) -> Result<u64> {
        let physical = self.place(access, false)?;
        if access.width == 4 && physical & 3 == 0 {
            let (value, kind) = self.current(physical)?;
            self.loaded.push(kind);
            return Ok(value.into());
        }
        let end = physical + u32::from(access.width);
        let mut all = 0u128;
        for word in (physical & !3..end).step_by(4) {
            let (value, kind) = self.current(word)?;
            self.fix(kind)?;
            all = all << 32 | u128::from(value);
        }
        let past = (end.next_multiple_of(4) - end) * 8;
        let mask = u64::MAX >> (64 - 8 * u32::from(access.width));
        Ok((all >> past) as u64 & mask)
    }

    fn store(&mut self, store: Store) -> Result<()> {
        let physical = self.place(store.access, true)?;
        let kind = self.storing.pop().unwrap_or(PLAIN);
        let width = u32::from(store.access.width);
        if width == 4 && physical & 3 == 0 {
            self.cells.insert(
                physical,
                Cell {
                    value: store.value as u32,
                    mask: u32::MAX,
                    kind,
                },
            );
            return Ok(());
        }
        self.fix(kind)?;
        let end = physical + width;
        let past = (end.next_multiple_of(4) - end) * 8;
        let ones = u64::MAX >> (64 - 8 * width);
        let (bits, mask) = (
            u128::from(store.value & ones) << past,
            u128::from(ones) << past,
        );
        let first = physical & !3;
        let count = (end.next_multiple_of(4) - first) / 4;
        for at in 0..count {
            let shift = 32 * (count - 1 - at);
            let (bits, mask) = ((bits >> shift) as u32, (mask >> shift) as u32);
            let word = first + 4 * at;
            let old = match self.cells.get(&word).copied() {
                // A word replaced as a whole is not used.
                Some(cell) if mask != u32::MAX => {
                    self.fix(cell.kind)?;
                    cell
                }
                _ => Cell {
                    value: 0,
                    mask: 0,
                    kind: PLAIN,
                },
            };
            self.cells.insert(
                word,
                Cell {
                    value: old.value & !mask | bits,
                    mask: old.mask | mask,
                    kind: PLAIN,
                },
            );
        }
        Ok(())
    }

    fn check(&mut self, access: Access, write: bool) -> Result<()> {
        self.place(access, write).map(|_| ())
    }

    fn read_spr(&mut self, register: u16) -> Result<u32> {
        if matches!(register, 268 | 269) {
            let config = &self.machine.config;
            let cycles = u128::from(self.executed) * u128::from(config.cycles_per_instruction);
            let ticks = (self.machine.fraction + cycles * u128::from(config.bus_hz))
                / (4 * u128::from(config.core_hz));
            let time = self.machine.tb.wrapping_add(ticks as u64);
            if register == 268 {
                return Ok(time as u32);
            }
            self.upper = true;
            return Ok((time >> 32) as u32);
        }
        if self
            .machine
            .plain_register(register, self.cpu.msr)
            .is_none()
        {
            return self.no(Refusal::Register);
        }
        if !self.sprs.contains(&register) {
            self.sprs.push(register);
        }
        Ok(match register {
            1 => self.cpu.xer,
            8 => self.cpu.lr,
            9 => self.cpu.ctr,
            _ => self.cpu.spr[usize::from(register)],
        })
    }

    fn write_spr(&mut self, register: u16, value: u32) -> Result<()> {
        let Some(mask) = self.machine.plain_register(register, self.cpu.msr) else {
            return self.no(Refusal::Register);
        };
        if !self.sprs.contains(&register) {
            self.sprs.push(register);
        }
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

impl Kept {
    fn value(&self, machine: &Machine, inputs: &[u32], base: Base) -> u32 {
        match base {
            FIXED => 0,
            CLOCK => machine.tb as u32,
            input => inputs[usize::from(input - INPUT)],
        }
    }

    /// The registers the group uses are as they were.
    fn registers(&self, cpu: &Cpu) -> bool {
        let old = &*self.cpu;
        (old.lr, old.xer, old.msr) == (cpu.lr, cpu.xer, cpu.msr)
            && (old.cr ^ cpu.cr) & self.cr == 0
            && (old.fpscr ^ cpu.fpscr) & !LAST_RESULT == 0
            && (!self.ctr || old.ctr == cpu.ctr)
            && (0..32).all(|r| {
                (self.gprs & 1 << r == 0 || old.gpr[r] == cpu.gpr[r])
                    && (0..2).all(|half| {
                        self.fprs[half] & 1 << r == 0 || old.fpr[r][half] == cpu.fpr[r][half]
                    })
            })
            && self
                .sprs
                .iter()
                .all(|&s| old.spr[usize::from(s)] == cpu.spr[usize::from(s)])
            // Which floating-point instructions exist, and how they compute.
            && old.spr[920] == cpu.spr[920]
    }

    fn registers_differ(&self, cpu: &Cpu) {
        let old = &*self.cpu;
        let list = |used: u32, differ: &dyn Fn(usize) -> bool| -> Vec<usize> {
            (0..32)
                .filter(|&r| used & 1 << r != 0 && differ(r))
                .collect()
        };
        eprintln!(
            "step idle stale: gpr {:?} fpr {:?} cr {} lr {} ctr {} xer {} fpscr {:#x} msr {}",
            list(self.gprs, &|r| old.gpr[r] != cpu.gpr[r]),
            [0, 1].map(|half| list(self.fprs[half], &|r| old.fpr[r][half] != cpu.fpr[r][half])),
            (old.cr ^ cpu.cr) & self.cr != 0,
            old.lr != cpu.lr,
            self.ctr && old.ctr != cpu.ctr,
            old.xer != cpu.xer,
            (old.fpscr ^ cpu.fpscr) & !LAST_RESULT,
            old.msr != cpu.msr
        );
    }

    /// The start values of the inputs, or which part no longer holds.
    fn start(&self, machine: &Machine) -> std::result::Result<Vec<u32>, usize> {
        if self.mapping != machine.mapping_epoch
            || self
                .lines
                .iter()
                .any(|line| machine.line_version(line.physical) != line.version)
        {
            return Err(0);
        }
        if !self.registers(&machine.cpu) {
            return Err(1);
        }
        let mut values = Vec::with_capacity(self.inputs.len());
        for input in &self.inputs {
            let value = machine
                .ram_backing(input.word, 4)
                .and_then(|bytes| bytes.try_into().ok())
                .map(u32::from_be_bytes)
                .ok_or(2usize)?;
            if input.fixed && value != input.value {
                return Err(2);
            }
            values.push(value);
        }
        Ok(values)
    }

    /// How many groups from here end as proved.
    fn groups(&self, machine: &Machine, inputs: &[u32]) -> u64 {
        let value = |base| self.value(machine, inputs, base);
        if self
            .ties
            .iter()
            .any(|&(a, b, apart)| value(a).wrapping_sub(value(b)) != apart)
            || self.upper && machine.tb >> 32 != self.clock >> 32
            || self.accesses.iter().any(|&(access, physical, store)| {
                machine.period_ram(access, store) != Some(physical)
            })
        {
            return 0;
        }
        let mut groups = u64::MAX;
        if self.upper {
            // The upper half stays while the lower one does not wrap.
            groups = u64::from(u32::MAX - machine.tb as u32) / u64::from(self.ticks.max(1));
        }
        for check in &self.checks {
            groups = groups.min(check.holds(value));
            if groups == 0 {
                break;
            }
        }
        groups
    }

    /// The words after `groups` groups.
    fn words(&self, machine: &Machine, inputs: &[u32], groups: u64) -> Vec<(u32, u32, u32)> {
        self.written
            .iter()
            .map(|written| {
                let e = written.end;
                let value = self
                    .value(machine, inputs, e.kind.base)
                    .wrapping_add(e.offset)
                    .wrapping_add(e.kind.step.wrapping_mul((groups - 1) as u32));
                (written.word, value, written.mask)
            })
            .collect()
    }
}

fn agree(machine: &Machine, prediction: &Prediction) -> std::result::Result<(), String> {
    // All of the state, also what the group does not use.
    if machine.cpu != *prediction.cpu {
        return Err("registers".into());
    }
    for &(word, value, mask) in &prediction.words {
        let now = machine
            .ram_backing(word, 4)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_be_bytes);
        if now.is_none_or(|now| (now ^ value) & mask != 0) {
            return Err(format!("word {word:#x}: {now:x?}, predicted {value:#x}"));
        }
    }
    Ok(())
}

impl Machine {
    /// Whether arrivals are looked at now, not during a pause.
    #[inline]
    pub(crate) fn looks_for_steps(&self) -> bool {
        self.time >= self.step_idle.wake
    }

    /// Built code led back to JIT code at the program counter. Whether rounds were skipped: then
    /// what was looked up before no longer counts.
    #[inline]
    pub(crate) fn note_step_arrival(&mut self, deadline: u64) -> bool {
        self.looks_for_steps() && self.step_look(deadline)
    }

    /// Whether the arrival is one of a row that repeats, and rounds were skipped for it.
    #[inline(never)]
    fn step_look(&mut self, deadline: u64) -> bool {
        let (pc, time) = (self.cpu.pc, self.time);
        let state = &mut self.step_idle;
        if state.pc != pc {
            // Keep to a place while it is still arrived at, except after a pause.
            if state.wake > state.time || time.wrapping_sub(state.time) > MAX_ROUND {
                state.pc = pc;
                state.time = time;
                state.streak = 0;
                state.quiet = 0;
            }
            state.miss(time);
            return false;
        }
        let gap = time.wrapping_sub(state.time);
        state.time = time;
        if gap != state.gap || state.gpr != self.cpu.gpr {
            state.gap = gap;
            state.gpr = self.cpu.gpr;
            state.streak = 0;
            state.miss(time);
            return false;
        }
        state.misses = 0;
        state.streak += 1;
        let enough = if state.known == pc {
            KNOWN_STREAK
        } else {
            STREAK
        };
        if state.streak >= enough && time >= state.quiet {
            self.step_arrival(deadline);
        }
        self.time != time
    }

    #[cold]
    #[inline(never)]
    fn step_arrival(&mut self, deadline: u64) {
        let state = &mut self.step_idle;
        if *state
            .off
            .get_or_insert_with(|| std::env::var_os("ALCHEMII_NO_STEP_IDLE").is_some())
        {
            state.quiet = u64::MAX;
            return;
        }
        // Where proofs fail and none is kept there is nothing to look for yet.
        let (pc, time) = (self.cpu.pc, self.time);
        let refused = state.refused_until(pc);
        if time < refused && !state.kept.iter().any(|kept| kept.pc == pc) {
            state.quiet = refused;
            return;
        }
        let checking = *state
            .checking
            .get_or_insert_with(|| std::env::var_os("ALCHEMII_CHECK_STEP_IDLE").is_some());
        state.stats.arrivals += 1;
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
        if self.external
            || self.decrementer_pending
            || self
                .hardware
                .as_ref()
                .is_some_and(crate::hw::Chipset::interrupt)
        {
            return;
        }
        if let Some(prediction) = &self.step_idle.prediction {
            if prediction.pc == pc && time < prediction.time {
                return;
            }
            let prediction = self.step_idle.prediction.take().expect("just seen");
            if prediction.pc == pc && time == prediction.time {
                let at = prediction.kept;
                let result = agree(self, &prediction);
                match result {
                    Ok(()) => {
                        self.step_idle.kept[at].seen = true;
                        self.step_idle.stats.checked += 1;
                    }
                    Err(what) => {
                        if prediction.checking {
                            self.host.log(&format!("step idle check FAILED: {what}"));
                        }
                        self.step_idle.kept.remove(at);
                        self.step_idle.refuse(pc, time, Refusal::Prediction);
                        return;
                    }
                }
            } else if prediction.checking {
                self.host
                    .log("step idle check FAILED: the group did not end in time");
            }
        }
        let until = self
            .next_idle_event()
            .min(self.decrementer_due())
            .min(deadline);
        let room = until.saturating_sub(1).saturating_sub(time);
        let mut stale = None;
        let mut due = u64::MAX;
        for at in 0..self.step_idle.kept.len() {
            let kept = &self.step_idle.kept[at];
            if kept.pc != pc || kept.round != self.step_idle.gap {
                continue;
            }
            if kept.fraction != self.fraction {
                let away = kept.fraction.abs_diff(self.fraction);
                if away.is_multiple_of(kept.apart) {
                    let wait = self.rounds_to(kept.fraction, kept.round, kept.cycles);
                    if wait < due && kept.start(self).is_ok() {
                        due = wait;
                    }
                }
                continue;
            }
            let inputs = match kept.start(self) {
                Ok(inputs) => inputs,
                Err(why) => {
                    stale = Some((at, why));
                    continue;
                }
            };
            let limit = kept.groups(self, &inputs);
            let fit = room / kept.cycles;
            let groups = limit.min(fit);
            if groups == 0 {
                if fit == 0 {
                    self.step_idle.quiet = time + room;
                }
                return;
            }
            self.step_use(at, inputs, groups, fit <= limit, checking, deadline);
            return;
        }
        // A kept proof may hold at another point between two ticks: go on until there.
        if due != u64::MAX {
            self.step_idle.quiet = time + due;
            return;
        }
        if self.step_idle.streak < STREAK || time < self.step_idle.refused_until(pc) {
            return;
        }
        if let Some((at, why)) = stale {
            self.step_idle.stats.stale[why] += 1;
            if why == 1 && self.step_idle.checking == Some(true) {
                self.step_idle.kept[at].registers_differ(&self.cpu);
            }
            if why == 0 {
                self.step_idle.kept.remove(at);
            }
        }
        self.step_prove(room);
    }

    /// Cycles until rounds of `round` cycles come by the point `fraction` between two ticks;
    /// they do within `cycles`.
    fn rounds_to(&self, fraction: u128, round: u64, cycles: u64) -> u64 {
        let divisor = 4 * u128::from(self.config.core_hz);
        let part = u128::from(round) * u128::from(self.config.bus_hz) % divisor;
        let (mut at, mut wait) = (self.fraction, 0);
        while at != fraction && wait < cycles {
            at = (at + part) % divisor;
            wait += round;
        }
        wait
    }

    fn step_prove(&mut self, room: u64) {
        let (pc, time) = (self.cpu.pc, self.time);
        let cost = u64::from(self.config.cycles_per_instruction);
        let round = self.step_idle.gap;
        let (bus, divisor) = (
            u128::from(self.config.bus_hz),
            4 * u128::from(self.config.core_hz),
        );
        if round == 0 || !round.is_multiple_of(cost) || round / cost > MAX_ROUND || bus == 0 {
            return;
        }
        let part = u128::from(round) * bus % divisor;
        let (mut a, mut b) = (divisor, part);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        let rounds = (divisor / a) as u64;
        let Some(cycles) = rounds
            .checked_mul(round)
            .filter(|&cycles| cycles / cost <= MAX_GROUP)
        else {
            self.step_idle.refuse(pc, time, Refusal::Length);
            return;
        };
        // One group to run and one to skip.
        if room / cycles < 3 {
            self.step_idle.quiet = time + room;
            return;
        }
        self.step_idle.stats.proofs += 1;
        let count = (cycles / cost) as u32;
        let ticks = (u128::from(cycles) * bus / divisor) as u32;
        let kept = match self.step_group(count, ticks, cycles, a) {
            Ok(kept) => kept,
            Err(why) => {
                self.step_idle.refuse(pc, time, why);
                return;
            }
        };
        let state = &mut self.step_idle;
        if state.kept.len() == KEPT {
            let oldest = (0..KEPT).min_by_key(|&at| state.kept[at].used);
            state.kept.remove(oldest.expect("a full list"));
        }
        state.kept.push(kept);
        let at = state.kept.len() - 1;
        let Ok(inputs) = self.step_idle.kept[at].start(self) else {
            return;
        };
        if self.step_idle.kept[at].groups(self, &inputs) != 0 {
            self.step_predict(at, &inputs, 1, cycles, false);
        }
    }

    /// Why a walk ended; in a checked run also where.
    fn step_refused(&self, walk: &Walk<'_>) -> Refusal {
        if self.step_idle.checking == Some(true) {
            let pc = walk.cpu.pc;
            let moving: Vec<_> = (0..32)
                .filter(|&reg| walk.kinds[reg] != PLAIN)
                .map(|reg| (reg, walk.kinds[reg]))
                .collect();
            eprintln!(
                "step idle refused: {:?} at {pc:#x} after {}: {:?}, moving {moving:?}, ticks {}",
                walk.refusal,
                walk.executed,
                self.idle_cached_op(pc),
                walk.ticks
            );
        }
        walk.refusal
    }

    fn step_group(
        &self,
        count: u32,
        ticks: u32,
        cycles: u64,
        apart: u128,
    ) -> std::result::Result<Kept, Refusal> {
        let mut first = Walk::new(self, 0, None);
        first.group(count).map_err(|_| self.step_refused(&first))?;
        let mut steps = HashMap::with_capacity(first.cells.len());
        for (&word, cell) in &first.cells {
            let start = first.word(word).ok_or(Refusal::Device)?;
            if cell.mask == u32::MAX {
                steps.insert(word, cell.value.wrapping_sub(start));
            } else if (cell.value ^ start) & cell.mask != 0 && first.input_at.contains_key(&word) {
                return Err(Refusal::State);
            }
        }
        let mut walk = Walk::new(self, ticks, Some(&steps));
        walk.group(count).map_err(|_| self.step_refused(&walk))?;
        let written = walk.finish().map_err(|_| self.step_refused(&walk))?;
        Ok(Kept {
            pc: self.cpu.pc,
            round: self.step_idle.gap,
            fraction: self.fraction,
            apart,
            mapping: self.mapping_epoch,
            lines: walk.lines,
            gprs: walk.used,
            fprs: walk.fprs,
            cr: walk.cr,
            ctr: walk.ctr || walk.sprs.contains(&9),
            sprs: walk.sprs,
            cpu: Box::new(self.cpu.clone()),
            inputs: walk.inputs,
            clock: self.tb,
            upper: walk.upper,
            ties: walk.ties,
            checks: walk.checks,
            accesses: walk
                .accesses
                .into_iter()
                .map(|((address, width, store), physical)| {
                    (Access { address, width }, physical, store)
                })
                .collect(),
            written,
            instructions: count,
            cycles,
            ticks,
            seen: false,
            used: self.time,
        })
    }

    fn step_predict(
        &mut self,
        at: usize,
        inputs: &[u32],
        groups: u64,
        cycles: u64,
        checking: bool,
    ) {
        let words = self.step_idle.kept[at].words(self, inputs, groups);
        let mut cpu = Box::new(self.cpu.clone());
        // The decrementer, which the group does not read, goes on with the clock.
        let ticks = self.step_idle.kept[at].ticks.wrapping_mul(groups as u32);
        cpu.spr[22] = cpu.spr[22].wrapping_sub(ticks);
        self.step_idle.prediction = Some(Prediction {
            time: self.time + cycles,
            pc: self.cpu.pc,
            cpu,
            words,
            kept: at,
            checking,
        });
    }

    fn step_use(
        &mut self,
        at: usize,
        inputs: Vec<u32>,
        groups: u64,
        event: bool,
        checking: bool,
        deadline: u64,
    ) {
        let kept = &self.step_idle.kept[at];
        let (cycles, count) = (kept.cycles, u64::from(kept.instructions));
        if !kept.seen {
            self.step_predict(at, &inputs, 1, cycles, false);
            return;
        }
        let instructions = groups * count;
        let stats = &mut self.step_idle.stats;
        stats.skips += 1;
        stats.groups += groups;
        stats.instructions += instructions;
        if event {
            stats.at_event += 1;
        } else {
            stats.at_limit += 1;
        }
        self.step_idle.kept[at].used = self.time;
        self.step_idle.known = self.cpu.pc;
        if checking {
            self.step_predict(at, &inputs, groups, groups * cycles, true);
            return;
        }
        let kept = &self.step_idle.kept[at];
        let words = kept.words(self, &inputs, groups);
        let mut stores = Vec::with_capacity(words.len());
        for &(access, physical, store) in &kept.accesses {
            if !store {
                continue;
            }
            let end = physical + u32::from(access.width);
            let mut all = 0u128;
            for word in (physical & !3..end).step_by(4) {
                let found = words
                    .binary_search_by_key(&word, |&(word, ..)| word)
                    .expect("a stored word is written");
                all = all << 32 | u128::from(words[found].1);
            }
            let past = (end.next_multiple_of(4) - end) * 8;
            let mask = u64::MAX >> (64 - 8 * u32::from(access.width));
            let value = (all >> past) as u64 & mask;
            stores.push(Store { access, value });
        }
        for store in stores {
            if State::store(self, store).is_err() {
                // `groups` found every one of them to be plain RAM.
                self.set_stop(crate::Stop::Fatal("a checked store failed".into()));
                return;
            }
        }
        self.time += groups * cycles;
        self.translated += instructions;
        self.step_idle.time = self.time;
        self.advance_clock(groups * cycles);
        self.refresh_execution_limits(deadline);
    }

    /// Waits retired by `step_idle`.
    pub fn step_idle_stats(&self) -> StepIdleStats {
        self.step_idle.stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, NullBus, Profile, Stop};

    const START: u32 = 0x4000;
    const DATA: u32 = 0x7000;
    const HIGH: u32 = DATA + 8;
    const LOW: u32 = DATA + 12;
    const LIMIT: u32 = DATA + 16;
    const SCALE: u32 = START + 12;

    fn d(op: u32, reg: u32, base: u32, imm: u32) -> u32 {
        op << 26 | reg << 21 | base << 16 | imm & 0xffff
    }
    fn x(reg: u32, a: u32, b: u32, op: u32) -> u32 {
        31 << 26 | reg << 21 | a << 16 | b << 11 | op << 1
    }
    /// `r5 = r5 << shift`.
    fn scale(shift: u32) -> u32 {
        21 << 26 | 5 << 21 | 5 << 16 | shift << 11 | (31 - shift) << 1
    }

    /// A wait that adds four times the time since the last round to a 64-bit counter until its
    /// low word reaches a limit. `patch` replaces words.
    fn machine(patch: &[(u32, u32)]) -> Machine {
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        let code = [
            0x7c6c_42e6,      // mftb r3
            d(32, 4, 31, 4),  // lwz r4,4(r31)
            x(5, 4, 3, 40),   // subf r5,r4,r3
            scale(2),         // slwi r5,r5,2
            d(32, 6, 31, 12), // lwz r6,12(r31)
            x(6, 6, 5, 10),   // addc r6,r6,r5
            d(36, 6, 31, 12), // stw r6,12(r31)
            d(32, 7, 31, 8),  // lwz r7,8(r31)
            x(7, 7, 0, 202),  // addze r7,r7
            d(36, 7, 31, 8),  // stw r7,8(r31)
            0x7c6c_42e6,      // mftb r3
            d(36, 3, 31, 4),  // stw r3,4(r31)
            d(32, 8, 31, 16), // lwz r8,16(r31)
            x(0, 6, 8, 32),   // cmplw r6,r8
            d(14, 3, 0, 0),   // li r3,0
            d(14, 4, 0, 0),   // li r4,0
            d(14, 5, 0, 0),   // li r5,0
            d(14, 6, 0, 0),   // li r6,0
            d(14, 7, 0, 0),   // li r7,0
            d(14, 8, 0, 0),   // li r8,0
            0x4180_ffb0,      // blt START
            0x4800_0000,      // b .
        ];
        for (at, word) in code.into_iter().enumerate() {
            let at = START + 4 * at as u32;
            machine.write_physical(at, &word.to_be_bytes()).unwrap();
        }
        for &(at, word) in [(LIMIT, 400_000)].iter().chain(patch) {
            machine.write_physical(at, &word.to_be_bytes()).unwrap();
        }
        machine.cpu.pc = START;
        machine.cpu.msr = ppc::MSR_RI;
        machine.cpu.gpr[31] = DATA;
        machine.cpu.spr[22] = 0x7fff_ffff;
        machine
    }

    /// Run to `end`, looking for skips at the start of each round.
    fn run(machine: &mut Machine, end: u64, skipping: bool) {
        while machine.time < end {
            if skipping && machine.cpu.pc == START {
                machine.note_step_arrival(end);
                if machine.time >= end {
                    break;
                }
            }
            assert_eq!(machine.run(1), Stop::Budget);
        }
    }

    fn assert_same(plain: &mut Machine, skipping: &mut Machine) {
        plain.sync_clock();
        skipping.sync_clock();
        assert_eq!(plain.cpu, skipping.cpu);
        assert_eq!((plain.time, plain.tb), (skipping.time, skipping.tb));
        assert_eq!(plain.fraction, skipping.fraction);
        assert_eq!(plain.mem1[0x7000..0x7020], skipping.mem1[0x7000..0x7020]);
    }

    /// Both ways to `end` lead to the same state; the statistics of the skips.
    fn pair(patch: &[(u32, u32)], end: u64) -> StepIdleStats {
        let (mut plain, mut skipping) = (machine(patch), machine(patch));
        run(&mut plain, end, false);
        run(&mut skipping, end, true);
        assert_same(&mut plain, &mut skipping);
        skipping.step_idle_stats()
    }

    #[test]
    fn a_moving_counter_is_skipped_up_to_the_deadline() {
        let stats = pair(&[], 600_000);
        assert_eq!((stats.proofs, stats.refused), (1, [0; REFUSALS]));
        assert!(stats.at_event > 0 && stats.at_limit == 0, "{stats:?}");
        assert!(stats.instructions > 200_000, "{stats:?}");
    }

    #[test]
    fn the_skip_stops_before_the_comparison_changes() {
        for limit in [100_000, 100_001, 100_003, 100_050, 101_111] {
            let stats = pair(&[(LIMIT, limit)], 600_000);
            assert!(stats.at_limit > 0, "{limit}: {stats:?}");
        }
    }

    #[test]
    fn the_skip_stops_before_the_low_word_carries() {
        let stats = pair(&[(LOW, 0xffff_0000), (LIMIT, u32::MAX)], 600_000);
        assert!(stats.at_limit > 0, "{stats:?}");
        let mut end = machine(&[(LOW, 0xffff_0000), (LIMIT, u32::MAX)]);
        run(&mut end, 600_000, true);
        assert_eq!(end.mem1[HIGH as usize + 3], 1);
    }

    #[test]
    fn values_that_move_apart_are_not_subtracted() {
        let machine = machine(&[]);
        let steps = HashMap::from([(LOW, 8), (HIGH, 4)]);
        let mut walk = Walk::new(&machine, 0, Some(&steps));
        let subtract = Assign {
            op: Alu::Sub,
            dst: 5,
            a: Value::Reg(3),
            b: Value::Reg(4),
            carry_in: false,
            carry_out: false,
            overflow: false,
            record: false,
        };
        walk.kinds[3] = walk.input(LOW).unwrap().1;
        walk.kinds[4] = walk.input(HIGH).unwrap().1;
        assert!(walk.sum(subtract).is_err());
        walk.kinds[4] = walk.kinds[3];
        assert_eq!(walk.sum(subtract), Ok(PLAIN));
    }

    #[test]
    fn a_moving_word_may_be_replaced_but_not_changed_in_part() {
        let machine = machine(&[]);
        let steps = HashMap::from([(LOW, 8)]);
        let moving = Kind {
            base: CLOCK,
            step: 8,
        };
        for (width, address, allowed) in [(8, HIGH, true), (2, LOW, false), (1, LOW + 3, false)] {
            let mut walk = Walk::new(&machine, 8, Some(&steps));
            let word = Access {
                address: LOW,
                width: 4,
            };
            walk.storing.push(moving);
            let value = 5;
            State::store(
                &mut walk,
                Store {
                    access: word,
                    value,
                },
            )
            .unwrap();
            let access = Access { address, width };
            let stored = State::store(&mut walk, Store { access, value });
            assert_eq!(stored.is_ok(), allowed);
            if allowed {
                assert_eq!(walk.current(LOW).unwrap(), (5, PLAIN));
            }
        }
    }

    #[test]
    fn state_the_wait_never_uses_does_not_end_a_kept_proof() {
        let (mut plain, mut skipping) = (machine(&[]), machine(&[]));
        for (machine, skip) in [(&mut plain, false), (&mut skipping, true)] {
            for part in 1..=6 {
                run(machine, part * 60_000, skip);
                machine.cpu.fpr[3] = [part; 2];
                machine.cpu.cr = machine.cpu.cr & 0xf000_0000 | part as u32;
                machine.cpu.ctr = part as u32;
                machine.cpu.fpscr = (part as u32) << 13;
            }
            run(machine, 400_000, skip);
        }
        assert_same(&mut plain, &mut skipping);
        let stats = skipping.step_idle_stats();
        assert!(stats.proofs == 1 && stats.skips >= 6, "{stats:?}");
        // A condition field the wait does use.
        skipping.cpu.cr ^= 0x1000_0000;
        assert!(!skipping.step_idle.kept[0].registers(&skipping.cpu));
    }

    #[test]
    fn a_wait_that_begins_during_a_pause_is_found_after_it() {
        let (mut plain, mut skipping) = (machine(&[]), machine(&[]));
        for (machine, skip) in [(&mut plain, false), (&mut skipping, true)] {
            run(machine, 2 * MAX_ROUND, false);
            // Rounds that differ in a register the wait does not use, so none repeats.
            for round in 0..2 * MISSES {
                while machine.cpu.pc != START {
                    assert_eq!(machine.run(1), Stop::Budget);
                }
                machine.cpu.gpr[20] = round;
                if skip && machine.step_idle.wake == 0 {
                    machine.note_step_arrival(600_000);
                }
                assert_eq!(machine.run(1), Stop::Budget);
            }
            // From here on the same wait goes round unchanged.
            let wake = machine.step_idle.wake;
            assert_eq!(wake > machine.time, skip);
            run(machine, wake, skip);
            assert_eq!(machine.step_idle_stats().arrivals, 0);
        }
        // The same number of rounds for both, the plain one without looking.
        let end = 600_000;
        run(&mut plain, end, false);
        run(&mut skipping, end, true);
        assert_same(&mut plain, &mut skipping);
        let stats = skipping.step_idle_stats();
        assert!(stats.proofs == 1 && stats.skips > 0, "{stats:?}");
        assert!(stats.instructions > 200_000, "{stats:?}");
    }

    #[test]
    fn a_device_read_is_refused() {
        let machine = machine(&[]);
        let mut walk = Walk::new(&machine, 0, None);
        let access = |address| Access { address, width: 4 };
        assert!(walk.load(access(DATA)).is_ok());
        assert!(walk.load(access(0x0c00_3000)).is_err());
        assert_eq!(walk.refusal, Refusal::Device);
    }

    #[test]
    fn changed_code_ends_the_kept_proof() {
        let (mut plain, mut skipping) = (machine(&[]), machine(&[]));
        for (machine, skip) in [(&mut plain, false), (&mut skipping, true)] {
            run(machine, 200_000, skip);
            while machine.cpu.pc != START {
                assert_eq!(machine.run(1), Stop::Budget);
            }
            machine
                .write_physical(SCALE, &scale(3).to_be_bytes())
                .unwrap();
            State::invalidate(machine, SCALE).unwrap();
            run(machine, 400_000, skip);
        }
        assert_same(&mut plain, &mut skipping);
        let stats = skipping.step_idle_stats();
        assert_eq!((stats.proofs, stats.stale[0]), (2, 1), "{stats:?}");
    }

    #[test]
    fn a_pending_interrupt_allows_no_skip() {
        let mut machine = machine(&[]);
        machine.decrementer_pending = true;
        run(&mut machine, 100_000, true);
        assert_eq!(machine.step_idle_stats().proofs, 0);
    }

    #[test]
    fn a_kept_proof_serves_the_next_wait() {
        let (mut plain, mut skipping) = (machine(&[]), machine(&[]));
        for (machine, skip) in [(&mut plain, false), (&mut skipping, true)] {
            for part in 1..=6 {
                run(machine, part * 100_000, skip);
                while machine.cpu.pc != START {
                    assert_eq!(machine.run(1), Stop::Budget);
                }
                // Another start value and limit; the clock is out of step for a round.
                let low = 1000 * part as u32;
                machine.write_physical(LOW, &low.to_be_bytes()).unwrap();
                machine
                    .write_physical(LIMIT, &(low + 200_000).to_be_bytes())
                    .unwrap();
                run(machine, part * 100_000 + 7 * part, skip);
            }
        }
        assert_same(&mut plain, &mut skipping);
        let stats = skipping.step_idle_stats();
        assert!(stats.proofs == 1 && stats.skips >= 6, "{stats:?}");
    }

    #[test]
    fn checks_hold_exactly_as_long_as_their_outcome() {
        let moving = |offset: u32, step: i32| Expression {
            kind: Kind {
                base: CLOCK,
                step: step as u32,
            },
            offset,
        };
        let values = [
            0u32,
            1,
            2,
            5,
            0x7fff_fffe,
            0x8000_0000,
            0xffff_fffd,
            u32::MAX,
        ];
        for a in values {
            for b in values {
                for (sa, sb) in [(1, 0), (-1, 0), (3, 1), (0, 2), (1, 1), (-2, 1)] {
                    let at = |v: u32, s: i32, k: u32| v.wrapping_add((s as u32).wrapping_mul(k));
                    let brute = |outcome: &dyn Fn(u32, u32) -> bool| {
                        (0..40)
                            .take_while(|&k| outcome(at(a, sa, k), at(b, sb, k)))
                            .count() as u64
                    };
                    for signed in [false, true] {
                        let cmp = |x: u32, y: u32| {
                            if signed {
                                (x as i32).cmp(&(y as i32))
                            } else {
                                x.cmp(&y)
                            }
                        };
                        let order = cmp(a, b);
                        let check = Check::Compare {
                            a: moving(a, sa),
                            b: moving(b, sb),
                            signed,
                            order,
                        };
                        // A wrap may leave the outcome as it was: stopping there is allowed.
                        let holds = check.holds(|_| 0);
                        assert!(holds >= 1 && holds.min(40) <= brute(&|x, y| cmp(x, y) == order));
                    }
                    let out = u64::from(a) + u64::from(b) > u64::from(u32::MAX);
                    let check = Check::Carry {
                        a: moving(a, sa),
                        b: moving(b, sb),
                        carry: 0,
                        out,
                    };
                    let holds = check.holds(|_| 0);
                    let same =
                        |x: u32, y: u32| (u64::from(x) + u64::from(y) > u64::from(u32::MAX)) == out;
                    assert!(holds >= 1 && holds.min(40) <= brute(&same));
                }
            }
        }
    }
}
