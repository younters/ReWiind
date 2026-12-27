//! Opt-in, name-free library recognition. A proof describes a bounded guest path;
//! preparing a call checks its inputs and produces a transaction without live effects.
#[cfg(test)]
mod bulk_watch_tests;
mod copy_loop;
#[cfg(test)]
mod copy_loop_tests;
mod cursor;
#[cfg(test)]
mod fill_loop_tests;
mod inputs;
mod loops;
pub use copy_loop::{MemLoop, MemLoopGate, mem_loop};
use cursor::Cursor;
pub(crate) use cursor::CursorCall;
use inputs::{Inputs, Memo};

use self::loops::{Kernel, Operation};
use crate::{Machine, ppc};
use ppc::{Access, Branch, Cpu, Op, Special, State, Store, Target};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap, hash_map},
    num::NonZeroU8,
    rc::Rc,
};

pub const LIBRARY_MEMORY: u8 = 2;
/// Spec 05b §2.1 and §2.2: translated code may ask the runtime to run counted byte-copy and
/// fill loops. Enabled together with call shortcuts.
pub const LIBRARY_LOOPS: u8 = 4;
/// Common lower bound used by the compiled entry gate.
pub const LIBRARY_MIN_ARGUMENT: u32 = 48;
/// Entries of a routine that is only looked at and then runs as it is (`Cursor`), whoever
/// enters it: also from the dispatcher, where no call is known.
pub const LIBRARY_LOOKS: u8 = 8;
/// Spec 05b §2.1 and §2.2: a byte-copy or fill loop that moves fewer bytes stays in guest
/// code. An entry costs the runtime about 400–500 cycles on a Raspberry Pi 5 plus a quarter
/// of a cycle a byte (`copy_loop_entry_cost`), against 10–15 a byte for the translated
/// guest loop, so the copy pays from about 50 bytes; this leaves a margin.
pub const MEM_LOOP_MIN_BYTES: u32 = 64;
/// Spec 05b §2.2: nor does a fill loop that would retire fewer guest instructions: those of
/// the smallest byte copy the class takes, 64 iterations of three. What an entry saves
/// follows the guest instructions it replaces rather than the bytes, and an entry costs more
/// for a longer body (`fill_loop_entry_cost`: about 450 cycles for a byte fill, 750 for a
/// 32-byte block of word stores). A fill unrolled to a block of words retires ten
/// instructions for 32 bytes and needs this bound. Byte copies are bounded by
/// `MEM_LOOP_MIN_BYTES` alone, as §2.1 specifies.
pub const MEM_LOOP_MIN_INSTRUCTIONS: u32 = 192;
const COPY_LOOP_CLASS: &str = "byte_copy_loop";
const FILL_LOOP_CLASS: &str = "fill_loop";
const MAX_CODE: u32 = 128 * 4;
const MAX_RETIRED: u32 = 2_097_152;
const SHADOW_PERIOD: u64 = 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Reason {
    Structure,
    CodeChange,
    Inputs,
    Access,
    Alias,
    Region,
    Fault,
    Observation,
    PendingCopy,
    UnseenDomain,
    TooLittleWork,
    Disabled,
}

impl Reason {
    fn name(self) -> &'static str {
        match self {
            Self::Structure => "structural_rejection",
            Self::CodeChange => "code_change",
            Self::Inputs => "unresolved_inputs_or_outputs",
            Self::Access => "access_or_alignment",
            Self::Alias => "physical_overlap",
            Self::Region => "region",
            Self::Fault => "fault",
            Self::Observation => "event_or_observation_bound",
            Self::PendingCopy => "pending_copy",
            Self::UnseenDomain => "unseen_domain",
            Self::TooLittleWork => "below_break_even",
            Self::Disabled => "disabled",
        }
    }
}

type Checked<T> = Result<T, Reason>;

#[derive(Default, Serialize)]
pub(crate) struct Statistics {
    candidates: u64,
    recognised_entries: u64,
    structural_rejections: u64,
    shortcut_dispatches: u64,
    memoized_fallbacks: BTreeMap<&'static str, u64>,
    disabled_classes: Vec<&'static str>,
    fallbacks: BTreeMap<&'static str, u64>,
    entries: BTreeMap<u32, EntryReport>,
}

#[derive(Default, Serialize)]
struct EntryReport {
    family: &'static str,
    class: &'static str,
    calls: u64,
    disabled: bool,
    native: Work,
    initial_shadow: Work,
    periodic_shadow: Work,
    other_guest: Work,
    shadow_agreements: u64,
    shadow_mismatches: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    first_mismatch: Option<(u64, &'static str)>,
    fallbacks: BTreeMap<&'static str, u64>,
}

#[derive(Clone, Copy, Default, Serialize)]
struct Work {
    calls: u64,
    bytes: u64,
    examined: u64,
    /// Loop iterations, and calls that stopped before a service point (spec 05b §2.1).
    #[serde(skip_serializing_if = "is_zero")]
    iterations: u64,
    #[serde(skip_serializing_if = "is_zero")]
    splits: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl Work {
    fn add(&mut self, other: Self) {
        self.calls += other.calls;
        self.bytes += other.bytes;
        self.examined += other.examined;
        self.iterations += other.iterations;
        self.splits += other.splits;
    }

    fn record(&mut self, plan: &Plan) {
        self.calls += 1;
        self.bytes += plan.bytes;
        self.examined += plan.examined;
        self.iterations += plan.iterations;
        self.splits += u64::from(plan.split);
    }
}

#[cfg(feature = "desktop")]
#[derive(Serialize)]
pub(crate) struct StatisticsReport<'a> {
    #[serde(flatten)]
    statistics: &'a Statistics,
    /// Spec 05b §2.1 loops, by the guest address of the loop head.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    loop_entries: BTreeMap<u32, &'a EntryReport>,
    families: BTreeMap<&'static str, BTreeMap<&'static str, Coverage>>,
    screened_short_calls: u64,
}

#[cfg(feature = "desktop")]
#[derive(Default, Serialize)]
struct Coverage {
    entries: u64,
    recognised_calls: u64,
    native_calls: u64,
    initial_shadow_calls: u64,
    periodic_shadow_calls: u64,
    shadow_agreements: u64,
    shadow_mismatches: u64,
    other_guest_calls: u64,
    disabled_entries: u64,
}

#[cfg(feature = "desktop")]
impl Coverage {
    fn record(&mut self, entry: &EntryReport) {
        self.entries += 1;
        self.recognised_calls += entry.calls;
        self.native_calls += entry.native.calls;
        self.initial_shadow_calls += entry.initial_shadow.calls;
        self.periodic_shadow_calls += entry.periodic_shadow.calls;
        self.shadow_agreements += entry.shadow_agreements;
        self.shadow_mismatches += entry.shadow_mismatches;
        self.other_guest_calls += entry.other_guest.calls;
        self.disabled_entries += u64::from(entry.disabled);
    }
}

#[derive(Default)]
struct Domain {
    shadows: u64,
    distinct: bool,
    first: Option<[u32; 3]>,
}

impl Domain {
    fn qualified(&self) -> bool {
        self.shadows >= 3 && self.distinct
    }

    fn agree(&mut self, args: [u32; 3]) {
        self.shadows += 1;
        let first = self.first.get_or_insert(args);
        self.distinct |= *first != args;
    }
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
struct Context {
    mapping: MappingContext,
    path: Vec<(u32, u8)>,
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
struct MappingContext {
    mode: u32,
    spans: Vec<(u32, u32, u32)>,
}

struct Entry {
    proof: Rc<Proof>,
    active_domain: Option<(Context, Domain)>,
    domains: HashMap<Context, Domain>,
    since_shadow: u64,
    disabled: bool,
    memos: Vec<Memo>,
}

#[cold]
fn activate_domain(
    active: &mut Option<(Context, Domain)>,
    seen: &mut HashMap<Context, Domain>,
    context: &Context,
) {
    let domain = seen.remove(context).unwrap_or_default();
    if let Some((old_context, old_domain)) = active.replace((context.clone(), domain)) {
        seen.insert(old_context, old_domain);
    }
}

struct Candidate {
    proof: Option<Entry>,
    /// The routine that places a cursor. It runs as compiled and is only looked at.
    cursor: Option<Cursor>,
    physical: Vec<u32>,
    code_pages: Vec<(u32, u32)>,
}

struct CachedCandidate {
    physical_entry: u32,
    candidate: Candidate,
    generation: u64,
    mapping: u64,
    views: Vec<(u32, crate::code::LibraryView)>,
    missing: Vec<u32>,
}

impl CachedCandidate {
    fn refresh(&mut self, machine: &Machine) -> bool {
        if self.generation != machine.code.generation() {
            if self.views.iter().any(|&(at, before)| {
                match (before, machine.code.library_view(at)) {
                    (Some((base, region)), Some((new_base, new_region))) => {
                        base != new_base || !std::ptr::eq(region, new_region)
                    }
                    (None, None) => false,
                    _ => true,
                }
            }) {
                return false;
            }
            self.generation = machine.code.generation();
        }
        if self.mapping != machine.call_guard() {
            if self.candidate.code_pages.iter().any(|&(page, physical)| {
                machine.library_instruction_address(page) != Some(physical)
            }) {
                return false;
            }
            self.mapping = machine.call_guard();
        }
        !self
            .missing
            .iter()
            .any(|line| machine.instructions.contains_key(line))
    }
}

/// The candidates by entry address, found again by the code they were proved from.
#[derive(Default)]
struct Candidates {
    entries: crate::LineMap<CachedCandidate>,
    by_line: LineOwners,
}

/// What was proved from the instructions in each physical 32-byte line, so that an `icbi`
/// looks only at what it may change. A line may list an owner that no longer reads it.
#[derive(Default)]
struct LineOwners(crate::LineMap<Vec<u32>>);

impl LineOwners {
    /// Note that `owner` read the instructions at the physical addresses `read`.
    fn add(&mut self, owner: u32, read: impl Iterator<Item = u32>) {
        let mut last = None;
        for line in read.map(|physical| physical & !31) {
            if last.replace(line) != Some(line) {
                let owners = self.0.entry(line).or_default();
                if !owners.contains(&owner) {
                    owners.push(owner);
                }
            }
        }
    }

    /// The owners listed for `line`, which no longer lists them.
    fn take(&mut self, line: u32) -> Vec<u32> {
        self.0.remove(&line).unwrap_or_default()
    }
}

pub(crate) struct Library {
    candidates: Candidates,
    loops: copy_loop::CopyLoops,
    plan: Plan,
    report: Statistics,
    /// Candidates and loops that an `icbi` looked at.
    checked: u64,
}

impl Library {
    fn new() -> Self {
        Self {
            candidates: Candidates::default(),
            loops: copy_loop::CopyLoops::new(),
            plan: Plan::default(),
            report: Statistics::default(),
            checked: 0,
        }
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn checked(&self) -> u64 {
        self.checked
    }

    /// Forget what was proved from the instructions in the physical 32-byte `line` (from any
    /// instructions with `None`).
    pub(crate) fn invalidate(&mut self, line: Option<u32>) {
        self.checked += invalidate_candidates(&mut self.candidates, &mut self.report, line);
        self.checked += copy_loop::invalidate(&mut self.loops, &mut self.report, line);
    }
}

/// Returns how many candidates it looked at.
fn invalidate_candidates(
    candidates: &mut Candidates,
    report: &mut Statistics,
    line: Option<u32>,
) -> u64 {
    let mut changed = |candidate: &CachedCandidate| {
        if candidate.candidate.proof.is_some() {
            *report
                .fallbacks
                .entry(Reason::CodeChange.name())
                .or_default() += 1;
        }
    };
    let Some(line) = line else {
        candidates.entries.values().for_each(&mut changed);
        let checked = candidates.entries.len() as u64;
        *candidates = Candidates::default();
        return checked;
    };
    let owners = candidates.by_line.take(line);
    for &pc in &owners {
        if let hash_map::Entry::Occupied(slot) = candidates.entries.entry(pc)
            && slot
                .get()
                .candidate
                .physical
                .iter()
                .any(|physical| physical & !31 == line)
        {
            changed(&slot.remove());
        }
    }
    owners.len() as u64
}

#[derive(Clone)]
struct Instruction {
    word: u32,
    op: Op,
}

struct Proof {
    start: u32,
    slots: Vec<Option<Slot>>,
    kernels: Vec<Kernel>,
    operation: Operation,
    inputs: Option<Inputs>,
    directional_copy: bool,
}

struct Slot {
    instruction: Instruction,
    kernel: Option<NonZeroU8>,
}

fn pure(op: &Op) -> bool {
    matches!(
        op,
        Op::Assign(_)
            | Op::Compare { .. }
            | Op::Rotate { .. }
            | Op::CrBit { .. }
            | Op::CrField { .. }
            | Op::Noop { supervisor: false }
            | Op::InstructionSync
            | Op::Special {
                special: Special::Spr(9),
                ..
            }
    )
}

fn returns(b: Branch) -> bool {
    b.target == Target::Link && !b.link && b.options & 20 == 20
}

impl Proof {
    #[inline]
    fn slot(&self, pc: u32) -> Option<&Slot> {
        self.slots
            .get((pc.wrapping_sub(self.start) >> 2) as usize)?
            .as_ref()
    }

    fn class(&self) -> &'static str {
        match self.operation {
            Operation::Copy if self.directional_copy => "overlap_safe_copy",
            Operation::Copy => "disjoint_copy",
            operation => operation.name(),
        }
    }

    fn reachable(
        pc: u32,
        emission: bool,
        mut instruction: impl FnMut(u32) -> Option<Instruction>,
    ) -> BTreeMap<u32, Instruction> {
        let mut instructions = BTreeMap::new();
        if pc.checked_add(MAX_CODE).is_none() {
            return instructions;
        }
        let mut frontier = vec![pc];
        while let Some(at) = frontier.pop() {
            if at.wrapping_sub(pc) >= MAX_CODE || instructions.contains_key(&at) {
                continue;
            }
            let ins = instruction(at);
            let Some(ins) = ins else { continue };
            let op = &ins.op;
            match op {
                Op::Branch(b) if !b.link && b.direct(at).is_some() => {
                    if b.options & 20 != 20 {
                        frontier.push(at.wrapping_add(4));
                    }
                    frontier.extend(b.direct(at));
                }
                Op::Branch(b) if b.target == Target::Link && !b.link && !returns(*b) => {
                    frontier.push(at.wrapping_add(4))
                }
                Op::Cache { .. } if emission => frontier.push(at.wrapping_add(4)),
                Op::Memory(_) => frontier.push(at.wrapping_add(4)),
                _ if pure(op) => frontier.push(at.wrapping_add(4)),
                _ => {}
            }
            instructions.insert(at, ins);
        }
        instructions
    }

    fn analyse(
        pc: u32,
        mut instruction: impl FnMut(u32) -> (Option<u32>, Option<Instruction>),
    ) -> Candidate {
        let mut physical = Vec::new();
        let mut code_pages = Vec::new();
        let mut read = |at| {
            let (address, ins) = instruction(at);
            if let Some(address) = address {
                let line = address & !31;
                if physical.last() != Some(&line) && !physical.contains(&line) {
                    physical.push(line);
                }
                // 4 KiB, the page-table granularity (01 §4); a BAT keeps every page of it.
                let page = (at & !0xfff, address & !0xfff);
                if code_pages.last() != Some(&page) && !code_pages.contains(&page) {
                    code_pages.push(page);
                }
            }
            ins
        };
        let cursor = Cursor::recognise(pc, &mut read);
        let instructions = Self::reachable(pc, false, &mut read);
        let mut kernels = BTreeMap::new();
        for (&latch, ins) in &instructions {
            let Op::Branch(branch) = ins.op else { continue };
            let Some(head) = branch.direct(latch).filter(|head| *head < latch) else {
                continue;
            };
            if let Some(kernel) = Kernel::recognise(|at| instructions.get(&at), head, latch, branch)
            {
                kernels.insert(head, kernel);
            }
        }
        let operation = kernels
            .values()
            .max_by_key(|k| k.width())
            .map(|k| k.operation);
        let directional_copy = [-1, 1].into_iter().all(|direction| {
            kernels.values().any(|kernel| {
                kernel.operation == Operation::Copy && kernel.direction() == direction
            })
        });
        let proof = operation.map(|operation| {
            let inputs = (operation == Operation::Fill).then(|| Inputs::analyse(&instructions, pc));
            let mut slots = Vec::new();
            let mut loops = Vec::new();
            for (at, instruction) in instructions {
                let kernel = kernels.remove(&at).map(|kernel| {
                    loops.push(kernel);
                    NonZeroU8::new(loops.len() as u8).expect("bounded proof")
                });
                let index = ((at - pc) >> 2) as usize;
                slots.resize_with(index + 1, || None);
                slots[index] = Some(Slot {
                    instruction,
                    kernel,
                });
            }
            Entry {
                proof: Rc::new(Self {
                    start: pc,
                    slots,
                    kernels: loops,
                    inputs,
                    operation,
                    directional_copy,
                }),
                active_domain: None,
                domains: HashMap::new(),
                since_shadow: 0,
                disabled: false,
                memos: Vec::new(),
            }
        });
        Candidate {
            proof,
            cursor,
            physical,
            code_pages,
        }
    }
}

/// Reserved bit in the exact emitter's entry ABI. No runtime sets this bit.
/// Preserving the gate keeps already generated exact modules reproducible.
pub const RESERVED_ENTRY: u8 = 1;

/// Classify ordinary compiled entry offsets for the emitter. The runtime must
/// still prove the currently bound instructions and validate the call.
pub fn library_entry_candidates(
    start: u32,
    slots: usize,
    mut word: impl FnMut(usize) -> Option<u32>,
    entries: impl IntoIterator<Item = usize>,
    exact_abi: bool,
) -> Vec<(usize, u8)> {
    let instructions: Vec<_> = (0..slots)
        .map(|slot| {
            word(slot).map(|word| Instruction {
                word,
                op: ppc::lower(word),
            })
        })
        .collect();
    // A prospective entry must reach a backward branch with a body supported by
    // the same kernel recogniser. Mark the bounded range of possible starts.
    let mut possible = vec![false; slots];
    let mut gates = BTreeMap::new();
    let read = |at: u32| {
        let offset = at.checked_sub(start)?;
        if offset & 3 != 0 {
            return None;
        }
        instructions.get((offset / 4) as usize)?.as_ref()
    };
    for (slot, ins) in instructions.iter().enumerate() {
        let Some(ins) = ins else { continue };
        let Some(latch) = start.checked_add((slot as u32) * 4) else {
            break;
        };
        let Op::Branch(branch) = ins.op else { continue };
        let Some(head) = branch.direct(latch).filter(|&head| head < latch) else {
            continue;
        };
        if head < start || latch - head >= MAX_CODE {
            continue;
        }
        let mask = if Kernel::recognise(read, head, latch, branch).is_some() {
            LIBRARY_MEMORY
        } else if exact_abi && Kernel::reserved_entry(read, head, latch, branch).is_some() {
            RESERVED_ENTRY
        } else {
            continue;
        };
        gates.insert(latch, (head, mask));
        let last = ((head - start) / 4) as usize;
        let first = (((latch - start) / 4) as usize + 1).saturating_sub((MAX_CODE / 4) as usize);
        possible[first..=last].fill(true);
    }
    entries
        .into_iter()
        .filter_map(|slot| {
            let pc = start + (slot as u32) * 4;
            if !exact_abi && Cursor::recognise(pc, |at| read(at).cloned()).is_some() {
                return Some((slot, LIBRARY_LOOKS));
            }
            if possible.get(slot) != Some(&true) {
                return None;
            }
            let reachable = Proof::reachable(pc, exact_abi, |at| read(at).cloned());
            let mut mask = 0;
            for latch in reachable.keys() {
                if let Some(&(head, flag)) = gates.get(latch)
                    && (head..*latch)
                        .step_by(4)
                        .all(|at| reachable.contains_key(&at))
                {
                    mask |= flag;
                }
            }
            (mask != 0).then_some((slot, mask))
        })
        .collect()
}

#[derive(Default)]
struct Trial {
    cpu: Cpu,
}

macro_rules! denied {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $result:ty;)*) => {
        $(fn $name(&mut self, $($arg: $ty),*) -> ppc::Result<$result> {
            Err(ppc::ILLEGAL.into())
        })*
    };
}

impl State for Trial {
    fn cpu(&mut self) -> &mut Cpu {
        &mut self.cpu
    }
    fn read_spr(&mut self, reg: u16) -> ppc::Result<u32> {
        if reg == 9 {
            Ok(self.cpu.ctr)
        } else {
            Err(ppc::ILLEGAL.into())
        }
    }
    fn write_spr(&mut self, reg: u16, value: u32) -> ppc::Result<()> {
        if reg != 9 {
            return Err(ppc::ILLEGAL.into());
        }
        self.cpu.ctr = value;
        Ok(())
    }
    denied! {
        load(_access: Access) -> u64;
        store(_store: Store) -> ();
        check(_access: Access, _write: bool) -> ();
        reserve(_address: u32) -> ();
        conditional_store(_store: Store) -> bool;
        invalidate(_address: u32) -> ();
    }
    fn check_cache_store_translation(&self, _: u32) -> ppc::Result<()> {
        Err(ppc::ILLEGAL.into())
    }
    fn check_cache_zero(&self, _: u32) -> ppc::Result<()> {
        Err(ppc::ILLEGAL.into())
    }
}

#[derive(Debug)]
enum Effect {
    Fill {
        effective: u32,
        physical: u32,
        size: u32,
        byte: u8,
        descending: bool,
    },
    Copy {
        source_ea: u32,
        source: u32,
        effective: u32,
        physical: u32,
        size: u32,
        descending: bool,
    },
}

#[derive(Default)]
struct Plan {
    trial: Trial,
    context: Context,
    effects: Vec<Effect>,
    validation_map: Vec<(u32, u32, u32)>,
    instructions: u32,
    interval: u16,
    bytes: u64,
    examined: u64,
    comparison: Option<(u32, u32, i32)>,
    /// Spec 05b §2.1: the loop iterations covered, and whether a service point ends them
    /// before the loop exits.
    iterations: u64,
    split: bool,
    /// Spec 05b §2.2: the bytes one iteration of a fill loop writes, from its lowest byte.
    /// The plan's fill effect repeats them; its `byte` is only their first.
    pattern: Vec<u8>,
}

impl Plan {
    fn reset(&mut self, machine: &Machine) {
        // Allowed trial instructions can only read or write these CPU fields.
        copy_trial_registers(&mut self.trial.cpu, &machine.cpu);
        self.context.mapping.mode = machine.cpu.msr & (ppc::MSR_DR | ppc::MSR_PR | ppc::MSR_IR);
        self.context.mapping.spans.clear();
        self.context.path.clear();
        self.effects.clear();
        self.validation_map.clear();
        self.instructions = 0;
        self.interval = machine.interval;
        self.bytes = 0;
        self.examined = 0;
        self.comparison = None;
        self.iterations = 0;
        self.split = false;
        self.pattern.clear();
    }

    fn step(&mut self, at: u32, op: &Op) -> Checked<()> {
        ppc::evaluate(&mut self.trial, op).map_err(|_| Reason::Inputs)?;
        self.retire(1, self.trial.cpu.pc <= at);
        Ok(())
    }

    fn retire(&mut self, count: u32, backward: bool) {
        self.instructions += count;
        self.interval = if backward {
            0
        } else {
            (u32::from(self.interval) + count).rem_euclid(2048) as u16
        };
    }
}

fn copy_trial_registers(destination: &mut Cpu, source: &Cpu) {
    destination.gpr = source.gpr;
    destination.cr = source.cr;
    destination.xer = source.xer;
    destination.ctr = source.ctr;
    destination.pc = source.pc;
    destination.lr = source.lr;
}

impl Machine {
    pub fn set_library_shortcuts(&mut self, mem: bool) {
        self.fast_options |= mem;
        self.library_options = if mem {
            LIBRARY_MEMORY | LIBRARY_LOOPS | LIBRARY_LOOKS
        } else {
            0
        };
        self.library_short_calls = 0;
        self.library = mem.then(|| Box::new(Library::new()));
    }

    /// Whether a memory shortcut may act.
    #[inline]
    fn library_calls(&self) -> bool {
        self.library_options & LIBRARY_MEMORY != 0
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn library_report(&self) -> Option<StatisticsReport<'_>> {
        let library = self.library.as_ref()?;
        let statistics = &library.report;
        let loop_entries: BTreeMap<u32, &EntryReport> = library.loops.rows().collect();
        let mut families = BTreeMap::new();
        for entry in statistics
            .entries
            .values()
            .chain(loop_entries.values().copied())
        {
            let classes: &mut BTreeMap<_, Coverage> = families.entry(entry.family).or_default();
            classes.entry(entry.class).or_default().record(entry);
        }
        Some(StatisticsReport {
            statistics,
            loop_entries,
            families,
            screened_short_calls: self.library_short_calls,
        })
    }

    fn library_instruction_address(&self, pc: u32) -> Option<u32> {
        self.instruction_address_fast(pc)
            .or_else(|| self.instruction_address(pc).ok())
    }

    fn library_instruction(&self, pc: u32) -> Option<(u32, u32)> {
        let physical = self.library_instruction_address(pc)?;
        let word = if let Some(word) = self.code.library_word(physical) {
            word
        } else if self.code.at(physical).is_some() {
            return None;
        } else {
            let line = self.instructions.get(&(physical & !31))?;
            let offset = (physical & 31) as usize;
            u32::from_be_bytes(line.get(offset..offset + 4)?.try_into().ok()?)
        };
        Some((physical, word))
    }

    #[inline]
    pub(crate) fn library_after_fallback_link(
        &mut self,
        pc: u32,
        word: u32,
        deadline: u64,
    ) -> bool {
        let next = pc.wrapping_add(4);
        if !self.library_calls() || self.cpu.pc == next || self.cpu.lr != next {
            return false;
        }
        self.library_fallback_link(word, deadline)
    }

    #[cold]
    fn library_fallback_link(&mut self, word: u32, deadline: u64) -> bool {
        if self
            .last_exception
            .is_some_and(|event| event.time == self.time)
            || !matches!(ppc::lower(word), Op::Branch(Branch { link: true, .. }))
        {
            return false;
        }
        self.try_library_miss(deadline)
    }

    #[cold]
    pub(crate) fn try_library_miss(&mut self, deadline: u64) -> bool {
        if !self.library_calls() {
            return false;
        }
        self.try_library(deadline, true, true)
    }

    pub fn try_library_entry(&mut self, deadline: u64) -> bool {
        self.try_library(deadline, false, true)
    }

    #[cold]
    fn try_library(&mut self, deadline: u64, refresh: bool, check_profitability: bool) -> bool {
        let Some(mut library) = self.library.take() else {
            return false;
        };
        let ran = self.library_call(deadline, refresh, check_profitability, &mut library);
        self.library = Some(library);
        ran
    }

    #[cold]
    fn discover_library(
        &self,
        pc: u32,
        physical_entry: u32,
        report: &mut Statistics,
    ) -> CachedCandidate {
        let mut views = Vec::new();
        let mut missing = Vec::new();
        let candidate = Proof::analyse(pc, |at| {
            let address = self.library_instruction_address(at);
            if let Some(physical) = address {
                let view = self.code.library_view(physical);
                views.push((physical, view));
                if view.is_none() && !self.instructions.contains_key(&(physical & !31)) {
                    missing.push(physical & !31);
                }
            }
            let ins = self.library_instruction(at).map(|(_, word)| Instruction {
                word,
                op: ppc::lower(word),
            });
            (address, ins)
        });
        report.candidates += 1;
        if let Some(entry) = &candidate.proof {
            report.recognised_entries += 1;
            let report = report.entries.entry(pc).or_default();
            report.class = entry.proof.class();
            report.family = "play-mem";
            report.disabled = false;
        } else {
            report.structural_rejections += 1;
        }
        CachedCandidate {
            physical_entry,
            candidate,
            generation: self.code.generation(),
            mapping: self.call_guard(),
            views,
            missing,
        }
    }

    fn library_call(
        &mut self,
        deadline: u64,
        refresh: bool,
        check_profitability: bool,
        library: &mut Library,
    ) -> bool {
        library.report.shortcut_dispatches += 1;
        let pc = self.cpu.pc;
        let Some(physical) = self.library_instruction_address(pc) else {
            return false;
        };
        let Candidates { entries, by_line } = &mut library.candidates;
        let cached = match entries.entry(pc) {
            hash_map::Entry::Occupied(mut slot) => {
                let cached = slot.get_mut();
                if cached.physical_entry != physical || !cached.refresh(self) {
                    if cached.candidate.proof.is_some() {
                        *library
                            .report
                            .fallbacks
                            .entry(Reason::CodeChange.name())
                            .or_default() += 1;
                    }
                    let found = self.discover_library(pc, physical, &mut library.report);
                    by_line.add(pc, found.candidate.physical.iter().copied());
                    slot.insert(found);
                }
                slot.into_mut()
            }
            hash_map::Entry::Vacant(slot) => {
                let found = self.discover_library(pc, physical, &mut library.report);
                by_line.add(pc, found.candidate.physical.iter().copied());
                slot.insert(found)
            }
        };
        if let Some(cursor) = &cached.candidate.cursor {
            if let Some(call) = cursor.call(self)
                && let Some(hardware) = &mut self.hardware
            {
                hardware.cursor_called(call);
            }
            return false;
        }
        let Some(entry) = cached.candidate.proof.as_mut() else {
            return false;
        };
        if refresh {
            self.refresh_execution_limits(deadline);
        }
        let report = library.report.entries.entry(pc).or_default();
        report.calls += 1;
        let class = entry.proof.class();
        let disabled = entry.disabled || library.report.disabled_classes.contains(&class);
        // A short operation won't amortize call preparation and qualification.
        let too_short = check_profitability
            && match entry.proof.operation {
                Operation::Fill => self.cpu.gpr[5] < 384,
                Operation::Copy => self.cpu.gpr[5] < LIBRARY_MIN_ARGUMENT,
                Operation::Compare => self.cpu.gpr[5] < 256,
            };
        if !disabled
            && !too_short
            && let Some(inputs) = &entry.proof.inputs
            && let Some(memo) = entry
                .memos
                .iter()
                .rev()
                .find(|memo| memo.matches(self, inputs))
        {
            report.other_guest.add(memo.work);
            *report.fallbacks.entry(memo.reason.name()).or_default() += 1;
            *library
                .report
                .fallbacks
                .entry(memo.reason.name())
                .or_default() += 1;
            *library
                .report
                .memoized_fallbacks
                .entry(memo.reason.name())
                .or_default() += 1;
            return false;
        }
        let plan = &mut library.plan;
        let prepared = if disabled {
            Err(Reason::Disabled)
        } else if too_short {
            Err(Reason::TooLittleWork)
        } else {
            self.prepare_library(deadline, &entry.proof, plan)
        };
        if let Err(reason) = prepared {
            if reason == Reason::Inputs
                && let Some(inputs) = &entry.proof.inputs
            {
                let memo = Memo::new(
                    self,
                    inputs,
                    reason,
                    Work {
                        calls: 1,
                        ..Work::default()
                    },
                );
                if entry.memos.len() == 4 {
                    entry.memos.remove(0);
                }
                entry.memos.push(memo);
            }
            report.other_guest.calls += 1;
            *report.fallbacks.entry(reason.name()).or_default() += 1;
            *library.report.fallbacks.entry(reason.name()).or_default() += 1;
            return false;
        }
        if entry
            .active_domain
            .as_ref()
            .is_none_or(|(context, _)| context != &plan.context)
        {
            activate_domain(&mut entry.active_domain, &mut entry.domains, &plan.context);
        }
        let (_, domain) = entry
            .active_domain
            .as_mut()
            .expect("domain was just activated");
        let initial = !domain.qualified();
        let args: [u32; 3] = self.cpu.gpr[3..6]
            .try_into()
            .expect("three argument registers");
        if initial && domain.shadows >= 3 && domain.first == Some(args) {
            report.other_guest.record(plan);
            if let Some(inputs) = &entry.proof.inputs {
                let mut work = Work::default();
                work.record(plan);
                let memo = Memo::new(self, inputs, Reason::UnseenDomain, work);
                if entry.memos.len() == 4 {
                    entry.memos.remove(0);
                }
                entry.memos.push(memo);
            }
            *report.fallbacks.entry("unseen_domain").or_default() += 1;
            *library.report.fallbacks.entry("unseen_domain").or_default() += 1;
            return false;
        }
        // The domain names the mapping of every span (§1.3's relevant context), so a call
        // under a changed translation is in a domain of its own and shadows until that
        // qualifies. Returning to a mapping already qualified needs no shadow: its spans
        // translate as they did when it qualified. Otherwise shadow every 1,024 calls.
        let shadow = initial || entry.since_shadow >= SHADOW_PERIOD - 1;
        if shadow {
            if initial {
                report.initial_shadow.record(plan);
                *report.fallbacks.entry("unseen_domain").or_default() += 1;
                *library.report.fallbacks.entry("unseen_domain").or_default() += 1;
            } else {
                report.periodic_shadow.record(plan);
            }
            entry.since_shadow = 0;
            let start = self.time;
            if let Some(mismatch) = self.shadow_library(deadline, &entry.proof, plan) {
                entry.disabled = true;
                report.disabled = true;
                report.shadow_mismatches += 1;
                report.first_mismatch.get_or_insert((start, mismatch));
                let total = library
                    .report
                    .entries
                    .values()
                    .filter(|row| row.class == class)
                    .count();
                let disabled = library
                    .report
                    .entries
                    .values()
                    .filter(|row| row.class == class && row.shadow_mismatches != 0)
                    .count();
                if disabled * 100 > total {
                    library.report.disabled_classes.push(class);
                }
            } else {
                domain.agree(args);
                if initial && domain.qualified() {
                    entry
                        .memos
                        .retain(|memo| memo.reason != Reason::UnseenDomain);
                }
                report.shadow_agreements += 1;
            }
        } else {
            entry.since_shadow += 1;
            report.native.record(plan);
            self.publish_library(plan);
        }
        true
    }

    fn prepare_library(&self, deadline: u64, proof: &Proof, plan: &mut Plan) -> Checked<()> {
        if self.coverage.is_some()
            || self.gx_coverage
            || self.force_fallback
            || self.stop_pc.is_some()
            || self.handler_entry.is_some()
            || self.limits_dirty
        {
            return Err(Reason::Observation);
        }
        plan.reset(self);
        for _ in 0..MAX_CODE / 4 {
            let pc = plan.trial.cpu.pc;
            let slot = proof.slot(pc).ok_or(Reason::Inputs)?;
            if let Some(index) = slot.kernel
                && let kernel = &proof.kernels[usize::from(index.get()) - 1]
                && kernel.operation == proof.operation
            {
                kernel.prepare(self, proof, plan)?;
                continue;
            }
            let op = &slot.instruction.op;
            if let Op::Branch(branch) = *op {
                if branch.target == Target::Link && !branch.link {
                    if !returns(branch) && (plan.trial.cpu.lr & !3) == pc + 4 {
                        return Err(Reason::Structure);
                    }
                    plan.step(pc, op)?;
                    let taken = returns(branch) || plan.trial.cpu.pc != pc + 4;
                    plan.context.path.push((pc, u8::from(taken)));
                    if taken {
                        self.validate_memory_result(proof.operation, plan)?;
                        return self.finish_library_plan(deadline, plan);
                    }
                    continue;
                }
                if branch.link
                    || branch.direct(pc).is_none_or(|target| {
                        target <= pc && proof.slot(target).and_then(|s| s.kernel).is_none()
                    })
                {
                    return Err(Reason::Structure);
                }
                plan.step(pc, op)?;
                plan.context
                    .path
                    .push((pc, u8::from(plan.trial.cpu.pc != pc + 4)));
                continue;
            } else if !pure(op) {
                if let Op::Memory(transfer) = *op
                    && proof.operation == Operation::Fill
                {
                    self.prepare_fill_store(plan, transfer)?;
                    continue;
                }
                return Err(Reason::Structure);
            }
            plan.step(pc, op)?;
        }
        Err(Reason::Structure)
    }

    fn prepare_fill_store(&self, plan: &mut Plan, transfer: ppc::Transfer) -> Checked<()> {
        let ppc::TransferKind::Unsigned(width @ (1 | 2 | 4)) = transfer.kind else {
            return Err(Reason::Structure);
        };
        if !transfer.store {
            return Err(Reason::Structure);
        }
        let effective = transfer.address.get(&plan.trial.cpu);
        let size = u32::from(width);
        let value = plan.trial.cpu.gpr[transfer.register as usize];
        let byte = self.cpu.gpr[4] as u8;
        if value.to_be_bytes()[4 - usize::from(width)..]
            .iter()
            .any(|&b| b != byte)
        {
            return Err(Reason::Inputs);
        }
        let physical = self.library_span(&mut plan.context.mapping.spans, effective, size, true)?;
        plan.add_write(Effect::Fill {
            effective,
            physical,
            size,
            byte,
            descending: false,
        })?;
        plan.bytes += u64::from(size);
        if transfer.update {
            plan.trial.cpu.gpr[transfer.address.base.ok_or(Reason::Structure)? as usize] =
                effective;
        }
        plan.trial.cpu.pc += 4;
        plan.retire(1, false);
        Ok(())
    }

    fn validate_memory_result(&self, operation: Operation, plan: &mut Plan) -> Checked<()> {
        let [dest, value, size] = self.cpu.gpr[3..6]
            .try_into()
            .expect("three argument registers");
        if operation == Operation::Compare {
            let actual = plan.trial.cpu.gpr[3];
            return if plan.bytes == u64::from(size)
                && plan.comparison.is_some_and(|(left, right, difference)| {
                    (left, right) == (dest, value)
                        && (actual == difference as u32 || actual == difference.signum() as u32)
                })
                || size == 0 && actual == 0 && plan.examined == 0
            {
                Ok(())
            } else {
                Err(Reason::Inputs)
            };
        }
        if plan.bytes != u64::from(size) {
            return Err(Reason::Inputs);
        }
        if size == 0 {
            return Ok(());
        }
        // Each effect's contiguous effective and physical span was already
        // checked, including pending-copy visibility, while preparing the loop.
        match plan.effects.as_slice() {
            [
                Effect::Fill {
                    effective, byte, ..
                },
            ] if operation == Operation::Fill && (*effective, *byte) == (dest, value as u8) => {
                return Ok(());
            }
            [
                Effect::Copy {
                    effective,
                    source_ea,
                    ..
                },
            ] if operation == Operation::Copy && (*effective, *source_ea) == (dest, value) => {
                return Ok(());
            }
            _ => {}
        }
        let physical = self.library_span(&mut plan.validation_map, dest, size, true)?;
        let source = if operation == Operation::Copy {
            Some(self.library_span(&mut plan.validation_map, value, size, false)?)
        } else {
            None
        };
        for effect in &plan.effects {
            let (at, len) = effect.writes().ok_or(Reason::Inputs)?;
            let offset = at.checked_sub(physical).ok_or(Reason::Inputs)?;
            if len > size || offset > size - len {
                return Err(Reason::Inputs);
            }
            match *effect {
                Effect::Fill { byte, .. }
                    if operation == Operation::Fill && byte == value as u8 => {}
                Effect::Copy { source: from, .. }
                    if source.is_some_and(|src| src + offset == from) => {}
                _ => return Err(Reason::Inputs),
            }
        }
        Ok(())
    }

    fn finish_library_plan(&self, deadline: u64, plan: &Plan) -> Checked<()> {
        let end = self
            .time
            .checked_add(
                u64::from(plan.instructions) * u64::from(self.config.cycles_per_instruction),
            )
            .ok_or(Reason::Observation)?;
        if end >= deadline.min(self.back_limit) {
            return Err(Reason::Observation);
        }
        Ok(())
    }

    fn shadow_library(
        &mut self,
        deadline: u64,
        proof: &Proof,
        plan: &Plan,
    ) -> Option<&'static str> {
        let end = self.time
            + u64::from(plan.instructions) * u64::from(self.config.cycles_per_instruction);
        let tb_start = self.region_time_base(0);
        let tb_end = self.region_time_base(plan.instructions);
        let delta = tb_end.wrapping_sub(tb_start);
        let dec_start = self.cpu.spr[22].wrapping_sub(tb_start.wrapping_sub(self.tb) as u32);
        let expected_dec = dec_start.wrapping_sub(delta as u32);
        let visibility = self.visibility;
        let mut predicted = self.cpu.clone();
        copy_trial_registers(&mut predicted, &plan.trial.cpu);
        let mut expected = plan
            .effects
            .iter()
            .filter_map(|effect| match *effect {
                Effect::Fill {
                    physical,
                    size,
                    byte,
                    ..
                } => Some((physical, vec![byte; size as usize])),
                Effect::Copy {
                    source,
                    physical,
                    size,
                    ..
                } => Some((physical, self.ram_backing(source, size as usize)?.to_vec())),
            })
            .collect::<Vec<_>>();
        let mut reservation = self.reservation;
        for (physical, bytes) in &expected {
            crate::memory::clear_reservation(&mut reservation, *physical, bytes.len());
        }
        let mut events = Vec::new();
        for _ in 0..plan.instructions {
            let pc = self.cpu.pc;
            let Some(slot) = proof.slot(pc) else {
                return Some("control_flow");
            };
            let ins = &slot.instruction;
            self.compiled_instruction(deadline, ins.word, |machine| {
                ppc::evaluate(
                    &mut Shadow {
                        machine,
                        events: &mut events,
                    },
                    &ins.op,
                )
            });
            if self.stop.is_some() || self.yielded || self.render_backpressure {
                return Some("guest_stop");
            }
        }
        if !self.shadow_effects_match(&plan.effects, &expected, &events) {
            return Some("ordered_effects");
        }
        self.refresh_execution_limits(deadline);
        predicted.spr[22] = expected_dec;
        if self.tb != tb_end {
            return Some("time_base");
        }
        if self.time != end || self.interval != plan.interval {
            return Some("cycles_or_service_boundary");
        }
        if self.cpu != predicted {
            return Some("registers");
        }
        if self.visibility != visibility {
            return Some("cache_invalidation");
        }
        if self.reservation != reservation {
            return Some("reservation");
        }
        if expected
            .drain(..)
            .any(|(physical, bytes)| self.ram_backing(physical, bytes.len()) != Some(&bytes))
        {
            return Some("ram");
        }
        None
    }

    fn shadow_effects_match(
        &self,
        effects: &[Effect],
        expected_writes: &[(u32, Vec<u8>)],
        events: &[ShadowEvent],
    ) -> bool {
        let mut events = events.iter();
        let mut writes = expected_writes.iter();
        for effect in effects {
            let descending = match *effect {
                Effect::Fill { descending, .. } | Effect::Copy { descending, .. } => descending,
            };
            let Some((base, bytes)) = writes.next() else {
                return false;
            };
            let mut used = 0;
            while used < bytes.len() {
                let Some(ShadowEvent::Store {
                    physical,
                    width,
                    value,
                }) = events.next()
                else {
                    return false;
                };
                let width = usize::from(*width);
                if width > bytes.len() - used {
                    return false;
                }
                let offset = if descending {
                    bytes.len() - used - width
                } else {
                    used
                };
                if *base + offset as u32 != *physical
                    || bytes[offset..offset + width] != value.to_be_bytes()[8 - width..]
                {
                    return false;
                }
                used += width;
            }
        }
        events.next().is_none()
    }

    fn publish_library(&mut self, plan: &Plan) {
        for effect in &plan.effects {
            match *effect {
                Effect::Fill {
                    physical,
                    size,
                    byte,
                    ..
                } => self.library_fill(physical, size, byte),
                Effect::Copy {
                    physical,
                    source,
                    size,
                    ..
                } => self.library_copy(source, physical, size),
            }
        }
        // No special register is written by a proved path except CTR. Preserve
        // the live decrementer clock until advancing the ordinary cycle charge.
        self.cpu.gpr = plan.trial.cpu.gpr;
        self.cpu.cr = plan.trial.cpu.cr;
        self.cpu.ctr = plan.trial.cpu.ctr;
        self.cpu.xer = plan.trial.cpu.xer;
        self.cpu.pc = plan.trial.cpu.pc;
        self.sync_region(plan.instructions, plan.interval);
    }
}

impl Plan {
    fn add_write(&mut self, effect: Effect) -> Checked<()> {
        let (dest, len) = effect.writes().ok_or(Reason::Inputs)?;
        for previous in &self.effects {
            if let Some((at, size)) = previous.writes()
                && overlaps(dest, len, at, size)
            {
                return Err(Reason::Alias);
            }
            // Until the transfer can compose deferred reads and writes, each
            // source must still reflect the pre-call RAM image.
            if let Effect::Copy { source, size, .. } = effect
                && previous
                    .writes()
                    .is_some_and(|(at, len)| overlaps(source, size, at, len))
            {
                return Err(Reason::Alias);
            }
        }
        self.effects.push(effect);
        Ok(())
    }
}

fn overlaps(a: u32, a_len: u32, b: u32, b_len: u32) -> bool {
    a < b + b_len && b < a + a_len
}

impl Effect {
    fn writes(&self) -> Option<(u32, u32)> {
        match *self {
            Self::Fill { physical, size, .. } | Self::Copy { physical, size, .. } => {
                Some((physical, size))
            }
        }
    }
}

enum ShadowEvent {
    Store {
        physical: u32,
        width: u8,
        value: u64,
    },
}

struct Shadow<'a> {
    machine: &'a mut Machine,
    events: &'a mut Vec<ShadowEvent>,
}

impl State for Shadow<'_> {
    fn cpu(&mut self) -> &mut Cpu {
        &mut self.machine.cpu
    }

    fn store(&mut self, store: Store) -> ppc::Result<()> {
        self.machine.store(store)?;
        let (physical, _) = self.machine.translate(store.access.address, false, true)?;
        self.events.push(ShadowEvent::Store {
            physical,
            width: store.access.width,
            value: store.value,
        });
        Ok(())
    }

    fn invalidate(&mut self, address: u32) -> ppc::Result<()> {
        self.machine.invalidate(address)
    }

    fn load(&mut self, access: Access) -> ppc::Result<u64> {
        self.machine.load(access)
    }
    fn check(&mut self, access: Access, write: bool) -> ppc::Result<()> {
        self.machine.check(access, write)
    }
    fn check_cache_store_translation(&self, at: u32) -> ppc::Result<()> {
        self.machine.check_cache_store_translation(at)
    }
    fn check_cache_zero(&self, at: u32) -> ppc::Result<()> {
        self.machine.check_cache_zero(at)
    }
    fn read_spr(&mut self, reg: u16) -> ppc::Result<u32> {
        self.machine.read_spr(reg)
    }
    fn write_spr(&mut self, reg: u16, value: u32) -> ppc::Result<()> {
        self.machine.write_spr(reg, value)
    }

    denied! {
        reserve(_address: u32) -> ();
        conditional_store(_store: Store) -> bool;
    }
}

#[cfg(test)]
mod tests;
