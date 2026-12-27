use alchemii_disc::{Dol, Metadata, Rel, Section};
use alchemii_ppc::{Alu, Op, Special, Target, TransferKind, Value, lower, never_valid};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, VecDeque};

// Evidence for a discovered instruction slot (spec 01 section 6, 05 section 3.1 item 1).
const ENTRY: u16 = 1;
const BRANCH: u16 = 2;
const RELOCATION: u16 = 4;
const POINTER: u16 = 8;
const TABLE: u16 = 16;
const FLOW: u16 = 32;
const CALL: u16 = 64;
// An address that code builds and hands on as code.
const CONSTRUCTED: u16 = 128;
// A function start found by the gap sweep.
const SWEPT: u16 = 256;
// A candidate that landed inside code already found: an extra entry of that function.
const EXTRA: u16 = 512;
// How far apart the two halves of a constructed address, and its use, may be.
const CONSTRUCT_WINDOW: usize = 12;
const NOP: u32 = 0x6000_0000;

pub const REGION_BLOCK_BITS: u32 = 5;
pub const PLAY_REGION_BLOCK_BITS: u32 = 6;
// A bounded neighborhood keeps local switch lowering independent of distant functions.
pub const PLAY_SWITCH_WORDS: usize = 32;

pub fn region_bits(play: bool) -> u32 {
    if play {
        PLAY_REGION_BLOCK_BITS
    } else {
        REGION_BLOCK_BITS
    }
}
const MAX_BLOCK_INSNS: usize = 64;
const MAX_INSNS_PER_REGION: usize = 256;
const MAX_PLAY_INSNS_PER_REGION: usize = 1500;
// Spec 06 §4: keep Wasm Play v2 regions bounded so browser optimising tiers compile
// every hot function and Liftoff host frames stay small. A loop cut between two regions
// pays a tail call on every pass, so blocks are as many as native allows.
const MAX_WASM_PLAY_INSNS_PER_REGION: usize = 512;
const MAX_SPAN_SLOTS: usize = 0x7fff;

pub struct Region<'a> {
    /// The executable it was linked with: 0 for the main executable and the modules, then the
    /// others in `Metadata::executables` order. They share load addresses.
    pub image: usize,
    /// 0 in every executable.
    pub module: u32,
    pub section: Section,
    pub bytes: &'a [u8],
    pub relocs: Vec<&'a alchemii_disc::Relocation>,
    pub unresolved: Option<u32>,
    pub entry_points: Vec<u32>,
}

impl Region<'_> {
    fn slot(&self, offset: u32) -> Option<usize> {
        (offset.is_multiple_of(4) && offset as usize / 4 < self.bytes.len() / 4)
            .then_some(offset as usize / 4)
    }

    /// Leaves only these instructions of an executable's section.
    fn keep(&mut self, slots: std::ops::Range<usize>) {
        let bytes = slots.start * 4..slots.end * 4;
        let start = bytes.start as u32;
        self.section.file_offset += start;
        self.section.address = self.section.address.map(|address| address + start);
        self.section.size = bytes.len() as u32;
        self.bytes = &self.bytes[bytes];
        self.entry_points = self
            .entry_points
            .iter()
            .filter_map(|entry| entry.checked_sub(start))
            .collect();
    }

    fn word(&self, slot: usize) -> u32 {
        u32::from_be_bytes(
            self.bytes[slot * 4..slot * 4 + 4]
                .try_into()
                .expect("fixed-width slice"),
        )
    }
}

pub fn regions(disc: &Metadata) -> Vec<Region<'_>> {
    let mut regions = Vec::new();
    add_executable(&mut regions, 0, &disc.dol, &disc.dol_bytes);
    for (index, code) in code_in_data(&disc.dol, &disc.dol_bytes, &regions) {
        regions[index].keep(code);
    }
    for (_, rel, bytes) in &disc.modules {
        for section in rel
            .sections
            .iter()
            .filter(|s| s.executable && s.file_offset != 0 && s.size != 0)
        {
            let mut relocs: Vec<_> = rel
                .relocations
                .iter()
                .filter(|r| r.source_section as usize == section.index)
                .collect();
            relocs.sort_by_key(|r| r.offset);
            regions.push(Region {
                image: 0,
                module: rel.id,
                section: *section,
                bytes: section.bytes(bytes).expect("validated REL section"),
                relocs,
                unresolved: (rel.entries[2].0 as usize == section.index && rel.entries[2].0 != 0)
                    .then_some(rel.entries[2].1),
                entry_points: rel
                    .entries
                    .iter()
                    .filter(|&&(index, _)| index != 0 && index as usize == section.index)
                    .map(|&(_, offset)| offset)
                    .collect(),
            });
        }
    }
    for (index, (_, dol, bytes)) in disc.executables.iter().enumerate() {
        add_executable(&mut regions, index + 1, dol, bytes);
    }
    regions
}

/// Where the code is in each region that is a data slot of the executable, in instructions.
/// Variables share those sections with it (spec 03h section 3.1), and a section whose bytes
/// change is not bound to its translation.
fn code_in_data(
    dol: &Dol,
    file: &[u8],
    regions: &[Region<'_>],
) -> Vec<(usize, std::ops::Range<usize>)> {
    if !regions.iter().any(|region| region.section.index >= 7) {
        return Vec::new();
    }
    let found = discover_image(dol, file, &[], regions, &[]);
    found
        .marks
        .iter()
        .enumerate()
        .filter(|(index, _)| regions[*index].section.index >= 7)
        .map(|(index, marks)| (index, densest(marks)))
        .collect()
}

/// The range with the most marked slots after taking away its unmarked ones: stray marks in
/// data do not extend it, and tables between functions do not end it.
fn densest(marks: &[u16]) -> std::ops::Range<usize> {
    let (mut best, mut best_sum) = (0..0, 0i64);
    let (mut start, mut sum) = (0, 0i64);
    for (slot, &mark) in marks.iter().enumerate() {
        sum += if mark == 0 { -1 } else { 1 };
        if sum <= 0 {
            (start, sum) = (slot + 1, 0);
        } else if sum > best_sum {
            (best, best_sum) = (start..slot + 1, sum);
        }
    }
    best
}

/// The bits of an address that name a place in memory, not how it is reached.
const PHYSICAL: u32 = 0x3fff_ffff;

fn add_executable<'a>(regions: &mut Vec<Region<'a>>, image: usize, dol: &Dol, file: &'a [u8]) {
    for section in dol.sections.iter().filter(|s| s.executable) {
        let bytes = section.bytes(file).expect("validated DOL section");
        // Binding goes by content, so a section two executables share needs one translation.
        if regions
            .iter()
            .any(|r| r.module == 0 && r.section.address == section.address && r.bytes == bytes)
        {
            continue;
        }
        regions.push(Region {
            image,
            module: 0,
            section: *section,
            bytes,
            relocs: Vec::new(),
            unresolved: None,
            // The Wii Menu starts at a physical address (spec 03h section 3.3).
            entry_points: (dol.entry & PHYSICAL)
                .checked_sub(section.address.expect("DOL section has a load address") & PHYSICAL)
                .into_iter()
                .collect(),
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Word {
    Unknown,
    Code,
    // Rejected candidate code, or literal data after a call.
    Data,
    // Touched by the candidate decode in progress.
    Trial,
}

/// Spec 05 section 3.1 item 1: what discovery found, per game.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Report {
    pub functions: u64,
    pub confirmed_instructions: u64,
    pub candidate_instructions: u64,
    pub accepted_candidates: u64,
    pub rejected_candidates: u64,
    pub rejected_words: u64,
    pub swept_functions: u64,
    pub swept_instructions: u64,
    pub inline_data_words: u64,
    #[serde(default)]
    pub learned_roots: u64,
    #[serde(default)]
    pub learned_unmatched: u64,
}

impl Report {
    fn add(&mut self, other: &Self) {
        self.functions += other.functions;
        self.confirmed_instructions += other.confirmed_instructions;
        self.candidate_instructions += other.candidate_instructions;
        self.accepted_candidates += other.accepted_candidates;
        self.rejected_candidates += other.rejected_candidates;
        self.rejected_words += other.rejected_words;
        self.swept_functions += other.swept_functions;
        self.swept_instructions += other.swept_instructions;
        self.inline_data_words += other.inline_data_words;
        self.learned_roots += other.learned_roots;
        self.learned_unmatched += other.learned_unmatched;
    }
}

#[derive(Serialize, Deserialize)]
pub struct Discovered {
    pub marks: Vec<Vec<u16>>,
    pub report: Report,
}

// What one instruction leads to.
#[derive(Default)]
struct Step {
    // Branch targets and the next instruction: part of the same function.
    local: Vec<(usize, usize, u16)>,
    // Call targets and jump-table entries: functions or entries of their own.
    remote: Vec<(usize, usize, u16)>,
    // Literal data after a call that jumps over it.
    inline: Option<std::ops::Range<usize>>,
}

struct Discovery<'a> {
    regions: &'a [Region<'a>],
    marks: Vec<Vec<u16>>,
    words: Vec<Vec<Word>>,
    pending: VecDeque<(usize, usize)>,
    candidates: VecDeque<(usize, usize, u16)>,
    sections: BTreeMap<(u32, usize), usize>,
    executable: Vec<(u32, usize)>,
    data: Vec<(u32, &'a [u8])>,
    report: Report,
}

// The register an operation writes, as far as constant tracking needs to know.
fn written_register(op: &Op) -> Option<u8> {
    match *op {
        Op::Assign(op) => Some(op.dst),
        Op::Rotate { dst, .. } => Some(dst),
        Op::Memory(op) if !op.store => Some(op.register),
        Op::Special {
            reg, write: false, ..
        } => Some(reg),
        _ => None,
    }
}

fn constant(known: &[Option<u32>; 32], value: Value) -> Option<u32> {
    match value {
        Value::Reg(reg) => known[reg as usize],
        Value::Imm(value) => Some(value),
        Value::Carry => None,
    }
}

// Whether `op` hands register `reg` on as a code address: moved to LR or CTR, stored as a
// word, or passed to a call in an argument register.
fn hands_on(op: &Op, reg: u8) -> bool {
    match *op {
        Op::Special {
            reg: source,
            special: Special::Spr(8 | 9),
            write: true,
        } => source == reg,
        Op::Memory(op) => {
            op.store && op.register == reg && matches!(op.kind, TransferKind::Unsigned(4))
        }
        Op::Branch(branch) => branch.link && (3..=10).contains(&reg),
        _ => false,
    }
}

impl<'a> Discovery<'a> {
    fn new(dol: &Dol, file: &'a [u8], regions: &'a [Region<'a>]) -> Self {
        let sections = regions
            .iter()
            .enumerate()
            .map(|(index, r)| ((r.module, r.section.index), index))
            .collect();
        let mut executable: Vec<_> = regions
            .iter()
            .enumerate()
            .filter_map(|(index, r)| Some((r.section.address?, index)))
            .collect();
        executable.sort_unstable();
        let data = dol
            .data_sections()
            .map(|s| {
                (
                    s.address.expect("DOL section has a load address"),
                    s.bytes(file).expect("validated DOL section"),
                )
            })
            .collect();
        Self {
            marks: regions.iter().map(|r| vec![0; r.bytes.len() / 4]).collect(),
            words: regions
                .iter()
                .map(|r| vec![Word::Unknown; r.bytes.len() / 4])
                .collect(),
            pending: VecDeque::new(),
            candidates: VecDeque::new(),
            sections,
            executable,
            data,
            regions,
            report: Report::default(),
        }
    }

    // Confirmed code: decoded without validity checks.
    fn confirm(&mut self, region: usize, slot: usize, reason: u16) {
        if self.words[region][slot] != Word::Code {
            self.words[region][slot] = Word::Code;
            self.pending.push_back((region, slot));
        }
        self.marks[region][slot] |= reason;
    }

    fn locate(&self, address: u32) -> Option<(usize, usize)> {
        let point = self
            .executable
            .partition_point(|(base, _)| *base <= address);
        let &(base, region) = self.executable.get(point.checked_sub(1)?)?;
        let slot = self.regions[region].slot(address - base)?;
        Some((region, slot))
    }

    fn candidate_address(&mut self, address: u32, reason: u16) {
        if let Some((region, slot)) = self.locate(address) {
            self.candidates.push_back((region, slot, reason));
        }
    }

    fn seed(&mut self, modules: &[(String, Rel, Vec<u8>)]) {
        for (index, region) in self.regions.iter().enumerate() {
            for &offset in &region.entry_points {
                if let Some(slot) = region.slot(offset) {
                    self.confirm(index, slot, ENTRY);
                }
            }
        }
        for (_, module, _) in modules {
            for rel in &module.relocations {
                if let Some((region, slot)) = self.relocation_target(rel) {
                    self.candidates.push_back((region, slot, RELOCATION));
                }
            }
        }
        for index in 0..self.data.len() {
            let (_, data) = self.data[index];
            for word in data.as_chunks::<4>().0.iter() {
                self.candidate_address(u32::from_be_bytes(*word), POINTER);
            }
        }
    }

    fn relocation_target(&self, rel: &alchemii_disc::Relocation) -> Option<(usize, usize)> {
        if rel.target_module == 0 {
            self.locate(rel.addend)
        } else {
            let &index = self
                .sections
                .get(&(rel.target_module, rel.target_section as usize))?;
            Some((index, self.regions[index].slot(rel.addend)?))
        }
    }

    fn jump_table(&self, region: usize, slot: usize) -> Vec<(usize, usize)> {
        let words = &self.regions[region];
        let mut known = [None::<u32>; 32];
        let mut indexed = [None::<u32>; 32];
        let mut table = None;
        for at in slot.saturating_sub(12)..slot {
            match lower(words.word(at)) {
                Op::Assign(op) if matches!(op.op, Alu::Add | Alu::Or) => {
                    known[op.dst as usize] = constant(&known, op.a)
                        .zip(constant(&known, op.b))
                        .map(|(a, b)| {
                            if op.op == Alu::Or {
                                a | b
                            } else {
                                a.wrapping_add(b)
                            }
                        });
                    indexed[op.dst as usize] = None;
                }
                Op::Assign(op) => {
                    known[op.dst as usize] = None;
                    indexed[op.dst as usize] = None;
                }
                Op::Memory(op) if !op.store => {
                    known[op.register as usize] = None;
                    indexed[op.register as usize] = if matches!(op.kind, TransferKind::Unsigned(4))
                        && matches!(op.address.offset, Value::Reg(_))
                    {
                        op.address.base.and_then(|r| known[r as usize])
                    } else {
                        None
                    };
                }
                Op::Special {
                    reg,
                    special: Special::Spr(9),
                    write: true,
                } => table = indexed[reg as usize],
                Op::Branch(_) => {
                    known.fill(None);
                    indexed.fill(None);
                    table = None;
                }
                _ => {}
            }
        }
        let Some(table) = table else {
            return Vec::new();
        };
        // Recognize absolute tables in a data section and in a non-reachable text tail.
        let data = self
            .data
            .iter()
            .find_map(|(base, bytes)| bytes.get(table.checked_sub(*base)? as usize..))
            .or_else(|| {
                self.locate(table)
                    .map(|(index, slot)| &self.regions[index].bytes[slot * 4..])
            });
        let Some(data) = data else {
            return Vec::new();
        };
        let entries: Vec<_> = data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_be_bytes(*word))
            .map_while(|address| self.locate(address))
            .collect();
        if entries.len() >= 2 {
            entries
        } else {
            Vec::new()
        }
    }

    // A call over literal data: the target starts with `mflr rX` and soon loads through rX.
    fn jumps_over_data(&self, region: usize, slot: usize, target: usize) -> bool {
        let r = &self.regions[region];
        if target <= slot + 1 || target >= r.bytes.len() / 4 {
            return false;
        }
        let Op::Special {
            reg,
            special: Special::Spr(8),
            write: false,
        } = lower(r.word(target))
        else {
            return false;
        };
        for at in target + 1..(target + 6).min(r.bytes.len() / 4) {
            let op = lower(r.word(at));
            if let Op::Memory(transfer) = op
                && !transfer.store
                && transfer.address.base == Some(reg)
            {
                return true;
            }
            if written_register(&op) == Some(reg) || matches!(op, Op::Branch(_)) {
                return false;
            }
        }
        false
    }

    fn step(&self, region: usize, slot: usize) -> Step {
        let r = &self.regions[region];
        let offset = (slot * 4) as u32;
        let address = r.section.address.unwrap_or(0).wrapping_add(offset);
        let mut step = Step::default();
        let fallthrough = match lower(r.word(slot)) {
            Op::Branch(branch) => {
                let relocation = r
                    .relocs
                    .binary_search_by_key(&offset, |rel| rel.offset)
                    .ok()
                    .map(|i| r.relocs[i])
                    .filter(|rel| matches!(rel.kind, 2 | 7..=13));
                let call = branch.link && !matches!(branch.target, Target::Relative(4));
                let reason = if call { BRANCH | CALL } else { BRANCH };
                let target = if let Some(rel) = relocation {
                    self.relocation_target(rel)
                } else {
                    match branch.target {
                        Target::Count => {
                            for (index, entry) in self.jump_table(region, slot) {
                                step.remote.push((index, entry, TABLE));
                            }
                            None
                        }
                        Target::Link => None,
                        _ if r.module == 0 => {
                            self.locate(branch.direct(address).expect("direct branch target"))
                        }
                        Target::Relative(delta) => r
                            .slot(offset.wrapping_add_signed(delta))
                            .map(|target| (region, target)),
                        Target::Absolute(addr) => self.locate(addr),
                    }
                };
                let mut over_data = false;
                if let Some((index, target)) = target {
                    if call {
                        over_data = index == region && self.jumps_over_data(region, slot, target);
                        if over_data {
                            step.inline = Some(slot + 1..target);
                        }
                        step.remote.push((index, target, reason));
                    } else if index == region {
                        step.local.push((index, target, reason));
                    } else {
                        step.remote.push((index, target, reason));
                    }
                }
                !over_data && (branch.link || branch.options & 20 != 20)
            }
            Op::ReturnFromInterrupt | Op::Illegal | Op::Unsupported(_) => false,
            _ => true,
        };
        if fallthrough && slot + 1 < r.bytes.len() / 4 {
            step.local.push((region, slot + 1, FLOW));
        }
        step
    }

    // Entry points a run reached in the fallback: code, since it ran.
    fn learn(&mut self, learned: &[alchemii_runtime::LearnedEntry]) {
        let hashes: Vec<_> = self
            .regions
            .iter()
            .map(|region| alchemii_runtime::section_sha256(region.bytes))
            .collect();
        for entry in learned {
            let found = self.regions.iter().enumerate().find(|(index, region)| {
                region.module == entry.module
                    && region.section.index == usize::from(entry.section)
                    && hashes[*index] == entry.section_sha256
            });
            if let Some((index, slot)) =
                found.and_then(|(index, region)| Some((index, region.slot(entry.offset)?)))
            {
                self.confirm(index, slot, BRANCH);
                self.report.learned_roots += 1;
            }
        }
    }

    fn mark_inline(&mut self, region: usize, range: std::ops::Range<usize>) {
        for slot in range {
            if self.words[region][slot] == Word::Unknown {
                self.words[region][slot] = Word::Data;
                self.report.inline_data_words += 1;
            }
        }
    }

    fn follow(&mut self) {
        while let Some((region, slot)) = self.pending.pop_front() {
            let step = self.step(region, slot);
            if let Some(range) = step.inline {
                self.mark_inline(region, range);
            }
            for (index, target, reason) in step.local {
                self.confirm(index, target, reason);
            }
            for (index, target, reason) in step.remote {
                if reason == TABLE {
                    self.candidates.push_back((index, target, reason));
                } else {
                    self.confirm(index, target, reason);
                }
            }
        }
    }

    // Addresses built with `lis` and `addi`/`ori` at `slot` and handed on as code, in the main
    // executable (modules are covered by their relocations).
    fn constructed_at(&self, region: usize, slot: usize, out: &mut Vec<u32>) {
        let r = &self.regions[region];
        if r.module != 0 {
            return;
        }
        let Op::Assign(high) = lower(r.word(slot)) else {
            return;
        };
        if high.op != Alu::Add || high.a != Value::Imm(0) || !matches!(high.b, Value::Imm(_)) {
            return;
        }
        let mut known = [None::<u32>; 32];
        known[high.dst as usize] = constant(&known, high.b);
        // Registers holding a complete address, and where they were completed.
        let mut complete = Vec::<(u8, u32, usize)>::new();
        let end = (slot + 1 + 2 * CONSTRUCT_WINDOW).min(r.bytes.len() / 4);
        // `at` also addresses the section's instruction words.
        #[allow(clippy::needless_range_loop)]
        for at in slot + 1..end {
            if self.words[region][at] != Word::Code {
                break;
            }
            let next = lower(r.word(at));
            if let Some(&(_, value, _)) = complete.iter().find(|&&(reg, _, _)| hands_on(&next, reg))
            {
                out.push(value);
            }
            if let Some(dst) = written_register(&next) {
                complete.retain(|&(reg, _, _)| reg != dst);
                known[dst as usize] = match next {
                    Op::Assign(op)
                        if matches!(op.op, Alu::Add | Alu::Or)
                            && op.a != Value::Imm(0)
                            && !op.carry_in =>
                    {
                        let value =
                            constant(&known, op.a)
                                .zip(constant(&known, op.b))
                                .map(|(a, b)| {
                                    if op.op == Alu::Or {
                                        a | b
                                    } else {
                                        a.wrapping_add(b)
                                    }
                                });
                        if let Some(value) = value
                            && at - slot <= CONSTRUCT_WINDOW
                        {
                            complete.push((dst, value, at));
                        }
                        value
                    }
                    _ => None,
                };
            }
            complete.retain(|&(_, _, done)| at - done < CONSTRUCT_WINDOW);
            let stop = match next {
                Op::Branch(branch) => !branch.link && branch.options & 20 == 20,
                Op::ReturnFromInterrupt | Op::Illegal => true,
                _ => false,
            };
            if stop || (complete.is_empty() && known.iter().all(Option::is_none)) {
                break;
            }
        }
    }

    fn queue_constructed(&mut self, slots: impl IntoIterator<Item = (usize, usize)>) {
        let mut found = Vec::new();
        for (region, slot) in slots {
            self.constructed_at(region, slot, &mut found);
        }
        for address in found {
            if address.is_multiple_of(4) {
                self.candidate_address(address, CONSTRUCTED);
            }
        }
    }

    // Decodes a candidate function from `slot`. It is rejected as data, with every word it
    // touched, if the decode reaches a word that is never an instruction or that was rejected;
    // the decode stops at code already found. Returns the instructions it added.
    fn try_candidate(&mut self, region: usize, slot: usize, reason: u16) -> usize {
        match self.words[region][slot] {
            Word::Code => {
                // A table entry stays a case block of its function.
                self.marks[region][slot] |= EXTRA | (reason & TABLE);
                return 0;
            }
            Word::Data | Word::Trial => return 0,
            Word::Unknown => {}
        }
        let mut touched = Vec::new();
        let mut evidence = Vec::new();
        let mut remote = Vec::new();
        let mut inline = Vec::new();
        let mut stack = vec![(region, slot, reason)];
        let mut rejected = false;
        while let Some((r, s, why)) = stack.pop() {
            match self.words[r][s] {
                Word::Code => {
                    if why & BRANCH != 0 {
                        evidence.push((r, s, EXTRA));
                    }
                    continue;
                }
                Word::Trial => {
                    evidence.push((r, s, why));
                    continue;
                }
                Word::Data => {
                    rejected = true;
                    break;
                }
                Word::Unknown => {}
            }
            self.words[r][s] = Word::Trial;
            touched.push((r, s));
            if never_valid(self.regions[r].word(s)) {
                rejected = true;
                break;
            }
            evidence.push((r, s, why));
            let step = self.step(r, s);
            if let Some(range) = step.inline {
                inline.push((r, range));
            }
            stack.extend(step.local);
            remote.extend(step.remote);
        }
        if rejected {
            for &(r, s) in &touched {
                self.words[r][s] = Word::Data;
            }
            self.report.rejected_candidates += 1;
            self.report.rejected_words += touched.len() as u64;
            return 0;
        }
        for &(r, s) in &touched {
            self.words[r][s] = Word::Code;
        }
        for (r, s, why) in evidence {
            self.marks[r][s] |= why;
        }
        for (r, range) in inline {
            self.mark_inline(r, range);
        }
        self.candidates.extend(remote);
        self.queue_constructed(touched.iter().copied());
        self.report.accepted_candidates += 1;
        self.report.candidate_instructions += touched.len() as u64;
        touched.len()
    }

    fn try_candidates(&mut self) {
        while let Some((region, slot, reason)) = self.candidates.pop_front() {
            self.try_candidate(region, slot, reason);
        }
    }

    // Every word not yet covered, not a `nop` and not rejected, as a candidate start, until a
    // round finds nothing new.
    fn sweep(&mut self) {
        loop {
            let mut found = false;
            for region in 0..self.regions.len() {
                for slot in 0..self.words[region].len() {
                    if self.words[region][slot] != Word::Unknown
                        || self.regions[region].word(slot) == NOP
                    {
                        continue;
                    }
                    let added = self.try_candidate(region, slot, SWEPT);
                    if added != 0 {
                        found = true;
                        self.report.swept_functions += 1;
                        self.report.swept_instructions += added as u64;
                        self.try_candidates();
                    }
                }
            }
            if !found {
                break;
            }
        }
    }
}

pub fn discover(
    disc: &Metadata,
    regions: &[Region<'_>],
    learned: &[alchemii_runtime::LearnedEntry],
) -> Discovered {
    let main = (&disc.dol, &disc.dol_bytes, &disc.modules[..]);
    let others = disc
        .executables
        .iter()
        .map(|(_, dol, bytes)| (dol, bytes, &[][..]));
    let mut all = Discovered {
        marks: Vec::with_capacity(regions.len()),
        report: Report::default(),
    };
    // One executable at a time: an address means something else in each.
    for (image, (dol, bytes, modules)) in std::iter::once(main).chain(others).enumerate() {
        let first = regions.partition_point(|r| r.image < image);
        let end = regions.partition_point(|r| r.image <= image);
        let found = discover_image(dol, bytes, modules, &regions[first..end], learned);
        all.marks.extend(found.marks);
        all.report.add(&found.report);
    }
    all.report.learned_unmatched = (learned.len() as u64).saturating_sub(all.report.learned_roots);
    all
}

fn discover_image<'a>(
    dol: &Dol,
    file: &'a [u8],
    modules: &[(String, Rel, Vec<u8>)],
    regions: &'a [Region<'a>],
    learned: &[alchemii_runtime::LearnedEntry],
) -> Discovered {
    let mut discovery = Discovery::new(dol, file, regions);
    discovery.seed(modules);
    discovery.learn(learned);
    discovery.follow();
    let confirmed: Vec<_> = discovery
        .words
        .iter()
        .enumerate()
        .flat_map(|(region, words)| {
            words
                .iter()
                .enumerate()
                .filter(|&(_, &word)| word == Word::Code)
                .map(move |(slot, _)| (region, slot))
        })
        .collect();
    discovery.report.confirmed_instructions = confirmed.len() as u64;
    discovery.queue_constructed(confirmed);
    discovery.try_candidates();
    discovery.sweep();
    let Discovery {
        marks, mut report, ..
    } = discovery;
    report.functions = marks
        .iter()
        .flatten()
        .filter(|&&mark| {
            mark & (ENTRY | CALL | RELOCATION) != 0
                || (mark & (POINTER | CONSTRUCTED | SWEPT) != 0 && mark & TABLE == 0)
        })
        .count() as u64;
    Discovered { marks, report }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Stats {
    pub discovered_instructions: u64,
    pub invalid_encodings: u64,
    pub unsupported_instructions: u64,
    pub unsupported_mnemonics: std::collections::BTreeMap<String, u64>,
    pub executable_bytes: u64,
    pub uncovered_executable_bytes: u64,
    pub decoded_instructions: u64,
    pub entry: u64,
    pub branch: u64,
    pub relocation: u64,
    pub data_pointer: u64,
    pub jump_table: u64,
    #[serde(default)]
    pub constructed: u64,
    #[serde(default)]
    pub swept: u64,
    pub invalid: Vec<Diagnostic>,
    pub unsupported: Vec<Diagnostic>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Diagnostic {
    pub module: u32,
    pub section: usize,
    pub address: u32,
    pub word: u32,
    pub instruction: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Instruction {
    pub op: Op,
    pub word: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RegionBlock {
    /// Region capacity alone prevented including this successor.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub split_branch: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub split_fallthrough: bool,
    /// Byte offset from the first block of the enclosing `CompiledRegion`.
    pub offset: u32,
    pub insns: Vec<Instruction>,
    /// True if all instructions (except possibly the trailing branch) are open-coded batchable.
    pub fast: bool,
    /// Internal target block index for a non-link direct branch within the same region.
    pub branch_target: Option<u8>,
    /// Internal fallthrough block index (`block_idx + 1`) within the same region.
    pub fallthrough_target: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CompiledRegion {
    pub blocks: Vec<RegionBlock>,
    /// Validated reducible loops `(header_block, tail_block)` inclusive.
    pub loops: Vec<(u8, u8)>,
    /// Total byte span from start of block 0 to end of last block.
    pub span_bytes: u32,
}

impl CompiledRegion {
    pub fn instruction_count(&self) -> usize {
        self.blocks.iter().map(|b| b.insns.len()).sum()
    }
}

fn default_region_bits() -> u32 {
    REGION_BLOCK_BITS
}
fn default_region_width(bits: &u32) -> bool {
    *bits == REGION_BLOCK_BITS
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Program {
    #[serde(
        default = "default_region_bits",
        skip_serializing_if = "default_region_width"
    )]
    pub region_bits: u32,
    pub regions: Vec<Vec<u32>>,
    pub compiled: Vec<CompiledRegion>,
    pub stats: Stats,
}

pub fn can_batch_op(op: &Op) -> bool {
    match op {
        Op::Noop { supervisor: false }
        | Op::Assign(_)
        | Op::Compare { .. }
        | Op::Rotate { .. }
        | Op::CrBit { .. }
        | Op::CrField { .. }
        | Op::Float(_) => true,
        Op::Special {
            special: Special::Spr(268 | 269),
            write: false,
            ..
        } => true,
        Op::Special { special, .. } => matches!(
            special,
            Special::Spr(1 | 8 | 9)
                | Special::Cr
                | Special::CrMask(_)
                | Special::XerToCr(_)
                | Special::Msr
        ),
        Op::Memory(transfer) => {
            matches!(
                transfer.kind,
                TransferKind::Unsigned(_)
                    | TransferKind::Reverse(_)
                    | TransferKind::SignedHalf
                    | TransferKind::Float(_)
                    | TransferKind::FloatInteger
                    | TransferKind::Quantized { .. }
            ) || (transfer.kind == TransferKind::Multiple
                && (transfer.store
                    || !transfer
                        .address
                        .base
                        .is_some_and(|base| base >= transfer.register)))
        }
        _ => false,
    }
}

pub fn is_control_exit(op: &Op) -> bool {
    matches!(
        op,
        Op::ReturnFromInterrupt
            | Op::InstructionSync
            | Op::Trap { .. }
            | Op::Cache {
                kind: alchemii_ppc::Cache::InvalidateInstruction,
                ..
            }
            | Op::Special {
                write: true,
                special: Special::Msr,
                ..
            }
            | Op::SystemCall
            | Op::Illegal
            | Op::Unsupported(_)
    ) || matches!(op, Op::Special {
        write: true,
        special: Special::Spr(register),
        ..
    } if !matches!(register, 1 | 8 | 9))
}

struct RawBlock {
    start_slot: usize,
    insns: Vec<Instruction>,
    fast: bool,
    is_func_entry: bool,
    falls_through: bool,
    direct_branch_slot: Option<usize>,
    is_call: bool,
    is_bl_next: bool,
}

impl RawBlock {
    fn end_slot(&self) -> usize {
        self.start_slot + self.insns.len()
    }
}

fn raw_block_ends_control(op: &Op) -> bool {
    matches!(op, Op::Branch(_)) || is_control_exit(op) || matches!(op, Op::Cache { .. })
}

/// What the game's linker makes of the instruction at `offset`, if the disc tells: `None`
/// without a relocation, `Some(None)` if the result depends on where a module is loaded or a
/// relocation is not one of the usual fields.
fn relocated(region: &Region<'_>, word: u32, offset: u32) -> Option<Option<Instruction>> {
    let first = region
        .relocs
        .partition_point(|rel| rel.offset.saturating_add(4) <= offset);
    let mut reaching = region.relocs[first..]
        .iter()
        .take_while(|rel| rel.offset < offset + 4)
        .map(|rel| alchemii_runtime::Relocation {
            offset: rel.offset,
            kind: rel.kind,
            target_module: rel.target_module,
            target_section: rel.target_section,
            addend: rel.addend,
        })
        .filter(|rel| rel.offset + rel.width() as u32 > offset);
    let rel = reaching.next()?;
    if reaching.next().is_some() || rel.target_module != 0 {
        return Some(None);
    }
    let op = lower(word);
    Some(match (rel.kind, op) {
        (3..=6, Op::Branch(_)) => None,
        (3..=6, _) if rel.offset == offset + 2 => {
            let word = word & !rel.mask() | rel.encode(rel.addend, 0);
            Some(Instruction {
                op: lower(word),
                word,
            })
        }
        // The word depends on where the module is loaded, but the target does not. A section
        // with a branch out of reach does not bind.
        (2 | 7..=13, Op::Branch(mut branch))
            if rel.offset == offset
                && rel.addend.is_multiple_of(4)
                && match branch.target {
                    Target::Absolute(_) => rel.kind < 10,
                    Target::Relative(_) => rel.kind >= 10,
                    Target::Link | Target::Count => false,
                }
                && (word >> 26 == 18) == matches!(rel.kind, 2 | 10) =>
        {
            branch.target = Target::Absolute(rel.addend);
            Some(Instruction {
                op: Op::Branch(branch),
                word: word & !rel.mask(),
            })
        }
        _ => None,
    })
}

/// `play` also lifts the relocated instructions the disc tells the final form of
/// (spec 05h). The others are left to the interpreter, with the id 1.
fn build_section_blocks(
    region: &Region<'_>,
    marks: &[u16],
    play: bool,
    stats: &mut Stats,
) -> (Vec<RawBlock>, Vec<u32>) {
    let mut blocks = Vec::new();
    let mut slots = vec![0u32; marks.len()];
    let mut cur_start = 0usize;
    let mut cur_mark = 0u16;
    let mut cur_insns: Vec<Instruction> = Vec::with_capacity(MAX_BLOCK_INSNS);
    let section_len_slots = region.bytes.len() / 4;

    let flush_fast = |blocks: &mut Vec<RawBlock>,
                      cur_start: usize,
                      cur_mark: u16,
                      cur_insns: &mut Vec<Instruction>| {
        if cur_insns.is_empty() {
            return;
        }
        let insns = std::mem::take(cur_insns);
        let end_slot = cur_start + insns.len();
        let last = &insns[insns.len() - 1].op;
        let mut falls_through = true;
        let mut direct_branch_slot = None;
        let mut is_call = false;
        let mut is_bl_next = false;
        if let Op::Branch(branch) = *last {
            falls_through = branch.link || branch.options & 20 != 20;
            if branch.link && matches!(branch.target, Target::Relative(4)) {
                is_bl_next = true;
            } else {
                is_call = branch.link;
                if let Target::Relative(delta) = branch.target
                    && let Some(target) = (end_slot - 1).checked_add_signed(delta as isize / 4)
                    && target < section_len_slots
                {
                    direct_branch_slot = Some(target);
                }
            }
        } else if matches!(
            last,
            Op::ReturnFromInterrupt | Op::Illegal | Op::Unsupported(_)
        ) {
            falls_through = false;
        }
        let is_func_entry = cur_mark & (ENTRY | CALL | RELOCATION) != 0
            || (cur_mark & (POINTER | CONSTRUCTED | SWEPT) != 0 && cur_mark & TABLE == 0);
        blocks.push(RawBlock {
            start_slot: cur_start,
            insns,
            fast: true,
            is_func_entry,
            falls_through,
            direct_branch_slot,
            is_call,
            is_bl_next,
        });
    };

    stats.executable_bytes += region.bytes.len() as u64;
    stats.uncovered_executable_bytes += (region.bytes.len() % 4) as u64;

    for (slot, &mark) in marks.iter().enumerate() {
        let offset = (slot * 4) as u32;
        if mark == 0 {
            flush_fast(&mut blocks, cur_start, cur_mark, &mut cur_insns);
            stats.uncovered_executable_bytes += 4;
            continue;
        }
        if mark & (ENTRY | BRANCH | RELOCATION | POINTER | TABLE | CONSTRUCTED | SWEPT | EXTRA) != 0
        {
            flush_fast(&mut blocks, cur_start, cur_mark, &mut cur_insns);
        }
        for (flag, count) in [
            (ENTRY, &mut stats.entry),
            (BRANCH, &mut stats.branch),
            (RELOCATION, &mut stats.relocation),
            (POINTER, &mut stats.data_pointer),
            (TABLE, &mut stats.jump_table),
            (CONSTRUCTED, &mut stats.constructed),
            (SWEPT, &mut stats.swept),
        ] {
            *count += u64::from(mark & flag != 0);
        }
        let mut word = region.word(slot);
        let mut op = lower(word);
        stats.discovered_instructions += 1;
        let diagnostic = |instruction| Diagnostic {
            module: region.module,
            section: region.section.index,
            address: region.section.address.unwrap_or(0).wrapping_add(offset),
            word,
            instruction,
        };
        match op {
            Op::Illegal => {
                stats.invalid_encodings += 1;
                stats.invalid.push(diagnostic(None));
            }
            Op::Unsupported(ref name) => {
                stats.unsupported_instructions += 1;
                *stats.unsupported_mnemonics.entry(name.clone()).or_default() += 1;
                stats.unsupported.push(diagnostic(Some(name.clone())));
            }
            _ => stats.decoded_instructions += 1,
        }
        if let Some(linked) = relocated(region, word, offset) {
            let Some(linked) = linked.filter(|_| play) else {
                flush_fast(&mut blocks, cur_start, cur_mark, &mut cur_insns);
                slots[slot] = 1;
                continue;
            };
            Instruction { op, word } = linked;
        }
        let is_branch = matches!(op, Op::Branch(_));
        let batchable = can_batch_op(&op);
        if !batchable && !is_branch {
            flush_fast(&mut blocks, cur_start, cur_mark, &mut cur_insns);
            let is_func_entry = mark & (ENTRY | CALL | RELOCATION) != 0
                || (mark & (POINTER | CONSTRUCTED | SWEPT) != 0 && mark & TABLE == 0);
            let falls_through = !is_control_exit(&op);
            blocks.push(RawBlock {
                start_slot: slot,
                insns: vec![Instruction { op, word }],
                fast: false,
                is_func_entry,
                falls_through,
                direct_branch_slot: None,
                is_call: false,
                is_bl_next: false,
            });
            continue;
        }
        if cur_insns.is_empty() {
            cur_start = slot;
            cur_mark = mark;
        }
        let end_after = raw_block_ends_control(&op);
        cur_insns.push(Instruction { op, word });
        if end_after || cur_insns.len() == MAX_BLOCK_INSNS {
            flush_fast(&mut blocks, cur_start, cur_mark, &mut cur_insns);
        }
    }
    flush_fast(&mut blocks, cur_start, cur_mark, &mut cur_insns);
    (blocks, slots)
}

#[derive(Hash, PartialEq, Eq)]
struct RegionKey {
    compiled: CompiledRegion,
    external_targets: Vec<(usize, u8, usize)>,
}

fn validate_loops(blocks: &mut [RegionBlock]) -> Vec<(u8, u8)> {
    let n = blocks.len();
    let mut cand_tail = vec![None::<usize>; n];
    for (u, block) in blocks.iter().enumerate() {
        if let Some(v) = block.branch_target
            && (v as usize) <= u
        {
            let h = v as usize;
            cand_tail[h] = Some(cand_tail[h].map_or(u, |prev| prev.max(u)));
        }
    }
    let mut accepted: Vec<(usize, usize)> = Vec::new();
    let mut rejected_headers = vec![false; n];
    for (h, maybe_tail) in cand_tail.into_iter().enumerate() {
        let Some(tail) = maybe_tail else {
            continue;
        };
        let mut ok = true;
        // Must not partially overlap any already-accepted loop.
        // Forward jumps into the middle of a loop (e.g. bottom-tested while loops)
        // are supported via the loop's entry dispatcher.
        for &(ah, at) in &accepted {
            let disjoint = tail < ah || h > at;
            let inside = h >= ah && tail <= at;
            let encloses = h <= ah && tail >= at;
            if !(disjoint || inside || encloses) {
                ok = false;
                break;
            }
        }
        if ok {
            accepted.push((h, tail));
        } else {
            rejected_headers[h] = true;
        }
    }
    for (u, block) in blocks.iter_mut().enumerate() {
        if let Some(v) = block.branch_target
            && (v as usize) <= u
            && rejected_headers[v as usize]
        {
            block.branch_target = None;
        }
    }
    accepted
        .into_iter()
        .map(|(h, t)| (h as u8, t as u8))
        .collect()
}

pub fn lower_regions(regions: &[Region<'_>], marks: &[Vec<u16>]) -> Program {
    lower_regions_with_limit(
        regions,
        marks,
        MAX_INSNS_PER_REGION,
        1 << REGION_BLOCK_BITS,
        REGION_BLOCK_BITS,
    )
}

/// Whole-function lifting for Play builds (spec 05 §10.3): raises per-region instruction
/// budget so complete functions stay in one LLVM function for SSA promotion and hoisting.
/// WebAssembly keeps smaller regions (spec 06 §4) so browser compilers optimize every hot
/// function and keep Liftoff stack frames compact.
pub fn lower_regions_play(regions: &[Region<'_>], marks: &[Vec<u16>], wasm: bool) -> Program {
    let (max_insns, max_blocks) = if wasm {
        (MAX_WASM_PLAY_INSNS_PER_REGION, 1 << PLAY_REGION_BLOCK_BITS)
    } else {
        (MAX_PLAY_INSNS_PER_REGION, 1 << PLAY_REGION_BLOCK_BITS)
    };
    lower_regions_with_limit(
        regions,
        marks,
        max_insns,
        max_blocks,
        PLAY_REGION_BLOCK_BITS,
    )
}

fn lower_regions_with_limit(
    regions: &[Region<'_>],
    marks: &[Vec<u16>],
    max_insns_per_region: usize,
    max_blocks: usize,
    bits: u32,
) -> Program {
    let mut program = Program {
        region_bits: bits,
        regions: Vec::new(),
        compiled: Vec::new(),
        stats: Stats::default(),
    };
    let mut dedup: HashMap<RegionKey, u32> = HashMap::new();

    for (region_idx, (region, marks)) in regions.iter().zip(marks).enumerate() {
        let (raw_blocks, mut slots) = build_section_blocks(
            region,
            marks,
            bits == PLAY_REGION_BLOCK_BITS,
            &mut program.stats,
        );
        let mut slot_to_block: HashMap<usize, usize> = HashMap::with_capacity(raw_blocks.len());
        for (i, b) in raw_blocks.iter().enumerate() {
            slot_to_block.insert(b.start_slot, i);
        }
        let mut claimed = vec![false; raw_blocks.len()];
        let mut seed_order: Vec<usize> = Vec::with_capacity(raw_blocks.len());
        for (i, b) in raw_blocks.iter().enumerate() {
            if b.is_func_entry {
                seed_order.push(i);
            }
        }
        for (i, b) in raw_blocks.iter().enumerate() {
            if !b.is_func_entry {
                seed_order.push(i);
            }
        }

        for seed in seed_order {
            if claimed[seed] {
                continue;
            }
            claimed[seed] = true;
            let mut members = vec![seed];
            let mut capacity_edges = Vec::new();
            let mut queue = VecDeque::new();
            queue.push_back(seed);
            let mut min_slot = raw_blocks[seed].start_slot;
            let mut max_end = raw_blocks[seed].end_slot();
            let mut total_insns = raw_blocks[seed].insns.len();

            while let Some(bi) = queue.pop_front() {
                let b = &raw_blocks[bi];
                let mut candidates = [None; 2];
                let mut count = 0;
                if b.falls_through
                    && let Some(&next) = slot_to_block.get(&b.end_slot())
                {
                    candidates[count] = Some(next);
                    count += 1;
                }
                if !b.is_call
                    && !b.is_bl_next
                    && let Some(target_slot) = b.direct_branch_slot
                    && let Some(&tgt) = slot_to_block.get(&target_slot)
                {
                    candidates[count] = Some(tgt);
                    count += 1;
                }
                let switch_end = if bits == PLAY_REGION_BLOCK_BITS
                    && matches!(
                        b.insns.last().map(|i| &i.op),
                        Some(Op::Branch(alchemii_ppc::Branch {
                            target: Target::Count,
                            link: false,
                            ..
                        }))
                    ) {
                    b.end_slot() + PLAY_SWITCH_WORDS
                } else {
                    0
                };
                let local_cases = ((bi + 1)..raw_blocks.len())
                    .take_while(|&next| {
                        let candidate = &raw_blocks[next];
                        candidate.start_slot < switch_end && !candidate.is_func_entry
                    })
                    .filter(|&next| marks[raw_blocks[next].start_slot] & TABLE != 0);
                for cand in candidates[..count]
                    .iter()
                    .flatten()
                    .copied()
                    .chain(local_cases)
                {
                    if claimed[cand] || raw_blocks[cand].is_func_entry {
                        continue;
                    }
                    let cb = &raw_blocks[cand];
                    let new_min = min_slot.min(cb.start_slot);
                    let new_max = max_end.max(cb.end_slot());
                    if total_insns + cb.insns.len() > max_insns_per_region
                        || new_max - new_min > MAX_SPAN_SLOTS
                    {
                        if bits == PLAY_REGION_BLOCK_BITS {
                            capacity_edges.push((bi, cb.start_slot));
                        }
                        continue;
                    }
                    if members.len() >= max_blocks {
                        if bits == PLAY_REGION_BLOCK_BITS {
                            capacity_edges.push((bi, cb.start_slot));
                        }
                        continue;
                    }
                    claimed[cand] = true;
                    min_slot = new_min;
                    max_end = new_max;
                    total_insns += cb.insns.len();
                    members.push(cand);
                    queue.push_back(cand);
                }
            }

            members.sort_unstable_by_key(|&bi| raw_blocks[bi].start_slot);
            let base_slot = raw_blocks[members[0]].start_slot;
            let mut local_index: HashMap<usize, u8> = HashMap::with_capacity(members.len());
            for (idx, &bi) in members.iter().enumerate() {
                local_index.insert(raw_blocks[bi].start_slot, idx as u8);
            }

            let mut external_targets = Vec::new();
            let mut blocks = Vec::with_capacity(members.len());
            for (idx, &bi) in members.iter().enumerate() {
                let rb = &raw_blocks[bi];
                let offset = ((rb.start_slot - base_slot) * 4) as u32;
                let branch_target = if !rb.is_call && !rb.is_bl_next {
                    rb.direct_branch_slot
                        .and_then(|s| local_index.get(&s).copied())
                } else {
                    None
                };
                if branch_target.is_none()
                    && !rb.is_bl_next
                    && let Some(target_slot) = rb.direct_branch_slot
                {
                    external_targets.push((region_idx, idx as u8, target_slot));
                }
                let fallthrough_target = if rb.falls_through {
                    local_index.get(&rb.end_slot()).copied()
                } else {
                    None
                };
                if rb.falls_through && fallthrough_target.is_none() {
                    external_targets.push((region_idx, idx as u8 | 0x80, rb.end_slot()));
                }
                blocks.push(RegionBlock {
                    split_fallthrough: rb.falls_through
                        && capacity_edges.contains(&(bi, rb.end_slot())),
                    split_branch: !rb.is_call
                        && rb
                            .direct_branch_slot
                            .is_some_and(|slot| capacity_edges.contains(&(bi, slot))),
                    offset,
                    insns: rb.insns.clone(),
                    fast: rb.fast,
                    branch_target,
                    fallthrough_target,
                });
            }
            let loops = validate_loops(&mut blocks);
            // If a backward branch was rejected as irreducible, record its external target in key.
            for (idx, (&bi, block)) in members.iter().zip(&blocks).enumerate() {
                let rb = &raw_blocks[bi];
                if !rb.is_call
                    && !rb.is_bl_next
                    && block.branch_target.is_none()
                    && let Some(target_slot) = rb.direct_branch_slot
                    && local_index.contains_key(&target_slot)
                {
                    external_targets.push((region_idx, idx as u8 | 0x40, target_slot));
                }
            }
            let last_block = blocks.last().expect("region has an entry block");
            let span_bytes = last_block.offset + (last_block.insns.len() as u32) * 4;
            let compiled = CompiledRegion {
                blocks,
                loops,
                span_bytes,
            };
            let key = RegionKey {
                compiled: compiled.clone(),
                external_targets,
            };
            let region_id = *dedup.entry(key).or_insert_with(|| {
                program.compiled.push(compiled);
                program.compiled.len() as u32
            });
            for (idx, &bi) in members.iter().enumerate() {
                let rb = &raw_blocks[bi];
                slots[rb.start_slot] = (region_id << bits) | (idx as u32);
                for k in 1..rb.insns.len() {
                    slots[rb.start_slot + k] = 2;
                }
            }
        }
        program.regions.push(slots);
    }
    program
}

/// A sample is usable only for the section it was recorded against.
pub fn names_section(
    region: &Region<'_>,
    sha256: &str,
    entry: &alchemii_runtime::LearnedEntry,
) -> bool {
    region.module == entry.module
        && region.section.index == usize::from(entry.section)
        && sha256 == entry.section_sha256
}

#[cfg(test)]
mod tests {
    use super::densest;

    #[test]
    fn code_in_a_data_section_ends_where_its_variables_begin() {
        let marks: Vec<u16> = [(0, 4), (1, 50), (0, 9), (1, 30), (0, 90), (1, 5), (0, 40)]
            .into_iter()
            .flat_map(|(mark, count)| std::iter::repeat_n(mark, count))
            .collect();
        assert_eq!(densest(&marks), 4..93);
        assert_eq!(densest(&[0; 8]), 0..0);
    }
}
