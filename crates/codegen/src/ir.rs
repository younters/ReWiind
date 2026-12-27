//! The SSA form every pass works on. Blocks take parameters instead of phis, constants are
//! values outside any block, and an instruction is one fixed-size record.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// A value, by the index of the instruction that makes it.
pub type V = u32;
/// A block, by index.
pub type B = u32;
/// A symbol of the module, by index.
pub type Sym = u32;

pub const NONE: u32 = u32::MAX;

/// A fast hash for the small integer keys the passes use.
#[derive(Default, Clone, Copy)]
pub struct Fx(u64);

impl Hasher for Fx {
    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 29)
    }
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }
    fn write_u8(&mut self, n: u8) {
        self.write_u64(n.into());
    }
    fn write_u32(&mut self, n: u32) {
        self.write_u64(n.into());
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    fn write_i64(&mut self, n: i64) {
        self.write_u64(n as u64);
    }
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
    fn write_isize(&mut self, n: isize) {
        self.write_u64(n as u64);
    }
}

pub type Map<K, T> = HashMap<K, T, BuildHasherDefault<Fx>>;

/// The type of a value. A pointer is an `I64`. A vector comparison gives a mask as wide as
/// its operands (`V2I32` or `V2I64`, each lane all ones or zero).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Ty {
    #[default]
    Void,
    I1,
    I8,
    I16,
    I32,
    I64,
    F32,
    F64,
    V2F32,
    V2I32,
    V2F64,
    V2I64,
    /// A pointer and an `i32`, as `call` returns them.
    Pair,
}

impl Ty {
    pub fn bits(self) -> u32 {
        match self {
            Ty::Void => 0,
            Ty::I1 => 1,
            Ty::I8 => 8,
            Ty::I16 => 16,
            Ty::I32 | Ty::F32 => 32,
            Ty::I64 | Ty::F64 | Ty::V2F32 | Ty::V2I32 => 64,
            Ty::V2F64 | Ty::V2I64 | Ty::Pair => 128,
        }
    }
    pub fn bytes(self) -> u32 {
        self.bits().div_ceil(8)
    }
    pub fn is_int(self) -> bool {
        matches!(self, Ty::I1 | Ty::I8 | Ty::I16 | Ty::I32 | Ty::I64)
    }
    pub fn is_vector(self) -> bool {
        matches!(self, Ty::V2F32 | Ty::V2I32 | Ty::V2F64 | Ty::V2I64)
    }
    /// All the bits of an integer type.
    pub fn mask(self) -> u64 {
        match self.bits() {
            0 => 0,
            bits if bits >= 64 => u64::MAX,
            bits => (1 << bits) - 1,
        }
    }
    pub fn lane(self) -> Ty {
        match self {
            Ty::V2F32 => Ty::F32,
            Ty::V2I32 => Ty::I32,
            Ty::V2F64 => Ty::F64,
            Ty::V2I64 => Ty::I64,
            other => other,
        }
    }
}

/// Integer conditions.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Cc {
    Eq,
    Ne,
    Ult,
    Ule,
    Ugt,
    Uge,
    Slt,
    Sle,
    Sgt,
    Sge,
}

#[allow(clippy::should_implement_trait)]
impl Cc {
    pub fn not(self) -> Cc {
        use Cc::*;
        match self {
            Eq => Ne,
            Ne => Eq,
            Ult => Uge,
            Ule => Ugt,
            Ugt => Ule,
            Uge => Ult,
            Slt => Sge,
            Sle => Sgt,
            Sgt => Sle,
            Sge => Slt,
        }
    }
    /// The condition with its operands exchanged.
    pub fn swap(self) -> Cc {
        use Cc::*;
        match self {
            Eq => Eq,
            Ne => Ne,
            Ult => Ugt,
            Ule => Uge,
            Ugt => Ult,
            Uge => Ule,
            Slt => Sgt,
            Sle => Sge,
            Sgt => Slt,
            Sge => Sle,
        }
    }
    pub fn eval(self, a: u64, b: u64, ty: Ty) -> bool {
        use Cc::*;
        let shift = 64 - ty.bits().min(64);
        let (sa, sb) = (
            ((a << shift) as i64) >> shift,
            ((b << shift) as i64) >> shift,
        );
        match self {
            Eq => a == b,
            Ne => a != b,
            Ult => a < b,
            Ule => a <= b,
            Ugt => a > b,
            Uge => a >= b,
            Slt => sa < sb,
            Sle => sa <= sb,
            Sgt => sa > sb,
            Sge => sa >= sb,
        }
    }
}

/// Float conditions: which of less, equal, greater and unordered make it true.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Fcc(pub u8);

#[allow(clippy::should_implement_trait)]
impl Fcc {
    pub const LT: u8 = 1;
    pub const EQ: u8 = 2;
    pub const GT: u8 = 4;
    pub const UN: u8 = 8;
    pub fn not(self) -> Fcc {
        Fcc(self.0 ^ 15)
    }
    pub fn swap(self) -> Fcc {
        let lt = self.0 & Self::LT != 0;
        let gt = self.0 & Self::GT != 0;
        let mut bits = self.0 & (Self::EQ | Self::UN);
        if lt {
            bits |= Self::GT;
        }
        if gt {
            bits |= Self::LT;
        }
        Fcc(bits)
    }
}

/// What a memory access touches, so accesses of different kinds never alias.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[repr(u8)]
pub enum Mem {
    /// Nothing known.
    #[default]
    Any,
    /// Machine state and the runtime's tables.
    Machine,
    /// Guest RAM.
    Guest,
    /// Constant data of this module.
    Const,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Op {
    /// `imm` holds the bits (of a vector, its low 64; the high 64 are in `args[0..2]`).
    Const,
    Undef,
    /// Parameter `imm` of the block that lists it (the function's arguments in block 0).
    Param,

    Add,
    Sub,
    Mul,
    /// The high 64 bits are never needed: 32-bit high products are written as 64-bit ones.
    Udiv,
    Sdiv,
    And,
    Or,
    Xor,
    Shl,
    Lshr,
    Ashr,
    /// Rotate left.
    Rotl,
    /// The low 64 bits of `(a:b) >> (c & 63)`.
    Fshr,
    Umin,
    Umax,
    Smin,
    Smax,
    Clz,
    Ctz,
    Bswap,
    Zext,
    Sext,
    Trunc,
    Bitcast,

    Fadd,
    Fsub,
    Fmul,
    Fdiv,
    Fneg,
    Fabs,
    /// `a * b + c`, rounded once.
    Fma,
    Fpext,
    Fptrunc,
    Sitofp,
    /// To a signed integer, saturating, NaN to zero.
    FptosiSat,

    Icmp(Cc),
    Fcmp(Fcc),
    /// `args[0]` is an `I1`, or a mask for vectors.
    Select,

    /// Lane `imm` of a vector.
    Lane,
    /// `args[0]` with lane `imm` replaced by `args[1]`.
    SetLane,
    /// Both lanes `args[0]` (a scalar).
    Splat,
    /// The vector of lane `args[0]` then `args[1]` (scalars).
    Pack,
    /// Lane `imm & 1` of `args[0]`, then lane `imm >> 1 & 1` of `args[1]`.
    Shuffle,
    /// Whether both lanes, or either lane, of a mask are set.
    AllOf,
    AnyOf,

    /// `args[0] + imm`.
    Load,
    /// `args[1]` to `args[0] + imm`.
    Store,
    /// The address of symbol `imm`.
    SymAddr,
    /// The address of stack slot `imm`.
    SlotAddr,
    /// `Func::calls[imm]`.
    Call,
    /// Element `imm` of a `Pair`.
    Part,
    MkPair,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Inst {
    pub op: Op,
    pub ty: Ty,
    pub mem: Mem,
    pub args: [V; 3],
    pub imm: i64,
}

impl Inst {
    pub fn new(op: Op, ty: Ty, args: &[V], imm: i64) -> Inst {
        let mut a = [NONE; 3];
        a[..args.len()].copy_from_slice(args);
        Inst {
            op,
            ty,
            mem: Mem::Any,
            args: a,
            imm,
        }
    }
    /// The value arguments (a call's are in `Func::calls`).
    pub fn arg_count(&self) -> usize {
        match self.op {
            Op::Const | Op::Undef | Op::Param | Op::SymAddr | Op::SlotAddr | Op::Call => 0,
            Op::Fma | Op::Select | Op::Fshr => 3,
            Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Udiv
            | Op::Sdiv
            | Op::And
            | Op::Or
            | Op::Xor
            | Op::Shl
            | Op::Lshr
            | Op::Ashr
            | Op::Rotl
            | Op::Umin
            | Op::Umax
            | Op::Smin
            | Op::Smax
            | Op::Fadd
            | Op::Fsub
            | Op::Fmul
            | Op::Fdiv
            | Op::Icmp(_)
            | Op::Fcmp(_)
            | Op::SetLane
            | Op::Pack
            | Op::Shuffle
            | Op::Store
            | Op::MkPair => 2,
            _ => 1,
        }
    }
    pub fn args(&self) -> &[V] {
        &self.args[..self.arg_count()]
    }
    /// Whether it only computes: no memory, no effect, not tied to its place.
    pub fn pure(&self) -> bool {
        !matches!(self.op, Op::Load | Op::Store | Op::Call | Op::Param)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Callee {
    Sym(Sym),
    Value(V),
}

#[derive(Clone, Debug)]
pub struct CallInfo {
    pub callee: Callee,
    pub args: Vec<V>,
    /// Rarely reached (`cold`).
    pub cold: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Edge {
    pub to: B,
    pub args: Vec<V>,
}

/// How often the first edge of a conditional branch is taken, in 4096ths.
pub type Weight = u16;
pub const EVEN: Weight = 2048;

#[derive(Clone, Debug)]
pub enum Term {
    Jump(Edge),
    /// Condition, taken edge, other edge, weight of the taken edge.
    If(V, Edge, Edge, Weight),
    Switch(V, Edge, Vec<(u64, Edge)>),
    Ret(V),
    /// Leave through a call that takes this function's place.
    Tail(u32),
    Unreachable,
}

impl Term {
    pub fn edges(&self) -> Vec<&Edge> {
        match self {
            Term::Jump(e) => vec![e],
            Term::If(_, a, b, _) => vec![a, b],
            Term::Switch(_, d, cases) => std::iter::once(d)
                .chain(cases.iter().map(|c| &c.1))
                .collect(),
            _ => Vec::new(),
        }
    }
    pub fn edges_mut(&mut self) -> Vec<&mut Edge> {
        match self {
            Term::Jump(e) => vec![e],
            Term::If(_, a, b, _) => vec![a, b],
            Term::Switch(_, d, cases) => std::iter::once(d)
                .chain(cases.iter_mut().map(|c| &mut c.1))
                .collect(),
            _ => Vec::new(),
        }
    }
    pub fn for_each_edge(&self, mut f: impl FnMut(&Edge)) {
        match self {
            Term::Jump(e) => f(e),
            Term::If(_, a, b, _) => {
                f(a);
                f(b);
            }
            Term::Switch(_, d, cases) => {
                f(d);
                for (_, e) in cases {
                    f(e);
                }
            }
            _ => {}
        }
    }
    /// The value the terminator itself reads.
    pub fn input(&self) -> Option<V> {
        match *self {
            Term::If(v, ..) | Term::Switch(v, ..) => Some(v),
            Term::Ret(v) if v != NONE => Some(v),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Block {
    pub params: Vec<V>,
    pub insts: Vec<V>,
    pub term: Term,
}

impl Default for Block {
    fn default() -> Self {
        Block {
            params: Vec::new(),
            insts: Vec::new(),
            term: Term::Unreachable,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Func {
    pub sym: Sym,
    pub ret: Ty,
    pub insts: Vec<Inst>,
    pub blocks: Vec<Block>,
    pub calls: Vec<CallInfo>,
    /// Stack slot sizes in bytes.
    pub slots: Vec<u32>,
    pub consts: Map<(Ty, u64, u64), V>,
}

impl Func {
    /// The symbols it calls or takes the address of.
    pub fn names(&self) -> impl Iterator<Item = Sym> + '_ {
        let called = self.calls.iter().filter_map(|c| match c.callee {
            Callee::Sym(s) => Some(s),
            Callee::Value(_) => None,
        });
        let taken = self.insts.iter().filter(|i| i.op == Op::SymAddr);
        called.chain(taken.map(|i| i.imm as Sym))
    }

    pub fn push(&mut self, inst: Inst) -> V {
        self.insts.push(inst);
        (self.insts.len() - 1) as V
    }
    pub fn iconst(&mut self, ty: Ty, bits: u64) -> V {
        self.vconst(ty, bits & if ty.is_int() { ty.mask() } else { u64::MAX }, 0)
    }
    pub fn vconst(&mut self, ty: Ty, low: u64, high: u64) -> V {
        if let Some(&v) = self.consts.get(&(ty, low, high)) {
            return v;
        }
        let v = self.push(Inst {
            op: Op::Const,
            ty,
            mem: Mem::Any,
            args: [high as u32, (high >> 32) as u32, NONE],
            imm: low as i64,
        });
        self.consts.insert((ty, low, high), v);
        v
    }
    pub fn undef(&mut self, ty: Ty) -> V {
        self.push(Inst::new(Op::Undef, ty, &[], 0))
    }
    pub fn at(&self, v: V) -> &Inst {
        &self.insts[v as usize]
    }
    pub fn ty(&self, v: V) -> Ty {
        self.insts[v as usize].ty
    }
    /// The bits of an integer (or 64-bit) constant.
    pub fn as_const(&self, v: V) -> Option<u64> {
        // `NONE`, a missing argument, is out of range.
        let i = self.insts.get(v as usize)?;
        (i.op == Op::Const).then_some(i.imm as u64)
    }
    pub fn high_bits(&self, v: V) -> u64 {
        let i = self.at(v);
        u64::from(i.args[0]) | u64::from(i.args[1]) << 32
    }
    /// Blocks in reverse postorder from the entry, visiting the likelier edge last so it
    /// follows its source.
    pub fn rpo(&self) -> Vec<B> {
        let mut seen = vec![false; self.blocks.len()];
        let mut order = Vec::with_capacity(self.blocks.len());
        let mut stack: Vec<(B, Vec<B>)> = Vec::new();
        let succs = |b: B| -> Vec<B> {
            let mut next = Vec::new();
            match &self.blocks[b as usize].term {
                // Popped from the back: the unlikely side is explored first.
                Term::If(_, a, c, w) if *w >= EVEN => next.extend([a.to, c.to]),
                Term::If(_, a, c, _) => next.extend([c.to, a.to]),
                term => term.for_each_edge(|e| next.push(e.to)),
            }
            next
        };
        seen[0] = true;
        stack.push((0, succs(0)));
        while let Some((b, next)) = stack.last_mut() {
            if let Some(n) = next.pop() {
                if !seen[n as usize] {
                    seen[n as usize] = true;
                    let s = succs(n);
                    stack.push((n, s));
                }
            } else {
                order.push(*b);
                stack.pop();
            }
        }
        order.reverse();
        order
    }
    pub fn preds(&self) -> Vec<Vec<B>> {
        let mut preds = vec![Vec::new(); self.blocks.len()];
        for (b, block) in self.blocks.iter().enumerate() {
            block
                .term
                .for_each_edge(|e| preds[e.to as usize].push(b as B));
        }
        preds
    }
    /// Every value `block`'s terminator reads, edge arguments and a tail call's included.
    pub fn for_each_term_use(&self, b: B, mut f: impl FnMut(V)) {
        let term = &self.blocks[b as usize].term;
        if let Some(v) = term.input() {
            f(v);
        }
        term.for_each_edge(|e| e.args.iter().for_each(|&v| f(v)));
        if let Term::Tail(call) = term {
            self.for_each_call_use(*call, f);
        }
    }
    pub fn for_each_call_use(&self, call: u32, mut f: impl FnMut(V)) {
        let info = &self.calls[call as usize];
        if let Callee::Value(v) = info.callee {
            f(v);
        }
        info.args.iter().for_each(|&v| f(v));
    }
    pub fn for_each_use(&self, v: V, f: impl FnMut(V)) {
        let inst = self.at(v);
        if inst.op == Op::Call {
            self.for_each_call_use(inst.imm as u32, f);
        } else {
            inst.args().iter().copied().for_each(f);
        }
    }
}

/// One element of a data table.
#[derive(Clone, Copy, Debug)]
pub enum Datum {
    I8(u8),
    I32(u32),
    I64(u64),
    Ptr(Option<Sym>),
}

#[derive(Clone, Debug)]
pub struct Data {
    pub sym: Sym,
    pub items: Vec<Datum>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Linkage {
    #[default]
    Undefined,
    /// Seen only inside the object.
    Local,
    /// Seen by the whole program, not exported from it.
    Hidden,
    Global,
}

#[derive(Clone, Debug, Default)]
pub struct Symbol {
    pub name: String,
    pub linkage: Linkage,
    /// A function declared `cold`.
    pub cold: bool,
}

#[derive(Default, Debug)]
pub struct Module {
    pub symbols: Vec<Symbol>,
    pub names: HashMap<String, Sym>,
    pub data: Vec<Data>,
}

impl Module {
    pub fn symbol(&mut self, name: &str) -> Sym {
        if let Some(&s) = self.names.get(name) {
            return s;
        }
        let s = self.symbols.len() as Sym;
        self.symbols.push(Symbol {
            name: name.to_owned(),
            ..Symbol::default()
        });
        self.names.insert(name.to_owned(), s);
        s
    }
}
