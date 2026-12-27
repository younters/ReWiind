//! Allocates registers, lays out blocks and the frame, and encodes.

use super::inst::*;
use super::share::{self, Go, Spot};
use super::{Abi, Code, Counts, Cross, Field};
use crate::ir::{B, Map, Sym};
use regalloc2::{Allocation, Function as _, InstPosition, PReg, PRegSet, RegClass};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RelocKind {
    Branch,
    Page,
    PageOffset,
    /// Of eight bytes that are loaded.
    PageOffset8,
}

/// What a relocation refers to: a symbol, or a thunk to one.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Target {
    Sym(Sym),
    Thunk(Sym, Result, Keep, Given),
}

#[derive(Clone, Copy, Debug)]
pub struct Reloc {
    pub offset: u32,
    pub kind: RelocKind,
    pub target: Target,
}

const SP: u32 = 31;
const FP: u32 = 29;
const LR: u32 = 30;

/// Where a word of a block names something placed later.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fix {
    /// Literal `n` of the pool.
    Literal(u32),
    Reloc(RelocKind, Target),
}

/// How a block leaves.
#[derive(Clone, Copy)]
pub enum Leave {
    /// Its code already does.
    Done,
    Jump(B),
    If(Test, u32, B, B),
    /// Jump table `n`, on a register.
    Table(u32, u32),
}

/// A block's words, then how it leaves.
pub struct Piece {
    pub start: usize,
    pub end: usize,
    /// Where its entries in `fixes` begin.
    pub fixes: usize,
    pub leave: Leave,
}

struct Emitter<'m> {
    m: &'m Machine,
    words: Vec<u32>,
    fixes: Vec<(u32, Fix)>,
    literals: Vec<(u64, u64, u8)>,
    literal_index: Map<(u64, u64, u8), u32>,
    /// Bytes below the saved registers: arguments, slots, spills, the link register.
    locals: u32,
    save: u32,
    spills: u32,
    /// Where cold calls keep the link register, or `None` when they push it.
    link: Option<u32>,
    /// Whether the prologue saved the link register.
    linked: bool,
    saved: Vec<(PReg, PReg)>,
    wide_saves: bool,
    /// What the cold call being written must leave alone.
    keep: Keep,
    /// What its thunk provides.
    given: Given,
}

fn number(r: PReg) -> u32 {
    r.hw_enc() as u32
}

/// `add`/`sub` of a constant up to 24 bits, through `sp` or not.
fn add_imm(words: &mut Vec<u32>, sub: bool, d: u32, mut n: u32, value: u32) {
    let word = if sub { 0xd100_0000 } else { 0x9100_0000 };
    if value >> 12 != 0 {
        words.push(word | 1 << 22 | (value >> 12) << 10 | n << 5 | d);
        n = d;
    }
    if value & 4095 != 0 || value == 0 {
        words.push(word | (value & 4095) << 10 | n << 5 | d);
    }
}

pub fn integer(words: &mut Vec<u32>, d: u32, value: u64) {
    let halves = |value: u64| (0..4).map(move |n| (n, (value >> (16 * n)) as u32 & 0xffff));
    // 32-bit forms clear the top half.
    let wide = value >> 32 != 0;
    let sf = if wide { 1 << 31 } else { 0 };
    let count = if wide { 4 } else { 2 };
    let zeros = halves(value).take(count).filter(|h| h.1 == 0).count();
    let ones = halves(value).take(count).filter(|h| h.1 == 0xffff).count();
    if zeros + 1 >= count || ones + 1 >= count {
        // One instruction does it.
    } else if let Some(imm) = super::isel::logical(value, wide) {
        words.push(0x3200_03e0 | sf | imm | d);
        return;
    }
    let inverted = ones > zeros;
    let skip = if inverted { 0xffff } else { 0 };
    let mut first = true;
    for (n, half) in halves(value).take(count) {
        if half == skip {
            continue;
        }
        let word = match (first, inverted) {
            (true, false) => 0x5280_0000 | half << 5,
            (true, true) => 0x1280_0000 | (half ^ 0xffff) << 5,
            _ => 0x7280_0000 | half << 5,
        };
        words.push(word | sf | n << 21 | d);
        first = false;
    }
    if first {
        words.push(if inverted { 0x1280_0000 } else { 0x5280_0000 } | sf | d);
    }
}

/// The one instruction that makes a float or vector constant without a literal, if there is
/// one, for register 0.
pub fn small(low: u64, high: u64, wide: bool) -> Option<u32> {
    let whole = wide && high != 0;
    let vector = |imm: u32| (imm >> 5) << 16 | (imm & 31) << 5;
    if low == 0 && !whole {
        return Some(0x2f00_e400);
    }
    if low == u64::MAX && (!whole || high == u64::MAX) {
        return Some(if whole { 0x6f07_e7e0 } else { 0x2f07_e7e0 });
    }
    if whole {
        let same = (low == high).then(|| small_double(low)).flatten();
        return same.map(|imm| 0x6f00_f400 | vector(imm));
    }
    if let Some(imm) = small_double(low) {
        return Some(0x1e60_1000 | imm << 13);
    }
    let single = small_single(low as u32);
    if low >> 32 == 0 {
        single.map(|imm| 0x1e20_1000 | imm << 13)
    } else if low >> 32 == low & 0xffff_ffff {
        single.map(|imm| 0x0f00_f400 | vector(imm))
    } else {
        None
    }
}

fn small_double(bits: u64) -> Option<u32> {
    let imm = ((bits >> 63) << 7 | (bits >> 48 & 0x7f)) as u32;
    let b = u64::from(imm >> 6 & 1);
    let exponent = (b ^ 1) << 10 | (b * 0xff) << 2 | u64::from(imm >> 4 & 3);
    let made = u64::from(imm >> 7) << 63 | exponent << 52 | u64::from(imm & 15) << 48;
    (made == bits).then_some(imm)
}
fn small_single(bits: u32) -> Option<u32> {
    let imm = (bits >> 31) << 7 | (bits >> 19 & 0x7f);
    let b = imm >> 6 & 1;
    let exponent = (b ^ 1) << 7 | (b * 0x1f) << 2 | (imm >> 4 & 3);
    let made = (imm >> 7) << 31 | exponent << 23 | (imm & 15) << 19;
    (made == bits).then_some(imm)
}

impl Emitter<'_> {
    fn float(&mut self, d: u32, low: u64, high: u64, wide: bool) {
        let whole = wide && high != 0;
        if let Some(word) = small(low, high, wide) {
            self.words.push(word | d);
            return;
        }
        // The pool comes after the code, a megabyte away at most.
        if self.m.insts.len() > LARGE {
            integer(&mut self.words, 16, low);
            self.words.push(0x9e67_0000 | 16 << 5 | d);
            if whole {
                integer(&mut self.words, 16, high);
                self.words.push(0x4e18_1c00 | 16 << 5 | d);
            }
            return;
        }
        let (word, size) = if whole {
            (0x9c00_0000, 16)
        } else if low >> 32 == 0 {
            (0x1c00_0000, 4)
        } else {
            (0x5c00_0000, 8)
        };
        let key = (low, if whole { high } else { 0 }, size);
        let next = self.literals.len() as u32;
        let n = *self.literal_index.entry(key).or_insert(next);
        if n == next {
            self.literals.push(key);
        }
        self.fix(Fix::Literal(n));
        self.words.push(word | d);
    }

    fn fix(&mut self, fix: Fix) {
        self.fixes.push((self.words.len() as u32, fix));
    }

    fn slot(&self, n: usize) -> u32 {
        self.spills + 8 * n as u32
    }

    /// A load or store at `sp + offset`: the scaled word and its size's log.
    fn stack(&mut self, word: u32, log: u32, t: u32, offset: u32) {
        if offset >> log < 4096 && offset.trailing_zeros() >= log {
            self.words.push(word | (offset >> log) << 10 | SP << 5 | t);
        } else {
            integer(&mut self.words, 16, offset.into());
            self.words
                .push((word ^ 0x0100_0000) | 0x0020_6800 | 16 << 16 | SP << 5 | t);
        }
    }

    fn edit(&mut self, edit: Edit) {
        match edit {
            Edit::Move { from, to } => self.copy(from, to),
            Edit::Set { value, to } => match to.as_reg() {
                Some(r) => integer(&mut self.words, number(r), value),
                None => {
                    let r = if value == 0 { 31 } else { 17 };
                    if value != 0 {
                        integer(&mut self.words, r, value);
                    }
                    let offset = self.slot(to.as_stack().map_or(0, |s| s.index()));
                    self.stack(0xf900_0000, 3, r, offset);
                }
            },
        }
    }

    fn copy(&mut self, from: Allocation, to: Allocation) {
        match (from.as_reg(), to.as_reg()) {
            (Some(a), Some(b)) => {
                let (n, d) = (number(a), number(b));
                self.words.push(if a.class() == RegClass::Int {
                    0xaa00_03e0 | n << 16 | d
                } else {
                    0x4ea0_1c00 | n << 16 | n << 5 | d
                });
            }
            (Some(r), None) => {
                let offset = self.slot(to.as_stack().map_or(0, |s| s.index()));
                let (word, log) = if r.class() == RegClass::Int {
                    (0xf900_0000, 3)
                } else {
                    (0x3d80_0000, 4)
                };
                self.stack(word, log, number(r), offset);
            }
            (None, Some(r)) => {
                let offset = self.slot(from.as_stack().map_or(0, |s| s.index()));
                let (word, log) = if r.class() == RegClass::Int {
                    (0xf940_0000, 3)
                } else {
                    (0x3dc0_0000, 4)
                };
                self.stack(word, log, number(r), offset);
            }
            // The allocator goes through the scratch register.
            (None, None) => {}
        }
    }

    fn save_words(&self, load: bool) -> Vec<u32> {
        let mut words = Vec::new();
        let mut at = if self.linked { 16 } else { 0 };
        for &(a, b) in &self.saved {
            let int = a.class() == RegClass::Int;
            let (word, size) = match (int, self.wide_saves) {
                (true, _) => (0xa900_0000, 8),
                (false, false) => (0x6d00_0000, 8),
                (false, true) => (0xad00_0000, 16),
            };
            let word = word | if load { 1 << 22 } else { 0 };
            words.push(word | (at / size) << 15 | number(b) << 10 | SP << 5 | number(a));
            at += 2 * size;
        }
        words
    }

    fn prologue(&mut self) {
        let mut rest = self.save_words(false);
        if self.save > 0 {
            if self.linked && self.save <= 504 {
                let imm = (self.save / 8).wrapping_neg() & 0x7f;
                self.words
                    .push(0xa980_0000 | imm << 15 | LR << 10 | SP << 5 | FP);
            } else if !self.linked && self.save <= 256 && rest[0] >> 24 != 0xad {
                // The first pair makes the room.
                let imm = (self.save / 8).wrapping_neg() & 0x7f;
                rest[0] = (rest[0] & !(0x7f << 15)) | 1 << 23 | imm << 15;
            } else {
                add_imm(&mut self.words, true, SP, SP, self.save);
                if self.linked {
                    self.words.push(0xa900_0000 | LR << 10 | SP << 5 | FP);
                }
            }
            if self.linked {
                self.words.push(0x9100_0000 | SP << 5 | FP);
            }
            self.words.extend(rest);
        }
        if self.locals > 0 {
            add_imm(&mut self.words, true, SP, SP, self.locals);
        }
    }

    fn epilogue(&mut self) {
        if self.locals > 0 {
            add_imm(&mut self.words, false, SP, SP, self.locals);
        }
        if self.save == 0 {
            return;
        }
        let mut rest = self.save_words(true);
        let post = |word: u32, save: u32| {
            // Offset to post-index.
            (word & !(0x7f << 15) & !(1 << 24)) | 1 << 23 | (save / 8) << 15
        };
        if self.linked && self.save <= 504 {
            self.words.extend(rest.iter().rev());
            let word = 0xa940_0000 | LR << 10 | SP << 5 | FP;
            self.words.push(post(word, self.save));
        } else if !self.linked && self.save <= 256 && rest[0] >> 24 != 0xad {
            rest[0] = post(rest[0], self.save);
            self.words.extend(rest.iter().rev());
        } else {
            self.words.extend(rest);
            if self.linked {
                self.words.push(0xa940_0000 | LR << 10 | SP << 5 | FP);
            }
            add_imm(&mut self.words, false, SP, SP, self.save);
        }
    }

    /// Puts a call's arguments in their registers, all at once.
    fn arguments(&mut self, inst: &MInst, allocs: &[Allocation]) {
        if inst.moves == crate::ir::NONE {
            return;
        }
        let given = self.given;
        let mine = |to: PReg| to.class() == RegClass::Float || given.0[number(to) as usize] == 0;
        let list = &self.m.moves[inst.moves as usize];
        let mut left: Vec<(PReg, Allocation)> = list
            .iter()
            .filter_map(|&(to, from)| match from {
                From::Operand(n) => Some((to, allocs[n as usize])),
                From::Int(_) | From::Nothing => None,
            })
            .filter(|&(to, from)| from.as_reg() != Some(to) && mine(to))
            .collect();
        while !left.is_empty() {
            // One whose place nothing left still reads; or break a cycle.
            let free = left
                .iter()
                .position(|&(to, _)| !left.iter().any(|m| m.1.as_reg() == Some(to)));
            if let Some(n) = free {
                let (to, from) = left.swap_remove(n);
                self.copy(from, Allocation::reg(to));
            } else {
                let to = left[0].0;
                let spare = if to.class() == RegClass::Int {
                    x(17)
                } else {
                    v(31)
                };
                self.copy(Allocation::reg(to), Allocation::reg(spare));
                for m in &mut left {
                    if m.1.as_reg() == Some(to) {
                        m.1 = Allocation::reg(spare);
                    }
                }
            }
        }
        for &(to, from) in list {
            if let From::Int(n) = from
                && mine(to)
            {
                integer(&mut self.words, number(to), n);
            }
        }
    }

    fn inst(&mut self, inst: &MInst, allocs: &[Allocation]) -> Leave {
        self.arguments(inst, allocs);
        let reg = |n: usize| allocs[n].as_reg().map_or(31, number);
        let mut word = inst.word;
        for (a, &bit) in allocs.iter().zip(&inst.at) {
            if bit != NOWHERE {
                word |= a.as_reg().map_or(31, number) << bit;
            }
        }
        match inst.kind {
            // A copy to the same register.
            Kind::Word if inst.copies(word) && word & 31 == word >> 16 & 31 => {}
            Kind::Word => self.words.push(word),
            Kind::None => {}
            Kind::Int(value) => integer(&mut self.words, reg(0), value),
            Kind::Float(low, high, wide) => self.float(reg(0), low, high, wide),
            Kind::Address(sym) => {
                let d = reg(0);
                self.fix(Fix::Reloc(RelocKind::Page, Target::Sym(sym)));
                self.words.push(0x9000_0000 | d);
                self.fix(Fix::Reloc(RelocKind::PageOffset, Target::Sym(sym)));
                self.words.push(0x9100_0000 | d << 5 | d);
            }
            Kind::Slot(offset) => {
                let offset = offset + self.m.outgoing;
                add_imm(&mut self.words, false, reg(0), SP, offset);
            }
            Kind::Far(offset) => {
                integer(&mut self.words, 16, offset as u64);
                self.words.push(word | 16 << 16);
            }
            // The size's log is in the bits of the register.
            Kind::PutArg(offset) => {
                let r = if allocs.is_empty() { 31 } else { reg(0) };
                self.stack(inst.word & !31, inst.word & 7, r, offset);
            }
            Kind::GetArg(offset) => {
                let offset = offset + self.locals + self.save;
                self.stack(inst.word & !31, inst.word & 7, reg(0), offset);
            }
            Kind::Call(sym) => {
                self.fix(Fix::Reloc(RelocKind::Branch, Target::Sym(sym)));
                self.words.push(0x9400_0000);
            }
            Kind::CallReg => self.words.push(word),
            Kind::ColdCall(sym, result, _) => {
                let push = !self.linked && self.link.is_none();
                if push {
                    self.words.push(0xf81f_0ffe);
                } else if let Some(offset) = self.link {
                    self.stack(0xf900_0000, 3, LR, offset);
                }
                self.fix(Fix::Reloc(
                    RelocKind::Branch,
                    Target::Thunk(sym, result, self.keep, self.given),
                ));
                self.words.push(0x9400_0000);
                if push {
                    self.words.push(0xf841_07fe);
                } else if let Some(offset) = self.link {
                    self.stack(0xf940_0000, 3, LR, offset);
                }
            }
            Kind::Tail(sym) => {
                self.epilogue();
                self.fix(Fix::Reloc(RelocKind::Branch, Target::Sym(sym)));
                self.words.push(0x1400_0000);
            }
            Kind::TailReg => {
                self.epilogue();
                self.words.push(word);
            }
            Kind::Ret => {
                self.epilogue();
                self.words.push(0xd65f_03c0);
            }
            Kind::Trap => self.words.push(0xd420_0020),
            Kind::Jump(to) => return Leave::Jump(to),
            Kind::If(test, yes, no) => {
                let r = if allocs.is_empty() { 0 } else { reg(0) };
                return Leave::If(test, r, yes, no);
            }
            Kind::Switch(table) => return Leave::Table(table, reg(0)),
        }
        Leave::Done
    }
}

/// Puts the blocks in the order they are written in, so the allocator sees rare code apart
/// from the rest and splits live ranges between the two.
pub fn arrange(m: Machine) -> Machine {
    let order = layout(&m);
    let mut place = vec![0; order.len()];
    for (n, &b) in order.iter().enumerate() {
        place[b as usize] = n as B;
    }
    let moved = |list: &[regalloc2::Block]| {
        let list = list.iter().map(|b| place[b.index()] as usize);
        list.map(regalloc2::Block::new).collect()
    };
    let mut insts = Vec::with_capacity(m.insts.len());
    let mut blocks = Vec::with_capacity(m.blocks.len());
    for &b in &order {
        let block = &m.blocks[b as usize];
        let start = insts.len() as u32;
        insts.extend_from_slice(&m.insts[block.start as usize..block.end as usize]);
        if let Some(last) = insts.last_mut() {
            match &mut last.kind {
                Kind::Jump(to) => *to = place[*to as usize],
                Kind::If(_, yes, no) => {
                    *yes = place[*yes as usize];
                    *no = place[*no as usize];
                }
                _ => {}
            }
        }
        blocks.push(MBlock {
            start,
            end: insts.len() as u32,
            succs: moved(&block.succs),
            preds: moved(&block.preds),
            params: block.params.clone(),
            args: block.args.clone(),
            freq: block.freq,
        });
    }
    let mut tables = m.tables;
    for b in tables.iter_mut().flatten() {
        *b = place[*b as usize];
    }
    Machine {
        insts,
        blocks,
        tables,
        ..m
    }
}

/// The order blocks are written in: each followed by its likeliest successor, rare blocks at
/// the end.
fn layout(m: &Machine) -> Vec<B> {
    let rare = |b: usize| m.blocks[b].freq < 0.02;
    let mut order = Vec::with_capacity(m.blocks.len());
    let mut placed = vec![false; m.blocks.len()];
    for cold in [false, true] {
        for start in 0..m.blocks.len() {
            let mut next = Some(start);
            while let Some(b) = next {
                if placed[b] || rare(b) != cold {
                    break;
                }
                placed[b] = true;
                order.push(b as B);
                next = m.blocks[b]
                    .succs
                    .iter()
                    .map(|s| s.index())
                    .filter(|&s| !placed[s] && rare(s) == cold)
                    .max_by(|&a, &b| m.blocks[a].freq.total_cmp(&m.blocks[b].freq));
            }
        }
    }
    order
}

/// From this many instructions on, a function may be too large for the short ways to reach what
/// comes after its code.
const LARGE: usize = 1 << 15;

pub fn emit(m: Machine, abi: Abi) -> std::result::Result<Code, String> {
    let mut m = arrange(m);
    let pinned = super::pin::pin(&mut m);
    let (mut out, keeps) = super::alloc::run(&m, pinned)?;
    super::spare::run(&m, &mut out, &keeps);

    #[cfg(any(test, feature = "check"))]
    super::check::check(&m, &out).map_err(|e| format!("allocation: {e}"))?;

    // Registers the function must give back.
    let mut touched = PRegSet::empty();
    for a in &out.allocs {
        if let Some(r) = a.as_reg() {
            touched.add(r);
        }
    }
    for (_, edit) in &out.edits {
        let (Edit::Move { to, .. } | Edit::Set { to, .. }) = edit;
        if let Some(r) = to.as_reg() {
            touched.add(r);
        }
    }
    let mut results = PRegSet::empty();
    let mut cold_calls = false;
    for (i, inst) in m.insts.iter().enumerate() {
        match inst.kind {
            Kind::Ret => {
                for a in out.of(i) {
                    results.add(a.as_reg().unwrap_or(x(0)));
                }
            }
            Kind::Call(_) | Kind::CallReg if abi == Abi::Preserve => {
                touched.union_from(m.inst_clobbers(regalloc2::Inst::new(i)));
            }
            Kind::ColdCall(..) => {
                cold_calls = true;
                // Its arguments overwrite registers this function's caller may use.
                // Those the thunk provides are its own to give back.
                if abi == Abi::Preserve {
                    let mut lost = m.inst_clobbers(regalloc2::Inst::new(i));
                    for r in m.returned(i, out.of(i)) {
                        lost.remove(r);
                    }
                    touched.union_from(lost);
                }
            }
            _ => {}
        }
    }
    let mut saved = Vec::new();
    for class in [RegClass::Int, RegClass::Float] {
        let list: Vec<PReg> = (0..32)
            .map(|n| PReg::new(n, class))
            .filter(|&r| {
                let n = r.hw_enc();
                touched.contains(r)
                    && !results.contains(r)
                    && !m.free.contains(r)
                    && if abi == Abi::Preserve {
                        // Nothing stays in x16 to x18 and v31 from one instruction to the next.
                        n != 31 && (class == RegClass::Float || !(16..=18).contains(&n))
                    } else if class == RegClass::Int {
                        (19..29).contains(&n)
                    } else {
                        (8..16).contains(&n)
                    }
            })
            .collect();
        for pair in list.chunks(2) {
            // An odd one out is saved with one whose value does not matter.
            let spare = match (class, pair[0].hw_enc()) {
                (RegClass::Int, _) => x(17),
                (_, 31) => v(30),
                _ => v(31),
            };
            saved.push((pair[0], pair.get(1).copied().unwrap_or(spare)));
        }
    }
    // What callers hold and nothing here saves: a cold call must keep that too.
    let theirs = if abi == Abi::Preserve {
        let mut mine = results;
        mine.union_from(m.free);
        for s in &saved {
            mine.add(s.0);
            mine.add(s.1);
        }
        mine.add(v(31));
        let pairs = |count: usize, class: RegClass| {
            (0..count).fold(0u32, |all, n| {
                let both = [2 * n, 2 * n + 1].map(|n| mine.contains(PReg::new(n, class)));
                all | u32::from(both != [true; 2]) << n
            })
        };
        Keep {
            ints: pairs(8, RegClass::Int) as u8,
            floats: pairs(16, RegClass::Float) as u16,
        }
    } else {
        Keep::default()
    };
    let counts = super::stats::count(&m, &out, saved.len() * 2);
    let wide_saves = abi == Abi::Preserve;
    let float_size = if wide_saves { 32 } else { 16 };
    let linked = m.calls;
    let mut save: u32 = saved
        .iter()
        .map(|s| {
            if s.0.class() == RegClass::Int {
                16
            } else {
                float_size
            }
        })
        .sum();
    if linked {
        save += 16;
    }
    let mut locals = m.outgoing + m.slots;
    let spills = locals;
    locals += 8 * out.num_spillslots as u32;
    let mut link = None;
    if cold_calls && !linked && locals > 0 {
        link = Some(locals);
        locals += 8;
    }
    let locals = locals.next_multiple_of(16);

    let mut e = Emitter {
        m: &m,
        words: Vec::with_capacity(m.insts.len() * 2),
        fixes: Vec::new(),
        literals: Vec::new(),
        literal_index: Map::default(),
        locals,
        save,
        spills,
        link,
        linked,
        saved,
        wide_saves,
        keep: Keep::ALL,
        given: Given::default(),
    };
    if save > 504 && !saved_fits(&e) {
        return Err("a save area out of reach".into());
    }

    // Every block's words, then how it leaves.
    let mut order: Vec<B> = (0..m.blocks.len() as B).collect();
    // Rare returns share one way out, after the last block.
    let exit = m.blocks.len() as B;
    let rare = |b: B| m.blocks[b as usize].freq < 0.02;
    let returns = |b: &&B| m.insts[m.blocks[**b as usize].end as usize - 1].kind == Kind::Ret;
    let shared =
        order.iter().filter(|&&b| rare(b)).filter(returns).count() > 1 && e.locals + e.save > 0;
    order.push(exit);
    let large = m.insts.len() > LARGE;
    let mut pieces: Vec<Piece> = Vec::with_capacity(order.len());
    let mut position = vec![0usize; m.blocks.len() + 1];
    let edits = &out.edits;
    for (place, &b) in order.iter().enumerate() {
        position[b as usize] = place;
        let start = e.words.len();
        let fixes = e.fixes.len();
        if b == exit {
            if shared {
                e.epilogue();
                e.words.push(0xd65f_03c0);
            }
            pieces.push(Piece {
                start,
                end: e.words.len(),
                fixes,
                leave: Leave::Done,
            });
            continue;
        }
        if b == 0 {
            e.prologue();
        }
        let block = &m.blocks[b as usize];
        let first = regalloc2::ProgPoint::before(regalloc2::Inst::new(block.start as usize));
        let mut edit = edits.partition_point(|x| x.0 < first);
        let mut leave = Leave::Done;
        for i in block.start as usize..block.end as usize {
            for when in [InstPosition::Before, InstPosition::After] {
                let point = regalloc2::ProgPoint::new(regalloc2::Inst::new(i), when);
                if when == InstPosition::After {
                    let inst = &m.insts[i];
                    if inst.kind == Kind::Ret && shared && rare(b) {
                        leave = Leave::Jump(exit);
                        continue;
                    }
                    e.keep = keeps
                        .get(&(i as u32))
                        .map_or(Keep::ALL, |keep| keep.with(theirs));
                    e.given = m.given(i, out.of(i));
                    leave = e.inst(inst, out.of(i));
                }
                while edit < edits.len() && edits[edit].0 == point {
                    e.edit(edits[edit].1);
                    edit += 1;
                }
            }
        }
        pieces.push(Piece {
            start,
            end: e.words.len(),
            fixes,
            leave,
        });
    }

    let mut code = share::Pieces::new(&e.words, &e.fixes, pieces, &position);
    code.share(|n| order[n] == exit || rare(order[n]));
    let share::Pieces { pieces, .. } = &code;
    // What only jumps on takes no room.
    let skipped: Vec<bool> = (0..pieces.len()).map(|n| n != 0 && code.empty(n)).collect();
    // Rare code may be put somewhere else, so nothing runs on into it.
    let split = (0..order.len())
        .find(|&n| order[n] == exit || rare(order[n]))
        .filter(|_| !large)
        .unwrap_or(order.len());
    let next: Vec<Option<Spot>> = (0..pieces.len())
        .map(|n| {
            let next = (n + 1..pieces.len()).find(|&k| !skipped[k]);
            let next = next.filter(|&k| n >= split || k < split);
            next.map(|k| Spot {
                piece: k as u32,
                at: 0,
            })
        })
        .collect();
    let leaves: Vec<Go> = (0..pieces.len())
        .map(|n| match code.leave(n) {
            Go::If(test, r, yes, no) if next[n] == Some(yes) => Go::If(test.not(), r, no, yes),
            other => other,
        })
        .collect();

    // A test of a bit does not reach far: it goes to a jump after the code that often runs.
    let mut islands: Vec<Spot> = Vec::new();
    for n in 0..split {
        if let Go::If(Test::BitSet(_) | Test::BitClear(_), _, yes, _) = leaves[n]
            && !skipped[n]
            && yes.piece as usize >= split
            && !islands.contains(&yes)
        {
            islands.push(yes);
        }
    }
    let island = |n: usize, test: Test, yes: Spot| {
        (n < split && matches!(test, Test::BitSet(_) | Test::BitClear(_)))
            .then(|| islands.iter().position(|&i| i == yes))
            .flatten()
            .map(|i| i as u32)
    };

    // Sizes, with branches grown until every one reaches. A test of a bit in rare code never
    // reaches the rest.
    let mut long: Vec<bool> = (0..order.len())
        .map(|n| {
            matches!(leaves[n], Go::If(Test::BitSet(_) | Test::BitClear(_), _, yes, _)
                if n >= split && (yes.piece as usize) < split)
        })
        .collect();
    let mut starts = vec![0u32; order.len() + 1];
    let tables_at;
    loop {
        let mut at = 0u32;
        let mut islands_at = 0;
        for n in 0..order.len() {
            if n == split {
                islands_at = at;
                at += islands.len() as u32;
            }
            starts[n] = at;
            if skipped[n] {
                continue;
            }
            at += (pieces[n].end - pieces[n].start) as u32;
            at += match leaves[n] {
                Go::Done => 0,
                Go::Jump(to) => u32::from(next[n] != Some(to)),
                Go::If(_, _, _, no) => 1 + u32::from(long[n]) + u32::from(next[n] != Some(no)),
                Go::Table(..) => 6 + 2 * u32::from(large),
            };
        }
        starts[order.len()] = at;
        let mut grown = false;
        for n in 0..order.len() {
            if let Go::If(test, _, yes, _) = leaves[n]
                && !long[n]
                && !skipped[n]
            {
                let from = starts[n] + (pieces[n].end - pieces[n].start) as u32;
                let to = match island(n, test, yes) {
                    Some(i) => islands_at + i,
                    None => starts[yes.piece as usize] + yes.at,
                };
                let distance = i64::from(to) - i64::from(from);
                let reach = match test {
                    Test::BitSet(_) | Test::BitClear(_) => 1 << 13,
                    _ => 1 << 18,
                };
                if distance.abs() >= reach - 8 {
                    long[n] = true;
                    grown = true;
                }
            }
        }
        if !grown {
            tables_at = at;
            break;
        }
    }

    let mut words: Vec<u32> = Vec::with_capacity(tables_at as usize + 64);
    let mut relocs = Vec::new();
    let mut literal_uses = Vec::new();
    let mut tables: Vec<(u32, u32)> = Vec::new();
    let mut table_at = tables_at;
    let mut cross: Vec<Cross> = Vec::new();
    let place = |s: Spot| starts[s.piece as usize] + s.at;
    let mut islands_at = 0;
    if split < order.len() {
        islands_at = starts[split] - islands.len() as u32;
    }
    for n in 0..order.len() {
        if n == split {
            for &i in &islands {
                let at = words.len() as u32;
                cross.push(Cross {
                    at,
                    to: place(i),
                    field: Field::Jump,
                });
                words.push(0x1400_0000 | place(i).wrapping_sub(at) & 0x03ff_ffff);
            }
        }
        if skipped[n] {
            continue;
        }
        let p = &pieces[n];
        let here = words.len() as u32;
        debug_assert_eq!(here, starts[n]);
        words.extend_from_slice(&e.words[p.start..p.end]);
        let fixes_end = pieces.get(n + 1).map_or(e.fixes.len(), |p| p.fixes);
        for (at, fix) in &e.fixes[p.fixes..fixes_end] {
            if *at as usize >= p.end {
                // In what another block does for this one.
                break;
            }
            let offset = here + (*at - p.start as u32);
            // Sharing an ending may ask more of its calls.
            match code.fix(*at).unwrap_or(*fix) {
                Fix::Literal(n) => literal_uses.push((offset, n)),
                Fix::Reloc(kind, target) => relocs.push(Reloc {
                    offset: offset * 4,
                    kind,
                    target,
                }),
            }
        }
        let to = |words: &Vec<u32>, s: Spot| {
            (starts[s.piece as usize] + s.at).wrapping_sub(words.len() as u32)
        };
        let jump = |words: &mut Vec<u32>, cross: &mut Vec<Cross>, b: Spot| {
            let d = to(words, b);
            cross.push(Cross {
                at: words.len() as u32,
                to: place(b),
                field: Field::Jump,
            });
            words.push(0x1400_0000 | d & 0x03ff_ffff);
        };
        match leaves[n] {
            Go::Done => {}
            Go::Jump(b) => {
                if next[n] != Some(b) {
                    jump(&mut words, &mut cross, b);
                }
            }
            Go::If(test, r, yes, no) => {
                if long[n] {
                    words.push(branch(test.not(), r, 2));
                    jump(&mut words, &mut cross, yes);
                } else {
                    let at = words.len() as u32;
                    let to = match island(n, test, yes) {
                        Some(i) => islands_at + i,
                        None => place(yes),
                    };
                    cross.push(Cross {
                        at,
                        to,
                        field: Field::Near,
                    });
                    words.push(branch(test, r, to.wrapping_sub(at)));
                }
                if next[n] != Some(no) {
                    jump(&mut words, &mut cross, no);
                }
            }
            Go::Table(table, r) => {
                let list = &m.tables[table as usize];
                let count = list.len() as u32 - 1;
                // cmp r, #count; b.hs default; adr x16, table; ldrsw x17, [x16, r, lsl 2];
                // add x16, x16, x17; br x16
                if count >= 4096 {
                    return Err("a switch this large".into());
                }
                words.push(0x7100_001f | count << 10 | r << 5);
                let d = to(&words, code.block(list[0]));
                let at = words.len() as u32;
                cross.push(Cross {
                    at,
                    to: at.wrapping_add(d),
                    field: Field::Near,
                });
                words.push(branch(Test::Cond(Cond::Hs), 0, d));
                let d = (table_at - words.len() as u32) * 4;
                if large {
                    // From here, in two steps.
                    words.push(0x1000_0010);
                    words.push(0x9140_0210 | (d >> 12) << 10);
                    words.push(0x9100_0210 | (d & 0xfff) << 10);
                } else if d >= 1 << 20 {
                    return Err("a function this large".into());
                } else {
                    let at = words.len() as u32;
                    cross.push(Cross {
                        at,
                        to: table_at,
                        field: Field::Near,
                    });
                    words.push(0x1000_0010 | (d >> 2 & 0x7_ffff) << 5);
                }
                words.push(0xb8a0_5a11 | r << 16);
                words.push(0x8b11_0210);
                words.push(0xd61f_0200);
                tables.push((table, table_at));
                table_at += count;
            }
        }
    }
    for (table, at) in tables {
        for &b in &m.tables[table as usize][1..] {
            let to = code.block(b);
            let to = starts[to.piece as usize] + to.at;
            cross.push(Cross {
                at: words.len() as u32,
                to,
                field: Field::Entry,
            });
            words.push(to.wrapping_sub(at).wrapping_mul(4));
        }
    }
    // Literals, widest first so each is aligned.
    let mut places = vec![0u32; e.literals.len()];
    for size in [16u8, 8, 4] {
        for (n, &(low, high, s)) in e.literals.iter().enumerate() {
            if s != size {
                continue;
            }
            while !words.len().is_multiple_of(usize::from(size) / 4) {
                words.push(0);
            }
            places[n] = words.len() as u32;
            let halves = [
                low as u32,
                (low >> 32) as u32,
                high as u32,
                (high >> 32) as u32,
            ];
            words.extend_from_slice(&halves[..size as usize / 4]);
        }
    }
    for (at, n) in literal_uses {
        let d = places[n as usize] - at;
        if d >= 1 << 18 {
            return Err("literals this far away".into());
        }
        words[at as usize] |= d << 5;
        cross.push(Cross {
            at,
            to: places[n as usize],
            field: Field::Near,
        });
    }
    let hot = if split < order.len() {
        starts[split]
    } else {
        words.len() as u32
    };
    cross.retain(|c| (c.at < hot) != (c.to < hot));
    Ok(Code {
        hot: 4 * hot,
        cross,
        bytes: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        relocs,
        counts,
    })
}

fn saved_fits(e: &Emitter<'_>) -> bool {
    e.save < 1008
}

fn branch(test: Test, r: u32, distance: u32) -> u32 {
    let near = (distance & 0x7_ffff) << 5;
    let bit = |n: u8| u32::from(n >> 5) << 31 | u32::from(n & 31) << 19;
    match test {
        Test::Cond(c) => 0x5400_0000 | near | c as u32,
        Test::Zero(wide) => 0x3400_0000 | u32::from(wide) << 31 | near | r,
        Test::NonZero(wide) => 0x3500_0000 | u32::from(wide) << 31 | near | r,
        Test::BitClear(n) => 0x3600_0000 | bit(n) | (distance & 0x3fff) << 5 | r,
        Test::BitSet(n) => 0x3700_0000 | bit(n) | (distance & 0x3fff) << 5 | r,
    }
}

/// A function that is a jump to the address stored at `slot`.
pub fn jump_through(slot: Sym) -> Code {
    // adrp x16, slot; ldr x16, [x16, slot]; br x16
    let words = [0x9000_0010u32, 0xf940_0210, 0xd61f_0200];
    let reloc = |n: u32, kind| Reloc {
        offset: n * 4,
        kind,
        target: Target::Sym(slot),
    };
    Code {
        hot: 4 * words.len() as u32,
        cross: Vec::new(),
        bytes: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        relocs: vec![reloc(0, RelocKind::Page), reloc(1, RelocKind::PageOffset8)],
        counts: Counts::default(),
    }
}

/// Calls `sym` and restores everything it may change but its result.
pub fn thunk(sym: Sym, result: Result, keep: Keep, given: Given) -> Code {
    // The frame record, x0..x15, then the floats, each pair in its own place.
    let mut words = vec![0xa9b7_7bfd, 0x9100_03fd];
    let int = |n: u32| 0xa900_0000 | (2 + 2 * n) << 15 | (2 * n + 1) << 10 | SP << 5 | (2 * n);
    let float = |n: u32| 0xad00_0000 | (2 * n) << 15 | (2 * n + 1) << 10 | SP << 5 | (2 * n);
    let ints = (0..8).filter(|n| keep.ints >> n & 1 != 0);
    let floats: Vec<u32> = (0..16).filter(|n| keep.floats >> n & 1 != 0).collect();
    words.extend(ints.clone().map(int));
    if !floats.is_empty() {
        add_imm(&mut words, true, SP, SP, 512);
        words.extend(floats.iter().map(|&n| float(n)));
    }
    for (to, &what) in given.0.iter().enumerate() {
        match what {
            0 => {}
            GIVEN_REGISTER.. => {
                words.push(0xaa00_03e0 | u32::from(what - GIVEN_REGISTER) << 16 | to as u32);
            }
            _ => integer(&mut words, to as u32, u64::from(what) - 1),
        }
    }
    let call = words.len() as u32 * 4;
    words.push(0x9400_0000);
    let load = 1 << 22;
    if !floats.is_empty() {
        for &n in &floats {
            words.push(match (n, result) {
                // ldr q1, [sp, #16]
                (0, Result::Float) => 0x3dc0_0000 | 1 << 10 | SP << 5 | 1,
                _ => float(n) | load,
            });
        }
        add_imm(&mut words, false, SP, SP, 512);
    }
    for n in ints {
        match (n, result) {
            // ldr x1, [sp, #24]
            (0, Result::Int) => words.push(0xf940_0000 | 3 << 10 | SP << 5 | 1),
            (0, Result::Pair) => {}
            _ => words.push(int(n) | load),
        }
    }
    words.extend([0xa8c9_7bfd, 0xd65f_03c0]);
    Code {
        hot: 4 * words.len() as u32,
        cross: Vec::new(),
        bytes: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        counts: Counts::default(),
        relocs: vec![Reloc {
            offset: call,
            kind: RelocKind::Branch,
            target: Target::Sym(sym),
        }],
    }
}
