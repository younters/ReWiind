//! Chooses machine instructions. Each block is walked backwards, so an instruction is chosen
//! only once something already chosen reads it, and a reader may absorb what it reads.

mod lower;

use super::Abi;
use super::inst::{Result, *};
use crate::ir::*;
use regalloc2::{Operand, RegClass, VReg};

/// Uses at the start of an instruction, definitions at its end, unless said otherwise.
#[derive(Clone, Copy)]
enum O {
    Use(VReg),
    Def(VReg),
    /// A definition in the register of operand `n`.
    Reuse(VReg, usize),
    UseAt(VReg, regalloc2::PReg),
    DefAt(VReg, regalloc2::PReg),
    /// Wherever it is, a stack slot too.
    Any(VReg),
    /// The zero register.
    Zero,
}

/// How a load gives its value straight to its only reader.
#[derive(Clone, Copy)]
enum Absorbed {
    /// Sign-extended, to 64 bits or 32.
    Signed(VReg, bool),
    /// Into a float register.
    Float(VReg),
}

type Chosen = (MInst, Vec<Operand>);

/// Something cheap to make again rather than keep.
#[derive(Clone, Copy)]
enum Made {
    Constant(V),
    Base(VReg, i64),
}

struct Select<'f> {
    f: &'f Func,
    m: Machine,
    callee_abi: &'f dyn Fn(Sym) -> Abi,
    regs: Vec<Option<VReg>>,
    /// Readers of each value, over the whole function.
    readers: Vec<u32>,
    /// The instructions of the block, last first; each with its operands.
    out: Vec<Chosen>,
    /// The instructions being chosen for one value, in order.
    now: Vec<Chosen>,
    /// Constants of `Machine::known`.
    names: Map<u64, VReg>,
    /// Constants since the last call going backwards: one register each.
    constants: Map<V, VReg>,
    /// Constants that another block has made, by `keep`: the block being walked reads some,
    /// and those it makes for others have their registers here first.
    kept: std::collections::HashMap<V, B>,
    shared: std::collections::HashMap<(B, V), VReg>,
    /// Addresses near a register that loads and stores reach from, like constants.
    bases: Map<(VReg, i64), VReg>,
    /// Constants and bases whose region has ended.
    retired: Vec<(VReg, Made)>,
    absorbed: Map<V, Absorbed>,
    pairs: Map<V, [VReg; 2]>,
    slots: Vec<u32>,
    cold: bool,
    /// Whether this function may leave through a jump to another.
    tails: bool,
    error: Option<String>,
}

const RD: u8 = 0;
const RN: u8 = 5;
const RA: u8 = 10;
const RM: u8 = 16;

const W: u32 = 1 << 31;
const Q: u32 = 1 << 30;

fn class(ty: Ty) -> RegClass {
    if ty.is_int() {
        RegClass::Int
    } else {
        RegClass::Float
    }
}

/// `N:immr:imms` of a logical immediate.
pub fn logical(value: u64, wide: bool) -> Option<u32> {
    let value = if wide {
        value
    } else {
        let low = value & 0xffff_ffff;
        low | low << 32
    };
    if value == 0 || value == u64::MAX {
        return None;
    }
    let mut size = 64;
    while size > 2 {
        let half = size / 2;
        let mask = (1u64 << half) - 1;
        if value & mask != value >> half & mask {
            break;
        }
        size = half;
    }
    let mask = if size == 64 {
        u64::MAX
    } else {
        (1 << size) - 1
    };
    let element = value & mask;
    let ones = element.count_ones();
    // Rotated so the ones are at the bottom.
    let rotate = (0..size).find(|&r| {
        let turned = if r == 0 {
            element
        } else {
            (element >> r | element << (size - r)) & mask
        };
        turned == (1u64 << ones) - 1 || ones == 64
    })?;
    let immr = (size - rotate) % size;
    let n = u32::from(size == 64);
    let imms = (!(size * 2 - 1) & 0x3f) | (ones - 1);
    if !wide && n != 0 {
        return None;
    }
    Some(n << 22 | immr << 16 | imms << 10)
}

fn one_word(value: u64) -> bool {
    let mut words = Vec::new();
    super::emit::integer(&mut words, 0, value);
    words.len() == 1
}

/// The byte a view of guest memory holds where no memory is (`guest_ram::PATTERN` in the
/// runtime). Every load through the view compares its value with this byte repeated, and
/// hardly anything else does.
const NO_MEMORY: u64 = 0xe1e1_e1e1_e1e1_e1e1;

/// Whether the value is what a load finds where no memory is.
fn no_memory(value: u64, ty: Ty) -> bool {
    let unused = 64 - ty.bits();
    value << unused == NO_MEMORY << unused
}

fn cond(cc: Cc) -> Cond {
    match cc {
        Cc::Eq => Cond::Eq,
        Cc::Ne => Cond::Ne,
        Cc::Ult => Cond::Lo,
        Cc::Ule => Cond::Ls,
        Cc::Ugt => Cond::Hi,
        Cc::Uge => Cond::Hs,
        Cc::Slt => Cond::Lt,
        Cc::Sle => Cond::Le,
        Cc::Sgt => Cond::Gt,
        Cc::Sge => Cond::Ge,
    }
}

/// The condition after a float comparison, where one says it.
fn float_cond(cc: Fcc) -> Option<Cond> {
    const LT: u8 = Fcc::LT;
    const EQ: u8 = Fcc::EQ;
    const GT: u8 = Fcc::GT;
    const UN: u8 = Fcc::UN;
    const PAIRS: [(u8, Cond); 7] = [
        (LT, Cond::Mi),
        (EQ, Cond::Eq),
        (GT, Cond::Gt),
        (UN, Cond::Vs),
        (LT | EQ, Cond::Ls),
        (GT | EQ, Cond::Ge),
        (LT | UN, Cond::Lt),
    ];
    let direct = PAIRS.iter().find(|p| p.0 == cc.0).map(|p| p.1);
    direct.or_else(|| PAIRS.iter().find(|p| p.0 == cc.not().0).map(|p| p.1.not()))
}

/// Flags that make `cond` true.
fn flags_for(cond: Cond) -> u32 {
    const N: u32 = 8;
    const Z: u32 = 4;
    const C: u32 = 2;
    const V: u32 = 1;
    match cond {
        Cond::Eq | Cond::Ls | Cond::Le => Z,
        Cond::Ne | Cond::Lo | Cond::Pl | Cond::Vc | Cond::Ge | Cond::Gt => 0,
        Cond::Hs | Cond::Hi => C,
        Cond::Mi | Cond::Lt => N,
        Cond::Vs => V,
    }
}

/// The successors a terminator ends with, their arguments, and the constants each edge makes.
#[derive(Default, Clone)]
struct End {
    succs: Vec<B>,
    args: Vec<Vec<VReg>>,
    constants: Vec<Vec<Chosen>>,
}

pub fn select(
    f: &Func,
    freq: &[f32],
    abi: Abi,
    callee_abi: &dyn Fn(Sym) -> Abi,
) -> std::result::Result<Machine, String> {
    let rpo = f.rpo();
    let mut number = vec![NONE; f.blocks.len()];
    for (i, &b) in rpo.iter().enumerate() {
        number[b as usize] = i as B;
    }
    let mut readers = vec![0u32; f.insts.len()];
    let mut slot_used = vec![false; f.slots.len()];
    for &b in &rpo {
        for &v in &f.blocks[b as usize].insts {
            f.for_each_use(v, |a| readers[a as usize] += 1);
            if f.at(v).op == Op::SlotAddr {
                slot_used[f.at(v).imm as usize] = true;
            }
        }
        f.for_each_term_use(b, |a| readers[a as usize] += 1);
    }
    let mut slots = Vec::with_capacity(f.slots.len());
    let mut slot_bytes = 0u32;
    for (&size, used) in f.slots.iter().zip(slot_used) {
        slots.push(slot_bytes);
        if used {
            slot_bytes += size.next_multiple_of(16);
        }
    }
    let mut s = Select {
        f,
        m: Machine {
            slots: slot_bytes,
            ..Machine::default()
        },
        callee_abi,
        regs: vec![None; f.insts.len()],
        readers,
        out: Vec::new(),
        now: Vec::new(),
        names: Map::default(),
        constants: Map::default(),
        kept: Default::default(),
        shared: Default::default(),
        bases: Map::default(),
        retired: Vec::new(),
        absorbed: Map::default(),
        pairs: Map::default(),
        slots,
        cold: false,
        tails: abi == Abi::C,
        error: None,
    };
    let frequency = |b: B| freq.get(b as usize).copied().unwrap_or(1.0);
    // A value's readers all come after its block in this order, so walking it backwards
    // sees them first. What goes around a loop does so through parameters.
    let rare = |b: B| frequency(b) < 0.02;
    let mut kept = super::keep::plan(f, &rpo, &rare, &|b, call| s.is_call(call, rare(b)));
    let mut lists: Vec<Vec<Chosen>> = vec![Vec::new(); rpo.len()];
    let mut ends: Vec<End> = vec![End::default(); rpo.len()];
    for (i, &b) in rpo.iter().enumerate().rev() {
        s.cold = rare(b);
        s.kept = std::mem::take(&mut kept[b as usize]);
        s.start(b);
        ends[i] = s.terminator(b, &number);
        s.done();
        for &v in f.blocks[b as usize].insts.iter().rev() {
            s.value(v);
            s.done();
        }
        if i == 0 {
            s.arguments();
            s.done();
        }
        if let Some(e) = s.error.take() {
            return Err(e);
        }
        let mut list = std::mem::take(&mut s.out);
        list.reverse();
        s.constants_in(&mut list);
        repeated_tests(&mut list);
        lists[i] = super::pair::pair(list);
    }
    // Split critical edges.
    let mut count = vec![0u32; rpo.len()];
    count[0] = 1;
    for end in &ends {
        for &to in &end.succs {
            count[to as usize] += 1;
        }
    }
    let mut extra: Vec<(B, Vec<VReg>, Vec<Chosen>, f32)> = Vec::new();
    for (i, end) in ends.iter_mut().enumerate() {
        if end.succs.len() < 2 {
            continue;
        }
        let here = frequency(rpo[i]);
        for n in 0..end.succs.len() {
            let to = end.succs[n];
            if count[to as usize] > 1 {
                let there = frequency(rpo[to as usize]);
                end.succs[n] = (rpo.len() + extra.len()) as B;
                let args = std::mem::take(&mut end.args[n]);
                let constants = std::mem::take(&mut end.constants[n]);
                extra.push((to, args, constants, here.min(there)));
            }
        }
    }
    let params: Vec<Vec<VReg>> = rpo
        .iter()
        .enumerate()
        .map(|(i, &b)| {
            let params = &f.blocks[b as usize].params;
            if i == 0 {
                Vec::new()
            } else {
                params.iter().map(|&p| s.reg(p)).collect()
            }
        })
        .collect();
    let mut m = s.m;
    let add = |m: &mut Machine, list: Vec<Chosen>| {
        for (mut inst, operands) in list {
            inst.first = m.operands.len() as u32;
            inst.count = operands.len() as u16;
            m.operands.extend(operands);
            m.insts.push(inst);
        }
    };
    let blocks = |succs: &[B]| {
        succs
            .iter()
            .map(|&t| regalloc2::Block::new(t as usize))
            .collect()
    };
    for ((list, end), (i, params)) in lists
        .into_iter()
        .zip(ends)
        .zip(params.into_iter().enumerate())
    {
        let start = m.insts.len() as u32;
        add(&mut m, list);
        // The branch names its targets by what the edges became.
        if let Some(last) = m.insts.last_mut() {
            match &mut last.kind {
                Kind::Jump(to) => *to = end.succs[0],
                Kind::If(_, yes, no) => (*yes, *no) = (end.succs[0], end.succs[1]),
                Kind::Switch(table) => m.tables[*table as usize].clone_from(&end.succs),
                _ => {}
            }
        }
        m.blocks.push(MBlock {
            start,
            end: m.insts.len() as u32,
            succs: blocks(&end.succs),
            preds: Vec::new(),
            params,
            args: end.args,
            freq: frequency(rpo[i]),
        });
    }
    for (to, args, constants, freq) in extra {
        let start = m.insts.len() as u32;
        add(&mut m, constants);
        add(&mut m, vec![(plain(Kind::Jump(to), 0), Vec::new())]);
        m.blocks.push(MBlock {
            start,
            end: m.insts.len() as u32,
            succs: blocks(&[to]),
            preds: Vec::new(),
            params: Vec::new(),
            args: vec![args],
            freq,
        });
    }
    for b in 0..m.blocks.len() {
        for i in 0..m.blocks[b].succs.len() {
            let to = m.blocks[b].succs[i].index();
            m.blocks[to].preds.push(regalloc2::Block::new(b));
        }
    }
    Ok(m)
}

pub fn plain(kind: Kind, word: u32) -> MInst {
    MInst {
        kind,
        word,
        at: [NOWHERE; 4],
        first: 0,
        count: 0,
        access: Access::None,
        moves: NONE,
    }
}

/// Whether a word sets the flags.
fn sets_flags(word: u32) -> bool {
    // adds and subs, ands, conditional compares, float compares.
    word & 0x3f00_0000 == 0x2b00_0000
        || word & 0x3f00_0000 == 0x3100_0000
        || word & 0x7f80_0000 == 0x7200_0000
        || word & 0x7f00_0000 == 0x6a00_0000
        || word & 0x3fe0_0000 == 0x3a40_0000
        || word & 0xff20_fc07 == 0x1e20_2000
        || word & 0xff20_0c00 == 0x1e20_0400
}

/// Drops a comparison the flags already hold.
fn repeated_tests(list: &mut Vec<Chosen>) {
    let mut last: Option<Chosen> = None;
    list.retain(|entry| {
        let (inst, operands) = entry;
        if matches!(inst.access, Access::All) {
            last = None;
        }
        if inst.kind != Kind::Word || !sets_flags(inst.word) {
            return true;
        }
        let same = last
            .as_ref()
            .is_some_and(|l| l.0.word == inst.word && l.0.at == inst.at && l.1 == *operands);
        // A conditional comparison reads the flags it replaces.
        let conditional =
            inst.word & 0x3fe0_0000 == 0x3a40_0000 || inst.word & 0xff20_0c00 == 0x1e20_0400;
        if conditional {
            last = None;
            return true;
        }
        last = Some(entry.clone());
        !same
    });
}

/// The instruction that makes a constant.
fn constant(f: &Func, slots: &[u32], v: V, r: VReg) -> Chosen {
    let i = f.at(v);
    let kind = match i.op {
        Op::SlotAddr => Kind::Slot(slots[i.imm as usize]),
        Op::Undef => Kind::None,
        _ if i.ty.is_int() => Kind::Int(i.imm as u64),
        _ => Kind::Float(i.imm as u64, f.high_bits(v), i.ty.bits() == 128),
    };
    let mut inst = plain(kind, 0);
    inst.at[0] = RD;
    (inst, vec![Operand::reg_def(r)])
}

/// The scaled-offset load of a type, and its size's log.
fn load_word(ty: Ty) -> (u32, u32) {
    match ty.bits() {
        0..=8 => (0x3940_0000, 0),
        16 => (0x7940_0000, 1),
        32 if ty.is_int() => (0xb940_0000, 2),
        32 => (0xbd40_0000, 2),
        64 if ty.is_int() => (0xf940_0000, 3),
        64 => (0xfd40_0000, 3),
        _ => (0x3dc0_0000, 4),
    }
}
fn store_word(ty: Ty) -> (u32, u32) {
    let (word, log) = load_word(ty);
    // The opc field's load bit; 128-bit accesses use the next size up.
    (word & !(1 << 22), log)
}

/// Whether the ones of `mask` are one run, as (lowest, count).
fn run(mask: u64) -> Option<(u32, u32)> {
    if mask == 0 {
        return None;
    }
    let low = mask.trailing_zeros();
    let count = (mask >> low).trailing_ones();
    let whole = if count == 64 {
        u64::MAX
    } else {
        ((1 << count) - 1) << low
    };
    (whole == mask).then_some((low, count))
}

impl Select<'_> {
    fn fresh(&mut self, class: RegClass) -> VReg {
        self.m.vregs += 1;
        VReg::new(self.m.vregs - 1, class)
    }
    fn int(&mut self) -> VReg {
        self.fresh(RegClass::Int)
    }
    fn float(&mut self) -> VReg {
        self.fresh(RegClass::Float)
    }
    fn i(&self, v: V) -> Inst {
        *self.f.at(v)
    }
    fn once(&self, v: V) -> bool {
        self.readers[v as usize] == 1
    }
    fn fail(&mut self, what: &str, v: V) {
        if self.error.is_none() {
            let i = self.i(v);
            let from = i.args().first().map(|&a| self.f.ty(a));
            self.error = Some(format!("{what}: {:?} {:?} of {from:?}", i.op, i.ty));
        }
    }

    /// Whether the bits of `v`'s register above its type are zero.
    fn clean(&self, v: V) -> bool {
        let i = self.i(v);
        match i.op {
            _ if i.ty == Ty::I1 || i.ty == Ty::I64 => true,
            Op::Const | Op::Load | Op::Zext => true,
            Op::Param | Op::Call | Op::Undef | Op::Part | Op::Trunc => false,
            Op::And if i.ty.bits() < 32 => self.clean(i.args[0]) || self.clean(i.args[1]),
            Op::Or | Op::Xor if i.ty.bits() < 32 => self.clean(i.args[0]) && self.clean(i.args[1]),
            Op::Select if i.ty.bits() < 32 => self.clean(i.args[1]) && self.clean(i.args[2]),
            Op::Bswap if i.ty == Ty::I16 => self.clean(i.args[0]),
            Op::Lshr => true,
            _ => i.ty.bits() >= 32,
        }
    }

    /// The value whose register `v` is: conversions that change no bit share one.
    fn root(&self, mut v: V) -> V {
        loop {
            let i = self.i(v);
            let a = i.args[0];
            let same = match i.op {
                Op::Trunc => i.ty != Ty::I1 && !i.ty.is_vector(),
                Op::Bitcast => class(i.ty) == class(self.f.ty(a)),
                Op::Zext => !i.ty.is_vector() && self.clean(a),
                Op::Sext => i.ty == self.f.ty(a),
                Op::Lane => i.imm == 0 && !i.ty.is_int(),
                Op::SetLane => {
                    if i.imm == 0 && !self.f.ty(i.args[1]).is_int() && self.i(a).op == Op::Undef {
                        v = i.args[1];
                        continue;
                    }
                    false
                }
                _ => false,
            };
            if !same {
                return v;
            }
            v = a;
        }
    }

    fn reg(&mut self, v: V) -> VReg {
        let v = self.root(v);
        let i = self.i(v);
        match i.op {
            Op::Const | Op::Undef | Op::SlotAddr => {
                if let Some(&r) = self.constants.get(&v) {
                    return r;
                }
                if let Some(&maker) = self.kept.get(&v) {
                    // Its maker comes later in this walk, and makes it if anyone asked.
                    if let Some(&r) = self.shared.get(&(maker, v)) {
                        return r;
                    }
                    let r = self.fresh(class(i.ty));
                    self.shared.insert((maker, v), r);
                    return r;
                }
                let r = self.fresh(class(i.ty));
                self.constants.insert(v, r);
                return r;
            }
            Op::Part => return self.pair(i.args[0], v)[i.imm as usize & 1],
            _ => {}
        }
        if let Some(r) = self.regs[v as usize] {
            return r;
        }
        if i.ty == Ty::Pair || i.ty == Ty::Void {
            self.fail("register", v);
        }
        let r = self.fresh(class(i.ty));
        self.regs[v as usize] = Some(r);
        r
    }

    /// Whether a call in a rare block, or not, may change registers of the caller.
    fn is_call(&self, call: u32, rare: bool) -> bool {
        let info = &self.f.calls[call as usize];
        let Callee::Sym(sym) = info.callee else {
            return true;
        };
        if (self.callee_abi)(sym) == Abi::Preserve {
            return false;
        }
        let types: Vec<Ty> = info.args.iter().map(|&a| self.f.ty(a)).collect();
        !(rare || info.cold) || Self::places(&types).1 != 0
    }

    /// Begins the walk of a block, from its end: what later blocks read is wanted there.
    fn start(&mut self, b: B) {
        let constants = &mut self.constants;
        self.shared.retain(|&(maker, v), &mut r| {
            if maker == b {
                constants.insert(v, r);
            }
            maker != b
        });
    }

    /// The registers of a pair's two elements.
    fn pair(&mut self, v: V, reader: V) -> [VReg; 2] {
        let i = self.i(v);
        match i.op {
            Op::MkPair => [self.reg(i.args[0]), self.reg(i.args[1])],
            Op::Call => {
                if let Some(&p) = self.pairs.get(&v) {
                    return p;
                }
                let p = [self.int(), self.int()];
                self.pairs.insert(v, p);
                p
            }
            _ => {
                self.fail("pair", reader);
                [self.int(), self.int()]
            }
        }
    }

    /// An upper bound on the bits `v` has set, by what makes it.
    fn width(&self, v: V) -> u32 {
        let i = self.i(v);
        let full = i.ty.bits();
        match i.op {
            Op::Load => full,
            Op::Zext => self.width(i.args[0]).min(self.f.ty(i.args[0]).bits()),
            Op::Trunc => self.width(i.args[0]).min(full),
            Op::And => {
                let m = self
                    .f
                    .as_const(i.args[1])
                    .map_or(full, |m| 64 - m.leading_zeros());
                m.min(self.width(i.args[0]))
            }
            Op::Lshr => {
                let n = self.f.as_const(i.args[1]).unwrap_or(0) as u32;
                self.width(i.args[0]).saturating_sub(n)
            }
            _ => full,
        }
    }

    /// The register of `v`, with the bits above its type zero.
    fn zreg(&mut self, v: V) -> VReg {
        let r = self.reg(v);
        if self.clean(v) {
            return r;
        }
        let d = self.int();
        match self.f.ty(v).bits() {
            8 => self.rr(0x1200_1c00, d, r),
            16 => self.rr(0x1200_3c00, d, r),
            _ => self.word(0x2a00_03e0, &[(O::Def(d), RD), (O::Use(r), RM)]),
        }
        d
    }
    /// The register of `v`, sign-extended to 32 bits at least.
    fn sreg(&mut self, v: V) -> VReg {
        let r = self.reg(v);
        let bits = self.f.ty(v).bits();
        if bits >= 32 {
            return r;
        }
        let d = self.int();
        self.rr(0x1300_0000 | (bits - 1) << 10, d, r);
        d
    }
    /// The register of `v`, or the zero register for zero.
    fn z(&mut self, v: V) -> O {
        if self.f.ty(v).is_int() && self.f.as_const(v) == Some(0) {
            O::Zero
        } else {
            O::Use(self.reg(v))
        }
    }

    fn push(&mut self, kind: Kind, word: u32, operands: &[(O, u8)]) {
        let mut inst = plain(kind, word);
        let mut list = Vec::with_capacity(operands.len());
        for &(o, bit) in operands {
            let operand = match o {
                O::Use(r) => Operand::reg_use(r),
                O::Def(r) => Operand::reg_def(r),
                O::Reuse(r, n) => Operand::reg_reuse_def(r, n),
                O::UseAt(r, p) => Operand::reg_fixed_use(r, p),
                O::DefAt(r, p) => Operand::reg_fixed_def(r, p),
                O::Any(r) => Operand::any_use(r),
                O::Zero => {
                    inst.word |= 31 << bit;
                    continue;
                }
            };
            if list.len() < 4 {
                inst.at[list.len()] = bit;
            }
            list.push(operand);
        }
        if matches!(kind, Kind::Call(_) | Kind::CallReg | Kind::ColdCall(..)) {
            inst.access = Access::All;
        }
        if inst.access == Access::All || matches!(kind, Kind::Tail(_) | Kind::TailReg) {
            inst.moves = self.m.moves.len() as u32 - 1;
        }
        self.now.push((inst, list));
    }
    fn word(&mut self, word: u32, operands: &[(O, u8)]) {
        self.push(Kind::Word, word, operands);
    }
    fn rrr(&mut self, word: u32, d: VReg, n: VReg, m: VReg) {
        self.word(word, &[(O::Def(d), RD), (O::Use(n), RN), (O::Use(m), RM)]);
    }
    fn rr(&mut self, word: u32, d: VReg, n: VReg) {
        self.word(word, &[(O::Def(d), RD), (O::Use(n), RN)]);
    }
    /// `d` starts as `old` and `n` goes into part of it.
    fn into(&mut self, word: u32, d: VReg, old: VReg, n: VReg) {
        self.word(
            word,
            &[
                (O::Use(old), NOWHERE),
                (O::Reuse(d, 0), RD),
                (O::Use(n), RN),
            ],
        );
    }

    /// Moves what was chosen for one value to the block's list.
    fn done(&mut self) {
        while let Some(inst) = self.now.pop() {
            self.out.push(inst);
        }
    }

    /// Ends the region in which constants share registers: they are cheaper to make again
    /// than to keep across a call.
    fn retire(&mut self) {
        let old = std::mem::take(&mut self.constants);
        self.retired
            .extend(old.into_iter().map(|(v, r)| (r, Made::Constant(v))));
        let old = std::mem::take(&mut self.bases);
        self.retired
            .extend(old.into_iter().map(|((b, n), r)| (r, Made::Base(b, n))));
    }

    fn make(&self, made: Made, r: VReg) -> Chosen {
        match made {
            Made::Constant(v) => constant(self.f, &self.slots, v, r),
            Made::Base(base, offset) => {
                let mut inst = plain(Kind::Word, 0x9140_0000 | ((offset >> 12) as u32) << 10);
                inst.at[..2].copy_from_slice(&[RD, RN]);
                (inst, vec![Operand::reg_def(r), Operand::reg_use(base)])
            }
        }
    }

    /// Puts each constant's instruction before its first reader.
    fn constants_in(&mut self, list: &mut Vec<Chosen>) {
        self.retire();
        if self.retired.is_empty() {
            return;
        }
        let mut from: Map<usize, Made> = Map::default();
        for (r, v) in self.retired.drain(..) {
            from.insert(r.vreg(), v);
        }
        let last = list.len() - 1;
        let old = std::mem::replace(list, Vec::with_capacity(list.len() + from.len()));
        for (n, entry) in old.into_iter().enumerate() {
            for op in &entry.1 {
                if let Some(v) = from.remove(&op.vreg().vreg()) {
                    list.push(self.make(v, op.vreg()));
                }
            }
            if n == last {
                // Read by the edge's arguments only.
                let mut rest: Vec<(usize, V)> = from
                    .drain()
                    .filter_map(|(r, made)| match made {
                        Made::Constant(v) => Some((r, v)),
                        Made::Base(..) => None,
                    })
                    .collect();
                rest.sort_unstable();
                for (r, v) in rest {
                    let r = VReg::new(r, class(self.f.ty(v)));
                    list.push(constant(self.f, &self.slots, v, r));
                }
            }
            list.push(entry);
        }
    }

    /// A register for an argument with a fixed place: constants are made right there.
    fn placed(&mut self, v: V) -> VReg {
        let root = self.root(v);
        let i = self.i(root);
        if matches!(i.op, Op::Const | Op::Undef | Op::SlotAddr) {
            let r = self.fresh(class(i.ty));
            let made = constant(self.f, &self.slots, root, r);
            self.now.push(made);
            return r;
        }
        if self.f.ty(v).bits() < 32 && !self.clean(v) {
            return self.zreg(v);
        }
        let r = self.reg(v);
        if self.once(root) && i.op != Op::Param {
            return r;
        }
        // A copy, so the value itself may live anywhere.
        let copy = self.fresh(r.class());
        self.copy(copy, r);
        copy
    }
    fn copy(&mut self, d: VReg, n: VReg) {
        if n.class() == RegClass::Int {
            self.word(0xaa00_03e0, &[(O::Def(d), RD), (O::Use(n), RM)]);
        } else {
            self.word(
                0x4ea0_1c00,
                &[(O::Def(d), RD), (O::Use(n), RN), (O::Use(n), RM)],
            );
        }
    }

    /// Where each argument goes: a register, or an offset on the stack.
    fn places(types: &[Ty]) -> (Vec<std::result::Result<regalloc2::PReg, u32>>, u32) {
        let (mut ints, mut floats, mut stack) = (0, 0, 0u32);
        let list = types
            .iter()
            .map(|ty| {
                let (n, reg): (&mut usize, fn(usize) -> regalloc2::PReg) = if ty.is_int() {
                    (&mut ints, |n| x(n))
                } else {
                    (&mut floats, |n| v(n))
                };
                if *n < 8 {
                    *n += 1;
                    return Ok(reg(*n - 1));
                }
                let size = ty.bytes();
                stack = stack.next_multiple_of(size);
                stack += size;
                Err(stack - size)
            })
            .collect();
        (list, stack)
    }

    fn arguments(&mut self) {
        let params = self.f.blocks[0].params.clone();
        let types: Vec<Ty> = params.iter().map(|&p| self.f.ty(p)).collect();
        let (places, _) = Self::places(&types);
        if !self.tails {
            for &reg in places.iter().flatten() {
                self.m.free.add(reg);
            }
        }
        let mut fixed = Vec::new();
        let mut loads = Vec::new();
        let mut copies = Vec::new();
        for ((&p, place), ty) in params.iter().zip(places).zip(types) {
            let r = self.reg(p);
            match place {
                Ok(reg) if self.m.calls => {
                    let copy = self.fresh(r.class());
                    copies.push((r, copy));
                    fixed.push((O::DefAt(copy, reg), NOWHERE));
                }
                Ok(reg) => fixed.push((O::DefAt(r, reg), NOWHERE)),
                Err(offset) => loads.push((r, offset, load_word(ty))),
            }
        }
        self.push(Kind::None, 0, &fixed);
        for (r, copy) in copies {
            self.copy(r, copy);
        }
        // Those on the stack are loaded just before what reads them first, if that is here:
        // all at once they may take more registers than there are. `out` runs backwards.
        for (r, offset, (word, log)) in loads {
            let reads = |(_, list): &Chosen| list.iter().any(|o| o.vreg() == r);
            let mut inst = plain(Kind::GetArg(offset), word | log);
            inst.at[0] = RD;
            let load = (inst, vec![Operand::reg_def(r)]);
            match self.out.iter().rposition(reads) {
                Some(n) => self.out.insert(n + 1, load),
                None => self.now.push(load),
            }
        }
    }

    /// Notes where the arguments in registers come from and reads them. The next call pushed
    /// takes the list.
    fn moves(
        &mut self,
        args: &[V],
        places: &[std::result::Result<regalloc2::PReg, u32>],
        operands: &mut Vec<(O, u8)>,
    ) {
        let mut list = Vec::with_capacity(args.len());
        for (&a, place) in args.iter().zip(places) {
            let Ok(to) = *place else { continue };
            let root = self.root(a);
            let i = self.i(root);
            let from = match i.op {
                Op::Undef => From::Nothing,
                Op::Const if i.ty.is_int() => From::Int(i.imm as u64 & self.f.ty(a).mask()),
                _ => {
                    let narrow = self.f.ty(a).bits() < 32;
                    let r = if narrow { self.zreg(a) } else { self.reg(a) };
                    operands.push((O::Any(r), NOWHERE));
                    From::Operand(operands.len() as u8 - 1)
                }
            };
            list.push((to, from));
        }
        self.m.moves.push(list);
    }

    fn call(&mut self, call: u32, result: V, ty: Ty) {
        let info = &self.f.calls[call as usize];
        let types: Vec<Ty> = info.args.iter().map(|&a| self.f.ty(a)).collect();
        let (places, stack) = Self::places(&types);
        self.m.outgoing = self.m.outgoing.max(stack.next_multiple_of(16));
        let mut operands = Vec::new();
        for ((&a, place), &ty) in info.args.iter().zip(&places).zip(&types) {
            if let Err(offset) = *place {
                let (word, log) = store_word(ty);
                let a = self.z(a);
                let mut inst = plain(Kind::PutArg(offset), word | log);
                inst.at[0] = NOWHERE;
                let operands = match a {
                    O::Use(r) => vec![Operand::reg_use(r)],
                    _ => Vec::new(),
                };
                self.now.push((inst, operands));
            }
        }
        let target = match info.callee {
            Callee::Value(target) => {
                // Not where an argument goes.
                operands.push((O::UseAt(self.reg(target), x(9)), RN));
                true
            }
            Callee::Sym(_) => false,
        };
        self.moves(&info.args, &places, &mut operands);
        let used = result != NONE && self.readers[result as usize] > 0;
        let kind = match ty {
            Ty::Void => Result::None,
            Ty::Pair => Result::Pair,
            ty if ty.is_int() => Result::Int,
            _ => Result::Float,
        };
        let mut results = Vec::new();
        let mut after = None;
        if ty == Ty::Pair && result != NONE {
            let p = self.pair(result, result);
            results.extend([
                (O::DefAt(p[0], x(0)), NOWHERE),
                (O::DefAt(p[1], x(1)), NOWHERE),
            ]);
        } else if used || (kind != Result::None && result != NONE) {
            let r = self.reg(result);
            let at = if ty.is_int() { x(0) } else { v(0) };
            if self.readers[result as usize] > 1 {
                let copy = self.fresh(r.class());
                results.push((O::DefAt(copy, at), NOWHERE));
                after = Some((r, copy));
            } else {
                results.push((O::DefAt(r, at), NOWHERE));
            }
        }
        match info.callee {
            Callee::Sym(sym) => {
                operands.extend(results);
                if !self.is_call(call, self.cold) {
                    let kind = if used { kind } else { Result::None };
                    let through = (self.callee_abi)(sym) != Abi::Preserve;
                    self.push(Kind::ColdCall(sym, kind, through), 0, &operands);
                } else {
                    self.push(Kind::Call(sym), 0, &operands);
                    self.m.calls = true;
                    self.retire_before();
                }
            }
            Callee::Value(_) => {
                debug_assert!(target);
                operands.extend(results);
                self.push(Kind::CallReg, 0xd63f_0000, &operands);
                self.m.calls = true;
                self.retire_before();
            }
        }
        if let Some((r, copy)) = after {
            self.copy(r, copy);
        }
    }

    /// Constants asked for by a call itself belong to the code before it, those asked for
    /// earlier in this walk to the code after it.
    fn retire_before(&mut self) {
        let mine: Vec<usize> = self
            .now
            .iter()
            .flat_map(|(_, ops)| ops.iter().map(|o| o.vreg().vreg()))
            .collect();
        let old = std::mem::take(&mut self.constants);
        for (v, r) in old {
            if mine.contains(&r.vreg()) {
                self.constants.insert(v, r);
            } else {
                self.retired.push((r, Made::Constant(v)));
            }
        }
        for (key, r) in std::mem::take(&mut self.bases) {
            if mine.contains(&r.vreg()) {
                self.bases.insert(key, r);
            } else {
                self.retired.push((r, Made::Base(key.0, key.1)));
            }
        }
    }

    fn terminator(&mut self, b: B, number: &[B]) -> End {
        let term = &self.f.blocks[b as usize].term;
        let mut end = End::default();
        let edges = term.edges();
        let many = edges.len() > 1;
        for e in edges {
            end.succs.push(number[e.to as usize]);
            let mut made = Vec::new();
            let mut list = Vec::with_capacity(e.args.len());
            for &a in &e.args {
                let root = self.root(a);
                let i = self.i(root);
                let integer = i.op == Op::Const && i.ty.is_int();
                if integer && (many || self.cold || one_word(i.imm as u64)) {
                    list.push(self.known(i.imm as u64));
                } else if many
                    // A split edge makes its own constants.
                    && matches!(i.op, Op::Const | Op::Undef | Op::SlotAddr)
                {
                    let r = self.fresh(class(i.ty));
                    made.push(constant(self.f, &self.slots, root, r));
                    list.push(r);
                } else {
                    list.push(self.reg(a));
                }
            }
            end.args.push(list);
            end.constants.push(made);
        }
        match term {
            Term::Jump(_) => self.push(Kind::Jump(0), 0, &[]),
            Term::If(v, ..) => {
                let (test, reg) = self.test(*v);
                match reg {
                    Some(r) => self.push(Kind::If(test, 0, 0), 0, &[(O::Use(r), RD)]),
                    None => self.push(Kind::If(test, 0, 0), 0, &[]),
                }
            }
            Term::Switch(v, _, cases) => self.switch(*v, cases, &mut end),
            Term::Ret(v) => {
                let mut operands = Vec::new();
                if *v != NONE {
                    if self.f.ty(*v) == Ty::Pair {
                        let p = self.pair(*v, *v);
                        operands.push((O::UseAt(p[0], x(0)), NOWHERE));
                        operands.push((O::UseAt(p[1], x(1)), NOWHERE));
                    } else {
                        let float = !self.f.ty(*v).is_int();
                        let at = if float { super::inst::v(0) } else { x(0) };
                        operands.push((O::UseAt(self.placed(*v), at), NOWHERE));
                    }
                }
                self.push(Kind::Ret, 0, &operands);
            }
            Term::Tail(call) => self.tail(*call),
            Term::Unreachable => self.push(Kind::Trap, 0, &[]),
        }
        end
    }

    /// The name of a constant on the ways out of blocks.
    fn known(&mut self, value: u64) -> VReg {
        if let Some(&r) = self.names.get(&value) {
            return r;
        }
        let r = self.fresh(RegClass::Int);
        self.names.insert(value, r);
        self.m.known.insert(r.vreg() as u32, value);
        r
    }

    fn tail(&mut self, call: u32) {
        let info = &self.f.calls[call as usize];
        let types: Vec<Ty> = info.args.iter().map(|&a| self.f.ty(a)).collect();
        let (places, stack) = Self::places(&types);
        if stack != 0 || !self.tails {
            if self.error.is_none() {
                self.error = Some("a tail call with arguments on the stack".into());
            }
            return;
        }
        let mut operands = Vec::new();
        if let Callee::Value(target) = info.callee {
            // Not a register the epilogue restores.
            operands.push((O::UseAt(self.reg(target), x(9)), RN));
        }
        self.moves(&info.args, &places, &mut operands);
        match info.callee {
            Callee::Sym(sym) => self.push(Kind::Tail(sym), 0, &operands),
            Callee::Value(_) => {
                self.push(Kind::TailReg, 0xd61f_0000, &operands);
            }
        }
    }

    /// A table over the cases, which `module` has made dense.
    fn switch(&mut self, v: V, cases: &[(u64, Edge)], end: &mut End) {
        let low = cases.iter().map(|c| c.0).min().unwrap_or(0);
        let high = cases.iter().map(|c| c.0).max().unwrap_or(0);
        let mut index = self.zreg(v);
        if low != 0 {
            let d = self.int();
            if low < 4096 {
                self.rr(0x5100_0000 | (low as u32) << 10, d, index);
            } else {
                let c = self.int();
                let mut inst = plain(Kind::Int(low), 0);
                inst.at[0] = RD;
                self.now.push((inst, vec![Operand::reg_def(c)]));
                self.rrr(0x4b00_0000, d, index, c);
            }
            index = d;
        }
        // Edges as the table sees them: the default, then one per index.
        let old = std::mem::take(end);
        let take = |n: usize, end: &mut End| {
            end.succs.push(old.succs[n]);
            end.args.push(old.args[n].clone());
            end.constants.push(old.constants[n].clone());
        };
        take(0, end);
        let mut at = vec![0; (high - low + 1) as usize];
        for (n, c) in cases.iter().enumerate() {
            at[(c.0 - low) as usize] = n + 1;
        }
        for n in at {
            take(n, end);
        }
        self.m.tables.push(Vec::new());
        let table = self.m.tables.len() as u32 - 1;
        self.push(Kind::Switch(table), 0, &[(O::Use(index), RD)]);
    }

    // Conditions.

    /// A branch's test of an `I1`, with the register it reads.
    fn test(&mut self, v: V) -> (Test, Option<VReg>) {
        let v = self.root(v);
        let i = self.i(v);
        match i.op {
            Op::Xor if self.f.as_const(i.args[1]) == Some(1) => {
                let (test, r) = self.test(i.args[0]);
                return (test.not(), r);
            }
            Op::Trunc => {
                let (r, bit) = self.bit_of(i.args[0], 0);
                return (Test::BitSet(bit), Some(r));
            }
            Op::Icmp(cc) if self.f.ty(i.args[0]).is_int() => {
                let (a, b) = (i.args[0], i.args[1]);
                let ty = self.f.ty(a);
                let top = ty.bits() - 1;
                match (cc, self.f.as_const(b)) {
                    (Cc::Eq | Cc::Ne, Some(0)) => {
                        let j = self.i(a);
                        let equal = |t: Test| if cc == Cc::Eq { t.not() } else { t };
                        if j.op == Op::And
                            && let Some(mask) = self.f.as_const(j.args[1])
                        {
                            if mask.is_power_of_two() {
                                let (r, bit) = self.bit_of(j.args[0], mask.trailing_zeros() as u8);
                                return (equal(Test::BitSet(bit)), Some(r));
                            }
                        } else if j.op != Op::And || !self.once(a) {
                            let r = self.zreg_for(a);
                            return (equal(Test::NonZero(ty == Ty::I64)), Some(r));
                        }
                    }
                    // The test after a load through the view, whose constant no compare can
                    // hold: what differs from it. Other constants keep the compare, as several
                    // tests can share one.
                    (Cc::Eq | Cc::Ne, Some(n))
                        if ty.bits() >= 32
                            && no_memory(n, ty)
                            && logical(n, ty == Ty::I64).is_some() =>
                    {
                        let (wide, imm) = (ty == Ty::I64, logical(n, ty == Ty::I64));
                        let r = self.zreg_for(a);
                        let rest = self.int();
                        let word = 0x5200_0000 | if wide { W } else { 0 } | imm.unwrap_or(0);
                        self.rr(word, rest, r);
                        let test = Test::NonZero(wide);
                        return (if cc == Cc::Eq { test.not() } else { test }, Some(rest));
                    }
                    (Cc::Slt, Some(0)) => {
                        return (Test::BitSet(top as u8), Some(self.reg(a)));
                    }
                    (Cc::Sge, Some(0)) => {
                        return (Test::BitClear(top as u8), Some(self.reg(a)));
                    }
                    (Cc::Sgt, Some(n)) if n == ty.mask() => {
                        return (Test::BitClear(top as u8), Some(self.reg(a)));
                    }
                    _ => {}
                }
            }
            Op::AnyOf => {
                let r = self.lanes(i.args[0]);
                return (Test::NonZero(true), Some(r));
            }
            _ => {}
        }
        if self.flagged(v) {
            return (Test::Cond(self.flags(v)), None);
        }
        (Test::NonZero(false), Some(self.reg(v)))
    }

    /// Bit `bit` of `v`, looking through shifts.
    fn bit_of(&mut self, v: V, bit: u8) -> (VReg, u8) {
        let v = self.root(v);
        let i = self.i(v);
        if i.op == Op::Lshr
            && let Some(n) = self.f.as_const(i.args[1])
            && n + u64::from(bit) < u64::from(i.ty.bits())
        {
            return self.bit_of(i.args[0], bit + n as u8);
        }
        (self.reg(v), bit)
    }

    /// A mask's two lanes in one integer register.
    fn lanes(&mut self, mask: V) -> VReg {
        let mut r = self.reg(mask);
        if self.f.ty(mask).bits() == 128 {
            let d = self.float();
            self.rr(0x0ea1_2800, d, r);
            r = d;
        }
        let d = self.int();
        self.rr(0x9e66_0000, d, r);
        d
    }

    /// Whether `flags` does better than testing `v`'s register.
    fn flagged(&self, v: V) -> bool {
        let i = self.i(v);
        match i.op {
            Op::Icmp(_) => self.f.ty(i.args[0]).is_int(),
            Op::Fcmp(cc) => !self.f.ty(i.args[0]).is_vector() && float_cond(cc).is_some(),
            Op::Xor => self.f.as_const(i.args[1]) == Some(1) && self.flagged(i.args[0]),
            Op::And | Op::Or => {
                i.ty == Ty::I1
                    && self.once(v)
                    && (self.halves(i.args[0], i.args[1]) || self.halves(i.args[1], i.args[0]))
            }
            Op::AllOf | Op::AnyOf => true,
            _ => false,
        }
    }
    /// Whether a combined test may start with `a` and end with `b`: one of them at least is
    /// a comparison only it needs.
    fn halves(&self, a: V, b: V) -> bool {
        let first = self.flagged(a) && self.once(a);
        (first && !matches!(self.i(b).op, Op::AllOf | Op::AnyOf))
            || (self.second(b) && !matches!(self.i(b).op, Op::And | Op::Or))
    }
    /// The two halves of a combined test in the better order.
    fn ordered(&self, i: &Inst) -> (V, V) {
        let (a, b) = (i.args[0], i.args[1]);
        // A test of bits has no conditional form.
        let bits = |v: V| {
            let i = self.i(v);
            matches!(i.op, Op::Icmp(Cc::Eq | Cc::Ne))
                && (self.f.as_const(i.args[1]) == Some(0) && self.i(i.args[0]).op == Op::And
                    || self.within(i.args[0], i.args[1]).is_some()
                    || self.within(i.args[1], i.args[0]).is_some())
        };
        if !self.halves(a, b) || (self.halves(b, a) && self.second(a) && bits(b) && !bits(a)) {
            (b, a)
        } else {
            (a, b)
        }
    }
    /// Sets the flags from both halves.
    fn combined(&mut self, i: &Inst) -> Cond {
        // Only the start of a chain can itself be a test of the other kind.
        let mut parts = Vec::new();
        self.parts(i, &mut parts);
        let nested =
            |s: &Self, v: V| matches!(s.i(v).op, Op::And | Op::Or) && s.once(v) && s.flagged(v);
        if parts.len() > 1
            && let Some(at) = parts.iter().position(|&v| nested(self, v))
        {
            let first = parts.remove(at);
            let first = self.flags(first);
            return parts.iter().fold(first, |c, &v| self.then(c, i.op, v));
        }
        let (a, b) = self.ordered(i);
        let first = self.flags(a);
        self.then(first, i.op, b)
    }
    /// The values that `i` and the tests of its kind only it needs combine.
    fn parts(&self, i: &Inst, parts: &mut Vec<V>) {
        for &v in &i.args[..2] {
            let j = self.i(v);
            if j.op == i.op && self.once(v) {
                self.parts(&j, parts);
            } else {
                parts.push(v);
            }
        }
    }
    /// Combines the test in the flags, `first`, with `b`.
    fn then(&mut self, first: Cond, op: Op, b: V) -> Cond {
        let or = op == Op::Or;
        let when = if or { first.not() } else { first };
        let chain = Some((when, or));
        let second = self.i(b);
        let (x, y) = (second.args[0], second.args[1]);
        if self.second(b) {
            match second.op {
                Op::Icmp(cc) => return self.compare(cc, x, y, chain),
                Op::Fcmp(cc) => {
                    if let Some(cond) = self.float_compare(cc, x, y, chain) {
                        return cond;
                    }
                }
                _ => {}
            }
        }
        // A bit in a register, against zero.
        let r = self.reg(b);
        let nzcv = flags_for(if or { Cond::Ne } else { Cond::Eq });
        let word = 0x7a40_0800 | (when as u32) << 12 | nzcv;
        self.word(word, &[(O::Use(r), RN)]);
        Cond::Ne
    }

    /// Whether `v` can be the second half of a combined test.
    fn second(&self, v: V) -> bool {
        let i = self.i(v);
        self.once(v)
            && match i.op {
                Op::Icmp(_) => self.f.ty(i.args[0]).is_int(),
                Op::Fcmp(cc) => !self.f.ty(i.args[0]).is_vector() && float_cond(cc).is_some(),
                _ => false,
            }
    }

    /// Sets the flags from an `I1`: the condition that means it is set.
    fn flags(&mut self, v: V) -> Cond {
        let v = self.root(v);
        let i = self.i(v);
        if self.flagged(v) {
            match i.op {
                Op::Icmp(cc) => return self.compare(cc, i.args[0], i.args[1], None),
                Op::Fcmp(cc) => {
                    if let Some(cond) = self.float_compare(cc, i.args[0], i.args[1], None) {
                        return cond;
                    }
                }
                Op::Xor => return self.flags(i.args[0]).not(),
                Op::And | Op::Or => return self.combined(&i),
                Op::AnyOf => {
                    let r = self.lanes(i.args[0]);
                    self.word(0xf100_001f, &[(O::Use(r), RN)]);
                    return Cond::Ne;
                }
                Op::AllOf => {
                    let r = self.lanes(i.args[0]);
                    self.word(0xb100_041f, &[(O::Use(r), RN)]);
                    return Cond::Eq;
                }
                _ => {}
            }
            self.fail("condition", v);
        }
        if i.op == Op::Trunc {
            let (r, bit) = self.bit_of(i.args[0], 0);
            let wide = bit > 31;
            let imm = logical(1 << bit, wide).unwrap_or(0);
            self.word(
                0x7200_001f | imm | if wide { W } else { 0 },
                &[(O::Use(r), RN)],
            );
            return Cond::Ne;
        }
        let r = self.reg(v);
        self.word(0x7100_001f, &[(O::Use(r), RN)]);
        Cond::Ne
    }

    /// Compares two integers. With `chain`, only when that condition holds; otherwise the
    /// flags say the result is the given one.
    fn compare(&mut self, cc: Cc, a: V, b: V, chain: Option<(Cond, bool)>) -> Cond {
        if self.f.as_const(a).is_some() && self.f.as_const(b).is_none() {
            return self.compare(cc.swap(), b, a, chain);
        }
        let ty = self.f.ty(a);
        let wide = if ty == Ty::I64 { W } else { 0 };
        let signed = matches!(cc, Cc::Slt | Cc::Sle | Cc::Sgt | Cc::Sge);
        let cond = cond(cc);
        let constant = self.f.as_const(b).map(|n| {
            let shift = 64 - ty.bits();
            if signed || ty.bits() >= 32 {
                ((n << shift) as i64) >> shift
            } else {
                n as i64
            }
        });
        if chain.is_none() && constant == Some(0) && matches!(cc, Cc::Eq | Cc::Ne) {
            let j = self.i(a);
            let mask = self.f.as_const(j.args[1]);
            if j.op == Op::And && self.once(a) && (ty.bits() >= 32 || mask.is_some()) {
                if let Some(mask) = mask {
                    if let Some(imm) = logical(mask, ty == Ty::I64) {
                        let r = self.reg(j.args[0]);
                        self.word(0x7200_001f | wide | imm, &[(O::Use(r), RN)]);
                        return cond;
                    }
                } else {
                    let (n, m) = (self.reg(j.args[0]), self.reg(j.args[1]));
                    self.word(0x6a00_001f | wide, &[(O::Use(n), RN), (O::Use(m), RM)]);
                    return cond;
                }
            }
        }
        if chain.is_none()
            && matches!(cc, Cc::Eq | Cc::Ne)
            && let Some((n, mask)) = self.within(a, b).or_else(|| self.within(b, a))
        {
            // Nothing outside the mask.
            let outside = self.f.as_const(mask).map(|m| !m & ty.mask());
            if let Some(imm) = outside.and_then(|m| logical(m, ty == Ty::I64)) {
                let r = self.reg(n);
                self.word(0x7200_001f | wide | imm, &[(O::Use(r), RN)]);
            } else {
                let (r, m) = (self.reg(n), self.reg(mask));
                self.word(0x6a20_001f | wide, &[(O::Use(r), RN), (O::Use(m), RM)]);
            }
            return cond;
        }
        let n = if signed {
            self.sreg(a)
        } else {
            self.zreg_for(a)
        };
        // Only the least integer overflows when negated.
        if chain.is_none()
            && ty.bits() >= 32
            && self.f.as_const(b) == Some(1 << (ty.bits() - 1))
            && matches!(cc, Cc::Eq | Cc::Ne)
        {
            self.word(0x6b00_03ff | wide, &[(O::Use(n), RM)]);
            return if cc == Cc::Eq { Cond::Vs } else { Cond::Vc };
        }
        if let Some((when, value)) = chain {
            let nzcv = flags_for(if value { cond } else { cond.not() });
            let word = 0x7a40_0000 | wide | (when as u32) << 12 | nzcv;
            match constant {
                Some(c) if (0..32).contains(&c) => {
                    self.word(word | 0x800 | (c as u32) << 16, &[(O::Use(n), RN)]);
                }
                Some(c) if (-31..0).contains(&c) => {
                    let word = (word & !(1 << 30)) | 0x800;
                    self.word(word | ((-c) as u32) << 16, &[(O::Use(n), RN)]);
                }
                _ => {
                    let m = if signed {
                        self.sreg(b)
                    } else {
                        self.zreg_for(b)
                    };
                    self.word(word, &[(O::Use(n), RN), (O::Use(m), RM)]);
                }
            }
            return cond;
        }
        if let Some(c) = constant {
            let size = c.unsigned_abs();
            let imm = if size < 4096 {
                Some((size as u32) << 10)
            } else if size & 4095 == 0 && size < 1 << 24 {
                Some(1 << 22 | (size as u32 >> 12) << 10)
            } else {
                None
            };
            if let Some(imm) = imm {
                let word = if c < 0 { 0x3100_001f } else { 0x7100_001f };
                self.word(word | wide | imm, &[(O::Use(n), RN)]);
                return cond;
            }
        }
        if ty.bits() >= 32 {
            let (word, m) = self.shifted(b, ty, true);
            self.word(0x6b00_001f | wide | word, &[(O::Use(n), RN), (m, RM)]);
        } else {
            let m = if signed { self.sreg(b) } else { self.zreg(b) };
            self.word(0x6b00_001f, &[(O::Use(n), RN), (O::Use(m), RM)]);
        }
        cond
    }
    /// The mask when `masked` is `v & mask`, for this comparison only.
    fn within(&self, masked: V, v: V) -> Option<(V, V)> {
        let i = self.i(masked);
        if i.op != Op::And || i.ty.bits() < 32 || i.ty.is_vector() || !self.once(masked) {
            return None;
        }
        match i.args[..2] {
            [a, m] if a == v => Some((v, m)),
            [m, a] if a == v => Some((v, m)),
            _ => None,
        }
    }
    /// `zreg` where the comparison reads the bits above the type.
    fn zreg_for(&mut self, v: V) -> VReg {
        if self.f.ty(v).bits() >= 32 {
            self.reg(v)
        } else {
            self.zreg(v)
        }
    }

    fn float_compare(&mut self, cc: Fcc, a: V, b: V, chain: Option<(Cond, bool)>) -> Option<Cond> {
        let cond = float_cond(cc)?;
        let double = if self.f.ty(a) == Ty::F64 { 1 << 22 } else { 0 };
        let n = self.reg(a);
        if chain.is_none() && self.f.as_const(b) == Some(0) {
            self.word(0x1e20_2008 | double, &[(O::Use(n), RN)]);
            return Some(cond);
        }
        let m = self.reg(b);
        let word = match chain {
            None => 0x1e20_2000 | double,
            Some((when, value)) => {
                let nzcv = flags_for(if value { cond } else { cond.not() });
                0x1e20_0400 | double | (when as u32) << 12 | nzcv
            }
        };
        self.word(word, &[(O::Use(n), RN), (O::Use(m), RM)]);
        Some(cond)
    }

    /// `d` = whether `cond` holds.
    fn cset(&mut self, d: VReg, cond: Cond) {
        self.word(0x1a9f_07e0 | (cond.not() as u32) << 12, &[(O::Def(d), RD)]);
    }

    // Integer operands.

    /// The second operand of an arithmetic or logical instruction: shift bits and register.
    /// `arithmetic` has no rotate form.
    fn shifted(&mut self, v: V, ty: Ty, arithmetic: bool) -> (u32, O) {
        let i = self.i(v);
        if self.once(v)
            && i.ty == ty
            && ty.bits() >= 32
            && let Op::Shl | Op::Lshr | Op::Ashr | Op::Rotl = i.op
            && let Some(n) = self.f.as_const(i.args[1])
            && (i.op != Op::Rotl || !arithmetic)
        {
            let bits = u64::from(ty.bits());
            let (kind, n) = match i.op {
                Op::Shl => (0, n),
                Op::Lshr => (1, n),
                Op::Ashr => (2, n),
                _ => (3, (bits - n % bits) % bits),
            };
            // Shifted up before, it is a signed field, which takes one instruction by itself.
            let field = i.op == Op::Ashr && {
                let j = self.i(i.args[0]);
                j.op == Op::Shl
                    && self.once(i.args[0])
                    && self.f.as_const(j.args[1]).is_some_and(|up| up <= n)
            };
            if n < bits && !field {
                let r = self.reg(i.args[0]);
                return (kind << 22 | (n as u32) << 10, O::Use(r));
            }
        }
        (0, self.z(v))
    }

    fn ubfm(&mut self, d: VReg, n: VReg, immr: u32, imms: u32, ty: Ty) {
        let wide = if ty == Ty::I64 { W | 1 << 22 } else { 0 };
        self.rr(0x5300_0000 | wide | immr << 16 | imms << 10, d, n);
    }

    /// The operand address and the instruction's address bits for an access of `1 << log`
    /// bytes at `base + offset`: the word's changes, then the operands after the first.
    fn access(&mut self, inst: &Inst, word: u32, log: u32, first: O, load: bool) {
        let (base, offset) = (inst.args[0], inst.imm);
        let mut operands = vec![(first, RD)];
        let mem = inst.mem;
        let i = self.i(base);
        if offset == 0 && i.op == Op::Add && self.regs[base as usize].is_none() {
            let (mut b, mut index) = (i.args[0], i.args[1]);
            let is_index = |s: &Self, v: V| {
                let i = s.i(v);
                matches!(i.op, Op::Zext | Op::Sext | Op::Shl)
            };
            if is_index(self, b) && !is_index(self, index) {
                std::mem::swap(&mut b, &mut index);
            }
            if self.f.as_const(index).is_none() {
                let mut scaled = 0;
                let j = self.i(index);
                if j.op == Op::Shl && log > 0 && self.f.as_const(j.args[1]) == Some(log.into()) {
                    scaled = 1 << 12;
                    index = j.args[0];
                }
                let j = self.i(index);
                let narrow = matches!(j.op, Op::Zext | Op::Sext)
                    && self.f.ty(j.args[0]) == Ty::I32
                    && self.regs[index as usize].is_none();
                let (option, m) = if narrow && (j.op == Op::Sext || !self.clean(j.args[0])) {
                    let option = if j.op == Op::Zext { 2 } else { 6 };
                    (option, self.reg(j.args[0]))
                } else {
                    (3, self.reg(index))
                };
                let n = self.reg(b);
                operands.extend([(O::Use(n), RN), (O::Use(m), RM)]);
                let word = (word ^ 0x0100_0000) | 0x0020_0800 | option << 13 | scaled;
                self.word(word, &operands);
                self.note(if load {
                    Access::LoadAt(mem)
                } else {
                    Access::StoreAt(mem)
                });
                return;
            }
        }
        let n = self.reg(base);
        operands.push((O::Use(n), RN));
        let size = 1i64 << log;
        if offset >= 0 && offset % size == 0 && offset < 4096 * size {
            self.word(word | ((offset >> log) as u32) << 10, &operands);
        } else if (-256..256).contains(&offset) {
            let word = (word & !0x0100_0000) | (offset as u32 & 0x1ff) << 12;
            self.word(word, &operands);
        } else if (0..1 << 24).contains(&offset) && (offset & 4095) % size == 0 {
            let key = (n, offset & !4095);
            let near = match self.bases.get(&key) {
                Some(&r) => r,
                None => {
                    let r = self.int();
                    self.bases.insert(key, r);
                    r
                }
            };
            operands.pop();
            operands.push((O::Use(near), RN));
            let low = offset & 4095;
            self.word(word | ((low >> log) as u32) << 10, &operands);
        } else {
            let word = (word ^ 0x0100_0000) | 0x0020_0800 | 3 << 13;
            self.push(Kind::Far(offset), word, &operands);
        }
        let offset = i32::try_from(offset).ok();
        self.note(match (load, offset) {
            (true, Some(n)) => Access::Load(mem, n),
            (true, None) => Access::LoadAt(mem),
            (false, Some(n)) => Access::Store(mem, n),
            (false, None) => Access::StoreAt(mem),
        });
    }
    fn note(&mut self, access: Access) {
        if let Some(last) = self.now.last_mut() {
            last.0.access = access;
        }
    }
}
