//! Checks a finished register allocation without trusting how it was made: follows which
//! values each register and stack slot holds along every way through the function, and compares
//! that with what each instruction reads.

use super::inst::{Allocated, Edit, Machine};
use regalloc2::{
    Allocation, Block, Function, Inst, InstPosition, Operand, OperandConstraint, OperandKind,
    OperandPos, RegClass, VReg,
};
use std::collections::BTreeSet;

/// The values each place holds: registers first, then stack slots.
#[derive(Clone, PartialEq)]
struct Held(Vec<Vec<VReg>>);

const REGS: usize = 256;

fn place(a: Allocation) -> usize {
    match (a.as_reg(), a.as_stack()) {
        (Some(r), _) => r.index(),
        (_, Some(s)) => REGS + s.index(),
        _ => usize::MAX,
    }
}

impl Held {
    /// Slots are 8 bytes; a float value takes two.
    fn put(&mut self, at: usize, values: Vec<VReg>) {
        if at >= REGS {
            let wide = |values: &[VReg]| values.iter().any(|v| v.class() != RegClass::Int);
            if at > REGS && wide(&self.0[at - 1]) {
                self.0[at - 1].clear();
            }
            if wide(&values) && at + 1 < self.0.len() {
                self.0[at + 1].clear();
            }
        }
        self.0[at] = values;
    }
    /// Keeps what both hold. Returns whether that is less.
    fn meet(&mut self, other: &Held) -> bool {
        let mut less = false;
        for (mine, theirs) in self.0.iter_mut().zip(&other.0) {
            let before = mine.len();
            mine.retain(|v| theirs.contains(v));
            less |= mine.len() != before;
        }
        less
    }
}

struct Checker<'a> {
    f: &'a Machine,
    out: &'a Allocated,
}

impl Checker<'_> {
    fn moves(&self, inst: Inst, position: InstPosition, held: &mut Held) {
        let from = self.out.edits.partition_point(|(at, _)| {
            (at.inst(), at.pos() == InstPosition::After) < (inst, position == InstPosition::After)
        });
        for (at, edit) in &self.out.edits[from..] {
            if at.inst() != inst || at.pos() != position {
                break;
            }
            match edit {
                Edit::Move { from, to } => {
                    let values = held.0[place(*from)].clone();
                    held.put(place(*to), values);
                }
                Edit::Set { value, to } => {
                    let name = self.f.known.iter().find(|k| k.1 == value);
                    let name = name.map(|k| VReg::new(*k.0 as usize, RegClass::Int));
                    held.put(place(*to), name.into_iter().collect());
                }
            }
        }
    }

    fn inst(&self, inst: Inst, held: &mut Held) -> Result<(), String> {
        self.moves(inst, InstPosition::Before, held);
        let operands = self.f.inst_operands(inst);
        let allocs = self.out.of(inst.index());
        let wrong = |op: &Operand, a: &Allocation, what: &str| {
            Err(format!("instruction {}: {op} in {a}: {what}", inst.index()))
        };
        // Pinned registers are operands without a value.
        let real = |op: &Operand| op.as_fixed_nonallocatable().is_none();
        for (op, a) in operands.iter().zip(allocs) {
            if !real(op) {
                continue;
            }
            match op.constraint() {
                OperandConstraint::FixedReg(r) if a.as_reg() != Some(r) => {
                    return wrong(op, a, "not the register it must be in");
                }
                OperandConstraint::Reuse(n) if *a != allocs[n] => {
                    return wrong(op, a, "not where the input it replaces is");
                }
                OperandConstraint::Reg if !a.is_reg() => {
                    return wrong(op, a, "not in a register");
                }
                _ => {}
            }
            if a.as_reg().is_some_and(|r| r.class() != op.class()) {
                return wrong(op, a, "a register of the other kind");
            }
            if op.kind() == OperandKind::Use && !held.0[place(*a)].contains(&op.vreg()) {
                return wrong(op, a, &format!("that holds {:?}", held.0[place(*a)]));
            }
        }
        for (n, (op, a)) in operands.iter().zip(allocs).enumerate() {
            if op.kind() != OperandKind::Def || !real(op) {
                continue;
            }
            for (m, (other, b)) in operands.iter().zip(allocs).enumerate() {
                // Written before the instruction is done reading, or by it twice.
                let together = other.kind() == OperandKind::Def
                    || op.pos() == OperandPos::Early
                    || other.pos() == OperandPos::Late;
                let reused = op.constraint() == OperandConstraint::Reuse(m);
                if n != m && a == b && together && !reused {
                    return wrong(op, a, &format!("also used by {other}"));
                }
            }
        }
        let returned = self.f.returned(inst.index(), allocs);
        for r in self.f.inst_clobbers(inst) {
            if !returned.contains(&r) {
                held.0[r.index()].clear();
            }
        }
        for (op, a) in operands.iter().zip(allocs) {
            if op.kind() == OperandKind::Def && real(op) {
                for values in &mut held.0 {
                    values.retain(|v| *v != op.vreg());
                }
                held.put(place(*a), vec![op.vreg()]);
            }
        }
        self.moves(inst, InstPosition::After, held);
        Ok(())
    }

    /// What `succ` starts with when `block` leaves `held` behind.
    fn way(&self, block: Block, succ: usize, held: &Held) -> Held {
        let insts = self.f.block_insns(block);
        let args = self.f.branch_blockparams(block, insts.last(), succ);
        let params = self.f.block_params(self.f.block_succs(block)[succ]);
        let mut next = held.clone();
        for values in &mut next.0 {
            let given = args.iter().zip(params).filter(|(a, _)| values.contains(a));
            let given: Vec<VReg> = given.map(|(_, p)| *p).collect();
            values.retain(|v| !params.contains(v));
            values.extend(given);
        }
        next
    }
}

/// Whether every instruction finds the values it reads.
pub fn check(f: &Machine, out: &Allocated) -> Result<(), String> {
    let checker = Checker { f, out };
    let entry = f.entry_block();
    let mut starts: Vec<Option<Held>> = vec![None; f.num_blocks()];
    starts[entry.index()] = Some(Held(vec![Vec::new(); REGS + out.num_spillslots + 1]));
    // The first visits assume the most, so an error counts only once nothing changes.
    let mut order = BTreeSet::from([entry.index()]);
    let mut errors = vec![None; f.num_blocks()];
    while let Some(b) = order.pop_first() {
        let Some(mut held) = starts[b].clone() else {
            continue;
        };
        let block = Block::new(b);
        errors[b] = None;
        for inst in f.block_insns(block).iter() {
            if let Err(e) = checker.inst(inst, &mut held) {
                errors[b] = Some(format!("block {b}, {e}"));
                break;
            }
        }
        if errors[b].is_some() {
            continue;
        }
        for (n, succ) in f.block_succs(block).iter().enumerate() {
            let next = checker.way(block, n, &held);
            let changed = match &mut starts[succ.index()] {
                Some(start) => start.meet(&next),
                start => {
                    *start = Some(next);
                    true
                }
            };
            if changed {
                order.insert(succ.index());
            }
        }
    }
    errors.into_iter().flatten().next().map_or(Ok(()), Err)
}
