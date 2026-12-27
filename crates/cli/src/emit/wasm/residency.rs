//! Which floating-point registers the blocks of a direct Play region may take as proven
//! singles (spec 05 §10.3). The register and proof facts themselves are shared by every
//! backend: see `emit::analysis::{registers, singles}`.
//!
//! Integer registers stay in locals within a block, in a loop the emitter writes as one Wasm
//! loop, and throughout a small looping region. Holding them across other blocks costs more
//! than the loads and stores it saves: the engine spills every live local around the calls on
//! the cold paths, and all of those blocks meet at the region's one dispatch loop.
use super::{play::Shard, *};
pub(super) use crate::emit::analysis::registers::{
    block_int_masks, float_read_mask, float_writes_fpr, int_masks, switch_cases,
};
pub(super) use crate::emit::analysis::singles::{
    later_singles, single_arithmetic_inputs, single_helper_mask,
};
use crate::emit::analysis::{
    registers::successors,
    singles::{Frsp, plan_singles},
};

/// The Wasm backend's `frsp` keeps a NaN input's whole payload in its runtime arm.
pub(super) const FRSP: Frsp = Frsp::KeepsPayload;

/// The proofs after `op`, from those before it, under this backend's `frsp`.
pub(super) fn update_proven_single(op: Float, singles: u32) -> u32 {
    crate::emit::analysis::singles::update_proven_single(op, singles, FRSP)
}

/// Whether `play_float` computes `op` inline, with the runtime helper as its cold arm.
pub(super) fn float_arithmetic_inline(op: Float) -> bool {
    !op.record
        && match op.op {
            FloatOp::Add | FloatOp::Sub | FloatOp::Mul | FloatOp::Div => true,
            FloatOp::Madd | FloatOp::Msub | FloatOp::Nmadd | FloatOp::Nmsub => {
                op.precision != Precision::Double
            }
            FloatOp::MulScalar(_) | FloatOp::MaddScalar(_) | FloatOp::Sum(_) => {
                op.precision == Precision::Pair
            }
            FloatOp::Round => op.precision == Precision::Single,
            FloatOp::Reciprocal => op.precision != Precision::Double,
            FloatOp::ReciprocalSqrt => op.precision == Precision::Double,
            _ => false,
        }
}

/// The FPRs each block of a full-tier region takes as proven singles.
pub(in crate::emit::wasm) struct SinglePlan {
    pub(in crate::emit::wasm) blocks: Vec<u32>,
}

impl SinglePlan {
    pub(in crate::emit::wasm) fn analyze(
        shard: &Shard<'_>,
        region: &CompiledRegion,
        links: &[Links],
    ) -> Self {
        let blocks = &region.blocks;
        let next: Vec<Vec<usize>> = (0..blocks.len()).map(|b| successors(blocks, b)).collect();
        let calls: Vec<bool> = blocks
            .iter()
            .zip(links)
            .map(|(block, link)| {
                // An inlined leaf never leaves the region's own code.
                matches!(
                    block.insns.last().map(|ins| &ins.op),
                    Some(&Op::Branch(branch)) if branch.link
                        && branch.target != Target::Relative(4)
                        && analysis::uses_block_body(block)
                        && shard.inlined_leaf(branch, *link).is_none()
                )
            })
            .collect();
        Self {
            blocks: plan_singles(blocks, &next, &calls, FRSP),
        }
    }

    /// Whether an entry from outside must check that registers hold singles.
    pub(in crate::emit::wasm) fn has_interior_checks(&self) -> bool {
        self.blocks[1..].iter().any(|&singles| singles != 0)
    }
}
