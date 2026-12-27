//! Which registers an instruction reads and writes, and where control goes inside a region.
//! Every backend's region planner uses these facts (spec 05 §10.3).
use super::{DIRTY_CR, DIRTY_CTR, DIRTY_LR, DIRTY_XER, inline_cache, uses_block_body};
use crate::lift::{Instruction, PLAY_SWITCH_WORDS, RegionBlock};
use alchemii_ppc::{Float, FloatOp, Op, Special, Target, TransferKind, Value};

pub(in crate::emit) fn float_writes_fpr(op: Float) -> bool {
    !matches!(
        op.op,
        FloatOp::Compare { .. }
            | FloatOp::WriteStatus(_)
            | FloatOp::SetStatusBit(_)
            | FloatOp::MoveStatusField
            | FloatOp::StatusImmediate
    )
}

pub(in crate::emit) fn float_read_mask(op: Float) -> u32 {
    match op.op {
        FloatOp::Compare { .. }
        | FloatOp::Merge(_, _)
        | FloatOp::Add
        | FloatOp::Sub
        | FloatOp::Div => (1u32 << op.a) | (1u32 << op.b),
        FloatOp::Mul | FloatOp::MulScalar(_) => (1u32 << op.a) | (1u32 << op.c),
        FloatOp::Madd
        | FloatOp::Msub
        | FloatOp::Nmadd
        | FloatOp::Nmsub
        | FloatOp::MaddScalar(_)
        | FloatOp::Sum(_)
        | FloatOp::Select => (1u32 << op.a) | (1u32 << op.b) | (1u32 << op.c),
        FloatOp::Move
        | FloatOp::Abs
        | FloatOp::Neg
        | FloatOp::Nabs
        | FloatOp::Round
        | FloatOp::Convert(_)
        | FloatOp::Reciprocal
        | FloatOp::ReciprocalSqrt
        | FloatOp::WriteStatus(_) => 1u32 << op.b,
        FloatOp::ReadStatus
        | FloatOp::SetStatusBit(_)
        | FloatOp::MoveStatusField
        | FloatOp::StatusImmediate => 0,
    }
}

/// The integer, CR, LR, CTR and XER registers `ins` reads and writes. A write that keeps
/// part of the old value counts as a read too.
pub(in crate::emit) fn int_masks(ins: &Instruction) -> (u64, u64) {
    let mut read = 0u64;
    let mut write = 0u64;
    let add_val = |v: Value, r: &mut u64| match v {
        Value::Reg(reg) => *r |= 1u64 << reg,
        Value::Carry => *r |= DIRTY_XER,
        Value::Imm(_) => {}
    };
    match ins.op {
        Op::Assign(a) => {
            add_val(a.a, &mut read);
            add_val(a.b, &mut read);
            if a.carry_in {
                read |= DIRTY_XER;
            }
            write |= 1u64 << a.dst;
            if a.carry_out || a.overflow {
                read |= DIRTY_XER;
                write |= DIRTY_XER;
            }
            if a.record {
                read |= DIRTY_CR | DIRTY_XER;
                write |= DIRTY_CR;
            }
        }
        Op::Compare { a, b: rhs, .. } => {
            add_val(a, &mut read);
            add_val(rhs, &mut read);
            read |= DIRTY_CR | DIRTY_XER;
            write |= DIRTY_CR;
        }
        Op::Rotate {
            dst,
            src,
            shift,
            insert,
            record,
            ..
        } => {
            read |= 1u64 << src;
            add_val(shift, &mut read);
            if insert {
                read |= 1u64 << dst;
            }
            write |= 1u64 << dst;
            if record {
                read |= DIRTY_CR | DIRTY_XER;
                write |= DIRTY_CR;
            }
        }
        Op::CrBit { .. } | Op::CrField { .. } => {
            read |= DIRTY_CR;
            write |= DIRTY_CR;
        }
        Op::Memory(op) => {
            if let Some(base) = op.address.base {
                read |= 1u64 << base;
                if op.update {
                    write |= 1u64 << base;
                }
            }
            add_val(op.address.offset, &mut read);
            if matches!(op.kind, TransferKind::Multiple) {
                let mask = u64::from(!((1u32 << op.register).wrapping_sub(1)));
                if op.store {
                    read |= mask;
                } else {
                    write |= mask;
                }
            } else if !matches!(
                op.kind,
                TransferKind::Float(_)
                    | TransferKind::FloatInteger
                    | TransferKind::Quantized { .. }
            ) {
                if op.store {
                    read |= 1u64 << op.register;
                } else {
                    write |= 1u64 << op.register;
                }
            }
        }
        Op::Float(op) => {
            if op.record || matches!(op.op, FloatOp::Compare { .. } | FloatOp::MoveStatusField) {
                read |= DIRTY_CR;
                write |= DIRTY_CR;
            }
        }
        Op::Special {
            special: Special::XerToCr(_),
            ..
        } => {
            // mcrxr encodes a CR field in the register bits. It
            // updates that field and clears SO, OV and CA in XER.
            read |= DIRTY_CR | DIRTY_XER;
            write |= DIRTY_CR | DIRTY_XER;
        }
        Op::Special {
            reg,
            special,
            write: is_write,
        } => {
            if is_write {
                read |= 1u64 << reg;
            } else {
                write |= 1u64 << reg;
            }
            match special {
                Special::Cr | Special::CrMask(_) => {
                    read |= DIRTY_CR;
                    if is_write {
                        write |= DIRTY_CR;
                    }
                }
                Special::Spr(1) => {
                    if is_write {
                        write |= DIRTY_XER;
                    } else {
                        read |= DIRTY_XER;
                    }
                }
                Special::Spr(8) => {
                    if is_write {
                        write |= DIRTY_LR;
                    } else {
                        read |= DIRTY_LR;
                    }
                }
                Special::Spr(9) => {
                    if is_write {
                        write |= DIRTY_CTR;
                    } else {
                        read |= DIRTY_CTR;
                    }
                }
                _ => {}
            }
        }
        Op::Branch(br) => {
            if br.options & 16 == 0 {
                read |= DIRTY_CR;
            }
            if br.options & 4 == 0 {
                read |= DIRTY_CTR;
                write |= DIRTY_CTR;
            }
            if br.target == Target::Link {
                read |= DIRTY_LR;
            }
            if br.target == Target::Count {
                read |= DIRTY_CTR;
            }
            if br.link {
                write |= DIRTY_LR;
            }
        }
        Op::Cache { address, .. } => {
            if let Some(base) = address.base {
                read |= 1u64 << base;
            }
            add_val(address.offset, &mut read);
        }
        _ => {}
    }
    (read, write)
}

/// The integer registers `block` reads and writes.
pub(in crate::emit) fn block_int_masks(block: &RegionBlock) -> (u64, u64) {
    block.insns.iter().fold((0, 0), |(read, write), ins| {
        let (r, w) = int_masks(ins);
        (read | r, write | w)
    })
}

/// The blocks control can reach from `index` without leaving the region's own code.
pub(in crate::emit) fn successors(blocks: &[RegionBlock], index: usize) -> Vec<usize> {
    let block = &blocks[index];
    if !uses_block_body(block) && inline_cache(block).is_none() {
        return Vec::new();
    }
    let mut next: Vec<usize> = [block.fallthrough_target, block.branch_target]
        .into_iter()
        .flatten()
        .map(usize::from)
        .collect();
    if let Some(Op::Branch(branch)) = block.insns.last().map(|ins| &ins.op)
        && !branch.link
        && block.branch_target.is_none()
        && branch.target == Target::Count
    {
        next.extend(switch_cases(blocks, index));
    }
    next.sort_unstable();
    next.dedup();
    next
}

/// The blocks a `bctr` ending block `index` can enter as forward switch cases.
pub(in crate::emit) fn switch_cases(
    blocks: &[RegionBlock],
    index: usize,
) -> std::ops::Range<usize> {
    let block = &blocks[index];
    let latch = block.offset + 4 * (block.insns.len() as u32 - 1);
    let limit = latch + 4 * PLAY_SWITCH_WORDS as u32;
    let count = blocks[index + 1..]
        .iter()
        .take_while(|case| case.offset <= limit)
        .count();
    index + 1..index + 1 + count
}
