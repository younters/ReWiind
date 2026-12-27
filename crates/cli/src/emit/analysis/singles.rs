//! Which floating-point registers hold proven singles (spec 05 §10.3), for every backend's
//! region planner.
use super::registers::{float_read_mask, float_writes_fpr};
use super::uses_block_body;
use crate::lift::{Instruction, RegionBlock};
use alchemii_ppc::{Float, FloatOp, Op, Precision, TransferKind};

/// Operand registers that must hold proven singles for binary32 arithmetic (spec 05 §10.3).
/// For `ps_sum0`/`ps_sum1`, only `a` and `b` participate in the sum; `c` is copied raw.
pub(in crate::emit) fn single_arithmetic_inputs(op: Float) -> Option<u32> {
    if op.record || op.precision == Precision::Double {
        return None;
    }
    match op.op {
        FloatOp::Add | FloatOp::Sub | FloatOp::Div => Some((1u32 << op.a) | (1u32 << op.b)),
        FloatOp::Mul => Some((1u32 << op.a) | (1u32 << op.c)),
        FloatOp::MulScalar(_) if op.precision == Precision::Pair => {
            Some((1u32 << op.a) | (1u32 << op.c))
        }
        FloatOp::Madd | FloatOp::Msub | FloatOp::Nmadd | FloatOp::Nmsub => {
            Some((1u32 << op.a) | (1u32 << op.b) | (1u32 << op.c))
        }
        FloatOp::MaddScalar(_) if op.precision == Precision::Pair => {
            Some((1u32 << op.a) | (1u32 << op.b) | (1u32 << op.c))
        }
        FloatOp::Sum(_) if op.precision == Precision::Pair => Some((1u32 << op.a) | (1u32 << op.b)),
        _ => None,
    }
}

/// Fast single arithmetic may choose a quiet NaN with a single's payload (spec 05 §10.3).
/// Keep sign and quiet bit, and leave the lane copied by `ps_sum` untouched.
pub(in crate::emit) fn single_helper_mask(op: Float) -> Option<[i64; 2]> {
    single_arithmetic_inputs(op)?;
    const SINGLE: i64 = -1i64 << 29;
    Some(match op.op {
        FloatOp::Sum(0) => [SINGLE, -1],
        FloatOp::Sum(1) => [-1, SINGLE],
        _ => [SINGLE; 2],
    })
}

/// What a backend's `frsp` writes when its input is not a proven single.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::emit) enum Frsp {
    /// A NaN keeps all of its payload (the runtime helper's result), so only a proven input
    /// gives a proven result. The Wasm backend.
    KeepsPayload,
    /// The result is always rounded to binary32, NaNs included. The LLVM backend.
    Rounds,
}

/// The registers whose proofs decide whether the result of `op` is a proven single, or
/// `None` if it never is.
fn passed_singles(op: Float, frsp: Frsp) -> Option<u32> {
    let arithmetic = single_arithmetic_inputs(op).is_some();
    if op.record {
        return None;
    }
    match op.op {
        FloatOp::Sum(_) if arithmetic => Some(1u32 << op.c),
        _ if arithmetic => Some(0),
        FloatOp::Round => Some(match frsp {
            Frsp::KeepsPayload => 1u32 << op.b,
            Frsp::Rounds => 0,
        }),
        FloatOp::Move | FloatOp::Abs | FloatOp::Neg | FloatOp::Nabs => {
            // The scalar forms leave the second lane alone.
            let kept = if op.precision == Precision::Pair {
                0
            } else {
                1u32 << op.dst
            };
            Some((1u32 << op.b) | kept)
        }
        FloatOp::Merge(_, _) if op.precision == Precision::Pair => {
            Some((1u32 << op.a) | (1u32 << op.b))
        }
        FloatOp::Select if op.precision == Precision::Pair => Some((1u32 << op.b) | (1u32 << op.c)),
        _ => None,
    }
}

pub(in crate::emit) fn update_proven_single(op: Float, mut singles: u32, frsp: Frsp) -> u32 {
    if float_writes_fpr(op) {
        if passed_singles(op, frsp).is_some_and(|passed| passed & !singles == 0) {
            singles |= 1u32 << op.dst;
        } else {
            singles &= !(1u32 << op.dst);
        }
    }
    singles
}

/// The proofs after `ins`, from those before it.
pub(in crate::emit) fn transfer_singles(ins: &Instruction, singles: u32, frsp: Frsp) -> u32 {
    match ins.op {
        Op::Memory(op) if !op.store => match op.kind {
            TransferKind::Float(4) | TransferKind::Quantized { .. } => {
                singles | (1u32 << op.register)
            }
            TransferKind::Float(_) => singles & !(1u32 << op.register),
            _ => singles,
        },
        Op::Float(op) => update_proven_single(op, singles, frsp),
        _ => singles,
    }
}

pub(in crate::emit) fn transfer_block_singles(
    block: &RegionBlock,
    singles: u32,
    frsp: Frsp,
) -> u32 {
    if !uses_block_body(block) {
        return 0;
    }
    block
        .insns
        .iter()
        .fold(singles, |singles, ins| transfer_singles(ins, singles, frsp))
}

/// The proofs some use needs before `ins`, from those needed after it and the `proven`
/// registers before it.
fn needed_singles(ins: &Instruction, proven: u32, after: u32, frsp: Frsp) -> u32 {
    let Op::Float(op) = ins.op else {
        return match ins.op {
            // A load replaces the value, so no proof of the old one is of any use.
            Op::Memory(op)
                if !op.store
                    && matches!(
                        op.kind,
                        TransferKind::Float(_) | TransferKind::Quantized { .. }
                    ) =>
            {
                after & !(1u32 << op.register)
            }
            _ => after,
        };
    };
    if !float_writes_fpr(op) {
        return after;
    }
    let dst = 1u32 << op.dst;
    let mut needed = after & !dst;
    // Arithmetic takes the binary32 path only when every operand is proven.
    if let Some(inputs) = single_arithmetic_inputs(op)
        && inputs & !proven == 0
    {
        needed |= inputs;
    }
    if after & dst != 0 {
        needed |= passed_singles(op, frsp).unwrap_or_default();
    }
    needed
}

/// The FPRs `block` needs proven at its entry, from those needed after it.
pub(in crate::emit) fn needed_block_singles(
    block: &RegionBlock,
    proven: u32,
    after: u32,
    frsp: Frsp,
) -> u32 {
    if !uses_block_body(block) {
        return 0;
    }
    let before: Vec<u32> = block
        .insns
        .iter()
        .scan(proven, |proven, ins| {
            let before = *proven;
            *proven = transfer_singles(ins, before, frsp);
            Some(before)
        })
        .collect();
    block
        .insns
        .iter()
        .zip(before)
        .rev()
        .fold(after, |after, (ins, proven)| {
            needed_singles(ins, proven, after, frsp)
        })
}

/// The FPRs that `ops` read as singles before anything writes them. A later instruction can
/// use such a register's image, so it is worth keeping where two paths meet.
pub(in crate::emit) fn later_singles(ops: &[Instruction]) -> u32 {
    ops.iter().rev().fold(0, |later, ins| match ins.op {
        Op::Memory(op) => {
            let register = 1u32 << op.register;
            match op.kind {
                TransferKind::Float(4) | TransferKind::Quantized { .. } if op.store => {
                    later | register
                }
                TransferKind::Float(_) | TransferKind::Quantized { .. } if !op.store => {
                    later & !register
                }
                _ => later,
            }
        }
        Op::Float(op) => {
            let kept = if float_writes_fpr(op) {
                later & !(1u32 << op.dst)
            } else {
                later
            };
            if op.precision == Precision::Double {
                kept
            } else {
                kept | float_read_mask(op)
            }
        }
        _ => later,
    })
}

/// The proofs each block may use from its first instruction on.
///
/// A proof holds at a block when every internal edge into it brings the proof. An entry from
/// outside has to confirm the same registers at run time, and cannot use the block if that
/// fails, so only a proof that some later instruction makes use of is worth asking for: a
/// register nobody needs proven may well hold something else there.
pub(in crate::emit) fn plan_singles(
    blocks: &[RegionBlock],
    next: &[Vec<usize>],
    calls: &[bool],
    frsp: Frsp,
) -> Vec<u32> {
    // Nothing is proven where no internal edge leads, as at the region's first block.
    let mut proven: Vec<u32> = (0..blocks.len())
        .map(|block| {
            if block != 0 && next.iter().any(|to| to.contains(&block)) {
                u32::MAX
            } else {
                0
            }
        })
        .collect();
    loop {
        let before = proven.clone();
        for b in 0..blocks.len() {
            // Nothing is proven after a call returns.
            let after = if calls[b] {
                0
            } else {
                transfer_block_singles(&blocks[b], proven[b], frsp)
            };
            for &to in &next[b] {
                proven[to] &= after;
            }
        }
        if proven == before {
            break;
        }
    }
    let mut needed = vec![0u32; blocks.len()];
    loop {
        let before = needed.clone();
        for b in (0..blocks.len()).rev() {
            let after = if calls[b] {
                0
            } else {
                next[b].iter().fold(0, |mask, &to| mask | needed[to])
            };
            needed[b] = proven[b] & needed_block_singles(&blocks[b], proven[b], after, frsp);
        }
        if needed == before {
            return needed;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LFS: u32 = 48;
    const LFD: u32 = 50;

    fn load(op: u32, register: u32) -> u32 {
        op << 26 | register << 21 | 3 << 16
    }

    /// `fadds to,a,b`
    fn add(to: u32, a: u32, b: u32) -> u32 {
        59 << 26 | to << 21 | a << 16 | b << 11 | 21 << 1
    }

    /// `ps_mr to,from`
    fn pair_move(to: u32, from: u32) -> u32 {
        4 << 26 | to << 21 | from << 11 | 72 << 1
    }

    /// Plan blocks with these instructions and successors.
    fn plan(blocks: &[(&[u32], &[usize])], calls: &[bool]) -> Vec<u32> {
        let next: Vec<Vec<usize>> = blocks.iter().map(|(_, next)| next.to_vec()).collect();
        let blocks: Vec<RegionBlock> = blocks
            .iter()
            .map(|(words, _)| RegionBlock {
                offset: 0,
                insns: words
                    .iter()
                    .map(|&word| Instruction {
                        word,
                        op: alchemii_ppc::lower(word),
                    })
                    .collect(),
                fast: true,
                branch_target: None,
                fallthrough_target: None,
                split_branch: false,
                split_fallthrough: false,
            })
            .collect();
        plan_singles(&blocks, &next, calls, Frsp::KeepsPayload)
    }

    #[test]
    fn a_block_asks_only_for_proofs_it_goes_on_to_use() {
        // The first block proves f1, f2 and f3. The second passes them on, and the third adds
        // f1 and f2 only after a double replaces f2.
        let blocks: &[(&[u32], &[usize])] = &[
            (&[load(LFS, 1), load(LFS, 2), load(LFS, 3)], &[1]),
            (&[load(LFS, 4)], &[2]),
            (&[load(LFD, 2), add(5, 1, 2), add(6, 3, 3)], &[]),
        ];
        assert_eq!(plan(blocks, &[false; 3]), [0, 1 << 3, 1 << 3]);
    }

    #[test]
    fn a_copy_needs_its_source_proven_only_if_the_copy_is_used() {
        let used: &[(&[u32], &[usize])] = &[
            (&[load(LFS, 1)], &[1]),
            (&[pair_move(2, 1)], &[2]),
            (&[add(5, 2, 2)], &[]),
        ];
        assert_eq!(plan(used, &[false; 3]), [0, 1 << 1, 1 << 2]);
        let unused: &[(&[u32], &[usize])] = &[
            (&[load(LFS, 1)], &[1]),
            (&[pair_move(2, 1)], &[2]),
            (&[load(LFS, 2), add(5, 2, 2)], &[]),
        ];
        assert_eq!(plan(unused, &[false; 3]), [0; 3]);
    }

    #[test]
    fn a_proof_holds_only_where_every_edge_brings_it() {
        // Both sides of a diamond bring f1, one brings f2, and a call ends every proof.
        let blocks: &[(&[u32], &[usize])] = &[
            (&[load(LFS, 1), load(LFS, 2)], &[1, 2]),
            (&[load(LFD, 2)], &[3]),
            (&[load(LFS, 4)], &[3]),
            (&[add(5, 1, 1), add(6, 2, 2)], &[4]),
            (&[add(7, 1, 1)], &[]),
        ];
        let f1 = 1 << 1;
        assert_eq!(plan(blocks, &[false; 5]), [0, f1, f1, f1, f1]);
        let call = [false, false, false, true, false];
        assert_eq!(plan(blocks, &call), [0, f1, f1, f1, 0]);
    }
}
