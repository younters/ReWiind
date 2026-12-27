//! Spec 05b §2.1 and §2.2: counted byte-copy and fill loops inside any function
//! (`play-mem`, loop classes).
//!
//! Translated code calls `Machine::play_copy_loop` at the head of a recognised loop with its
//! slice countdown. A host copy or fill covers the iterations that end before that countdown
//! runs out, which are the iterations translated code would have run without servicing
//! anything, and charges the same countdown. The loop goes on as guest code from the next
//! iteration, so every interrupt, event, deadline and DMA stays where ordinary execution
//! meets it.
use super::*;

/// The test translated code makes before asking the runtime about an entry to a recognised
/// loop. It fails only for entries the runtime would reject as below break-even, so skipping
/// the call then changes nothing but the report's counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemLoopGate {
    /// A loop counted by CTR: at its backward branch CTR holds the iterations left. Ask
    /// only if CTR is at least `minimum`.
    Ctr { minimum: u32 },
    /// A loop that runs until two registers (each plus a constant; `None` reads zero) become
    /// equal, stepping toward each other by a fixed amount: ask only if `a - b` (`b - a`
    /// with `negate`), as an unsigned 32-bit value, is at least `below`.
    Difference {
        a: (Option<u8>, i32),
        b: (Option<u8>, i32),
        negate: bool,
        below: u32,
    },
}

/// The recognised loops, kept in place so that an entry finds its loop by a direct-mapped
/// lookup on the head address, with the map searched only on a miss.
pub(super) struct CopyLoops {
    entries: Vec<CopyLoop>,
    index: HashMap<u32, usize>,
    /// The entries (by index) that read each line of code.
    by_line: LineOwners,
    /// The entry last found for heads with these address bits: its index plus one.
    recent: [u32; RECENT],
}

const RECENT: usize = 64;

impl CopyLoops {
    pub(super) fn new() -> Self {
        Self {
            entries: Vec::new(),
            index: HashMap::new(),
            by_line: LineOwners::default(),
            recent: [0; RECENT],
        }
    }

    /// The report row of each loop entered, by head address.
    #[cfg(feature = "desktop")]
    pub(super) fn rows(&self) -> impl Iterator<Item = (u32, &EntryReport)> {
        self.entries.iter().map(|entry| (entry.head, &entry.row))
    }

    #[cfg(test)]
    pub(super) fn row(&self, head: u32) -> Option<&EntryReport> {
        self.index.get(&head).map(|&index| &self.entries[index].row)
    }

    #[inline]
    fn find(&mut self, head: u32) -> Option<usize> {
        let slot = (head >> 2) as usize % RECENT;
        let recent = self.recent[slot] as usize;
        if recent != 0 && self.entries[recent - 1].head == head {
            return Some(recent - 1);
        }
        let index = *self.index.get(&head)?;
        self.recent[slot] = index as u32 + 1;
        Some(index)
    }

    /// Note the code that the entry at `index` was just proved from.
    fn note_code(&mut self, index: usize) {
        let words = self.entries[index].words.iter();
        self.by_line
            .add(index as u32, words.map(|&(physical, _)| physical));
    }

    fn insert(&mut self, entry: CopyLoop) -> usize {
        let index = self.entries.len();
        self.index.insert(entry.head, index);
        self.recent[(entry.head >> 2) as usize % RECENT] = index as u32 + 1;
        self.entries.push(entry);
        self.note_code(index);
        index
    }
}

/// A loop head as last proved, with its qualification state and report row.
pub(super) struct CopyLoop {
    head: u32,
    latch: u32,
    /// The report class of the kernel, which also names the class a mismatch can disable.
    class: &'static str,
    /// The physical address and word of each instruction from the head to the latch.
    words: Vec<(u32, u32)>,
    generation: u64,
    mapping: u64,
    body: Vec<Instruction>,
    kernel: Option<Kernel>,
    /// The domains seen (§1.3), and which was entered last.
    domains: Vec<(Context, Domain)>,
    active: usize,
    since_shadow: u64,
    disabled: bool,
    /// Changed code may have replaced the instructions: prove them again.
    stale: bool,
    row: EntryReport,
}

impl CopyLoop {
    /// The index of the domain of `context`, added if new.
    fn domain(&mut self, context: &Context) -> usize {
        if self
            .domains
            .get(self.active)
            .is_some_and(|(seen, _)| seen == context)
        {
            return self.active;
        }
        self.active = match self.domains.iter().position(|(seen, _)| seen == context) {
            Some(index) => index,
            None => {
                self.domains.push((context.clone(), Domain::default()));
                self.domains.len() - 1
            }
        };
        self.active
    }

    /// Whether the instructions this proof read are still the ones that run.
    fn current(&mut self, machine: &Machine, latch: u32) -> bool {
        if latch != self.latch {
            return false;
        }
        if self.generation == machine.code.generation() && self.mapping == machine.call_guard() {
            return true;
        }
        if self.words.is_empty() {
            // Discovery could not read every instruction: try again under the new code or
            // mapping.
            return false;
        }
        let head = self.latch - 4 * (self.words.len() as u32 - 1);
        if self.generation == machine.code.generation() {
            // Only the mapping changed. Unchanged code at the same physical words is the
            // same loop: check the head's translation, when the words share its page.
            let (first, _) = self.words[0];
            let last = first.wrapping_add(4 * (self.words.len() as u32 - 1));
            let contiguous = self
                .words
                .iter()
                .enumerate()
                .all(|(index, &(physical, _))| physical == first + 4 * index as u32);
            if first & !0xfff == last & !0xfff
                && contiguous
                && machine.library_instruction_address(head) == Some(first)
            {
                self.mapping = machine.call_guard();
                return true;
            }
        }
        let same = self.words.iter().enumerate().all(|(index, &read)| {
            machine.library_instruction(head + 4 * index as u32) == Some(read)
        });
        if same {
            self.generation = machine.code.generation();
            self.mapping = machine.call_guard();
        }
        same
    }
}

/// Recognise the counted byte copy or fill whose body runs from `head` to its backward
/// branch.
fn recognise(head: u32, body: &[Instruction]) -> Option<Kernel> {
    let latch = head.checked_add(4 * (body.len() as u32).checked_sub(1)?)?;
    let Op::Branch(branch) = body.last()?.op else {
        return None;
    };
    if branch.direct(latch) != Some(head) {
        return None;
    }
    let kernel = Kernel::recognise(
        |at| body.get((at.wrapping_sub(head) / 4) as usize),
        head,
        latch,
        branch,
    )?;
    (kernel.byte_copy() || kernel.fill_loop()).then_some(kernel)
}

/// A counted byte-copy or fill loop as the emitter sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemLoop {
    /// Whether it is a fill loop (§2.2) rather than a byte copy (§2.1).
    pub fill: bool,
    /// The test that lets translated code skip entries below break-even, when the loop's
    /// count has a form it can evaluate exactly.
    pub gate: Option<MemLoopGate>,
}

/// The counted byte-copy loop (spec 05b §2.1) or fill loop (§2.2) the instructions from
/// `head` to the backward branch at `latch` form, if any, for the emitter. The runtime
/// proves the instructions again when the loop runs.
pub fn mem_loop(head: u32, latch: u32, word: impl Fn(u32) -> Option<u32>) -> Option<MemLoop> {
    if latch < head || latch - head >= MAX_CODE {
        return None;
    }
    let body = (head..=latch)
        .step_by(4)
        .map(|at| {
            word(at).map(|word| Instruction {
                word,
                op: ppc::lower(word),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    recognise(head, &body).map(|kernel| MemLoop {
        fill: kernel.operation == Operation::Fill,
        gate: kernel.loop_gate(),
    })
}

/// Mark the loops with instructions in the physical 32-byte `line` (all with `None`) to be
/// proved again at their next entry. Returns how many it looked at.
pub(super) fn invalidate(loops: &mut CopyLoops, report: &mut Statistics, line: Option<u32>) -> u64 {
    let mut changed = |entry: &mut CopyLoop| {
        if !entry.stale {
            entry.stale = true;
            if entry.kernel.is_some() {
                *report
                    .fallbacks
                    .entry(Reason::CodeChange.name())
                    .or_default() += 1;
            }
        }
    };
    let Some(line) = line else {
        loops.entries.iter_mut().for_each(changed);
        return loops.entries.len() as u64;
    };
    // A loop marked here notes its code again once it is proved again.
    let owners = loops.by_line.take(line);
    for &index in &owners {
        let entry = &mut loops.entries[index as usize];
        if entry
            .words
            .iter()
            .any(|&(physical, _)| physical & !31 == line)
        {
            changed(entry);
        }
    }
    owners.len() as u64
}

fn count_fallback(row: &mut EntryReport, report: &mut Statistics, reason: Reason) {
    row.other_guest.calls += 1;
    *row.fallbacks.entry(reason.name()).or_default() += 1;
    *report.fallbacks.entry(reason.name()).or_default() += 1;
}

impl Machine {
    /// Spec 05b §2.1 and §2.2: at the head of a byte-copy or fill loop whose backward branch
    /// is at `latch`, with the slice countdown `cd` (positive) and every register in the
    /// machine. Returns the countdown left after running the iterations that fit before it
    /// runs out, with the registers and PC (`head`, or the instruction after `latch` when the
    /// loop is done) as those iterations leave them; or 0, changing nothing, when the loop
    /// goes on as guest code. On a shadow call the iterations run as ordinary guest
    /// instructions.
    pub fn play_copy_loop(&mut self, cd: i32, head: u32, latch: u32) -> i32 {
        let Some(mut library) = self.library.take() else {
            return 0;
        };
        let left = self.copy_loop_call(cd, head, latch, &mut library);
        self.library = Some(library);
        left
    }

    #[cold]
    fn discover_copy_loop(
        &self,
        head: u32,
        latch: u32,
        report: &mut Statistics,
        mut row: EntryReport,
    ) -> CopyLoop {
        let mut words = Vec::new();
        let mut body = Vec::new();
        if latch >= head && latch - head < MAX_CODE {
            for at in (head..=latch).step_by(4) {
                let Some((physical, word)) = self.library_instruction(at) else {
                    break;
                };
                words.push((physical, word));
                body.push(Instruction {
                    word,
                    op: ppc::lower(word),
                });
            }
        }
        let complete = words.len() as u32 == latch.wrapping_sub(head) / 4 + 1;
        let kernel = complete.then(|| recognise(head, &body)).flatten();
        report.candidates += 1;
        let class = kernel.as_ref().map_or("mem_loop", Kernel::loop_class);
        row.family = "play-mem";
        row.class = class;
        row.disabled = false;
        if kernel.is_some() {
            report.recognised_entries += 1;
        } else {
            report.structural_rejections += 1;
        }
        if !complete {
            words.clear();
        }
        CopyLoop {
            head,
            latch,
            class,
            words,
            generation: self.code.generation(),
            mapping: self.call_guard(),
            body,
            kernel,
            domains: Vec::new(),
            active: 0,
            since_shadow: 0,
            disabled: false,
            stale: false,
            row,
        }
    }

    fn copy_loop_call(&mut self, cd: i32, head: u32, latch: u32, library: &mut Library) -> i32 {
        let index = match library.loops.find(head) {
            Some(index) => index,
            None => {
                let entry = self.discover_copy_loop(
                    head,
                    latch,
                    &mut library.report,
                    EntryReport::default(),
                );
                library.loops.insert(entry)
            }
        };
        let entry = &mut library.loops.entries[index];
        if entry.stale || !entry.current(self, latch) {
            if !entry.stale && entry.kernel.is_some() {
                *library
                    .report
                    .fallbacks
                    .entry(Reason::CodeChange.name())
                    .or_default() += 1;
            }
            let row = std::mem::take(&mut entry.row);
            *entry = self.discover_copy_loop(head, latch, &mut library.report, row);
            library.loops.note_code(index);
        }
        let entry = &mut library.loops.entries[index];
        entry.row.calls += 1;
        let Some(kernel) = &entry.kernel else {
            count_fallback(&mut entry.row, &mut library.report, Reason::Structure);
            return 0;
        };
        let plan = &mut library.plan;
        let class = entry.class;
        let prepared = if entry.disabled || library.report.disabled_classes.contains(&class) {
            Err(Reason::Disabled)
        } else if self.coverage.is_some()
            || self.gx_coverage
            || self.force_fallback
            || self.stop_pc.is_some()
            || self.handler_entry.is_some()
        {
            // Requested per-instruction observation runs the guest instructions.
            Err(Reason::Observation)
        } else {
            plan.reset(self);
            plan.trial.cpu.pc = head;
            match u64::try_from(cd) {
                Ok(budget) if budget > 0 => kernel.plan_loop(self, &entry.body, budget, plan),
                _ => Err(Reason::Observation),
            }
        };
        if let Err(reason) = prepared {
            count_fallback(&mut entry.row, &mut library.report, reason);
            return 0;
        }
        let domain = entry.domain(&plan.context);
        let initial = !entry.domains[domain].1.qualified();
        let args = match plan.effects.first() {
            Some(&Effect::Copy {
                effective,
                source_ea,
                ..
            }) => [effective, source_ea, plan.iterations as u32],
            Some(&Effect::Fill { effective, .. }) => {
                let mut value = [0; 4];
                let first = plan.pattern.len().min(4);
                value[..first].copy_from_slice(&plan.pattern[..first]);
                [effective, u32::from_be_bytes(value), plan.iterations as u32]
            }
            _ => unreachable!("a loop plans one copy or fill"),
        };
        if initial
            && entry.domains[domain].1.shadows >= 3
            && entry.domains[domain].1.first == Some(args)
        {
            // Shadowing the same call again cannot qualify the domain.
            entry.row.other_guest.record(plan);
            *entry.row.fallbacks.entry("unseen_domain").or_default() += 1;
            *library.report.fallbacks.entry("unseen_domain").or_default() += 1;
            return 0;
        }
        // The domain names the mapping of both spans (§1.3's relevant context), so a call
        // under a changed translation is in a domain of its own and shadows until that
        // qualifies. Returning to a mapping already qualified needs no shadow: its spans
        // translate as they did when it qualified. Otherwise shadow every 1,024 calls.
        let shadow = initial || entry.since_shadow >= SHADOW_PERIOD - 1;
        if !shadow {
            entry.since_shadow += 1;
            entry.row.native.record(plan);
            let pieces = entry.kernel.as_ref().map_or(&[][..], Kernel::pieces);
            self.publish_copy_loop(plan, pieces);
        } else {
            if initial {
                entry.row.initial_shadow.record(plan);
                *entry.row.fallbacks.entry("unseen_domain").or_default() += 1;
                *library.report.fallbacks.entry("unseen_domain").or_default() += 1;
            } else {
                entry.row.periodic_shadow.record(plan);
            }
            entry.since_shadow = 0;
            let now = self.copy_loop_time(cd);
            if let Some(mismatch) = self.shadow_copy_loop(head, &entry.body, plan) {
                entry.disabled = true;
                entry.row.disabled = true;
                entry.row.shadow_mismatches += 1;
                entry.row.first_mismatch.get_or_insert((now, mismatch));
                let entries = || {
                    library
                        .loops
                        .entries
                        .iter()
                        .filter(|entry| entry.class == class)
                };
                let total = entries().count();
                let mismatched = entries()
                    .filter(|entry| entry.row.shadow_mismatches != 0)
                    .count();
                if mismatched * 100 > total && !library.report.disabled_classes.contains(&class) {
                    library.report.disabled_classes.push(class);
                }
            } else {
                entry.domains[domain].1.agree(args);
                entry.row.shadow_agreements += 1;
            }
        }
        let cycles = u64::from(plan.instructions) * u64::from(self.config.cycles_per_instruction);
        // Each taken loop branch resets the interval. The final
        // iteration that falls through still contributes its whole body.
        let left = cd - cycles as i32;
        #[cfg(feature = "play-layout")]
        {
            self.play_state.reset_cd = if self.cpu.pc == head {
                left
            } else {
                left + (cycles / plan.iterations) as i32
            };
        }
        left
    }

    /// The guest cycle at countdown `cd`, for the report.
    fn copy_loop_time(&self, cd: i32) -> u64 {
        #[cfg(feature = "play-layout")]
        {
            self.play_state.slice_end.wrapping_sub(i64::from(cd) as u64)
        }
        #[cfg(not(feature = "play-layout"))]
        {
            let _ = cd;
            self.time
        }
    }

    /// Validate a copy loop span as `library_span` does, telling a byte whose translation
    /// faults from one that is not plain RAM.
    pub(super) fn copy_loop_span(
        &self,
        context: &mut Vec<(u32, u32, u32)>,
        effective: u32,
        size: u32,
        store: bool,
    ) -> Checked<u32> {
        self.library_span(context, effective, size, store)
            .map_err(|reason| {
                if reason != Reason::Access {
                    return reason;
                }
                let Some(end) = effective.checked_add(size) else {
                    return Reason::Region;
                };
                let faults = (effective & !0xfff..end)
                    .step_by(0x1000)
                    .any(|page| self.translate(page.max(effective), false, store).is_err());
                if faults {
                    Reason::Fault
                } else {
                    Reason::Region
                }
            })
    }

    /// Validate a fill loop's span as `copy_loop_span` does a store span, except that pending
    /// GX copies may lie under it: the fill resolves them as its stores would.
    pub(super) fn fill_loop_span(
        &self,
        context: &mut Vec<(u32, u32, u32)>,
        effective: u32,
        size: u32,
    ) -> Checked<u32> {
        match self.library_ram_span(context, effective, size, true) {
            Ok(physical) => Ok(physical),
            Err(_) => self.copy_loop_span(context, effective, size, true),
        }
    }

    /// Make the planned stores. `pieces` are a fill loop's stores of one iteration.
    fn publish_copy_loop(&mut self, plan: &Plan, pieces: &[(u16, u8)]) {
        match plan.effects.first() {
            Some(&Effect::Copy {
                source,
                physical,
                size,
                descending,
                ..
            }) => self.copy_loop_store(source, physical, size, descending),
            Some(&Effect::Fill {
                physical,
                size,
                descending,
                ..
            }) => self.fill_loop_store(physical, size, &plan.pattern, pieces, descending),
            _ => {}
        }
        self.cpu.gpr = plan.trial.cpu.gpr;
        self.cpu.cr = plan.trial.cpu.cr;
        self.cpu.ctr = plan.trial.cpu.ctr;
        self.cpu.xer = plan.trial.cpu.xer;
        self.cpu.pc = plan.trial.cpu.pc;
    }

    /// Run the planned iterations as ordinary guest instructions and compare them with the
    /// plan. The machine is then as ordinary execution leaves it.
    fn shadow_copy_loop(
        &mut self,
        head: u32,
        body: &[Instruction],
        plan: &Plan,
    ) -> Option<&'static str> {
        let mut predicted = self.cpu.clone();
        copy_trial_registers(&mut predicted, &plan.trial.cpu);
        let mut expected = Vec::new();
        for effect in &plan.effects {
            match *effect {
                Effect::Copy {
                    source,
                    physical,
                    size,
                    ..
                } => {
                    let Some(bytes) = self.ram_backing(source, size as usize) else {
                        return Some("ram");
                    };
                    expected.push((physical, bytes.to_vec()));
                }
                Effect::Fill { physical, size, .. } => {
                    let bytes = plan.pattern.iter().copied().cycle().take(size as usize);
                    expected.push((physical, bytes.collect()));
                }
            }
        }
        let mut reservation = self.reservation;
        for (physical, bytes) in &expected {
            crate::memory::clear_reservation(&mut reservation, *physical, bytes.len());
        }
        let mut events = Vec::new();
        self.cpu.pc = head;
        for _ in 0..plan.instructions {
            let pc = self.cpu.pc;
            let Some(ins) = body.get((pc.wrapping_sub(head) / 4) as usize) else {
                return Some("control_flow");
            };
            let result = ppc::evaluate(
                &mut Shadow {
                    machine: self,
                    events: &mut events,
                },
                &ins.op,
            );
            if let Err(error) = result {
                // The plan checked every byte this loop accesses.
                self.set_stop(crate::Stop::Fatal(format!(
                    "{} at {head:#010x}: {error:?} at {pc:#010x} after its span checked",
                    plan.effects.first().map_or("loop", |effect| match effect {
                        Effect::Fill { .. } => "fill loop",
                        _ => "byte copy loop",
                    })
                )));
                return Some("fault");
            }
        }
        if !self.shadow_effects_match(&plan.effects, &expected, &events) {
            return Some("ordered_effects");
        }
        if self.cpu != predicted {
            return Some("registers");
        }
        if self.reservation != reservation {
            return Some("reservation");
        }
        if expected
            .iter()
            .any(|(physical, bytes)| self.ram_backing(*physical, bytes.len()) != Some(bytes))
        {
            return Some("ram");
        }
        None
    }
}
