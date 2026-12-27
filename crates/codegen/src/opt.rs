//! One forward walk that folds constants, simplifies, removes repeated work and forwards
//! memory. Instructions are rebuilt through `make`, so a rule sees operands that are already
//! in their simplest form and its own results are simplified in turn.

use crate::cfg::{self, Dom};
use crate::ir::*;

/// A value memory is known to hold.
#[derive(Clone, Copy, PartialEq)]
struct Known {
    value: V,
    ty: Ty,
    mem: Mem,
}

type Memory = Map<(V, i64), Known>;

/// What a pointer is derived from. Different known origins never overlap.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    Machine,
    Slot(i64),
    Symbol,
    /// Read from memory: not derived from the three above.
    Loaded,
    Unknown,
}

struct Opt<'f> {
    f: &'f mut Func,
    dom: Dom,
    /// What each value was replaced by (itself if by nothing).
    alias: Vec<V>,
    /// Bits known to be zero, those above the type's width included.
    zeros: Vec<u64>,
    table: Map<Inst, V>,
    home: Vec<B>,
    block: B,
    out: Vec<V>,
    memory: Memory,
    /// Conditions decided where a block dominates.
    facts: Map<V, Vec<(B, bool)>>,
}

/// Runs the walk until it stops paying, with the control flow tidied between.
pub fn optimize(f: &mut Func) {
    cfg::tidy(f);
    for round in 0..4 {
        walk(f);
        let narrowed = narrow_params(f) | (round == 1 && double_params(f));
        cfg::sweep(f);
        let changed = cfg::tidy(f);
        if round > 0 && !changed && !narrowed {
            break;
        }
    }
    dead_stores(f);
    cfg::sweep(f);
    // What only fed a dropped store may leave parameters nothing reads.
    cfg::prune_params(f);
}

fn walk(f: &mut Func) {
    let preds = f.preds();
    let dom = Dom::new(f, &preds);
    let n = f.insts.len();
    let mut home = vec![0; n];
    for &b in &dom.rpo {
        for &p in &f.blocks[b as usize].params {
            home[p as usize] = b;
        }
    }
    let zeros = (0..n)
        .map(|v| {
            let i = &f.insts[v];
            if i.op == Op::Const && i.ty.is_int() {
                !(i.imm as u64)
            } else {
                !i.ty.mask()
            }
        })
        .collect();
    let rpo = dom.rpo.clone();
    // For each block a retreating edge enters, the last block of what may loop back to it.
    let mut loop_end = vec![0u32; f.blocks.len()];
    for &b in &rpo {
        for &p in &preds[b as usize] {
            let at = dom.order[p as usize];
            if at != NONE && at >= dom.order[b as usize] {
                loop_end[b as usize] = loop_end[b as usize].max(at);
            }
        }
    }
    let mut left: Vec<u32> = preds.iter().map(|p| p.len() as u32).collect();
    let mut exits: Vec<Option<Memory>> = vec![None; f.blocks.len()];
    // Inlining copies constants. One of each stands for all, so what is made of them is equal.
    let mut alias: Vec<V> = (0..n as V).collect();
    for v in 0..n as V {
        let i = f.at(v);
        if i.op == Op::Const {
            let (ty, low, high) = (i.ty, i.imm as u64, f.high_bits(v));
            alias[v as usize] = *f.consts.entry((ty, low, high)).or_insert(v);
        }
    }
    let mut o = Opt {
        alias,
        zeros,
        table: Map::default(),
        home,
        block: 0,
        out: Vec::new(),
        memory: Memory::default(),
        facts: Map::default(),
        dom,
        f,
    };
    for (index, &b) in rpo.iter().enumerate() {
        o.block = b;
        o.enter(b, index as u32, &preds[b as usize], &rpo, &loop_end, &exits);
        for &p in &preds[b as usize] {
            left[p as usize] = left[p as usize].wrapping_sub(1);
        }
        let insts = std::mem::take(&mut o.f.blocks[b as usize].insts);
        o.out = Vec::with_capacity(insts.len());
        for v in insts {
            o.visit(v);
        }
        o.finish(b, &preds);
        o.f.blocks[b as usize].insts = std::mem::take(&mut o.out);
        exits[b as usize] = Some(std::mem::take(&mut o.memory));
        // Drop exit states every successor has read.
        if index % 64 == 0 {
            for &done in &rpo[..index] {
                let mut open = false;
                o.f.blocks[done as usize]
                    .term
                    .for_each_edge(|e| open |= o.dom.order[e.to as usize] > index as u32);
                if !open {
                    exits[done as usize] = None;
                }
            }
        }
    }
    let alias = std::mem::take(&mut o.alias);
    cfg::rewrite(f, |v| chase(&alias, v));
}

fn chase(alias: &[V], mut v: V) -> V {
    while alias[v as usize] != v {
        v = alias[v as usize];
    }
    v
}

/// Whether an addition holds `k`, or its negative, itself.
fn short(ty: Ty, k: u64) -> bool {
    let fits = |k: u64| k < 1 << 12 || k < 1 << 24 && k.is_multiple_of(1 << 12);
    fits(k & ty.mask()) || fits(k.wrapping_neg() & ty.mask())
}

/// How many instructions it takes to have `k` at hand to add it.
fn words(ty: Ty, k: u64) -> u32 {
    let k = k & ty.mask();
    if short(ty, k) || k == ty.mask() / 2 + 1 {
        return 0;
    }
    let parts = |k: u64| (0..4).filter(|n| k >> (16 * n) & 0xffff != 0).count() as u32;
    parts(k).min(parts(!k & ty.mask()) + 1)
}

/// The value of `op` on constants of type `ty` (`from` for an operand of another type).
fn fold(op: Op, ty: Ty, from: Ty, a: u64, b: u64) -> Option<u64> {
    let bits = u64::from(ty.bits());
    let sign = |x: u64, ty: Ty| {
        let shift = 64 - ty.bits();
        ((x << shift) as i64) >> shift
    };
    Some(
        ty.mask()
            & match op {
                Op::Add => a.wrapping_add(b),
                Op::Sub => a.wrapping_sub(b),
                Op::Mul => a.wrapping_mul(b),
                Op::Udiv if b != 0 => a / b,
                Op::Sdiv if b != 0 => sign(a, ty).wrapping_div(sign(b, ty)) as u64,
                Op::And => a & b,
                Op::Or => a | b,
                Op::Xor => a ^ b,
                Op::Shl if b < bits => a << b,
                Op::Lshr if b < bits => a >> b,
                Op::Ashr if b < bits => (sign(a, ty) >> b) as u64,
                Op::Rotl if ty == Ty::I32 => u64::from((a as u32).rotate_left(b as u32 & 31)),
                Op::Umin => a.min(b),
                Op::Umax => a.max(b),
                Op::Smin => sign(a, ty).min(sign(b, ty)) as u64,
                Op::Smax => sign(a, ty).max(sign(b, ty)) as u64,
                Op::Clz => u64::from(a.leading_zeros()) - (64 - bits),
                Op::Ctz => u64::from(a.trailing_zeros()).min(bits),
                Op::Bswap => a.swap_bytes() >> (64 - bits),
                Op::Zext | Op::Trunc => a,
                Op::Sext => sign(a, from) as u64,
                _ => return None,
            },
    )
}

/// The conditions of `cc` as less (1), equal (2) and greater (4), and whether it reads its
/// operands as signed (`None`: either way).
fn parts(cc: Cc) -> (u8, Option<bool>) {
    match cc {
        Cc::Eq => (2, None),
        Cc::Ne => (5, None),
        Cc::Ult => (1, Some(false)),
        Cc::Ule => (3, Some(false)),
        Cc::Ugt => (4, Some(false)),
        Cc::Uge => (6, Some(false)),
        Cc::Slt => (1, Some(true)),
        Cc::Sle => (3, Some(true)),
        Cc::Sgt => (4, Some(true)),
        Cc::Sge => (6, Some(true)),
    }
}

fn whole(bits: u8, signed: bool) -> Cc {
    match (bits, signed) {
        (2, _) => Cc::Eq,
        (5, _) => Cc::Ne,
        (1, false) => Cc::Ult,
        (3, false) => Cc::Ule,
        (4, false) => Cc::Ugt,
        (6, false) => Cc::Uge,
        (1, true) => Cc::Slt,
        (3, true) => Cc::Sle,
        (4, true) => Cc::Sgt,
        _ => Cc::Sge,
    }
}

/// Where one bit of a value comes from.
enum Bit {
    Is(V),
    Of(V, u32),
}

impl Opt<'_> {
    fn op(&self, v: V) -> Op {
        self.f.at(v).op
    }
    fn arg(&self, v: V, i: usize) -> V {
        self.f.at(v).args[i]
    }
    /// A scalar constant. The rules know nothing of a vector's second lane.
    fn c(&self, v: V) -> Option<u64> {
        let n = self.f.as_const(v)?;
        (!self.f.ty(v).is_vector()).then_some(n)
    }
    fn k(&mut self, ty: Ty, bits: u64) -> V {
        let v = self.f.iconst(ty, bits);
        self.track(v, !(self.f.at(v).imm as u64));
        v
    }
    fn vk(&mut self, ty: Ty, low: u64, high: u64) -> V {
        let v = self.f.vconst(ty, low, high);
        self.track(v, 0);
        v
    }
    /// Records facts about a value made during the walk.
    fn track(&mut self, v: V, zeros: u64) {
        while self.alias.len() <= v as usize {
            self.alias.push(self.alias.len() as V);
            self.zeros.push(0);
            self.home.push(0);
        }
        if zeros != 0 {
            self.zeros[v as usize] = zeros;
        }
    }
    fn z(&self, v: V) -> u64 {
        self.zeros[v as usize]
    }
    fn make1(&mut self, op: Op, ty: Ty, a: V) -> V {
        self.make(Inst::new(op, ty, &[a], 0), None)
    }
    fn make2(&mut self, op: Op, ty: Ty, a: V, b: V) -> V {
        self.make(Inst::new(op, ty, &[a, b], 0), None)
    }
    fn select(&mut self, ty: Ty, c: V, a: V, b: V) -> V {
        self.make(Inst::new(Op::Select, ty, &[c, a, b], 0), None)
    }
    fn not(&mut self, v: V) -> V {
        let one = self.k(Ty::I1, 1);
        self.make2(Op::Xor, Ty::I1, v, one)
    }

    fn enter(
        &mut self,
        b: B,
        index: u32,
        preds: &[B],
        rpo: &[B],
        loop_end: &[u32],
        exits: &[Option<Memory>],
    ) {
        let mut state: Option<Memory> = None;
        let mut first = NONE;
        for &p in preds {
            let at = self.dom.order[p as usize];
            if at == NONE || at >= index || p == first {
                continue;
            }
            let Some(exit) = &exits[p as usize] else {
                state = Some(Memory::default());
                break;
            };
            match &mut state {
                None => {
                    state = Some(exit.clone());
                    first = p;
                }
                Some(state) => state.retain(|key, known| exit.get(key) == Some(known)),
            }
        }
        let mut state = state.unwrap_or_default();
        if loop_end[b as usize] >= index && !state.is_empty() {
            // Forget what the loop may change.
            let mut end = loop_end[b as usize];
            let mut at = index;
            while at <= end {
                end = end.max(loop_end[rpo[at as usize] as usize]);
                at += 1;
            }
            self.memory = state;
            'scan: for &inside in &rpo[index as usize..=end as usize] {
                for i in 0..self.f.blocks[inside as usize].insts.len() {
                    let inst = *self.f.at(self.f.blocks[inside as usize].insts[i]);
                    match inst.op {
                        Op::Call => {
                            self.forget_all();
                            break 'scan;
                        }
                        Op::Store => {
                            let (base, off) = self.address(inst.args[0], inst.imm);
                            self.forget(base, off, inst.ty.bytes(), inst.mem);
                        }
                        _ => {}
                    }
                }
            }
            state = std::mem::take(&mut self.memory);
        }
        self.memory = state;
    }

    fn forget_all(&mut self) {
        self.memory.retain(|_, known| known.mem == Mem::Const);
    }

    fn origin(&self, v: V) -> Origin {
        let mut v = chase(&self.alias, v);
        for _ in 0..8 {
            let i = self.f.at(v);
            match i.op {
                Op::Param if i.imm == 0 && self.f.blocks[0].params.first() == Some(&v) => {
                    return Origin::Machine;
                }
                Op::SlotAddr => return Origin::Slot(i.imm),
                Op::SymAddr => return Origin::Symbol,
                Op::Load => return Origin::Loaded,
                Op::Add => {
                    let b = chase(&self.alias, i.args[1]);
                    // The pointer comes first; a constant or an index follows.
                    if matches!(self.op(b), Op::Param | Op::SlotAddr | Op::SymAddr)
                        && self.f.ty(b) == Ty::I64
                    {
                        let other = self.origin(b);
                        if other != Origin::Unknown {
                            return other;
                        }
                    }
                    v = chase(&self.alias, i.args[0]);
                }
                Op::Bitcast => v = chase(&self.alias, i.args[0]),
                _ => return Origin::Unknown,
            }
        }
        Origin::Unknown
    }

    /// Whether two accesses can touch the same bytes.
    fn overlaps(&self, a: (V, i64, u32, Mem), b: (V, i64, u32, Mem)) -> bool {
        if a.3 == Mem::Const || b.3 == Mem::Const {
            return false;
        }
        if a.3 != b.3 && a.3 != Mem::Any && b.3 != Mem::Any {
            return false;
        }
        if a.0 == b.0 {
            return a.1 < b.1 + i64::from(b.2) && b.1 < a.1 + i64::from(a.2);
        }
        let (x, y) = (self.origin(a.0), self.origin(b.0));
        x == y || x == Origin::Unknown || y == Origin::Unknown
    }

    fn forget(&mut self, base: V, off: i64, size: u32, mem: Mem) {
        let mut memory = std::mem::take(&mut self.memory);
        memory.retain(|&(b, o), known| {
            !self.overlaps((base, off, size, mem), (b, o, known.ty.bytes(), known.mem))
        });
        self.memory = memory;
    }

    /// Splits an address into a base and a constant offset.
    fn address(&self, v: V, mut off: i64) -> (V, i64) {
        let mut v = chase(&self.alias, v);
        while self.op(v) == Op::Add {
            let Some(k) = self.c(chase(&self.alias, self.arg(v, 1))) else {
                break;
            };
            off = off.wrapping_add(k as i64);
            v = chase(&self.alias, self.arg(v, 0));
        }
        (v, off)
    }

    fn visit(&mut self, v: V) {
        let mut inst = *self.f.at(v);
        match inst.op {
            Op::Call => {
                let alias = &self.alias;
                cfg::rewrite_call(&mut self.f.calls[inst.imm as usize], &|v| chase(alias, v));
                self.forget_all();
                self.home[v as usize] = self.block;
                self.out.push(v);
            }
            Op::Load => {
                let (base, off) = self.address(inst.args[0], inst.imm);
                if self.origin(base) == Origin::Symbol {
                    inst.mem = Mem::Const;
                }
                if let Some(known) = self.memory.get(&(base, off)).copied()
                    && known.ty.bits() == inst.ty.bits()
                    && (known.ty == Ty::I1) == (inst.ty == Ty::I1)
                {
                    let value = self.make1(Op::Bitcast, inst.ty, known.value);
                    self.alias[v as usize] = value;
                    return;
                }
                inst.args[0] = base;
                inst.imm = off;
                self.f.insts[v as usize] = inst;
                self.home[v as usize] = self.block;
                self.memory.insert(
                    (base, off),
                    Known {
                        value: v,
                        ty: inst.ty,
                        mem: inst.mem,
                    },
                );
                self.out.push(v);
            }
            Op::Store => {
                let (base, off) = self.address(inst.args[0], inst.imm);
                let mut value = chase(&self.alias, inst.args[1]);
                if self.op(value) == Op::Undef {
                    return;
                }
                // Store the bits, whatever they are called.
                while self.op(value) == Op::Bitcast {
                    value = chase(&self.alias, self.arg(value, 0));
                }
                let ty = self.f.ty(value);
                let known = Known {
                    value,
                    ty,
                    mem: inst.mem,
                };
                if self
                    .memory
                    .get(&(base, off))
                    .is_some_and(|k| k.value == value && k.ty == ty)
                {
                    return;
                }
                self.forget(base, off, ty.bytes(), inst.mem);
                self.memory.insert((base, off), known);
                inst.args[0] = base;
                inst.args[1] = value;
                inst.ty = ty;
                inst.imm = off;
                self.f.insts[v as usize] = inst;
                self.out.push(v);
            }
            _ => {
                let count = inst.arg_count();
                for a in &mut inst.args[..count] {
                    *a = chase(&self.alias, *a);
                }
                let new = self.make(inst, Some(v));
                self.alias[v as usize] = new;
            }
        }
    }

    fn finish(&mut self, b: B, preds: &[Vec<B>]) {
        let alias = std::mem::take(&mut self.alias);
        cfg::rewrite_term(self.f, b as usize, &|v| chase(&alias, v));
        self.alias = alias;
        let mut term = std::mem::replace(&mut self.f.blocks[b as usize].term, Term::Unreachable);
        if let Term::If(v, yes, no, w) = &mut term {
            // Branch on the condition itself, not its opposite.
            if self.op(*v) == Op::Xor && self.c(self.arg(*v, 1)) == Some(1) {
                *v = self.arg(*v, 0);
                std::mem::swap(yes, no);
                *w = 4096 - *w;
            }
            if let Some(&(_, value)) = self
                .facts
                .get(v)
                .and_then(|f| f.iter().find(|&&(at, _)| self.dom.dominates(at, b)))
            {
                *v = self.k(Ty::I1, value.into());
            } else if yes.to != no.to {
                let (v, yes, no) = (*v, yes.to, no.to);
                for (to, value) in [(yes, true), (no, false)] {
                    if preds[to as usize].len() == 1 {
                        self.learn(v, to, value);
                    }
                }
            }
        }
        self.f.blocks[b as usize].term = term;
    }

    /// `v` is `value` in the blocks `at` dominates.
    fn learn(&mut self, v: V, at: B, value: bool) {
        self.facts.entry(v).or_default().push((at, value));
        let i = *self.f.at(v);
        // The opposite test, if some block already makes it.
        if let Op::Icmp(cc) = i.op {
            let mut opposite = i;
            opposite.op = Op::Icmp(cc.not());
            if let Some(&o) = self.table.get(&opposite) {
                self.facts.entry(o).or_default().push((at, !value));
            }
        }
        // Both sides of a conjunction hold where it does; neither of a disjunction where it
        // does not.
        if (i.op == Op::And && value) || (i.op == Op::Or && !value) {
            for a in [i.args[0], i.args[1]] {
                self.learn(a, at, value);
            }
        }
    }

    fn fact(&self, v: V) -> Option<bool> {
        self.facts
            .get(&v)?
            .iter()
            .find(|&&(at, _)| self.dom.dominates(at, self.block))
            .map(|&(_, value)| value)
    }

    /// The simplest value equal to `inst`. `own` is the value whose definition it is.
    fn make(&mut self, mut inst: Inst, own: Option<V>) -> V {
        if let Some(v) = self.simplify(&mut inst) {
            return v;
        }
        if let Some(&v) = self.table.get(&inst)
            && self.dom.dominates(self.home[v as usize], self.block)
        {
            return v;
        }
        let v = match own {
            Some(v) => {
                self.f.insts[v as usize] = inst;
                v
            }
            None => self.f.push(inst),
        };
        self.track(v, 0);
        self.zeros[v as usize] = self.zeros_of(&inst);
        self.home[v as usize] = self.block;
        self.table.insert(inst, v);
        self.out.push(v);
        v
    }

    fn zeros_of(&self, i: &Inst) -> u64 {
        if !i.ty.is_int() {
            return 0;
        }
        let above = !i.ty.mask();
        let (a, b) = (i.args[0], i.args[1]);
        let shift = || self.c(b).filter(|&s| s < u64::from(i.ty.bits()));
        above
            | match i.op {
                Op::And => self.z(a) | self.z(b),
                Op::Or | Op::Xor => self.z(a) & self.z(b),
                Op::Shl => shift().map_or(0, |s| self.z(a) << s | ((1 << s) - 1)),
                Op::Lshr => shift().map_or(0, |s| self.z(a) >> s | !(u64::MAX >> s)),
                Op::Zext | Op::Trunc => self.z(a),
                Op::Add => {
                    let low = (!self.z(a))
                        .trailing_zeros()
                        .min((!self.z(b)).trailing_zeros());
                    let high = self.z(a).leading_ones().min(self.z(b).leading_ones());
                    let low = if low >= 64 { u64::MAX } else { (1 << low) - 1 };
                    let high = if high <= 1 {
                        0
                    } else {
                        !(u64::MAX >> (high - 1))
                    };
                    // Sums that wrap the type lose the high zeros, unless it is this wide.
                    if high & i.ty.mask() != 0 || i.ty == Ty::I64 {
                        low | high
                    } else {
                        low
                    }
                }
                Op::Select => self.z(i.args[1]) & self.z(i.args[2]),
                Op::Umin => {
                    let high = self.z(a).leading_ones().max(self.z(b).leading_ones());
                    if high >= 64 {
                        u64::MAX
                    } else {
                        !(u64::MAX >> high)
                    }
                }
                Op::Clz | Op::Ctz => !127,
                Op::Bswap => self.z(a).swap_bytes() >> (64 - i.ty.bits()),
                _ => 0,
            }
    }

    /// Where bit `k` of `v` comes from.
    fn bit(&mut self, v: V, k: u32, depth: u32) -> Bit {
        if self.z(v) >> k & 1 != 0 {
            return Bit::Is(self.k(Ty::I1, 0));
        }
        let i = *self.f.at(v);
        if depth == 0 {
            return Bit::Of(v, k);
        }
        let (a, b) = (i.args[0], i.args[1]);
        match i.op {
            Op::Const => Bit::Is(self.k(Ty::I1, i.imm as u64 >> k & 1)),
            Op::Zext if self.f.ty(a) == Ty::I1 => Bit::Is(a),
            Op::Zext | Op::Trunc => self.bit(a, k, depth - 1),
            Op::Sext if k < self.f.ty(a).bits() => self.bit(a, k, depth - 1),
            Op::And if self.c(b).is_some_and(|m| m >> k & 1 != 0) => self.bit(a, k, depth - 1),
            Op::Or if self.z(a) >> k & 1 != 0 => self.bit(b, k, depth - 1),
            Op::Or if self.z(b) >> k & 1 != 0 => self.bit(a, k, depth - 1),
            Op::Shl => match self.c(b) {
                Some(s) if s <= u64::from(k) => self.bit(a, k - s as u32, depth - 1),
                _ => Bit::Of(v, k),
            },
            Op::Lshr => match self.c(b) {
                Some(s) if s + u64::from(k) < 64 => self.bit(a, k + s as u32, depth - 1),
                _ => Bit::Of(v, k),
            },
            Op::Select => {
                let x = self.bit(i.args[1], k, depth - 1);
                let y = self.bit(i.args[2], k, depth - 1);
                match (x, y) {
                    (Bit::Is(x), Bit::Is(y)) => Bit::Is(self.select(Ty::I1, a, x, y)),
                    _ => Bit::Of(v, k),
                }
            }
            _ => Bit::Of(v, k),
        }
    }

    /// A value that agrees with `v` on the bits of `mask`, simpler if one is at hand.
    fn demand(&mut self, v: V, mask: u64, depth: u32) -> V {
        let i = *self.f.at(v);
        if depth == 0 || !i.ty.is_int() {
            return v;
        }
        let (a, b) = (i.args[0], i.args[1]);
        match i.op {
            Op::Or | Op::Xor => {
                if self.z(b) & mask == mask {
                    return self.demand(a, mask, depth - 1);
                }
                if self.z(a) & mask == mask {
                    return self.demand(b, mask, depth - 1);
                }
                let (x, y) = (
                    self.demand(a, mask, depth - 1),
                    self.demand(b, mask, depth - 1),
                );
                if (x, y) == (a, b) {
                    v
                } else {
                    self.make2(i.op, i.ty, x, y)
                }
            }
            Op::And => {
                if let Some(m) = self.c(b) {
                    if m & mask == mask & !self.z(a) {
                        return self.demand(a, mask, depth - 1);
                    }
                    let x = self.demand(a, mask & m, depth - 1);
                    if x != a {
                        return self.make2(Op::And, i.ty, x, b);
                    }
                }
                v
            }
            Op::Shl => match self.c(b) {
                Some(s) if s < 64 => {
                    let x = self.demand(a, mask >> s, depth - 1);
                    if x == a {
                        v
                    } else {
                        self.make2(Op::Shl, i.ty, x, b)
                    }
                }
                _ => v,
            },
            Op::Lshr => match self.c(b) {
                Some(s) if s < 64 => {
                    let x = self.demand(a, mask << s & i.ty.mask(), depth - 1);
                    if x == a {
                        v
                    } else {
                        self.make2(Op::Lshr, i.ty, x, b)
                    }
                }
                _ => v,
            },
            _ => v,
        }
    }

    /// The 64-bit integer `v` as the double it was made from, if it was.
    fn double(&mut self, v: V) -> Option<V> {
        let i = *self.f.at(v);
        match i.op {
            Op::Bitcast if self.f.ty(i.args[0]) == Ty::F64 => Some(i.args[0]),
            Op::Lane if i.ty == Ty::I64 => {
                let x = self.make1(Op::Bitcast, Ty::V2F64, i.args[0]);
                Some(self.make(Inst::new(Op::Lane, Ty::F64, &[x], i.imm), None))
            }
            _ => None,
        }
    }

    /// A vector put together from integers that are really doubles, put together from those.
    fn in_doubles(&mut self, i: &Inst) -> Option<V> {
        let first = if i.op == Op::SetLane { 1 } else { 0 };
        let mut args = i.args;
        for a in &mut args[first..i.arg_count()] {
            *a = self.double(*a)?;
        }
        if first == 1 {
            args[0] = self.make1(Op::Bitcast, Ty::V2F64, args[0]);
        }
        let new = Inst::new(i.op, Ty::V2F64, &args[..i.arg_count()], i.imm);
        let new = self.make(new, None);
        Some(self.make1(Op::Bitcast, Ty::V2I64, new))
    }

    /// Lane `n` of `v`, where it is known without reading the vector.
    fn lane(&mut self, v: V, n: u32) -> Option<V> {
        let i = *self.f.at(v);
        let ty = i.ty.lane();
        match i.op {
            Op::Splat => Some(i.args[0]),
            Op::Pack => Some(i.args[n as usize]),
            Op::SetLane if i.imm as u32 == n => Some(i.args[1]),
            Op::SetLane => self.lane(i.args[0], n),
            Op::Const => {
                let (low, high) = (i.imm as u64, self.f.high_bits(v));
                let bits = match (ty.bits(), n) {
                    (32, 0) => low & 0xffff_ffff,
                    (32, _) => low >> 32,
                    (_, 0) => low,
                    _ => high,
                };
                Some(if ty.is_int() {
                    self.k(ty, bits)
                } else {
                    self.vk(ty, bits, 0)
                })
            }
            Op::Bitcast
                if self.f.ty(i.args[0]).is_vector()
                    && self.f.ty(i.args[0]).lane().bits() == ty.bits() =>
            {
                let x = self.lane(i.args[0], n)?;
                Some(self.make1(Op::Bitcast, ty, x))
            }
            Op::Fpext | Op::Fptrunc => {
                let x = self.lane(i.args[0], n)?;
                Some(self.make1(i.op, ty, x))
            }
            _ => None,
        }
    }

    /// Whether arithmetic made `v`, so that it is no signalling NaN.
    fn computed(&self, v: V, depth: u32) -> bool {
        let i = self.f.at(v);
        match i.op {
            Op::Fadd | Op::Fsub | Op::Fmul | Op::Fdiv | Op::Fma | Op::Fptrunc | Op::Sitofp => true,
            _ if depth == 0 => false,
            Op::Splat | Op::Lane => self.computed(i.args[0], depth - 1),
            Op::Pack | Op::Shuffle | Op::SetLane => {
                self.computed(i.args[0], depth - 1) && self.computed(i.args[1], depth - 1)
            }
            _ => false,
        }
    }

    /// The ways the emitter turns a double's bits into a single's without rounding, or with
    /// NaNs kept, give back a single the double was widened from. Matches `i` by making the
    /// whole choice again: what is equal is the same value here.
    fn narrowed(&mut self, i: &Inst) -> Option<V> {
        use Op::*;
        let ty = i.ty;
        let (wide, double) = match ty {
            Ty::I32 => (Ty::I64, Ty::F64),
            Ty::V2I32 => (Ty::V2I64, Ty::V2F64),
            _ => return None,
        };
        // The widened value is at the bottom of the condition.
        let mut bits = i.args[0];
        for _ in 0..5 {
            if self.op(bits) == Bitcast || self.f.at(bits).arg_count() == 0 {
                break;
            }
            bits = self.arg(bits, 0);
        }
        if self.op(bits) != Bitcast || self.f.ty(bits) != wide {
            return None;
        }
        let from = self.arg(bits, 0);
        if self.op(from) != Fpext || self.f.ty(from) != double {
            return None;
        }
        let single = self.arg(from, 0);
        if !self.computed(single, 4) {
            return None;
        }
        let k = |s: &mut Self, n: u64| {
            if ty == Ty::I32 {
                s.k(ty, n)
            } else {
                s.vk(ty, n | n << 32, 0)
            }
        };
        let k64 = |s: &mut Self, n: u64| {
            if ty == Ty::I32 {
                s.k(wide, n)
            } else {
                s.vk(wide, n, n)
            }
        };
        let part = |s: &mut Self, shift: u64| {
            let by = k64(s, shift);
            let x = s.make2(Lshr, wide, bits, by);
            s.make1(Trunc, ty, x)
        };
        let same = if let Icmp(Cc::Ugt) = self.op(i.args[0]) {
            // Infinities and numbers are rounded, NaNs keep their bits.
            let (mask, sign) = (k(self, 0x7f_ffff), k(self, 0x8000_0000));
            let (one, special) = (k(self, 1), k(self, 0x7f80_0000));
            let high = part(self, 32);
            let sign = self.make2(And, ty, high, sign);
            let low = part(self, 29);
            let low = self.make2(And, ty, low, mask);
            let low = self.make2(Umax, ty, low, one);
            let high = self.make2(Or, ty, sign, special);
            let nan = self.make2(Or, ty, high, low);
            let (most, infinite) = (k64(self, i64::MAX as u64), k64(self, 0x7ff0 << 48));
            let size = self.make2(And, wide, bits, most);
            let mask = self.f.ty(i.args[0]);
            let isnan = self.make2(Icmp(Cc::Ugt), mask, size, infinite);
            let back = self.make1(Bitcast, ty, single);
            [isnan, nan, back] == i.args
        } else {
            false
        };
        same.then(|| self.make1(Bitcast, ty, single))
    }

    /// Applies the rules for `i`. Returns a value equal to it, or leaves the best form in `i`.
    fn simplify(&mut self, i: &mut Inst) -> Option<V> {
        use Op::*;
        let ty = i.ty;
        if matches!(i.op, Const | Undef | Param) {
            return None;
        }
        // Constants to the right; one order for the rest.
        if matches!(
            i.op,
            Add | Mul | And | Or | Xor | Umin | Umax | Smin | Smax | Fadd | Fmul
        ) {
            let (a, b) = (i.args[0], i.args[1]);
            let (ca, cb) = (self.op(a) == Const, self.op(b) == Const);
            if (ca && !cb) || (ca == cb && a > b && !matches!(i.op, Add)) {
                i.args.swap(0, 1);
            }
        }
        if let Icmp(cc) = i.op
            && self.op(i.args[0]) == Const
            && self.op(i.args[1]) != Const
        {
            i.args.swap(0, 1);
            i.op = Icmp(cc.swap());
        }
        let [a, b, d] = i.args;
        if i.arg_count() > 0 && ty.is_int() && self.f.ty(a).is_int() {
            let from = self.f.ty(a);
            let ka = self.c(a);
            match i.arg_count() {
                1 => {
                    if let Some(n) = ka.and_then(|n| fold(i.op, ty, from, n, 0)) {
                        return Some(self.k(ty, n));
                    }
                }
                2 => {
                    if let (Some(x), Some(y)) = (ka, self.c(b)) {
                        if let Icmp(cc) = i.op {
                            return Some(self.k(ty, cc.eval(x, y, from).into()));
                        }
                        if let Some(n) = fold(i.op, ty, from, x, y) {
                            return Some(self.k(ty, n));
                        }
                    }
                }
                _ => {}
            }
        }
        if ty.is_int() && !matches!(i.op, SymAddr | SlotAddr) {
            // Everything known to be zero.
            let zeros = self.zeros_of(i);
            if zeros == u64::MAX && !matches!(i.op, Bitcast) {
                return Some(self.k(ty, 0));
            }
        }
        let kb = if i.arg_count() >= 2 { self.c(b) } else { None };
        match i.op {
            Bitcast => {
                if self.f.ty(a) == ty {
                    return Some(a);
                }
                let mut from = a;
                while self.op(from) == Bitcast {
                    from = self.arg(from, 0);
                }
                if from != a {
                    return Some(self.make1(Bitcast, ty, from));
                }
                if self.op(a) == Const {
                    let (low, high) = (self.f.at(a).imm as u64, self.f.high_bits(a));
                    return Some(if ty.is_int() {
                        self.k(ty, low)
                    } else {
                        self.vk(ty, low, high)
                    });
                }
                if self.op(a) == Undef {
                    let u = self.f.undef(ty);
                    self.track(u, 0);
                    return Some(u);
                }
                // Lanes stay on the side that computes with them.
                if ty == Ty::F64
                    && let Some(x) = self.double(a)
                {
                    return Some(x);
                }
                let lanes = self.f.ty(a);
                if self.op(a) == Splat
                    && ty.is_vector()
                    && ty != Ty::V2I64
                    && lanes.lane().bits() == ty.lane().bits()
                {
                    let x = self.arg(a, 0);
                    let x = self.make1(Bitcast, ty.lane(), x);
                    return Some(self.make1(Splat, ty, x));
                }
            }
            Add => {
                if kb == Some(0) {
                    return Some(a);
                }
                if let Some(k) = kb
                    && self.op(a) == Add
                    && let Some(j) = self.c(self.arg(a, 1))
                    && (!short(ty, k) || words(ty, j.wrapping_add(k)) <= words(ty, j))
                {
                    let k = self.k(ty, j.wrapping_add(k));
                    let x = self.arg(a, 0);
                    return Some(self.make2(Add, ty, x, k));
                }
                // Move constants outward, to reach an address's offset.
                if kb.is_none()
                    && self.op(a) == Add
                    && let Some(j) = self.c(self.arg(a, 1))
                    && ty == Ty::I64
                {
                    let x = self.arg(a, 0);
                    let sum = self.make2(Add, ty, x, b);
                    let k = self.k(ty, j);
                    return Some(self.make2(Add, ty, sum, k));
                }
                if let Sub = self.op(b)
                    && self.c(self.arg(b, 0)) == Some(0)
                {
                    let x = self.arg(b, 1);
                    return Some(self.make2(Sub, ty, a, x));
                }
            }
            Sub => {
                if let Some(k) = kb {
                    let k = self.k(ty, 0u64.wrapping_sub(k));
                    return Some(self.make2(Add, ty, a, k));
                }
                if a == b {
                    return Some(self.k(ty, 0));
                }
                // (x + j) - (x + k), and either without its constant.
                let split = |s: &Self, mut v: V| {
                    let mut sum = 0u64;
                    while s.op(v) == Add
                        && let Some(k) = s.c(s.arg(v, 1))
                    {
                        sum = sum.wrapping_add(k);
                        v = s.arg(v, 0);
                    }
                    (v, sum)
                };
                let ((x, j), (y, k)) = (split(self, a), split(self, b));
                if x == y {
                    return Some(self.k(ty, j.wrapping_sub(k)));
                }
            }
            Mul => match kb {
                Some(0) => return Some(b),
                Some(1) => return Some(a),
                Some(k) if k.is_power_of_two() => {
                    let s = self.k(ty, k.trailing_zeros().into());
                    return Some(self.make2(Shl, ty, a, s));
                }
                _ => {}
            },
            Udiv => {
                if kb == Some(1) {
                    return Some(a);
                }
            }
            Sdiv => {
                if kb == Some(1) {
                    return Some(a);
                }
            }
            And => {
                if a == b {
                    return Some(a);
                }
                if let Some(k) = kb {
                    if k == 0 {
                        return Some(b);
                    }
                    // Nothing outside the mask can be set.
                    if !self.z(a) & !k == 0 {
                        return Some(a);
                    }
                    if self.op(a) == And
                        && let Some(j) = self.c(self.arg(a, 1))
                    {
                        let k = self.k(ty, j & k);
                        let x = self.arg(a, 0);
                        return Some(self.make2(And, ty, x, k));
                    }
                    let x = self.demand(a, k, 6);
                    if x != a {
                        return Some(self.make2(And, ty, x, b));
                    }
                    // Drop mask bits that are zero already, for one form of each mask.
                    if k & self.z(a) != 0 && self.op(a) != Load {
                        let k = self.k(ty, k & !self.z(a));
                        if k != b {
                            i.args[1] = k;
                        }
                    }
                    match self.op(a) {
                        // Rotations that only shift.
                        Rotl => {
                            if let Some(s) = self.c(self.arg(a, 1)).map(|s| s & 31) {
                                let x = self.arg(a, 0);
                                if s == 0 {
                                    return Some(self.make2(And, ty, x, b));
                                }
                                let low = (1u64 << s) - 1;
                                let (op, s) = if k & low == 0 {
                                    (Shl, s)
                                } else if k & !low == 0 {
                                    (Lshr, 32 - s)
                                } else {
                                    return None;
                                };
                                let s = self.k(ty, s);
                                let x = self.make2(op, ty, x, s);
                                return Some(self.make2(And, ty, x, b));
                            }
                        }
                        Select => {
                            let i = *self.f.at(a);
                            if self.c(i.args[1]).is_some() && self.c(i.args[2]).is_some() {
                                let x = self.make2(And, ty, i.args[1], b);
                                let y = self.make2(And, ty, i.args[2], b);
                                return Some(self.select(ty, i.args[0], x, y));
                            }
                        }
                        Zext if k <= self.f.ty(self.arg(a, 0)).mask() => {
                            let x = self.arg(a, 0);
                            let from = self.f.ty(x);
                            if from != Ty::I1 {
                                let k = self.k(from, k);
                                let x = self.make2(And, from, x, k);
                                return Some(self.make1(Zext, ty, x));
                            }
                        }
                        _ => {}
                    }
                }
                if ty == Ty::I1 {
                    return self.logic(true, a, b);
                }
            }
            Or => {
                if a == b || kb == Some(0) {
                    return Some(a);
                }
                if let Some(k) = kb {
                    if k == ty.mask() {
                        return Some(b);
                    }
                    if self.op(a) == Or
                        && let Some(j) = self.c(self.arg(a, 1))
                    {
                        let k = self.k(ty, j | k);
                        let x = self.arg(a, 0);
                        return Some(self.make2(Or, ty, x, k));
                    }
                }
                // Two masks of one value.
                if self.op(a) == And
                    && self.op(b) == And
                    && self.arg(a, 0) == self.arg(b, 0)
                    && let (Some(j), Some(k)) = (self.c(self.arg(a, 1)), self.c(self.arg(b, 1)))
                {
                    let k = self.k(ty, j | k);
                    let x = self.arg(a, 0);
                    return Some(self.make2(And, ty, x, k));
                }
                if ty == Ty::I1 {
                    return self.logic(false, a, b);
                }
            }
            Xor => {
                if kb == Some(0) {
                    return Some(a);
                }
                if a == b && ty.is_int() {
                    return Some(self.k(ty, 0));
                }
                if let Some(k) = kb
                    && self.op(a) == Xor
                    && let Some(j) = self.c(self.arg(a, 1))
                {
                    let k = self.k(ty, j ^ k);
                    let x = self.arg(a, 0);
                    return Some(self.make2(Xor, ty, x, k));
                }
                if ty == Ty::I1 && kb == Some(1) {
                    let mut inner = *self.f.at(a);
                    match inner.op {
                        Icmp(cc) => {
                            inner.op = Icmp(cc.not());
                            return Some(self.make(inner, None));
                        }
                        Fcmp(cc) => {
                            inner.op = Fcmp(cc.not());
                            return Some(self.make(inner, None));
                        }
                        _ => {}
                    }
                }
            }
            Shl | Lshr | Ashr => {
                if kb == Some(0) {
                    return Some(a);
                }
                let inner = self.op(a);
                if let Some(s) = kb
                    && matches!(inner, Shl | Lshr | Ashr)
                    && let Some(r) = self.c(self.arg(a, 1))
                {
                    let x = self.arg(a, 0);
                    let bits = u64::from(ty.bits());
                    if inner == i.op {
                        let sum = if i.op == Ashr {
                            (r + s).min(bits - 1)
                        } else {
                            r + s
                        };
                        if sum >= bits {
                            return Some(self.k(ty, 0));
                        }
                        let s = self.k(ty, sum);
                        return Some(self.make2(inner, ty, x, s));
                    }
                    if r == s && (inner, i.op) == (Shl, Lshr) {
                        let k = self.k(ty, ty.mask() >> s);
                        return Some(self.make2(And, ty, x, k));
                    }
                    if r == s && (inner, i.op) == (Lshr, Shl) {
                        let k = self.k(ty, ty.mask() >> s << s);
                        return Some(self.make2(And, ty, x, k));
                    }
                }
                if let Some(s) = kb
                    && i.op == Lshr
                {
                    // The bits shifted out do not matter.
                    let x = self.demand(a, ty.mask() >> s << s, 4);
                    if x != a {
                        return Some(self.make2(Lshr, ty, x, b));
                    }
                }
                if i.op == Ashr && self.z(a) >> (ty.bits() - 1) & 1 != 0 {
                    return Some(self.make2(Lshr, ty, a, b));
                }
            }
            Rotl => {
                if kb == Some(0) {
                    return Some(a);
                }
            }
            Zext | Sext => {
                if self.f.ty(a) == ty {
                    return Some(a);
                }
                let from = self.f.ty(a);
                if i.op == Sext && self.z(a) >> (from.bits() - 1) & 1 != 0 && from != Ty::I1 {
                    return Some(self.make1(Zext, ty, a));
                }
                match self.op(a) {
                    Zext => {
                        let x = self.arg(a, 0);
                        return Some(self.make1(Zext, ty, x));
                    }
                    Trunc if i.op == Zext => {
                        let x = self.arg(a, 0);
                        if self.z(x) | from.mask() == u64::MAX {
                            return Some(if self.f.ty(x).bits() > ty.bits() {
                                self.make1(Trunc, ty, x)
                            } else {
                                self.make1(Zext, ty, x)
                            });
                        }
                    }
                    _ => {}
                }
            }
            Bswap if self.op(a) == Bswap => return Some(self.arg(a, 0)),
            Trunc => {
                if self.f.ty(a) == ty {
                    return Some(a);
                }
                let inner = *self.f.at(a);
                match inner.op {
                    Trunc => return Some(self.make1(Trunc, ty, inner.args[0])),
                    Zext | Sext => {
                        let x = inner.args[0];
                        let from = self.f.ty(x);
                        if from == ty {
                            return Some(x);
                        }
                        let op = if from.bits() > ty.bits() {
                            Trunc
                        } else {
                            inner.op
                        };
                        return Some(self.make1(op, ty, x));
                    }
                    // Compute in the narrow type where that costs nothing.
                    Add | Sub | Mul | And | Or | Xor if matches!(ty, Ty::I32) && ty != Ty::I1 => {
                        let free = |s: &Self, v: V| matches!(s.op(v), Zext | Sext | Const);
                        if free(self, inner.args[0]) && free(self, inner.args[1]) {
                            let x = self.make1(Trunc, ty, inner.args[0]);
                            let y = self.make1(Trunc, ty, inner.args[1]);
                            return Some(self.make2(inner.op, ty, x, y));
                        }
                    }
                    Shl if ty == Ty::I32 => {
                        if let Some(s) = self.c(inner.args[1])
                            && s < 32
                            && self.op(inner.args[0]) == Zext
                        {
                            let x = self.make1(Trunc, ty, inner.args[0]);
                            let s = self.k(ty, s);
                            return Some(self.make2(Shl, ty, x, s));
                        }
                    }
                    Lshr if ty == Ty::I32 => {
                        if let Some(s) = self.c(inner.args[1])
                            && s < 32
                            && self.op(inner.args[0]) == Zext
                            && self.f.ty(self.arg(inner.args[0], 0)) == Ty::I32
                        {
                            let x = self.arg(inner.args[0], 0);
                            let s = self.k(ty, s);
                            return Some(self.make2(Lshr, ty, x, s));
                        }
                    }
                    Select => {
                        let [c, x, y] = inner.args;
                        if self.c(x).is_some() || self.c(y).is_some() {
                            let x = self.make1(Trunc, ty, x);
                            let y = self.make1(Trunc, ty, y);
                            return Some(self.select(ty, c, x, y));
                        }
                    }
                    _ => {}
                }
                if ty == Ty::I1 {
                    return match self.bit(a, 0, 6) {
                        Bit::Is(v) => Some(v),
                        Bit::Of(v, k) => Some(self.test(v, k, true)),
                    };
                }
                let x = self.demand(a, ty.mask(), 4);
                if x != a {
                    return Some(self.make1(Trunc, ty, x));
                }
            }
            Icmp(cc) => return self.compare(cc, a, b, i),
            Fcmp(cc) => {
                if self.op(a) == Const && self.op(b) != Const {
                    return Some(self.make2(Fcmp(cc.swap()), ty, b, a));
                }
                // Widening both sides changes no comparison.
                if self.op(a) == Fpext && self.op(b) == Fpext {
                    let (x, y) = (self.arg(a, 0), self.arg(b, 0));
                    if !ty.is_vector() {
                        return Some(self.make2(i.op, ty, x, y));
                    }
                }
            }
            Select => {
                if b == d {
                    return Some(b);
                }
                if let Some(x) = self.narrowed(i) {
                    return Some(x);
                }
                if ty.is_vector() {
                    return None;
                }
                if let Some(c) = self.c(a).map(|c| c != 0).or_else(|| self.fact(a)) {
                    return Some(if c { b } else { d });
                }
                if self.op(b) == Undef {
                    return Some(d);
                }
                if self.op(d) == Undef {
                    return Some(b);
                }
                if self.op(a) == Xor && self.c(self.arg(a, 1)) == Some(1) {
                    let c = self.arg(a, 0);
                    return Some(self.select(ty, c, d, b));
                }
                let (kb, kd) = (self.c(b), self.c(d));
                if ty == Ty::I1 {
                    match (kb, kd) {
                        (Some(1), Some(_)) => return Some(a),
                        (Some(_), Some(_)) => return Some(self.not(a)),
                        (Some(1), None) => return Some(self.make2(Or, ty, a, d)),
                        (None, Some(0)) => return Some(self.make2(And, ty, a, b)),
                        (Some(_), None) => {
                            let n = self.not(a);
                            return Some(self.make2(And, ty, n, d));
                        }
                        (None, Some(_)) => {
                            let n = self.not(a);
                            return Some(self.make2(Or, ty, n, b));
                        }
                        _ => {}
                    }
                } else if (kb, kd) == (Some(1), Some(0)) {
                    return Some(self.make1(Zext, ty, a));
                } else if (kb, kd) == (Some(0), Some(1)) {
                    let n = self.not(a);
                    return Some(self.make1(Zext, ty, n));
                }
                // An inner choice by the same condition.
                if self.op(b) == Select && self.arg(b, 0) == a {
                    let x = self.arg(b, 1);
                    return Some(self.select(ty, a, x, d));
                }
                if self.op(d) == Select && self.arg(d, 0) == a {
                    let y = self.arg(d, 2);
                    return Some(self.select(ty, a, b, y));
                }
            }
            Fneg => {
                if self.op(a) == Fneg {
                    return Some(self.arg(a, 0));
                }
            }
            Fabs => {
                if matches!(self.op(a), Fneg | Fabs) {
                    let x = self.arg(a, 0);
                    return Some(self.make1(Fabs, ty, x));
                }
            }
            Fptrunc => {
                if self.op(a) == Fpext {
                    return Some(self.arg(a, 0));
                }
                if self.op(a) == Splat {
                    let x = self.arg(a, 0);
                    let x = self.make1(Fptrunc, ty.lane(), x);
                    return Some(self.make1(Splat, ty, x));
                }
                if self.op(a) == Const && ty == Ty::F32 {
                    let bits = (f64::from_bits(self.f.at(a).imm as u64) as f32).to_bits();
                    return Some(self.vk(ty, bits.into(), 0));
                }
            }
            Fpext => {
                if self.op(a) == Splat {
                    let x = self.arg(a, 0);
                    let x = self.make1(Fpext, ty.lane(), x);
                    return Some(self.make1(Splat, ty, x));
                }
                if self.op(a) == Const && ty == Ty::F64 {
                    let bits = f64::from(f32::from_bits(self.f.at(a).imm as u32)).to_bits();
                    return Some(self.vk(ty, bits, 0));
                }
            }
            Lane => {
                if let Some(v) = self.lane(a, i.imm as u32) {
                    return Some(v);
                }
            }
            SetLane | Splat | Pack
                if ty == Ty::V2I64
                    && let Some(new) = self.in_doubles(i) =>
            {
                return Some(new);
            }
            SetLane => {
                let n = i.imm as u32;
                if let Some(other) = self.lane(a, 1 - n)
                    && self.op(other) != Undef
                {
                    let args = if n == 0 { [b, other] } else { [other, b] };
                    return Some(self.make2(Pack, ty, args[0], args[1]));
                }
                // A lane set twice in a row.
                if self.op(a) == SetLane && self.f.at(a).imm == i.imm {
                    let x = self.arg(a, 0);
                    let new = Inst::new(SetLane, ty, &[x, b], i.imm);
                    return Some(self.make(new, None));
                }
                // Putting a vector's own lane back.
                if self.op(b) == Lane && self.arg(b, 0) == a && self.f.at(b).imm == i.imm {
                    return Some(a);
                }
            }
            Pack => {
                if a == b {
                    return Some(self.make1(Splat, ty, a));
                }
                // Both lanes of one vector, as they are or as other types of their size.
                let from = |s: &Self, mut v: V, n: i64| {
                    while s.op(v) == Bitcast {
                        v = s.arg(v, 0);
                    }
                    (s.op(v) == Lane && s.f.at(v).imm == n).then(|| s.arg(v, 0))
                };
                if let (Some(x), Some(y)) = (from(self, a, 0), from(self, b, 1))
                    && x == y
                    && self.f.ty(x).bits() == ty.bits()
                    && self.f.ty(x).lane().bits() == ty.lane().bits()
                {
                    return Some(self.make1(Bitcast, ty, x));
                }
            }
            Splat => {
                if self.op(a) == Const {
                    let bits = self.f.at(a).imm as u64;
                    let (low, high) = if ty.lane().bits() == 32 {
                        (bits | bits << 32, 0)
                    } else {
                        (bits, bits)
                    };
                    return Some(self.vk(ty, low, high));
                }
            }
            Shuffle => {
                if a == b && i.imm == 0b10 {
                    return Some(a);
                }
                let x = self.lane(a, i.imm as u32 & 1);
                let y = self.lane(b, i.imm as u32 >> 1 & 1);
                if let (Some(x), Some(y)) = (x, y) {
                    return Some(self.make2(Pack, ty, x, y));
                }
            }
            Part if self.op(a) == MkPair => return Some(self.arg(a, i.imm as usize)),
            _ => {}
        }
        None
    }

    /// A conjunction or disjunction of conditions.
    fn logic(&mut self, and: bool, a: V, b: V) -> Option<V> {
        for (x, y) in [(a, b), (b, a)] {
            let k = self.c(x).or_else(|| self.fact(x).map(u64::from));
            if let Some(k) = k {
                return Some(if (k != 0) == and {
                    y
                } else {
                    self.k(Ty::I1, u64::from(!and))
                });
            }
            // One implies the other: (x and p) and x.
            let i = *self.f.at(x);
            if i.op == (if and { Op::And } else { Op::Or }) && (i.args[0] == y || i.args[1] == y) {
                return Some(x);
            }
            // Absorption: (x or p) and x.
            if i.op == (if and { Op::Or } else { Op::And }) && (i.args[0] == y || i.args[1] == y) {
                return Some(y);
            }
        }
        let (i, j) = (*self.f.at(a), *self.f.at(b));
        match (i.op, j.op) {
            (Op::Icmp(x), Op::Icmp(mut y)) => {
                let same = i.args == j.args;
                if !same && i.args[0] == j.args[1] && i.args[1] == j.args[0] {
                    y = y.swap();
                } else if !same {
                    return None;
                }
                let ((p, s), (q, t)) = (parts(x), parts(y));
                if s.is_some() && t.is_some() && s != t {
                    return None;
                }
                let bits = if and { p & q } else { p | q };
                Some(match bits {
                    0 => self.k(Ty::I1, 0),
                    7 => self.k(Ty::I1, 1),
                    _ => {
                        let cc = whole(bits, s.or(t).unwrap_or(false));
                        self.make2(Op::Icmp(cc), Ty::I1, i.args[0], i.args[1])
                    }
                })
            }
            (Op::Fcmp(x), Op::Fcmp(mut y)) => {
                let same = i.args == j.args;
                if !same && i.args[0] == j.args[1] && i.args[1] == j.args[0] {
                    y = y.swap();
                } else if !same {
                    return None;
                }
                let bits = if and { x.0 & y.0 } else { x.0 | y.0 };
                Some(match bits {
                    0 => self.k(Ty::I1, 0),
                    15 => self.k(Ty::I1, 1),
                    _ => self.make2(Op::Fcmp(Fcc(bits)), Ty::I1, i.args[0], i.args[1]),
                })
            }
            _ => None,
        }
    }

    /// Whether bit `k` of `v` is set (or clear).
    fn test(&mut self, v: V, k: u32, set: bool) -> V {
        let ty = self.f.ty(v);
        if ty == Ty::I1 {
            return if set { v } else { self.not(v) };
        }
        let mask = self.k(ty, 1 << k);
        let zero = self.k(ty, 0);
        let bit = self.make2(Op::And, ty, v, mask);
        let cc = if set { Cc::Ne } else { Cc::Eq };
        self.make2(Op::Icmp(cc), Ty::I1, bit, zero)
    }

    fn compare(&mut self, cc: Cc, a: V, b: V, inst: &mut Inst) -> Option<V> {
        let ty = self.f.ty(a);
        if ty.is_vector() {
            return None;
        }
        if a == b {
            let holds = parts(cc).0 & 2 != 0;
            return Some(self.k(Ty::I1, holds.into()));
        }
        let Some(k) = self.c(b) else {
            // One order for equality.
            if matches!(cc, Cc::Eq | Cc::Ne) && a > b {
                inst.args.swap(0, 1);
            }
            return None;
        };
        let equality = matches!(cc, Cc::Eq | Cc::Ne);
        let max = !self.z(a);
        // Unsigned bounds.
        match cc {
            Cc::Ult if k == 0 => return Some(self.k(Ty::I1, 0)),
            Cc::Uge if k == 0 => return Some(self.k(Ty::I1, 1)),
            Cc::Ugt if k == 0 => return Some(self.make2(Op::Icmp(Cc::Ne), Ty::I1, a, b)),
            Cc::Ule if k == 0 => return Some(self.make2(Op::Icmp(Cc::Eq), Ty::I1, a, b)),
            Cc::Ult if max < k => return Some(self.k(Ty::I1, 1)),
            Cc::Ule if max <= k => return Some(self.k(Ty::I1, 1)),
            Cc::Ugt if max <= k => return Some(self.k(Ty::I1, 0)),
            Cc::Uge if max < k => return Some(self.k(Ty::I1, 0)),
            Cc::Eq if k & !max != 0 => return Some(self.k(Ty::I1, 0)),
            Cc::Ne if k & !max != 0 => return Some(self.k(Ty::I1, 1)),
            _ => {}
        }
        if ty == Ty::I1 && equality {
            return Some(if (cc == Cc::Ne) == (k == 0) {
                a
            } else {
                self.not(a)
            });
        }
        if !equality {
            return None;
        }
        let i = *self.f.at(a);
        match i.op {
            Op::Zext => {
                let from = self.f.ty(i.args[0]);
                let k = self.k(from, k);
                return Some(self.make2(Op::Icmp(cc), Ty::I1, i.args[0], k));
            }
            Op::Add => {
                if let Some(j) = self.c(i.args[1]) {
                    let k = self.k(ty, k.wrapping_sub(j));
                    return Some(self.make2(Op::Icmp(cc), Ty::I1, i.args[0], k));
                }
            }
            Op::Sub | Op::Xor if k == 0 => {
                return Some(self.make2(Op::Icmp(cc), Ty::I1, i.args[0], i.args[1]));
            }
            Op::Select => {
                let (x, y) = (i.args[1], i.args[2]);
                if self.c(x).is_some() || self.c(y).is_some() {
                    let x = self.make2(Op::Icmp(cc), Ty::I1, x, b);
                    let y = self.make2(Op::Icmp(cc), Ty::I1, y, b);
                    if self.c(x).is_some() || self.c(y).is_some() {
                        return Some(self.select(Ty::I1, i.args[0], x, y));
                    }
                }
            }
            _ => {}
        }
        // One possible bit: a test of it, wherever it came from.
        let possible = max;
        if possible.is_power_of_two() && (k == 0 || k == possible) {
            let bit = possible.trailing_zeros();
            let set = (cc == Cc::Ne) == (k == 0);
            match self.bit(a, bit, 8) {
                Bit::Is(v) => return Some(if set { v } else { self.not(v) }),
                Bit::Of(v, n) if v != a && !(i.op == Op::And && v == i.args[0]) => {
                    return Some(self.test(v, n, set));
                }
                Bit::Of(..) if k != 0 => {
                    let zero = self.k(ty, 0);
                    let cc = if set { Cc::Ne } else { Cc::Eq };
                    return Some(self.make2(Op::Icmp(cc), Ty::I1, a, zero));
                }
                Bit::Of(..) => {}
            }
        }
        // A shift before a comparison with zero moves the mask instead.
        if k == 0
            && i.op == Op::And
            && let Some(m) = self.c(i.args[1])
            && self.op(i.args[0]) == Op::Lshr
            && let Some(s) = self.c(self.arg(i.args[0], 1))
        {
            let x = self.arg(i.args[0], 0);
            let mask = m << s & ty.mask();
            if mask >> s == m {
                let mask = self.k(ty, mask);
                let x = self.make2(Op::And, ty, x, mask);
                return Some(self.make2(Op::Icmp(cc), Ty::I1, x, b));
            }
        }
        None
    }
}

/// Carries a 64-bit block parameter as 32 bits where every reader truncates it.
fn narrow_params(f: &mut Func) -> bool {
    let rpo = f.rpo();
    // 1: read some other way.
    let mut wide = vec![false; f.insts.len()];
    let mut candidates = 0;
    for &b in &rpo {
        for &v in &f.blocks[b as usize].insts {
            if f.at(v).op != Op::Trunc || f.ty(v) != Ty::I32 {
                f.for_each_use(v, |a| wide[a as usize] = true);
            }
        }
        f.for_each_term_use(b, |a| wide[a as usize] = true);
    }
    let mut chosen: Map<V, V> = Map::default();
    let mut picks: Vec<Vec<usize>> = vec![Vec::new(); f.blocks.len()];
    for &b in &rpo[1..] {
        for i in 0..f.blocks[b as usize].params.len() {
            let p = f.blocks[b as usize].params[i];
            if f.ty(p) == Ty::I64 && !wide[p as usize] {
                let new = f.push(Inst::new(Op::Param, Ty::I32, &[], i as i64));
                f.blocks[b as usize].params[i] = new;
                chosen.insert(p, new);
                picks[b as usize].push(i);
                candidates += 1;
            }
        }
    }
    if candidates == 0 {
        return false;
    }
    for &b in &rpo {
        for i in 0..f.blocks[b as usize].insts.len() {
            let v = f.blocks[b as usize].insts[i];
            let inst = f.insts[v as usize];
            if inst.op == Op::Trunc
                && let Some(&new) = chosen.get(&inst.args[0])
            {
                f.insts[v as usize] = Inst::new(Op::Bitcast, Ty::I32, &[new], 0);
            }
        }
        let mut term = std::mem::replace(&mut f.blocks[b as usize].term, Term::Unreachable);
        for edge in term.edges_mut() {
            for &i in &picks[edge.to as usize] {
                let v = f.push(Inst::new(Op::Trunc, Ty::I32, &[edge.args[i]], 0));
                f.blocks[b as usize].insts.push(v);
                edge.args[i] = v;
            }
        }
        f.blocks[b as usize].term = term;
    }
    true
}

/// Carries 64-bit block parameters as doubles where that is what most of their readers and
/// makers have.
fn double_params(f: &mut Func) -> bool {
    let rpo = f.rpo();
    let mut group: Vec<V> = (0..f.insts.len() as V).collect();
    fn find(group: &mut [V], mut v: V) -> V {
        while group[v as usize] != v {
            group[v as usize] = group[group[v as usize] as usize];
            v = group[v as usize];
        }
        v
    }
    let mut param = vec![false; f.insts.len()];
    for &b in &rpo[1..] {
        for &p in &f.blocks[b as usize].params {
            param[p as usize] = f.ty(p) == Ty::I64;
        }
    }
    let mut score = vec![0i32; f.insts.len()];
    for &b in &rpo {
        for &v in &f.blocks[b as usize].insts {
            let i = f.at(v);
            let vector = matches!(i.op, Op::SetLane | Op::Splat | Op::Pack);
            let n = match i.op {
                Op::Bitcast if i.ty == Ty::F64 => 1,
                _ if vector => 1,
                // Either side does.
                Op::Store => 0,
                _ => -1,
            };
            f.for_each_use(v, |a| {
                if param[a as usize] {
                    score[a as usize] += n;
                }
            });
        }
        // Returned, or passed on.
        let term = &f.blocks[b as usize].term;
        if term.edges().is_empty() {
            f.for_each_term_use(b, |a| score[a as usize] -= 1);
        }
        for e in term.edges() {
            for (&p, &a) in f.blocks[e.to as usize].params.iter().zip(&e.args) {
                if !param[p as usize] {
                    continue;
                }
                if param[a as usize] {
                    let (x, y) = (find(&mut group, p), find(&mut group, a));
                    group[x as usize] = y;
                    continue;
                }
                let i = f.at(a);
                score[p as usize] += match i.op {
                    Op::Bitcast if f.ty(i.args[0]) == Ty::F64 => 1,
                    Op::Lane => 1,
                    Op::Const | Op::Undef | Op::Load => 0,
                    _ => -1,
                };
            }
        }
    }
    for v in 0..param.len() {
        let g = find(&mut group, v as V) as usize;
        if param[v] && g != v {
            score[g] += std::mem::take(&mut score[v]);
        }
    }
    let mut changed = false;
    // The integer each changed parameter's other readers get.
    let mut integer: Map<V, V> = Map::default();
    for &b in &rpo[1..] {
        let mut made = Vec::new();
        for i in 0..f.blocks[b as usize].params.len() {
            let p = f.blocks[b as usize].params[i];
            if param[p as usize] && score[find(&mut group, p) as usize] > 0 {
                let new = f.push(Inst::new(Op::Param, Ty::F64, &[], i as i64));
                f.blocks[b as usize].params[i] = new;
                // The old one becomes its bits.
                f.insts[p as usize] = Inst::new(Op::Bitcast, Ty::I64, &[new], 0);
                integer.insert(p, new);
                made.push(p);
                changed = true;
            }
        }
        f.blocks[b as usize].insts.splice(0..0, made);
    }
    if !changed {
        return false;
    }
    for &b in &rpo {
        let mut term = std::mem::replace(&mut f.blocks[b as usize].term, Term::Unreachable);
        for edge in term.edges_mut() {
            for n in 0..edge.args.len() {
                let p = f.blocks[edge.to as usize].params[n];
                let a = edge.args[n];
                if f.ty(p) != Ty::F64 || f.ty(a) == Ty::F64 {
                    continue;
                }
                edge.args[n] = match integer.get(&a) {
                    Some(&new) => new,
                    None => {
                        let v = f.push(Inst::new(Op::Bitcast, Ty::F64, &[a], 0));
                        f.blocks[b as usize].insts.push(v);
                        v
                    }
                };
            }
        }
        f.blocks[b as usize].term = term;
    }
    true
}

/// Drops stores to the machine that a later store always overwrites before anything reads
/// them. Works backwards over the whole function.
fn dead_stores(f: &mut Func) {
    let Some(&machine) = f.blocks[0].params.first() else {
        return;
    };
    // One bit per 4-byte word the function stores at a constant offset.
    let mut words: Map<i64, u32> = Map::default();
    let rpo = f.rpo();
    for &b in &rpo {
        for &v in &f.blocks[b as usize].insts {
            let i = f.at(v);
            if i.op == Op::Store && i.args[0] == machine && i.imm % 4 == 0 && i.ty.bytes() >= 4 {
                for w in 0..i64::from(i.ty.bytes() / 4) {
                    let next = words.len() as u32;
                    words.entry(i.imm / 4 + w).or_insert(next);
                }
            }
        }
    }
    if words.is_empty() {
        return;
    }
    let size = words.len().div_ceil(64);
    let index = |off: i64, bytes: u32| -> Vec<(usize, u64)> {
        (off.div_euclid(4)..=(off + i64::from(bytes) - 1).div_euclid(4))
            .filter_map(|w| words.get(&w))
            .map(|&n| (n as usize / 64, 1u64 << (n % 64)))
            .collect()
    };
    // Set: overwritten later on every path, before a read.
    let mut dead_in = vec![u64::MAX; f.blocks.len() * size];
    let mut dead = vec![0u64; size];
    let mut changed = true;
    let mut last = false;
    loop {
        if !changed {
            if last {
                break;
            }
            last = true;
        }
        changed = false;
        for &b in rpo.iter().rev() {
            let block = &f.blocks[b as usize];
            dead.fill(u64::MAX);
            let mut any = false;
            block.term.for_each_edge(|e| {
                any = true;
                for (d, s) in dead.iter_mut().zip(&dead_in[e.to as usize * size..]) {
                    *d &= s;
                }
            });
            if !any {
                dead.fill(0);
            }
            let mut drop = Vec::new();
            for &v in block.insts.iter().rev() {
                let i = f.at(v);
                match i.op {
                    Op::Call => dead.fill(0),
                    Op::Store if i.args[0] == machine => {
                        let at = index(i.imm, i.ty.bytes());
                        let covers = i.imm % 4 == 0
                            && i.ty.bytes() >= 4
                            && at.len() == i.ty.bytes() as usize / 4;
                        if covers {
                            if last && at.iter().all(|&(w, bit)| dead[w] & bit != 0) {
                                drop.push(v);
                                continue;
                            }
                            for (w, bit) in at {
                                dead[w] |= bit;
                            }
                        }
                    }
                    Op::Load if i.args[0] == machine => {
                        for (w, bit) in index(i.imm, i.ty.bytes()) {
                            dead[w] &= !bit;
                        }
                    }
                    // Somewhere else in the machine, perhaps.
                    Op::Load if i.mem != Mem::Guest && i.mem != Mem::Const => {
                        let base = f.at(i.args[0]).op;
                        if base != Op::Load && base != Op::SymAddr {
                            dead.fill(0);
                        }
                    }
                    _ => {}
                }
            }
            if last {
                if !drop.is_empty() {
                    f.blocks[b as usize].insts.retain(|v| !drop.contains(v));
                }
            } else {
                let at = b as usize * size;
                if dead_in[at..at + size] != dead[..] {
                    dead_in[at..at + size].copy_from_slice(&dead);
                    changed = true;
                }
            }
        }
        if last {
            break;
        }
    }
}
