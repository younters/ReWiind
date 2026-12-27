//! Machine instructions before and after register allocation. Most are one encoded word and
//! the bit positions their registers go to; the rest expand when emitted.

use crate::ir::{B, Map, Mem, Sym};
use regalloc2::{Allocation, Function as _, Operand, PReg, PRegSet, ProgPoint, RegClass, VReg};

pub const fn x(n: usize) -> PReg {
    PReg::new(n, RegClass::Int)
}
pub const fn v(n: usize) -> PReg {
    PReg::new(n, RegClass::Float)
}

/// Condition codes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Cond {
    Eq = 0,
    Ne = 1,
    Hs = 2,
    Lo = 3,
    Mi = 4,
    Vs = 6,
    Vc = 7,
    Hi = 8,
    Ls = 9,
    Ge = 10,
    Lt = 11,
    Gt = 12,
    Le = 13,
    Pl = 5,
}

impl Cond {
    pub fn not(self) -> Cond {
        use Cond::*;
        match self {
            Eq => Ne,
            Ne => Eq,
            Hs => Lo,
            Lo => Hs,
            Mi => Pl,
            Pl => Mi,
            Vs => Vc,
            Vc => Vs,
            Hi => Ls,
            Ls => Hi,
            Ge => Lt,
            Lt => Ge,
            Gt => Le,
            Le => Gt,
        }
    }
}

/// How a conditional branch tests.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Test {
    Cond(Cond),
    /// Operand 0 is not zero (64 bits wide or 32).
    NonZero(bool),
    Zero(bool),
    BitSet(u8),
    BitClear(u8),
}

impl Test {
    pub fn not(self) -> Test {
        match self {
            Test::Cond(c) => Test::Cond(c.not()),
            Test::NonZero(w) => Test::Zero(w),
            Test::Zero(w) => Test::NonZero(w),
            Test::BitSet(n) => Test::BitClear(n),
            Test::BitClear(n) => Test::BitSet(n),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// One word; operand `i` goes to bit `at[i]`.
    Word,
    /// Defines its operand with no code (an undefined value, or a function's arguments).
    None,
    /// An integer constant to operand 0.
    Int(u64),
    /// A float or vector constant to operand 0: its low and high bits, and whether it is
    /// 128 bits wide.
    Float(u64, u64, bool),
    /// The address of a symbol.
    Address(Sym),
    /// The address of a byte of the frame's slots.
    Slot(u32),
    /// A load or store at an offset no form encodes: the word is the register-offset form.
    Far(i64),
    /// An argument on the stack: stored for a callee, or loaded by one.
    PutArg(u32),
    GetArg(u32),
    Call(Sym),
    /// Changes nothing but its result: straight to a function that restores everything, or
    /// (if the last is set) through a thunk that does.
    ColdCall(Sym, Result, bool),
    CallReg,
    Tail(Sym),
    TailReg,
    Ret,
    Trap,
    Jump(B),
    If(Test, B, B),
    /// A table of jumps for 0..n: operand 0 the index, then the index into `targets`.
    Switch(u32),
}

#[derive(Clone, Copy, Debug)]
pub struct MInst {
    pub kind: Kind,
    pub word: u32,
    pub at: [u8; 4],
    /// Operands in `Machine::operands`.
    pub first: u32,
    pub count: u16,
    pub access: Access,
    /// Index into `Machine::moves` for calls, or `NONE`.
    pub moves: u32,
}

impl MInst {
    /// Whether it only copies a whole register, once `word` has its registers. Copying a
    /// vector is `orr` of it with itself.
    pub fn copies(&self, word: u32) -> bool {
        self.may_copy() && (self.word == 0xaa00_03e0 || word >> 5 & 31 == word >> 16 & 31)
    }
    /// Whether it may, going by all but its registers.
    pub fn may_copy(&self) -> bool {
        self.kind == Kind::Word && matches!(self.word, 0xaa00_03e0 | 0x4ea0_1c00)
    }
}

pub const NOWHERE: u8 = 255;

/// What a cold call returns, so its thunk leaves that alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Result {
    None,
    Int,
    Float,
    Pair,
}

/// The registers a cold call's thunk must save, in pairs: bit `n` is x`2n` and x`2n+1`, or
/// v`2n` and v`2n+1`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Keep {
    /// x0..x15.
    pub ints: u8,
    pub floats: u16,
}

/// Arguments a cold call's thunk puts in place itself, for x0 to x7: nothing, a small
/// constant plus one, or a register from `GIVEN_REGISTER` on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Given(pub [u8; 8]);

pub const GIVEN_REGISTER: u8 = 200;

/// What the allocator adds.
#[derive(Clone, Copy, Debug)]
pub enum Edit {
    Move { from: Allocation, to: Allocation },
    Set { value: u64, to: Allocation },
}

/// A finished allocation.
#[derive(Default)]
pub struct Allocated {
    pub num_spillslots: usize,
    /// In order.
    pub edits: Vec<(ProgPoint, Edit)>,
    pub allocs: Vec<Allocation>,
    /// Where each instruction's operands begin in `allocs`.
    pub first: Vec<u32>,
}

impl Allocated {
    pub fn of(&self, inst: usize) -> &[Allocation] {
        let end = self
            .first
            .get(inst + 1)
            .map_or(self.allocs.len(), |&n| n as usize);
        &self.allocs[self.first[inst] as usize..end]
    }
}

impl Keep {
    pub const ALL: Keep = Keep {
        ints: u8::MAX,
        floats: u16::MAX,
    };

    /// What saves all that either does.
    pub fn with(self, other: Keep) -> Keep {
        Keep {
            ints: self.ints | other.ints,
            floats: self.floats | other.floats,
        }
    }

    /// The registers of the pairs it does not save.
    pub fn others(self) -> PRegSet {
        let mut set = PRegSet::empty();
        for n in (0..16).filter(|n| self.ints >> (n / 2) & 1 == 0) {
            set.add(x(n));
        }
        for n in (0..32).filter(|n| self.floats >> (n / 2) & 1 == 0) {
            set.add(v(n));
        }
        set
    }

    pub fn pairs(self) -> u32 {
        self.ints.count_ones() + self.floats.count_ones()
    }
}

/// What an instruction does to memory, for moving loads and stores next to each other.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Access {
    None,
    /// At a fixed offset from operand 1.
    Load(Mem, i32),
    Store(Mem, i32),
    /// At an address not known here.
    LoadAt(Mem),
    StoreAt(Mem),
    /// Calls.
    All,
}

/// What an argument is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum From {
    /// This operand of the call.
    Operand(u8),
    /// An integer constant.
    Int(u64),
    /// Whatever is there. The callee may still change the register.
    Nothing,
}

#[derive(Default)]
pub struct Machine {
    pub insts: Vec<MInst>,
    pub operands: Vec<Operand>,
    /// Instruction range, successors, predecessors and parameters of each block.
    pub blocks: Vec<MBlock>,
    /// Jump tables: default, then the entries.
    pub tables: Vec<Vec<B>>,
    pub vregs: usize,
    /// Where a call's arguments go: moves done at once, just before it.
    pub moves: Vec<Vec<(PReg, From)>>,
    /// Integer constants only the ways between blocks read: they have no instruction, and each
    /// way makes them where they go.
    pub known: Map<u32, u64>,
    /// Bytes of slots, and of outgoing stack arguments.
    pub slots: u32,
    pub outgoing: u32,
    /// Whether some call clobbers the link register in the usual way.
    pub calls: bool,
    /// Registers a function that saves for its callers may change all the same: those its
    /// arguments come in, and those no caller has in use.
    pub free: PRegSet,
}

#[derive(Default, Clone)]
pub struct MBlock {
    pub start: u32,
    pub end: u32,
    pub succs: Vec<regalloc2::Block>,
    pub preds: Vec<regalloc2::Block>,
    pub params: Vec<VReg>,
    /// Arguments per successor.
    pub args: Vec<Vec<VReg>>,
    pub freq: f32,
}

fn clobbers() -> PRegSet {
    let mut set = PRegSet::empty();
    for n in 0..16 {
        set.add(x(n));
    }
    for n in 0..31 {
        set.add(v(n));
    }
    set
}

impl Machine {
    /// The arguments the thunk of cold call `n` provides: few different ones, for it is shared.
    pub fn given(&self, n: usize, allocs: &[Allocation]) -> Given {
        let mut given = Given::default();
        let inst = &self.insts[n];
        if !matches!(inst.kind, Kind::ColdCall(_, _, true)) {
            return given;
        }
        for &(to, from) in &self.moves[inst.moves as usize] {
            let what = match from {
                From::Int(value) if value <= 64 => 1 + value as u8,
                From::Operand(k) => match allocs[k as usize].as_reg() {
                    // Long-lived values, such as the machine's address, are there.
                    Some(r) if r == x(28) || r == x(27) => GIVEN_REGISTER + r.hw_enc() as u8,
                    _ => continue,
                },
                From::Int(_) | From::Nothing => continue,
            };
            if to.class() == RegClass::Int {
                given.0[to.hw_enc()] = what;
            }
        }
        given
    }

    /// The registers cold call `n` leaves alone though they carry its arguments: those that
    /// held the argument before, going by where its operands are, or whose its thunk provides.
    /// A function that saves for itself does not give them back.
    pub fn returned(&self, n: usize, allocs: &[Allocation]) -> Vec<PReg> {
        let inst = &self.insts[n];
        if !matches!(inst.kind, Kind::ColdCall(_, _, true)) {
            return Vec::new();
        }
        let operands = self.inst_operands(regalloc2::Inst::new(n));
        let given = self.given(n, allocs);
        let result = |r: PReg| {
            operands.iter().any(|op| {
                op.kind() == regalloc2::OperandKind::Def
                    && op.constraint() == regalloc2::OperandConstraint::FixedReg(r)
            })
        };
        self.moves[inst.moves as usize]
            .iter()
            .filter_map(|&(to, from)| match from {
                _ if to.class() == RegClass::Int && given.0[to.hw_enc()] != 0 => Some(to),
                From::Operand(k) if allocs[k as usize].as_reg() == Some(to) => Some(to),
                From::Nothing => Some(to),
                _ => None,
            })
            .filter(|&r| !result(r))
            .collect()
    }
}

impl regalloc2::Function for Machine {
    fn num_insts(&self) -> usize {
        self.insts.len()
    }
    fn num_blocks(&self) -> usize {
        self.blocks.len()
    }
    fn entry_block(&self) -> regalloc2::Block {
        regalloc2::Block::new(0)
    }
    fn block_insns(&self, block: regalloc2::Block) -> regalloc2::InstRange {
        let b = &self.blocks[block.index()];
        regalloc2::InstRange::new(
            regalloc2::Inst::new(b.start as usize),
            regalloc2::Inst::new(b.end as usize),
        )
    }
    fn block_succs(&self, block: regalloc2::Block) -> &[regalloc2::Block] {
        &self.blocks[block.index()].succs
    }
    fn block_preds(&self, block: regalloc2::Block) -> &[regalloc2::Block] {
        &self.blocks[block.index()].preds
    }
    fn block_params(&self, block: regalloc2::Block) -> &[VReg] {
        &self.blocks[block.index()].params
    }
    fn is_ret(&self, insn: regalloc2::Inst) -> bool {
        matches!(
            self.insts[insn.index()].kind,
            Kind::Ret | Kind::Trap | Kind::Tail(_) | Kind::TailReg
        )
    }
    fn is_branch(&self, insn: regalloc2::Inst) -> bool {
        matches!(
            self.insts[insn.index()].kind,
            Kind::Jump(_) | Kind::If(..) | Kind::Switch(_)
        )
    }
    fn branch_blockparams(
        &self,
        block: regalloc2::Block,
        _: regalloc2::Inst,
        succ: usize,
    ) -> &[VReg] {
        &self.blocks[block.index()].args[succ]
    }
    fn inst_operands(&self, insn: regalloc2::Inst) -> &[Operand] {
        let i = &self.insts[insn.index()];
        &self.operands[i.first as usize..i.first as usize + i.count as usize]
    }
    fn inst_clobbers(&self, insn: regalloc2::Inst) -> PRegSet {
        let i = &self.insts[insn.index()];
        let mut set = match i.kind {
            Kind::Call(_) | Kind::CallReg => clobbers(),
            Kind::ColdCall(..) => {
                let mut set = PRegSet::empty();
                for &(to, _) in &self.moves[i.moves as usize] {
                    set.add(to);
                }
                set
            }
            _ => return PRegSet::empty(),
        };
        for op in self.inst_operands(insn) {
            if op.kind() == regalloc2::OperandKind::Def
                && let regalloc2::OperandConstraint::FixedReg(reg) = op.constraint()
            {
                set.remove(reg);
            }
        }
        set
    }
    fn num_vregs(&self) -> usize {
        self.vregs
    }
    fn spillslot_size(&self, class: RegClass) -> usize {
        match class {
            RegClass::Int => 1,
            _ => 2,
        }
    }
    fn is_block_cold(&self, block: regalloc2::Block) -> bool {
        self.blocks[block.index()].freq < 0.02
    }
}
