//! Gives a function's busiest long-lived values a register of their own.
//!
//! The allocator cuts a value that is read everywhere (the machine's address, the base of
//! guest memory) at every conflict, and then reloads it before most reads. A value from the
//! entry block that is read this much earns a register for the whole function.

use super::inst::{Machine, x};
use regalloc2::{Operand, OperandConstraint, OperandKind, PReg, RegClass};

/// How many values can be pinned.
pub const MOST: usize = 2;

/// The register of the `n`th pinned value.
pub fn register(n: usize) -> PReg {
    x(28 - n)
}

/// Pins values and returns how many.
pub fn pin(m: &mut Machine) -> usize {
    // Without ordinary calls nothing pushes these values out of their registers.
    if !m.calls {
        return 0;
    }
    let mut score = vec![0f32; m.vregs];
    let mut fits = vec![false; m.vregs];
    let entry = &m.blocks[0];
    for inst in &m.insts[entry.start as usize..entry.end as usize] {
        for op in operands(m, inst.first, inst.count) {
            if op.kind() == OperandKind::Def && op.class() == RegClass::Int {
                fits[op.vreg().vreg()] = op.constraint() == OperandConstraint::Reg;
            }
        }
    }
    for block in &m.blocks {
        for inst in &m.insts[block.start as usize..block.end as usize] {
            let list = operands(m, inst.first, inst.count);
            for op in list {
                let v = op.vreg().vreg();
                match op.constraint() {
                    OperandConstraint::Reg | OperandConstraint::Any => {}
                    // The register written is the one read.
                    OperandConstraint::Reuse(n) => fits[list[n].vreg().vreg()] = false,
                    _ => fits[v] = false,
                }
                if op.kind() == OperandKind::Use {
                    score[v] += block.freq;
                }
            }
        }
        for v in block.args.iter().flatten().chain(&block.params) {
            fits[v.vreg()] = false;
        }
    }
    let mut best: Vec<usize> = (0..m.vregs)
        .filter(|&v| fits[v] && score[v] >= 6.0)
        .collect();
    best.sort_by(|&a, &b| score[b].total_cmp(&score[a]).then(a.cmp(&b)));
    best.truncate(MOST);
    for op in &mut m.operands {
        if op.class() == RegClass::Int
            && let Some(n) = best.iter().position(|&v| v == op.vreg().vreg())
        {
            *op = Operand::fixed_nonallocatable(register(n));
        }
    }
    best.len()
}

fn operands(m: &Machine, first: u32, count: u16) -> &[Operand] {
    &m.operands[first as usize..first as usize + count as usize]
}
