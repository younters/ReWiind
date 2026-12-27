//! Lean Play Codegen v2 — Stage A (spec 05 §10.3).
//!
//! Selected explicitly by `--play` on native builds. Exact mode and
//! `--fast-float` (§9 item 5) never call into this module and stay byte-identical.
//!
//! Key wins over the Exact/fast-float emitter:
//! - Native fused multiply-add intrinsics.
//! - Region-wide FPR SSA locals (`<2 x float>` for single/PS registers, `<2 x i64>` for
//!   double/raw registers) with bit-preserving single transfers.
//! - Deferred register writes at exits, with operand-only synchronization for floating-point helpers.
//! - Block-entry FP/PSE/FPSCR control guard (once per block, zero per-op reloads or counters).
//! - Compact float-only inline `psq_l`/`psq_st` with hoisted GQR checks and cold helpers.
//! - Fast-path memory using line checks for individual accesses, the 64 KiB page table for groups,
//!   and block base-pointer range hoisting for scalar, float, and paired-single runs.

use super::*;
use alchemii_runtime::guest_ram::{PATTERN, VIEW_GAP};
use alchemii_runtime::region_abi::{self, PlayLayout};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::emit::analysis::pointers::{Limits, Run, run};
use crate::emit::analysis::registers::{float_writes_fpr, successors};
use crate::emit::analysis::singles::{
    Frsp, single_arithmetic_inputs, single_helper_mask, transfer_singles, update_proven_single,
};

/// Full write-back sites emitted in Play v2 regions over 48 instructions since the last
/// `take_writeback_sites`: in place on hot paths, and through the shared cold write-back.
static WRITEBACK_SITES: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Memory-group spans whose watched-page flags are read with one two-byte load, since the
/// last call.
static PAGE_PAIR_SITES: AtomicU64 = AtomicU64::new(0);

pub(super) fn take_page_pair_sites() -> u64 {
    PAGE_PAIR_SITES.swap(0, Ordering::Relaxed)
}

/// Paired `psq_st` sites that round both lanes of a wide register in one vector helper, since
/// the last call.
static QUANTIZED_PAIR_SITES: AtomicU64 = AtomicU64::new(0);

pub(super) fn take_quantized_pair_sites() -> u64 {
    QUANTIZED_PAIR_SITES.swap(0, Ordering::Relaxed)
}

/// The write-back site counts `(in place, shared)` since the last call, for the build report.
pub(super) fn take_writeback_sites() -> (u64, u64) {
    let [hot, cold] = &WRITEBACK_SITES;
    (
        hot.swap(0, Ordering::Relaxed),
        cold.swap(0, Ordering::Relaxed),
    )
}

#[derive(Clone, Copy)]
pub(crate) struct PlayConfig {
    pub play_lay: PlayLayout,
}

pub(super) fn prelude() -> &'static str {
    r#"declare void @pprt_play_mark_dsp_mem1(ptr, i32, i32) #0
declare i64 @llvm.fshr.i64(i64, i64, i64)
declare <2 x i32> @llvm.bswap.v2i32(<2 x i32>)
declare float @llvm.fabs.f32(float)
declare <2 x float> @llvm.fabs.v2f32(<2 x float>)
declare double @llvm.fabs.f64(double)
declare <2 x double> @llvm.fabs.v2f64(<2 x double>)
declare float @llvm.fma.f32(float, float, float)
declare <2 x float> @llvm.fma.v2f32(<2 x float>, <2 x float>, <2 x float>)
declare double @llvm.fma.f64(double, double, double)
declare <2 x double> @llvm.fma.v2f64(<2 x double>, <2 x double>, <2 x double>)
declare float @llvm.arithmetic.fence.f32(float)
declare <2 x float> @llvm.arithmetic.fence.v2f32(<2 x float>)
declare double @llvm.arithmetic.fence.f64(double)
declare i1 @llvm.vector.reduce.or.v2i1(<2 x i1>)

define internal i64 @play_bswap_i64(i64 %x) #2 {
  %r = call i64 @llvm.bswap.i64(i64 %x)
  ret i64 %r
}

define internal <2 x i32> @play_bswap_v2i32(<2 x i32> %x) #2 {
  %r = call <2 x i32> @llvm.bswap.v2i32(<2 x i32> %x)
  ret <2 x i32> %r
}

declare <2 x i32> @llvm.umax.v2i32(<2 x i32>, <2 x i32>)

; Both lanes of `quantized_single` at once: round to single, keeping the sign and NaN payload.
define internal <2 x i32> @play_quantized_pair(<2 x i64> %bits) #2 {
  %magnitude = and <2 x i64> %bits, <i64 9223372036854775807, i64 9223372036854775807>
  %nan = icmp ugt <2 x i64> %magnitude, <i64 9218868437227405312, i64 9218868437227405312>
  %hi64 = lshr <2 x i64> %bits, <i64 32, i64 32>
  %hi = trunc <2 x i64> %hi64 to <2 x i32>
  %sign = and <2 x i32> %hi, <i32 -2147483648, i32 -2147483648>
  %lo64 = lshr <2 x i64> %bits, <i64 29, i64 29>
  %lo = trunc <2 x i64> %lo64 to <2 x i32>
  %frac = and <2 x i32> %lo, <i32 8388607, i32 8388607>
  %payload = call <2 x i32> @llvm.umax.v2i32(<2 x i32> %frac, <2 x i32> <i32 1, i32 1>)
  %special = or <2 x i32> %sign, <i32 2139095040, i32 2139095040>
  %alt = or <2 x i32> %special, %payload
  %dbl = bitcast <2 x i64> %bits to <2 x double>
  %flt = fptrunc <2 x double> %dbl to <2 x float>
  %norm = bitcast <2 x float> %flt to <2 x i32>
  %r = select <2 x i1> %nan, <2 x i32> %alt, <2 x i32> %norm
  ret <2 x i32> %r
}
"#
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum FprKind {
    #[default]
    Unused,
    /// Held in `<2 x float>` SSA alloca (`%pf{r}`) with a dirty guard `%dpf{r}`.
    SinglePair,
    /// Held in `<2 x i64>` SSA alloca (`%pf{r}`) preserving exact 64-bit IEEE bit patterns.
    DoublePair,
}

#[derive(Clone, Copy)]
pub(super) struct FprPlan {
    pub kind: [FprKind; 32],
    pub written: u32,
    pub live_in: u32,
    pub block_live_in: [u32; 64],
    pub must_single_in: [u32; 64],
    pub has_checked_single: bool,
    pub uses_fp: bool,
    pub uses_ps: bool,
    pub gqr_load: u8,
    pub gqr_store: u8,
    pub gqr_written: u8,
}

impl Default for FprPlan {
    fn default() -> Self {
        Self {
            kind: [FprKind::Unused; 32],
            written: 0,
            live_in: 0,
            block_live_in: [0; 64],
            must_single_in: [0; 64],
            has_checked_single: false,
            uses_fp: false,
            uses_ps: false,
            gqr_load: 0,
            gqr_store: 0,
            gqr_written: 0,
        }
    }
}

/// Play v2 rounds every `frsp` result to binary32 inline, NaNs included.
const FRSP: Frsp = Frsp::Rounds;

/// Whether `op`, which writes an FPR, leaves a proven single there (spec 05 §10.3).
/// A set bit covers both lanes.
fn float_produces_single(op: Float, singles: u32) -> bool {
    update_proven_single(op, singles, FRSP) & (1 << op.dst) != 0
}

fn transfer_block_singles(block: &RegionBlock, singles: u32) -> u32 {
    analysis::singles::transfer_block_singles(block, singles, FRSP)
}

impl FprPlan {
    pub(super) fn analyze(region: &CompiledRegion) -> Self {
        Self::analyze_inner(region, None)
    }

    pub(super) fn analyze_direct(
        region: &CompiledRegion,
        links: &[Links],
        summaries: &[super::super::summary::FuncSummary],
    ) -> Self {
        Self::analyze_inner(region, Some((links, summaries)))
    }

    fn analyze_inner(
        region: &CompiledRegion,
        direct: Option<(&[Links], &[super::super::summary::FuncSummary])>,
    ) -> Self {
        let mut plan = Self::default();
        let mut touch = |r: u8, write: bool, wide: bool| {
            let slot = &mut plan.kind[r as usize];
            if wide {
                *slot = FprKind::DoublePair;
            } else if *slot == FprKind::Unused {
                *slot = FprKind::SinglePair;
            }
            if write {
                plan.written |= 1 << r;
            }
        };
        let mut copy_edges: Vec<(u8, u8)> = Vec::new();

        for block in &region.blocks {
            if !analysis::uses_block_body(block) {
                continue;
            }
            for ins in &block.insns {
                match ins.op {
                    Op::Special {
                        special: Special::Spr(spr @ 912..=919),
                        write: true,
                        ..
                    } => {
                        plan.gqr_written |= 1 << (spr - 912);
                    }
                    Op::Memory(op) => match op.kind {
                        TransferKind::Float(4) => {
                            plan.uses_fp = true;
                            plan.uses_ps = true;
                            touch(op.register, !op.store, false);
                        }
                        TransferKind::Float(_) => {
                            plan.uses_fp = true;
                            touch(op.register, !op.store, true);
                        }
                        TransferKind::FloatInteger => {
                            plan.uses_fp = true;
                            touch(op.register, false, true);
                        }
                        TransferKind::Quantized { gqr, .. } => {
                            plan.uses_fp = true;
                            plan.uses_ps = true;
                            if op.store {
                                plan.gqr_store |= 1 << gqr;
                            } else {
                                plan.gqr_load |= 1 << gqr;
                            }
                            touch(op.register, !op.store, false);
                        }
                        _ => {}
                    },
                    Op::Float(op) => {
                        plan.uses_fp = true;
                        if op.precision != Precision::Double {
                            plan.uses_ps = true;
                        }
                        let wide = op.precision == Precision::Double;
                        match op.op {
                            FloatOp::Compare { .. } => {
                                // Comparisons read operands; single values fpext cleanly to double.
                                touch(op.a, false, false);
                                touch(op.b, false, false);
                            }
                            FloatOp::Convert(_) => {
                                touch(op.b, false, false);
                                touch(op.dst, true, true);
                            }
                            FloatOp::ReadStatus => {
                                touch(op.dst, true, true);
                            }
                            FloatOp::WriteStatus(_) => {
                                touch(op.b, false, true);
                            }
                            FloatOp::SetStatusBit(_)
                            | FloatOp::MoveStatusField
                            | FloatOp::StatusImmediate => {}
                            FloatOp::Move | FloatOp::Abs | FloatOp::Neg | FloatOp::Nabs => {
                                touch(op.b, false, false);
                                touch(op.dst, true, false);
                                copy_edges.push((op.b, op.dst));
                            }
                            FloatOp::Merge(_, _) => {
                                copy_edges.extend([(op.a, op.dst), (op.b, op.dst)]);
                                touch(op.a, false, false);
                                touch(op.b, false, false);
                                touch(op.dst, true, false);
                            }
                            FloatOp::Select => {
                                touch(op.a, false, false);
                                touch(op.b, false, false);
                                touch(op.c, false, false);
                                touch(op.dst, true, false);
                                copy_edges.extend([(op.b, op.dst), (op.c, op.dst)]);
                            }
                            FloatOp::Round => {
                                touch(op.b, false, false);
                                touch(op.dst, true, false);
                            }
                            FloatOp::Reciprocal | FloatOp::ReciprocalSqrt => {
                                touch(op.b, false, true);
                                touch(op.dst, true, true);
                            }
                            FloatOp::Add | FloatOp::Sub | FloatOp::Div => {
                                touch(op.a, false, wide);
                                touch(op.b, false, wide);
                                touch(op.dst, true, wide);
                            }
                            FloatOp::Mul | FloatOp::MulScalar(_) => {
                                touch(op.a, false, wide);
                                touch(op.c, false, wide);
                                touch(op.dst, true, wide);
                            }
                            FloatOp::Madd
                            | FloatOp::Msub
                            | FloatOp::Nmadd
                            | FloatOp::Nmsub
                            | FloatOp::MaddScalar(_)
                            | FloatOp::Sum(_) => {
                                if matches!(op.op, FloatOp::Sum(_)) {
                                    copy_edges.push((op.c, op.dst));
                                }
                                touch(op.a, false, wide);
                                touch(op.b, false, wide);
                                touch(op.c, false, wide);
                                touch(op.dst, true, wide);
                            }
                        }
                        if op.record {
                            // Record forms fall back to exact helpers via %m.
                            touch(op.dst, true, true);
                        }
                    }
                    _ => {}
                }
            }
        }

        let n = region.blocks.len();
        let mut block_use = [0u32; 64];
        let mut block_def = [0u32; 64];
        for (bi, block) in region.blocks.iter().enumerate() {
            if !analysis::uses_block_body(block) {
                continue;
            }
            let mut defined = 0u32;
            let mut live_in = 0u32;
            let read = |r: u8, defined: u32, live_in: &mut u32| {
                if defined & (1 << r) == 0 {
                    *live_in |= 1 << r;
                }
            };
            for ins in &block.insns {
                match ins.op {
                    Op::Memory(op) => match op.kind {
                        TransferKind::Float(4) | TransferKind::Quantized { .. } => {
                            if op.store {
                                read(op.register, defined, &mut live_in);
                            } else {
                                defined |= 1 << op.register;
                            }
                        }
                        TransferKind::Float(_) | TransferKind::FloatInteger => {
                            // `lfd` only writes ps0 and preserves ps1; `stfiwx` reads ps0.
                            read(op.register, defined, &mut live_in);
                        }
                        _ => {}
                    },
                    Op::Float(op) => {
                        let writes_both = op.precision != Precision::Double;
                        match op.op {
                            FloatOp::Compare { .. } => {
                                read(op.a, defined, &mut live_in);
                                read(op.b, defined, &mut live_in);
                            }
                            FloatOp::Convert(_) | FloatOp::Reciprocal | FloatOp::ReciprocalSqrt => {
                                read(op.b, defined, &mut live_in);
                                read(op.dst, defined, &mut live_in);
                            }
                            FloatOp::ReadStatus => read(op.dst, defined, &mut live_in),
                            FloatOp::WriteStatus(_) => read(op.b, defined, &mut live_in),
                            FloatOp::SetStatusBit(_)
                            | FloatOp::MoveStatusField
                            | FloatOp::StatusImmediate => {}
                            FloatOp::Move
                            | FloatOp::Abs
                            | FloatOp::Neg
                            | FloatOp::Nabs
                            | FloatOp::Round => {
                                read(op.b, defined, &mut live_in);
                                if writes_both {
                                    defined |= 1 << op.dst;
                                } else {
                                    read(op.dst, defined, &mut live_in);
                                }
                            }
                            FloatOp::Merge(_, _) | FloatOp::Add | FloatOp::Sub | FloatOp::Div => {
                                read(op.a, defined, &mut live_in);
                                read(op.b, defined, &mut live_in);
                                if writes_both {
                                    defined |= 1 << op.dst;
                                } else {
                                    read(op.dst, defined, &mut live_in);
                                }
                            }
                            FloatOp::Mul | FloatOp::MulScalar(_) => {
                                read(op.a, defined, &mut live_in);
                                read(op.c, defined, &mut live_in);
                                if writes_both {
                                    defined |= 1 << op.dst;
                                } else {
                                    read(op.dst, defined, &mut live_in);
                                }
                            }
                            FloatOp::Madd
                            | FloatOp::Msub
                            | FloatOp::Nmadd
                            | FloatOp::Nmsub
                            | FloatOp::MaddScalar(_)
                            | FloatOp::Sum(_)
                            | FloatOp::Select => {
                                read(op.a, defined, &mut live_in);
                                read(op.b, defined, &mut live_in);
                                read(op.c, defined, &mut live_in);
                                if writes_both {
                                    defined |= 1 << op.dst;
                                } else {
                                    read(op.dst, defined, &mut live_in);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            block_use[bi] = live_in;
            block_def[bi] = defined;
        }

        if let Some((links, summaries)) = direct {
            let block_mask = (1u32 << crate::lift::PLAY_REGION_BLOCK_BITS) - 1;
            let mut succs: Vec<Vec<usize>> = vec![Vec::new(); n];
            // None means no call. Even a call that preserves all FPRs (Some(0))
            // ends incoming single proofs on return under spec 05 §10.3.
            let mut call_fpr_write = [None; 64];
            for (bi, block) in region.blocks.iter().enumerate() {
                // An inline cache operation can fall through in the direct
                // function. Preserve liveness through its success edge.
                if !analysis::uses_block_body(block) && analysis::inline_cache(block).is_none() {
                    continue;
                }
                // Fallthrough, a static branch and forward switch cases.
                succs[bi] = successors(&region.blocks, bi);
                if let Some(Op::Branch(branch)) = block.insns.last().map(|i| &i.op)
                    && branch.link
                    && !matches!(branch.target, Target::Relative(4))
                {
                    let written = if matches!(branch.target, Target::Relative(_))
                        && let Some(id) = links[bi].branch
                        && id >= (1u32 << crate::lift::PLAY_REGION_BLOCK_BITS)
                        && (id & block_mask) == 0
                    {
                        let idx = ((id >> crate::lift::PLAY_REGION_BLOCK_BITS) - 1) as usize;
                        summaries
                            .get(idx)
                            .filter(|s| s.direct_callable)
                            .map_or(u32::MAX, |s| s.fpr_write)
                    } else {
                        u32::MAX
                    };
                    call_fpr_write[bi] = Some(written);
                }
            }

            // Backward liveness over internal CFG.
            let mut live_in = block_use;
            let mut changed = true;
            while changed {
                changed = false;
                for bi in (0..n).rev() {
                    let mut live_out = 0u32;
                    for &s in &succs[bi] {
                        let edge_live = if let Some(written) = call_fpr_write[bi]
                            && region.blocks[bi].fallthrough_target == Some(s as u8)
                        {
                            live_in[s] & !written
                        } else {
                            live_in[s]
                        };
                        live_out |= edge_live;
                    }
                    let next = block_use[bi] | (live_out & !block_def[bi]);
                    if next != live_in[bi] {
                        live_in[bi] = next;
                        changed = true;
                    }
                }
            }
            plan.block_live_in = live_in;
            plan.live_in = live_in[0];

            // SinglePair storage supplies an implicit proof in every block. Keep all
            // values read on return wide, regardless of the callee's write set, so
            // the continuation cannot silently recover an incoming proof.
            let mut live_on_return = 0u32;
            for (call, block) in call_fpr_write.iter().zip(&region.blocks) {
                if call.is_some()
                    && let Some(ft) = block.fallthrough_target
                {
                    live_on_return |= live_in[usize::from(ft)];
                }
            }
            for (r, kind) in plan.kind.iter_mut().enumerate() {
                if *kind == FprKind::SinglePair && live_on_return & (1 << r) != 0 {
                    *kind = FprKind::DoublePair;
                }
            }

            // Propagate DoublePair along copy/select edges so we never truncate a double.
            let mut changed = true;
            while changed {
                changed = false;
                for &(src, dst) in &copy_edges {
                    if plan.kind[src as usize] == FprKind::DoublePair
                        && plan.kind[dst as usize] != FprKind::DoublePair
                    {
                        plan.kind[dst as usize] = FprKind::DoublePair;
                        changed = true;
                    }
                }
            }

            // Forward must-single dataflow from b0 for DoublePair registers overwritten
            // by single/PS definitions (e.g. callee-saved registers reused in loops).
            let mut reachable = [false; 64];
            if n > 0 {
                let mut stack = vec![0usize];
                reachable[0] = true;
                while let Some(u) = stack.pop() {
                    for &v in &succs[u] {
                        if !reachable[v] {
                            reachable[v] = true;
                            stack.push(v);
                        }
                    }
                }
            }
            let single_mask = plan.single_pair_mask();
            let double_mask = plan.double_pair_mask();
            let mut must_in = [0u32; 64];
            let mut must_out = [0u32; 64];
            must_in[0] = single_mask;
            for bi in 1..n {
                if reachable[bi] {
                    must_in[bi] = u32::MAX;
                }
            }
            let mut changed = true;
            while changed {
                changed = false;
                for bi in 0..n {
                    if !reachable[bi] {
                        continue;
                    }
                    must_out[bi] = if call_fpr_write[bi].is_some() {
                        0
                    } else {
                        transfer_block_singles(&region.blocks[bi], must_in[bi])
                    };
                }
                for bi in 1..n {
                    if !reachable[bi] {
                        continue;
                    }
                    let mut acc = u32::MAX;
                    let mut any = false;
                    // Interior entries can reach a join without going through
                    // b0. Predecessors unreachable from b0 have zero must_out.
                    for p in 0..n {
                        if succs[p].contains(&bi) {
                            acc &= must_out[p];
                            any = true;
                        }
                    }
                    let next = if any { acc } else { 0 };
                    if next != must_in[bi] {
                        must_in[bi] = next;
                        changed = true;
                    }
                }
            }
            // An interior entry confirms these proofs at run time and runs every float in the
            // region on the exact path when one fails. Ask only for proofs that some later
            // instruction uses (spec 05 §10.3), as the shared plan does.
            let mut needed = [0u32; 64];
            loop {
                let before = needed;
                for bi in (0..n).rev() {
                    if !reachable[bi] {
                        continue;
                    }
                    let after = if call_fpr_write[bi].is_some() {
                        0
                    } else {
                        succs[bi].iter().fold(0, |mask, &to| mask | needed[to])
                    };
                    let proven = must_in[bi] | single_mask;
                    needed[bi] = proven
                        & analysis::singles::needed_block_singles(
                            &region.blocks[bi],
                            proven,
                            after,
                            FRSP,
                        );
                }
                if needed == before {
                    break;
                }
            }
            for bi in 0..n {
                plan.must_single_in[bi] = must_in[bi] & double_mask & live_in[bi] & needed[bi];
            }
            let entry_checked = (plan.live_in & single_mask) != 0
                || (1..n).any(|bi| {
                    ((live_in[bi] & single_mask & !plan.live_in) != 0)
                        || plan.must_single_in[bi] != 0
                });
            plan.has_checked_single = plan.uses_fp && entry_checked;
        } else {
            // Non-direct regions keep the conservative per-block rule.
            for &use_mask in &block_use[..n] {
                plan.live_in |= use_mask;
            }
            for (r, kind) in plan.kind.iter_mut().enumerate() {
                if plan.live_in & (1 << r) != 0 {
                    *kind = FprKind::DoublePair;
                }
            }
            let mut changed = true;
            while changed {
                changed = false;
                for &(src, dst) in &copy_edges {
                    if plan.kind[src as usize] == FprKind::DoublePair
                        && plan.kind[dst as usize] != FprKind::DoublePair
                    {
                        plan.kind[dst as usize] = FprKind::DoublePair;
                        changed = true;
                    }
                }
            }
        }

        plan
    }

    pub(super) fn single_pair_mask(&self) -> u32 {
        let mut mask = 0u32;
        for (r, &kind) in self.kind.iter().enumerate() {
            if kind == FprKind::SinglePair {
                mask |= 1 << r;
            }
        }
        mask
    }

    pub(super) fn double_pair_mask(&self) -> u32 {
        let mut mask = 0u32;
        for (r, &kind) in self.kind.iter().enumerate() {
            if kind == FprKind::DoublePair {
                mask |= 1 << r;
            }
        }
        mask
    }

    pub(super) fn is_used(&self, r: u8) -> bool {
        self.kind[r as usize] != FprKind::Unused
    }

    pub(super) fn is_written(&self, r: u8) -> bool {
        self.written & (1 << r) != 0
    }
}

/// A set bit proves both lanes hold widened binary32 values in this block.
/// Scalar single arithmetic and loads splat under the PSE guard. Partial writes
/// discard the whole register's proof.
#[derive(Default)]
struct BlockFp {
    checked: bool,
    singles: u32,
}

impl BlockFp {
    fn define(&mut self, reg: u8, single: bool) {
        self.singles &= !(1 << reg);
        if single {
            self.singles |= 1 << reg;
        }
    }
}

// A wide source can put a rounded binary64 intermediate exactly on a binary32
// midpoint. Use the checked path for these operations even when FPSCR is nearest.
fn wide_single_arithmetic(op: Float, plan: &FprPlan) -> bool {
    use FloatOp::*;
    let wide = |r: u8| plan.kind[r as usize] == FprKind::DoublePair;
    op.precision == Precision::Single
        && match op.op {
            Add | Sub | Div => wide(op.a) || wide(op.b),
            Mul => wide(op.a) || wide(op.c),
            Madd | Msub | Nmadd | Nmsub => wide(op.a) || wide(op.b) || wide(op.c),
            _ => false,
        }
}

/// Returns true if Play mode open-codes this float operation without calling runtime helpers.
fn is_inline_play_float(op: Float, plan: &FprPlan) -> bool {
    // Wide arithmetic uses the same rounding path as Exact. Moves and merges can
    // copy the architectural lane bits directly, and comparisons already use f64.
    if op.precision == Precision::Pair {
        use FloatOp::*;
        let wide = |r: u8| plan.kind[r as usize] == FprKind::DoublePair;
        let needs_exact = match op.op {
            // A wide C is only copied into the other lane; it is read as raw bits.
            Add | Sub | Div | Sum(_) => wide(op.a) || wide(op.b),
            Mul | MulScalar(_) => wide(op.a) || wide(op.c),
            Madd | Msub | Nmadd | Nmsub | MaddScalar(_) | Select => {
                wide(op.a) || wide(op.b) || wide(op.c)
            }
            _ => false,
        };
        if needs_exact {
            return false;
        }
    }
    if op.record || wide_single_arithmetic(op, plan) {
        return false;
    }
    matches!(
        op.op,
        FloatOp::Add
            | FloatOp::Sub
            | FloatOp::Mul
            | FloatOp::Div
            | FloatOp::Madd
            | FloatOp::Msub
            | FloatOp::Nmadd
            | FloatOp::Nmsub
            | FloatOp::Round
            | FloatOp::Sum(_)
            | FloatOp::MulScalar(_)
            | FloatOp::MaddScalar(_)
            | FloatOp::Move
            | FloatOp::Abs
            | FloatOp::Neg
            | FloatOp::Nabs
            | FloatOp::Merge(_, _)
            | FloatOp::Select
            | FloatOp::Compare { .. }
            | FloatOp::Convert(true)
    )
}

impl Func<'_> {
    /// The time base for `mftb` at `offset_cycles` into a block of a direct function that
    /// started with countdown `cd`: `Machine::play_time_base`, computed in place while the
    /// runtime's cache of the clock is current (`region_abi::play_inline_time_base`, which is
    /// the test), else through `pprt_play_time_base`.
    fn play_time_base(&mut self, cd: &str, offset_cycles: u32) -> String {
        let play_lay = self.play_cfg().play_lay;
        let slice_end = self.mload("i64", play_lay.slice_end);
        let cd64 = val!(self, "sext i32 {cd} to i64");
        let mut now = val!(self, "sub i64 {slice_end}, {cd64}");
        if offset_cycles != 0 {
            now = val!(self, "add i64 {now}, {offset_cycles}");
        }
        // `pending_clock_cycles + now.saturating_sub(time)`, refused where it would saturate.
        let time = self.mload("i64", self.lay.time);
        let pending = self.mload("i64", self.lay.pending_clock_cycles);
        let behind = val!(self, "icmp ult i64 {now}, {time}");
        let ahead = val!(self, "sub i64 {now}, {time}");
        let ahead = val!(self, "select i1 {behind}, i64 0, i64 {ahead}");
        let cycles = val!(self, "add i64 {pending}, {ahead}");
        let no_wrap = val!(self, "icmp uge i64 {cycles}, {pending}");
        let small = val!(self, "icmp ule i64 {cycles}, {}", 0x0fff_ffffu32);
        // Zero, or one more than `fraction / bus` with 12 core cycles per tick.
        let quot = self.mload("i64", play_lay.tb_quot);
        let quot = val!(self, "add i64 {quot}, -1");
        let cached = val!(self, "icmp ult i64 {quot}, 12");
        let ok = val!(self, "and i1 {no_wrap}, {small}");
        let ok = val!(self, "and i1 {ok}, {cached}");
        let (inline, call, done) = (
            self.label("ptb_inline"),
            self.label("ptb_call"),
            self.label("ptb_done"),
        );
        self.br_if(&ok, &inline, &call, LIKELY);
        self.at(&inline);
        let sum = val!(self, "add i64 {quot}, {cycles}");
        let ticks = val!(self, "udiv i64 {sum}, 12");
        let tb = self.mload("i64", play_lay.tb_ticks);
        let fast = val!(self, "add i64 {tb}, {ticks}");
        self.br(&done);
        self.at(&call);
        let slow = val!(
            self,
            "call i64 @pprt_play_time_base(ptr %m, i32 {cd}, i32 {offset_cycles})"
        );
        self.br(&done);
        self.at(&done);
        val!(self, "phi i64 [ {fast}, %{inline} ], [ {slow}, %{call} ]")
    }

    pub(super) fn play_cfg(&self) -> PlayConfig {
        self.play.expect("play helper called outside play mode")
    }

    /// Allocate Play-specific SSA locals (FPRs, dirty flags, hoisted guards) at region entry.
    pub(super) fn play_allocas(&mut self) {
        let plan = self.fpr_plan;
        for r in 0..32u8 {
            match plan.kind[r as usize] {
                FprKind::Unused => {}
                FprKind::SinglePair => {
                    ins!(self, "%pf{r} = alloca <2 x float>");
                    if plan.is_written(r) {
                        ins!(self, "%dpf{r} = alloca i1");
                    }
                }
                FprKind::DoublePair => {
                    ins!(self, "%pf{r} = alloca <2 x i64>");
                }
            }
        }
        if plan.uses_fp {
            ins!(self, "%play_fp_ok = alloca i1");
            if plan.has_checked_single {
                ins!(self, "%play_fpr_ok = alloca i1");
            }
        }
        if self.locals.has_memory {
            ins!(self, "%play_dsp_dirty = alloca i1");
        }
        for g in 0..8u8 {
            if plan.gqr_load & (1 << g) != 0 {
                ins!(self, "%play_gqr_ld{g} = alloca i1");
            }
            if plan.gqr_store & (1 << g) != 0 {
                ins!(self, "%play_gqr_st{g} = alloca i1");
            }
        }
    }

    /// Initialize `%watched_pages`, `%copy_lines`, and `%watched1`/`%watched2` pointers once at region entry.
    pub(super) fn play_load_pointers(&mut self) {
        let cfg = self.play_cfg();
        let wp = self.mload("i64", cfg.play_lay.watched_pages);
        ins!(self, "%watched_pages = inttoptr i64 {wp} to ptr");
        let cl = self.mload("i64", self.lay.copy_lines);
        ins!(self, "%copy_lines = inttoptr i64 {cl} to ptr");
        let w1 = self.mload("i64", self.lay.watched1);
        ins!(self, "%watched1 = inttoptr i64 {w1} to ptr");
        if self.wii {
            let w2 = self.mload("i64", self.lay.watched2);
            ins!(self, "%watched2 = inttoptr i64 {w2} to ptr");
        }
    }

    /// Load/refresh Play hoisted control flags (`fp_ok`, `dsp_dirty`, `gqr_*`) and FPR locals.
    pub(super) fn play_reload_state(&mut self) {
        if self.fpr_plan.has_checked_single {
            self.set("i1", "play_fpr_ok", "true");
        }
        if self.locals.has_memory {
            let dirty = self.mload("i64", self.lay.dsp_dirty);
            let tracked = val!(self, "icmp ne i64 {dirty}, 0");
            self.set("i1", "play_dsp_dirty", &tracked);
        }
        let gqr_load = self.fpr_plan.gqr_load;
        let gqr_store = self.fpr_plan.gqr_store;
        for g in 0..8u8 {
            if (gqr_load | gqr_store) & (1 << g) != 0 {
                self.play_refresh_gqr(g);
            }
        }
        for r in 0..32u8 {
            if self.fpr_plan.is_used(r) {
                if self.fpr_plan.kind[r as usize] == FprKind::SinglePair
                    && self.fpr_plan.live_in & (1 << r) == 0
                {
                    if self.fpr_plan.is_written(r) {
                        self.set("i1", &format!("dpf{r}"), "false");
                    }
                } else {
                    self.play_reload_fpr(r);
                }
            }
        }
        self.play_refresh_fp_ok();
    }

    pub(super) fn play_refresh_fp_ok(&mut self) {
        if !self.fpr_plan.uses_fp {
            return;
        }
        let fpscr = self.mload("i32", self.lay.fpscr);
        let controls = val!(self, "and i32 {fpscr}, 251");
        let nearest = val!(self, "icmp eq i32 {controls}, 0");
        let msr = self.mload("i32", self.lay.msr);
        let fp = val!(self, "and i32 {msr}, {}", c32(MSR_FP));
        let fp_on = self.nonzero(&fp);
        let mut ok = val!(self, "and i1 {nearest}, {fp_on}");
        if self.fpr_plan.uses_ps {
            let hid2 = self.mload("i32", self.lay.spr + 4 * 920);
            let pse = val!(self, "and i32 {hid2}, {}", c32(HID2_PSE));
            let pse_on = self.nonzero(&pse);
            ok = val!(self, "and i1 {ok}, {pse_on}");
        }
        if self.fpr_plan.has_checked_single {
            let fpr_ok = self.get("i1", "play_fpr_ok");
            ok = val!(self, "and i1 {ok}, {fpr_ok}");
        }
        self.set("i1", "play_fp_ok", &ok);
    }

    pub(super) fn play_refresh_gqr(&mut self, g: u8) {
        let ld = self.fpr_plan.gqr_load & (1 << g) != 0;
        let st = self.fpr_plan.gqr_store & (1 << g) != 0;
        if !ld && !st {
            return;
        }
        let control = self.mload("i32", self.lay.spr + 4 * (912 + u32::from(g)));
        if ld {
            let kind = val!(self, "and i32 {control}, {}", c32(7 << 16));
            let is_float = val!(self, "icmp eq i32 {kind}, 0");
            self.set("i1", &format!("play_gqr_ld{g}"), &is_float);
        }
        if st {
            let kind = val!(self, "and i32 {control}, 7");
            let is_float = val!(self, "icmp eq i32 {kind}, 0");
            self.set("i1", &format!("play_gqr_st{g}"), &is_float);
        }
    }

    pub(super) fn play_reload_fpr(&mut self, r: u8) {
        self.play_reload_fpr_from(r, None);
    }

    fn play_reload_fpr_from(&mut self, r: u8, helper: Option<Float>) {
        let kind = self.fpr_plan.kind[r as usize];
        if kind == FprKind::Unused {
            return;
        }
        let at = self.mptr(self.lay.fpr + 16 * u32::from(r));
        let mut wide = val!(self, "load <2 x i64>, ptr {at}, align 8, {TBAA_MACHINE}");
        if let Some([lo, hi]) = helper.and_then(single_helper_mask) {
            // An exact helper can retain a wide operand's NaN payload. A SinglePair
            // reload is clean, so the machine must hold the same bits as the local.
            wide = val!(self, "and <2 x i64> {wide}, <i64 {lo}, i64 {hi}>");
            ins!(
                self,
                "store <2 x i64> {wide}, ptr {at}, align 8, {TBAA_MACHINE}"
            );
        }
        match kind {
            FprKind::Unused => unreachable!(),
            FprKind::SinglePair => {
                if helper.is_none() && self.fpr_plan.has_checked_single {
                    let dbl = val!(self, "bitcast <2 x i64> {wide} to <2 x double>");
                    let flt = val!(self, "fptrunc <2 x double> {dbl} to <2 x float>");
                    let back = val!(self, "fpext <2 x float> {flt} to <2 x double>");
                    let back_bits = val!(self, "bitcast <2 x double> {back} to <2 x i64>");
                    let eq = val!(self, "icmp eq <2 x i64> {back_bits}, {wide}");
                    let both = val!(self, "call i1 @llvm.vector.reduce.and.v2i1(<2 x i1> {eq})");
                    let prev = self.get("i1", "play_fpr_ok");
                    let ok = val!(self, "and i1 {prev}, {both}");
                    self.set("i1", "play_fpr_ok", &ok);
                    self.set("<2 x float>", &format!("pf{r}"), &flt);
                } else {
                    // Reloading an exact-helper result must preserve a signalling NaN as well.
                    let mut pair = "poison".to_owned();
                    for lane in 0..2 {
                        let bits = val!(self, "extractelement <2 x i64> {wide}, i32 {lane}");
                        let conv = self.conv("narrow_single");
                        let bits = val!(self, "call i32 @{conv}(i64 {bits})");
                        pair = val!(
                            self,
                            "insertelement <2 x i32> {pair}, i32 {bits}, i32 {lane}"
                        );
                    }
                    let narrow = val!(self, "bitcast <2 x i32> {pair} to <2 x float>");
                    self.set("<2 x float>", &format!("pf{r}"), &narrow);
                }
                if self.fpr_plan.is_written(r) {
                    self.set("i1", &format!("dpf{r}"), "false");
                }
            }
            FprKind::DoublePair => {
                self.set("<2 x i64>", &format!("pf{r}"), &wide);
            }
        }
    }

    pub(super) fn play_reload_single_unchecked(&mut self, r: u8) {
        let at = self.mptr(self.lay.fpr + 16 * u32::from(r));
        let wide = val!(self, "load <2 x i64>, ptr {at}, align 8, {TBAA_MACHINE}");
        let dbl = val!(self, "bitcast <2 x i64> {wide} to <2 x double>");
        let flt = val!(self, "fptrunc <2 x double> {dbl} to <2 x float>");
        self.set("<2 x float>", &format!("pf{r}"), &flt);
    }

    pub(super) fn play_flush_fpr(&mut self, r: u8) {
        if !self.fpr_plan.is_written(r) || self.compact {
            return;
        }
        let kind = self.fpr_plan.kind[r as usize];
        match kind {
            FprKind::Unused => {}
            FprKind::SinglePair => {
                let dirty = self.get("i1", &format!("dpf{r}"));
                let (store, skip) = (self.label("pf_st"), self.label("pf_sk"));
                self.br_if(&dirty, &store, &skip, "");
                self.at(&store);
                let pair = self.get("<2 x float>", &format!("pf{r}"));
                let wide = self.play_widen_pair(&pair);
                let at = self.mptr(self.lay.fpr + 16 * u32::from(r));
                ins!(
                    self,
                    "store <2 x i64> {wide}, ptr {at}, align 8, {TBAA_MACHINE}"
                );
                self.br(&skip);
                self.at(&skip);
            }
            FprKind::DoublePair => {
                let raw = self.get("<2 x i64>", &format!("pf{r}"));
                let at = self.mptr(self.lay.fpr + 16 * u32::from(r));
                ins!(
                    self,
                    "store <2 x i64> {raw}, ptr {at}, align 8, {TBAA_MACHINE}"
                );
            }
        }
    }

    /// Values needed by an outlined full writeback. Passing the values keeps the
    /// region's register allocas promotable across the call.
    pub(super) fn play_flush_slots(&self) -> Vec<(&'static str, String)> {
        let mut slots = Vec::new();
        for (reg, _, _, written) in self.registers() {
            if written {
                slots.push(("i32", self.slot(reg).1));
            }
        }
        for r in 0..32 {
            if !self.fpr_plan.is_written(r) {
                continue;
            }
            match self.fpr_plan.kind[r as usize] {
                FprKind::SinglePair => {
                    slots.push(("<2 x float>", format!("pf{r}")));
                    slots.push(("i1", format!("dpf{r}")));
                }
                FprKind::DoublePair => slots.push(("<2 x i64>", format!("pf{r}"))),
                FprKind::Unused => {}
            }
        }
        slots
    }

    pub(super) fn outline_play_flush(&self) -> bool {
        // Short leaf functions can return with a few stores and no host call frame.
        // A compact function has nothing to write back (see `play_put_fpr`).
        self.direct_play && !self.compact && self.summaries[self.id - 1].insn_count > 48
    }

    /// Set FPR local `r`. A compact function also writes the value through to the machine
    /// at once, so its exits and aborts carry no floating-point write-back.
    fn play_put_fpr(&mut self, r: u8, ty: &str, val: &str) {
        self.set(ty, &format!("pf{r}"), val);
        if !self.compact {
            return;
        }
        let at = self.mptr(self.lay.fpr + 16 * u32::from(r));
        if ty == "<2 x float>" {
            let raw = val!(self, "bitcast <2 x float> {val} to <2 x i32>");
            ins!(
                self,
                "call void @play_compact_put_single(ptr {at}, <2 x i32> {raw})"
            );
        } else {
            ins!(
                self,
                "store <2 x i64> {val}, ptr {at}, align 8, {TBAA_MACHINE}"
            );
        }
    }

    /// A full write-back on a path that runs on every direct return, every call that needs
    /// all pending registers, or every direct tail transfer. Regions over 48 instructions send
    /// their other exits and aborts through the shared cold write-back. Here that call cost more
    /// than the stores themselves: most of its arguments went through the stack, and its
    /// `cold` mark made LLVM treat these hot blocks as cold. So the stores stay in place.
    pub(super) fn play_flush_all_hot(&mut self) {
        if self.outline_play_flush() {
            WRITEBACK_SITES[0].fetch_add(1, Ordering::Relaxed);
        }
        self.play_inline_flush_all();
    }

    pub(super) fn play_flush_all(&mut self) {
        if self.outline_play_flush() {
            WRITEBACK_SITES[1].fetch_add(1, Ordering::Relaxed);
            let mut args = String::from("ptr %m");
            let mut clean = Vec::new();
            if self.precise.on {
                // Only the dirty locals: the others stay as the machine holds them.
                let dirty = self.precise_mask(u64::MAX) & self.precise.written;
                write!(args, ", i64 {dirty}").expect("writing to a String cannot fail");
                clean = self
                    .registers()
                    .filter(|&(_, bit, _, written)| written && dirty & bit == 0)
                    .map(|(reg, ..)| self.slot(reg).1)
                    .collect();
            }
            for (ty, name) in self.play_flush_slots() {
                let value = if clean.contains(&name) {
                    "poison".to_owned()
                } else {
                    self.get(ty, &name)
                };
                write!(args, ", {ty} {value}").expect("writing to a String cannot fail");
            }
            let id = self.id;
            ins!(self, "call fastcc void @play_flush_{id}({args})");
        } else {
            self.play_inline_flush_all();
        }
    }

    /// The write-back of the shared abort path in a precise function: the register locals
    /// that `abort_dirty` names (set by each abort), then the floating-point registers.
    pub(super) fn play_flush_abort(&mut self) {
        let mask = self.get("i64", "abort_dirty");
        if self.outline_play_flush() {
            WRITEBACK_SITES[1].fetch_add(1, Ordering::Relaxed);
            let mut args = format!("ptr %m, i64 {mask}");
            for (ty, name) in self.play_flush_slots() {
                let value = self.get(ty, &name);
                write!(args, ", {ty} {value}").expect("writing to a String cannot fail");
            }
            let id = self.id;
            ins!(self, "call fastcc void @play_flush_{id}({args})");
        } else {
            self.precise_flush_selected(&mask);
            for r in 0..32u8 {
                if self.fpr_plan.is_written(r) {
                    self.play_flush_fpr(r);
                }
            }
        }
    }

    pub(super) fn play_inline_flush_all(&mut self) {
        self.flush(u64::MAX);
        for r in 0..32u8 {
            if self.fpr_plan.is_written(r) {
                self.play_flush_fpr(r);
            }
        }
    }

    fn play_read_v2f32(&mut self, r: u8) -> String {
        match self.fpr_plan.kind[r as usize] {
            FprKind::SinglePair => self.get("<2 x float>", &format!("pf{r}")),
            FprKind::DoublePair => {
                let raw = self.get("<2 x i64>", &format!("pf{r}"));
                let dbl = val!(self, "bitcast <2 x i64> {raw} to <2 x double>");
                val!(self, "fptrunc <2 x double> {dbl} to <2 x float>")
            }
            FprKind::Unused => unreachable!("FPR {r} not tracked in FprPlan"),
        }
    }

    fn play_read_f32(&mut self, r: u8, lane: u32) -> String {
        match self.fpr_plan.kind[r as usize] {
            FprKind::SinglePair => {
                let pair = self.get("<2 x float>", &format!("pf{r}"));
                val!(self, "extractelement <2 x float> {pair}, i32 {lane}")
            }
            FprKind::DoublePair => {
                let d = self.play_read_f64(r, lane);
                val!(self, "fptrunc double {d} to float")
            }
            FprKind::Unused => unreachable!("FPR {r} not tracked in FprPlan"),
        }
    }

    pub(super) fn play_read_f64(&mut self, r: u8, lane: u32) -> String {
        match self.fpr_plan.kind[r as usize] {
            FprKind::SinglePair => {
                let f = self.play_read_f32(r, lane);
                val!(self, "fpext float {f} to double")
            }
            FprKind::DoublePair => {
                let raw = self.get("<2 x i64>", &format!("pf{r}"));
                let bits = val!(self, "extractelement <2 x i64> {raw}, i32 {lane}");
                val!(self, "bitcast i64 {bits} to double")
            }
            FprKind::Unused => unreachable!("FPR {r} not tracked in FprPlan"),
        }
    }

    fn play_read_i64(&mut self, r: u8, lane: u32) -> String {
        match self.fpr_plan.kind[r as usize] {
            FprKind::SinglePair => {
                let f = self.play_read_f32(r, lane);
                let d = val!(self, "fpext float {f} to double");
                val!(self, "bitcast double {d} to i64")
            }
            FprKind::DoublePair => {
                let raw = self.get("<2 x i64>", &format!("pf{r}"));
                val!(self, "extractelement <2 x i64> {raw}, i32 {lane}")
            }
            FprKind::Unused => unreachable!("FPR {r} not tracked in FprPlan"),
        }
    }

    pub(super) fn play_widen_pair(&mut self, pair: &str) -> String {
        let wide = val!(self, "fpext <2 x float> {pair} to <2 x double>");
        val!(self, "bitcast <2 x double> {wide} to <2 x i64>")
    }

    pub(super) fn play_write_v2f32(&mut self, r: u8, val: &str) {
        match self.fpr_plan.kind[r as usize] {
            FprKind::SinglePair => {
                self.play_put_fpr(r, "<2 x float>", val);
                self.set("i1", &format!("dpf{r}"), "true");
            }
            FprKind::DoublePair => {
                let raw = self.play_widen_pair(val);
                self.play_put_fpr(r, "<2 x i64>", &raw);
            }
            FprKind::Unused => unreachable!("FPR {r} not tracked in FprPlan"),
        }
    }

    /// Write an IEEE arithmetic single-pair result (which cannot be a signalling NaN)
    /// using direct `fpext` widening when `r` is stored as `DoublePair`.
    pub(super) fn play_write_v2f32_arith(&mut self, r: u8, val: &str) {
        match self.fpr_plan.kind[r as usize] {
            FprKind::SinglePair => {
                self.play_put_fpr(r, "<2 x float>", val);
                self.set("i1", &format!("dpf{r}"), "true");
            }
            FprKind::DoublePair => {
                let dbl = val!(self, "fpext <2 x float> {val} to <2 x double>");
                let raw = val!(self, "bitcast <2 x double> {dbl} to <2 x i64>");
                self.play_put_fpr(r, "<2 x i64>", &raw);
            }
            FprKind::Unused => unreachable!("FPR {r} not tracked in FprPlan"),
        }
    }

    pub(super) fn play_write_f32_splat(&mut self, r: u8, val: &str) {
        // Under Play's FP guard, HID2[PSE] is guaranteed 1, so single ops splat to both lanes.
        let v0 = val!(self, "insertelement <2 x float> poison, float {val}, i32 0");
        let pair = val!(
            self,
            "shufflevector <2 x float> {v0}, <2 x float> poison, <2 x i32> zeroinitializer"
        );
        self.play_write_v2f32(r, &pair);
    }

    /// Splat an IEEE arithmetic single result to both lanes without `@widen_pair` overhead.
    pub(super) fn play_write_f32_splat_arith(&mut self, r: u8, val: &str) {
        match self.fpr_plan.kind[r as usize] {
            FprKind::SinglePair => {
                let v0 = val!(self, "insertelement <2 x float> poison, float {val}, i32 0");
                let pair = val!(
                    self,
                    "shufflevector <2 x float> {v0}, <2 x float> poison, <2 x i32> zeroinitializer"
                );
                self.play_put_fpr(r, "<2 x float>", &pair);
                self.set("i1", &format!("dpf{r}"), "true");
            }
            FprKind::DoublePair => {
                let d = val!(self, "fpext float {val} to double");
                let bits = val!(self, "bitcast double {d} to i64");
                let v0 = val!(self, "insertelement <2 x i64> poison, i64 {bits}, i32 0");
                let pair = val!(
                    self,
                    "shufflevector <2 x i64> {v0}, <2 x i64> poison, <2 x i32> zeroinitializer"
                );
                self.play_put_fpr(r, "<2 x i64>", &pair);
            }
            FprKind::Unused => unreachable!("FPR {r} not tracked in FprPlan"),
        }
    }

    fn play_write_f32_lane(&mut self, r: u8, lane: u32, val: &str) {
        match self.fpr_plan.kind[r as usize] {
            FprKind::SinglePair => {
                let old = self.get("<2 x float>", &format!("pf{r}"));
                let next = val!(
                    self,
                    "insertelement <2 x float> {old}, float {val}, i32 {lane}"
                );
                self.play_put_fpr(r, "<2 x float>", &next);
                self.set("i1", &format!("dpf{r}"), "true");
            }
            FprKind::DoublePair => {
                let d = val!(self, "fpext float {val} to double");
                self.play_write_f64_lane(r, lane, &d);
            }
            FprKind::Unused => unreachable!("FPR {r} not tracked in FprPlan"),
        }
    }

    fn play_write_f64_lane(&mut self, r: u8, lane: u32, val: &str) {
        let bits = val!(self, "bitcast double {val} to i64");
        self.play_write_i64_lane(r, lane, &bits);
    }

    fn play_write_i64_lane(&mut self, r: u8, lane: u32, bits: &str) {
        match self.fpr_plan.kind[r as usize] {
            FprKind::DoublePair => {
                let old = self.get("<2 x i64>", &format!("pf{r}"));
                let next = val!(
                    self,
                    "insertelement <2 x i64> {old}, i64 {bits}, i32 {lane}"
                );
                self.play_put_fpr(r, "<2 x i64>", &next);
            }
            FprKind::SinglePair => {
                let conv = self.conv("narrow_single");
                let bits = val!(self, "call i32 @{conv}(i64 {bits})");
                let f = val!(self, "bitcast i32 {bits} to float");
                self.play_write_f32_lane(r, lane, &f);
            }
            FprKind::Unused => unreachable!("FPR {r} not tracked in FprPlan"),
        }
    }

    /// Check `%play_fp_ok` once per block before the first FP/PS instruction.
    fn play_ensure_fp_ok(&mut self, cx: &Cx, offset: usize, checked: &mut bool) {
        if *checked {
            return;
        }
        *checked = true;
        let ok = self.get("i1", "play_fp_ok");
        let bad = val!(self, "xor i1 {ok}, true");
        self.abort_if(&bad, cx, offset);
    }

    /// Play byte-swap.
    pub(super) fn play_swap(&mut self, width: u8, value: &str) -> String {
        match width {
            1 => value.to_owned(),
            2 => val!(self, "call i16 @llvm.bswap.i16(i16 {value})"),
            4 => val!(self, "call i32 @llvm.bswap.i32(i32 {value})"),
            8 => val!(self, "call i64 @play_bswap_i64(i64 {value})"),
            _ => unreachable!("unexpected scalar width {width}"),
        }
    }

    fn play_page_flag(
        &mut self,
        offset: &str,
        mem2: bool,
        bit_mask: u8,
        play_lay: PlayLayout,
    ) -> String {
        let mut page = val!(self, "lshr i32 {offset}, {}", play_lay.watch_page_shift);
        if mem2 {
            page = val!(self, "add i32 {page}, {}", play_lay.mem1_watch_pages);
        }
        let page = val!(self, "zext i32 {page} to i64");
        let ptr = val!(
            self,
            "getelementptr inbounds i8, ptr %watched_pages, i64 {page}"
        );
        let flags = val!(self, "load i8, ptr {ptr}, {TBAA_MACHINE}");
        if bit_mask == 0xff {
            val!(self, "icmp ne i8 {flags}, 0")
        } else {
            let masked = val!(self, "and i8 {flags}, {bit_mask}");
            val!(self, "icmp ne i8 {masked}, 0")
        }
    }

    /// Whether the page of linear RAM offset `lo` (MEM1, then MEM2 from 0x0180_0000; see
    /// `RootSpan::linear`) or the page after it has a flag in
    /// `bit_mask`, read as one unaligned two-byte load. A span of at most one page that
    /// starts at `lo` lies in those two pages; the byte after the last MEM1 page is the
    /// first MEM2 page's, so the load stays inside the table and at worst sends the span to
    /// the exact test that follows a set flag.
    fn play_page_pair_flag(&mut self, lo: &str, bit_mask: u8, play_lay: PlayLayout) -> String {
        PAGE_PAIR_SITES.fetch_add(1, Ordering::Relaxed);
        let page = val!(self, "lshr i32 {lo}, {}", play_lay.watch_page_shift);
        let page = val!(self, "zext i32 {page} to i64");
        let ptr = val!(
            self,
            "getelementptr inbounds i8, ptr %watched_pages, i64 {page}"
        );
        let flags = val!(self, "load i16, ptr {ptr}, align 1, {TBAA_MACHINE}");
        if bit_mask == 0xff {
            val!(self, "icmp ne i16 {flags}, 0")
        } else {
            let both = u16::from(bit_mask) * 0x0101;
            let masked = val!(self, "and i16 {flags}, {both}");
            val!(self, "icmp ne i16 {masked}, 0")
        }
    }

    /// Whether any 32-byte block of `len` bytes at bank offset `lo` is watched in the bank's
    /// bitmap `watched`: the blocks single stores test. The blocks lie in one or two words of
    /// the bitmap.
    fn play_watched_blocks(&mut self, watched: &str, lo: &str, len: i32) -> String {
        debug_assert!((1..=WATCHED_SPAN_LIMIT).contains(&len));
        let hi = add_imm(self, lo, len - 1);
        let first = val!(self, "lshr i32 {lo}, 5");
        let last = val!(self, "lshr i32 {hi}, 5");
        let mut words = Vec::new();
        for block in [&first, &last] {
            let word = val!(self, "lshr i32 {block}, 6");
            let word = val!(self, "zext i32 {word} to i64");
            let word = val!(
                self,
                "getelementptr inbounds i64, ptr {watched}, i64 {word}"
            );
            words.push(val!(self, "load i64, ptr {word}, {TBAA_MACHINE}"));
        }
        let shift = val!(self, "and i32 {first}, 63");
        let shift = val!(self, "zext i32 {shift} to i64");
        // Bit i is block `first + i`. Within one word the rotation's wrapped bits lie
        // above the span's count and are masked off.
        let bits = val!(
            self,
            "call i64 @llvm.fshr.i64(i64 {}, i64 {}, i64 {shift})",
            words[1],
            words[0]
        );
        let span = val!(self, "sub i32 {last}, {first}");
        let unused = val!(self, "sub i32 63, {span}");
        let unused = val!(self, "zext i32 {unused} to i64");
        let mask = val!(self, "lshr i64 -1, {unused}");
        let hit = val!(self, "and i64 {bits}, {mask}");
        val!(self, "icmp ne i64 {hit}, 0")
    }

    /// Scalar/float load in Play mode (writes directly into SSA GPR or FPR local).
    fn play_load(&mut self, cx: &Cx, op: Transfer, offset: usize, width: u8) {
        if self.compact {
            self.compact_load(cx, op, offset, width);
            return;
        }
        let address = self.address(op.address);
        self.note_poll_address(offset, &address);
        self.float_alignment(cx, op, offset, &address);
        let (slow, join) = (self.label("pslow"), self.label("pjoin"));
        let mut direct = self.idle_ram_checks.then(Vec::new);
        let bits = u32::from(width) * 8;
        let mut incoming = Vec::new();
        let view = self.reads_view();
        for (hit, from) in self.load_paths(&address, width, &format!("i{bits}"), &slow) {
            self.at(&hit);
            let raw = self.path_value(from, &format!("i{bits}"));
            let raw = self.play_swap(width, &raw);
            let data = if width == 8 {
                raw
            } else {
                val!(self, "zext i{bits} {raw} to i64")
            };
            incoming.push(format!("[ {data}, %{hit} ]"));
            if let Some(direct) = &mut direct {
                direct.push(format!("[ true, %{hit} ]"));
            }
            self.br(&join);
        }
        self.at(&slow);
        let time = self.access_time(cx, offset);
        let status = val!(
            self,
            "call i32 @pprt_load_slow(ptr %m, i32 {address}, i32 {}, i64 {time}, ptr %scratch)",
            u32::from(width) | if view { region_abi::VIEW_LOAD } else { 0 }
        );
        let data = self.get("i64", "scratch");
        let (leave, missed, done) = (
            self.label("pdevice"),
            self.label("pmiss"),
            self.label("pgot"),
        );
        ins!(
            self,
            "switch i32 {status}, label %{missed} [ i32 0, label %{done} i32 1, label %{leave} ]"
        );
        self.open = false;
        self.at(&missed);
        self.abort(cx, offset, false);
        self.at(&leave);
        self.play_loaded(op, &data);
        self.update(op, &address);
        self.abort(cx, offset + 1, true);
        self.at(&done);
        incoming.push(format!("[ {data}, %{done} ]"));
        self.br(&join);
        self.at(&join);
        let data = val!(self, "phi i64 {}", incoming.join(", "));
        if let Some(mut direct) = direct {
            direct.push(format!("[ false, %{done} ]"));
            let hit = val!(self, "phi i1 {}", direct.join(", "));
            self.note_direct_read(hit);
        }
        self.play_loaded(op, &data);
        self.update(op, &address);
    }

    fn play_load_single_bits(&mut self, register: u8, bits: &str) {
        let f = val!(self, "bitcast i32 {bits} to float");
        self.play_write_f32_splat(register, &f);
    }

    fn play_store_single_bits(&mut self, register: u8, lane: u32, quantized: bool) -> String {
        if self.fpr_plan.kind[register as usize] == FprKind::SinglePair {
            let f = self.play_read_f32(register, lane);
            return val!(self, "bitcast float {f} to i32");
        }
        let wide = self.play_read_i64(register, lane);
        let helper = if quantized {
            "quantized_single"
        } else {
            "narrow_single"
        };
        {
            let conv = self.conv(helper);
            val!(self, "call i32 @{conv}(i64 {wide})")
        }
    }

    fn play_load_quantized_bits(&mut self, register: u8, swapped: &str, single: bool) {
        let pair = if single {
            let f = val!(self, "bitcast i32 {swapped} to float");
            val!(
                self,
                "insertelement <2 x float> <float 0.0, float 1.0>, float {f}, i32 0"
            )
        } else {
            val!(self, "bitcast <2 x i32> {swapped} to <2 x float>")
        };
        self.play_write_v2f32(register, &pair);
    }

    fn play_store_pair_bits(&mut self, register: u8) -> String {
        if self.fpr_plan.kind[register as usize] == FprKind::DoublePair {
            // Both lanes in the vector registers they are kept in.
            QUANTIZED_PAIR_SITES.fetch_add(1, Ordering::Relaxed);
            let wide = self.get("<2 x i64>", &format!("pf{register}"));
            return val!(
                self,
                "call <2 x i32> @play_quantized_pair(<2 x i64> {wide})"
            );
        }
        let lo = self.play_store_single_bits(register, 0, true);
        let hi = self.play_store_single_bits(register, 1, true);
        let pair = val!(self, "insertelement <2 x i32> poison, i32 {lo}, i32 0");
        val!(self, "insertelement <2 x i32> {pair}, i32 {hi}, i32 1")
    }

    pub(super) fn play_loaded(&mut self, op: Transfer, data: &str) {
        let register = op.register;
        match op.kind {
            TransferKind::Float(4) => {
                let bits = val!(self, "trunc i64 {data} to i32");
                self.play_load_single_bits(register, &bits);
            }
            TransferKind::Float(_) => {
                self.play_write_i64_lane(register, 0, data);
            }
            kind => {
                let value = match kind {
                    TransferKind::SignedHalf => {
                        let half = val!(self, "trunc i64 {data} to i16");
                        val!(self, "sext i16 {half} to i32")
                    }
                    TransferKind::Reverse(2) => {
                        let half = val!(self, "trunc i64 {data} to i16");
                        let half = self.play_swap(2, &half);
                        val!(self, "zext i16 {half} to i32")
                    }
                    TransferKind::Reverse(_) => {
                        let word = val!(self, "trunc i64 {data} to i32");
                        self.play_swap(4, &word)
                    }
                    _ => val!(self, "trunc i64 {data} to i32"),
                };
                self.write(Reg::Gpr(register), &value);
            }
        }
    }

    pub(super) fn play_store_data(&mut self, op: Transfer) -> String {
        let register = op.register;
        match op.kind {
            TransferKind::Float(4) => {
                let bits = self.play_store_single_bits(register, 0, false);
                val!(self, "zext i32 {bits} to i64")
            }
            TransferKind::Float(_) | TransferKind::FloatInteger => self.play_read_i64(register, 0),
            TransferKind::Reverse(reversed) => {
                let value = self.read(Reg::Gpr(register));
                if reversed == 2 {
                    let half = val!(self, "trunc i32 {value} to i16");
                    let half = self.play_swap(2, &half);
                    val!(self, "zext i16 {half} to i64")
                } else {
                    let word = self.play_swap(4, &value);
                    val!(self, "zext i32 {word} to i64")
                }
            }
            _ => {
                let value = self.read(Reg::Gpr(register));
                val!(self, "zext i32 {value} to i64")
            }
        }
    }

    /// Scalar/float store in Play mode (reads directly from SSA GPR or FPR local).
    fn play_store(&mut self, cx: &Cx, op: Transfer, offset: usize, width: u8) {
        if self.compact {
            self.compact_store(cx, op, offset, width);
            return;
        }
        let address = self.address(op.address);
        self.float_alignment(cx, op, offset, &address);
        let data = self.play_store_data(op);
        let (slow, done) = (self.label("pslow"), self.label("pdone"));
        let paths = self.ram_paths(&address, width, true, &slow);
        let bits = u32::from(width) * 8;
        for (hit, base, ram_offset, mem2) in paths {
            self.at(&hit);
            let pointer = self.guest_pointer(&base, &ram_offset);
            let narrow = if width == 8 {
                data.clone()
            } else {
                val!(self, "trunc i64 {data} to i{bits}")
            };
            let raw = self.play_swap(width, &narrow);
            ins!(
                self,
                "store i{bits} {raw}, ptr {pointer}, align 1, {TBAA_GUEST}"
            );
            self.finish_ram_store(&ram_offset, width, &mem2, &done);
        }
        self.at(&slow);
        if self.direct_play {
            let runtime = self.label("pgather_slow");
            self.play_inline_gather(&address, &data, width, &done, &runtime);
            self.at(&runtime);
        }
        let time = self.access_time(cx, offset);
        let pc = self.pc(cx.off + 4 * offset as u32);
        let result = val!(
            self,
            "call i32 @pprt_store_slow(ptr %m, i32 {address}, i64 {data}, i64 {time}, i32 {width}, i32 {pc})"
        );
        self.store_result(cx, op, offset, &address, &result);
        self.at(&done);
        self.update(op, &address);
    }

    /// Play v2: append a store to the graphics gather port in place, then go to `done`, when
    /// the runtime currently allows it (`PlayState::gather` nonzero) and the store leaves
    /// the 32-byte buffer short of a full block. Every other store goes to `runtime`, the
    /// unchanged `pprt_store_slow` call, which also bursts a completed block.
    pub(super) fn play_inline_gather(
        &mut self,
        address: &str,
        data: &str,
        width: u8,
        done: &str,
        runtime: &str,
    ) {
        let lay = self.play_cfg().play_lay;
        let (check, append) = (self.label("pgather"), self.label("pgather_add"));
        let port = val!(self, "sub i32 {address}, {}", c32(0xcc00_8000));
        let port = val!(self, "icmp ule i32 {port}, {}", 32 - u32::from(width));
        let gather = self.mload("i64", lay.gather);
        let armed = val!(self, "icmp ne i64 {gather}, 0");
        let inline = val!(self, "and i1 {port}, {armed}");
        self.br_if(&inline, &check, runtime, LIKELY);
        self.at(&check);
        let buffer = val!(self, "getelementptr inbounds i8, ptr %m, i64 {gather}");
        let len_at = val!(
            self,
            "getelementptr inbounds i8, ptr {buffer}, i64 {}",
            lay.gather_len
        );
        let len = val!(self, "load i8, ptr {len_at}, {TBAA_MACHINE}");
        let end = val!(self, "add i8 {len}, {width}");
        let fits = val!(self, "icmp ult i8 {end}, 32");
        self.br_if(&fits, &append, runtime, LIKELY);
        self.at(&append);
        let start = val!(self, "zext i8 {len} to i64");
        let at = val!(self, "getelementptr inbounds i8, ptr {buffer}, i64 {start}");
        let bits = u32::from(width) * 8;
        let narrow = if width == 8 {
            data.to_owned()
        } else {
            val!(self, "trunc i64 {data} to i{bits}")
        };
        let raw = self.play_swap(width, &narrow);
        ins!(
            self,
            "store i{bits} {raw}, ptr {at}, align 1, {TBAA_MACHINE}"
        );
        ins!(self, "store i8 {end}, ptr {len_at}, {TBAA_MACHINE}");
        let count_offset = self.mload("i64", lay.gather_bytes);
        let count_at = val!(
            self,
            "getelementptr inbounds i8, ptr %m, i64 {count_offset}"
        );
        let count = val!(self, "load i64, ptr {count_at}, {TBAA_MACHINE}");
        let count = val!(self, "add i64 {count}, {width}");
        ins!(self, "store i64 {count}, ptr {count_at}, {TBAA_MACHINE}");
        self.br(done);
    }

    /// Compact float-only inline `psq_l` with hoisted GQR; `psq` has the ways for ints.
    fn play_psq_load(&mut self, cx: &Cx, op: Transfer, offset: usize, gqr: u8, single: bool) {
        let address = self.address(op.address);
        let (inline, slow, done) = (
            self.label("psq_fl"),
            self.label("psq_slow"),
            self.label("psq_done"),
        );
        let is_float = self.get("i1", &format!("play_gqr_ld{gqr}"));
        self.br_if(&is_float, &inline, &slow, LIKELY);
        self.at(&inline);
        let width = if single { 4 } else { 8 };
        let ty = if single { "i32" } else { "<2 x i32>" };
        for (hit, from) in self.load_paths(&address, width, ty, &slow) {
            self.at(&hit);
            let raw = self.path_value(from, ty);
            if single {
                let swapped = val!(self, "call i32 @llvm.bswap.i32(i32 {raw})");
                self.play_load_quantized_bits(op.register, &swapped, true);
            } else {
                let swapped = val!(self, "call <2 x i32> @play_bswap_v2i32(<2 x i32> {raw})");
                self.play_load_quantized_bits(op.register, &swapped, false);
            }
            self.br(&done);
        }
        self.at(&slow);
        self.play_flush_fpr(op.register);
        let ok = val!(
            self,
            "call i32 @{}(ptr %m, i32 {address}, i32 {}, i32 {gqr})",
            super::psq::name(false, single),
            op.register
        );
        let failed = val!(self, "icmp eq i32 {ok}, 0");
        self.abort_if(&failed, cx, offset);
        self.play_reload_fpr(op.register);
        if self.fpr_plan.kind[op.register as usize] == FprKind::SinglePair {
            // Clean here and changed on the inline way: another write of the same value is
            // cheaper than a test of which way it was at every exit.
            self.set("i1", &format!("dpf{}", op.register), "true");
        }
        self.br(&done);
        self.at(&done);
        self.update(op, &address);
    }

    /// Compact float-only inline `psq_st` with hoisted GQR; `psq` has the ways for ints.
    fn play_psq_store(&mut self, cx: &Cx, op: Transfer, offset: usize, gqr: u8, single: bool) {
        let address = self.address(op.address);
        let (inline, slow, done) = (
            self.label("psq_fs"),
            self.label("psq_slow"),
            self.label("psq_done"),
        );
        let is_float = self.get("i1", &format!("play_gqr_st{gqr}"));
        self.br_if(&is_float, &inline, &slow, LIKELY);
        self.at(&inline);
        let width = if single { 4 } else { 8 };
        for (hit, base, ram_offset, mem2) in self.ram_paths(&address, width, true, &slow) {
            self.at(&hit);
            let pointer = self.guest_pointer(&base, &ram_offset);
            if single {
                let bits = self.play_store_single_bits(op.register, 0, true);
                let raw = val!(self, "call i32 @llvm.bswap.i32(i32 {bits})");
                ins!(
                    self,
                    "store i32 {raw}, ptr {pointer}, align 1, {TBAA_GUEST}"
                );
            } else {
                let bits = self.play_store_pair_bits(op.register);
                let raw = val!(self, "call <2 x i32> @play_bswap_v2i32(<2 x i32> {bits})");
                ins!(
                    self,
                    "store <2 x i32> {raw}, ptr {pointer}, align 1, {TBAA_GUEST}"
                );
            }
            self.finish_ram_store(&ram_offset, width, &mem2, &done);
        }
        self.at(&slow);
        self.play_flush_fpr(op.register);
        let time = self.access_time(cx, offset);
        let pc = self.pc(cx.off + 4 * offset as u32);
        let result = val!(
            self,
            "call i32 @{}(ptr %m, i32 {address}, i32 {}, i32 {gqr}, i64 {time}, i32 {pc})",
            super::psq::name(true, single),
            op.register
        );
        self.store_result(cx, op, offset, &address, &result);
        self.at(&done);
        self.update(op, &address);
    }

    pub(super) fn play_read_v2f64(&mut self, r: u8) -> String {
        match self.fpr_plan.kind[r as usize] {
            FprKind::DoublePair => {
                let bits = self.get("<2 x i64>", &format!("pf{r}"));
                val!(self, "bitcast <2 x i64> {bits} to <2 x double>")
            }
            FprKind::SinglePair => {
                let pair = self.play_read_v2f32(r);
                val!(self, "fpext <2 x float> {pair} to <2 x double>")
            }
            FprKind::Unused => unreachable!(),
        }
    }

    /// Wide add/sub can round directly when both lanes give interior normal
    /// singles away from a midpoint, or exact zeros. Use Exact for the rest.
    fn play_wide_pair_sum(&mut self, op: Float, exact: &str, done: &str) {
        let (a, b) = (self.play_read_v2f64(op.a), self.play_read_v2f64(op.b));
        let inst = if op.op == FloatOp::Sub {
            "fsub"
        } else {
            "fadd"
        };
        let sum = val!(self, "{inst} <2 x double> {a}, {b}");
        let single = val!(self, "fptrunc <2 x double> {sum} to <2 x float>");
        let bits = val!(self, "bitcast <2 x double> {sum} to <2 x i64>");
        // Binary32 has 29 fewer fraction bits than binary64. Only a binary64
        // midpoint can hide which side of a binary32 rounding boundary the sum lay on.
        let halfway = 1u64 << 28;
        let tail_mask = 2 * halfway - 1;
        let tail = val!(
            self,
            "and <2 x i64> {bits}, <i64 {tail_mask}, i64 {tail_mask}>"
        );
        let off_mid = val!(
            self,
            "icmp ne <2 x i64> {tail}, <i64 {halfway}, i64 {halfway}>"
        );
        let raw = val!(self, "bitcast <2 x float> {single} to <2 x i32>");
        let abs = val!(
            self,
            "and <2 x i32> {raw}, <i32 2147483647, i32 2147483647>"
        );
        // Exponents 2..254, as in the reference native paired-sum shortcut.
        let min = 2u32 << 23;
        let span = (254u32 << 23) - min;
        let range = val!(self, "sub <2 x i32> {abs}, <i32 {min}, i32 {min}>");
        let interior = val!(self, "icmp ult <2 x i32> {range}, <i32 {span}, i32 {span}>");
        let normal = val!(self, "and <2 x i1> {interior}, {off_mid}");
        let zero = val!(self, "fcmp oeq <2 x double> {sum}, zeroinitializer");
        let safe = val!(self, "or <2 x i1> {normal}, {zero}");
        let both = val!(
            self,
            "call i1 @llvm.vector.reduce.and.v2i1(<2 x i1> {safe})"
        );
        let fast = self.label("ps_sum_fast");
        self.br_if(&both, &fast, exact, LIKELY);
        self.at(&fast);
        self.play_write_v2f32_arith(op.dst, &single);
        self.br(done);
    }

    /// Emit a Play float/PS instruction directly on SSA FPR locals.
    fn play_float(&mut self, cx: &Cx, op: Float, word: u32, offset: usize, fp: &mut BlockFp) {
        let inputs = single_arithmetic_inputs(op);
        let local_arithmetic = inputs.is_some_and(|mask| mask & !fp.singles == 0);
        // Forget partial writes as well. On return to dispatch the next block
        // starts with no facts, including when entered after a device access.
        let writes_fpr = float_writes_fpr(op);
        if writes_fpr {
            fp.define(op.dst, float_produces_single(op, fp.singles));
        }
        if local_arithmetic || is_inline_play_float(op, &self.fpr_plan) {
            self.play_inline_float(op);
            return;
        }
        let checked_wide = !op.record
            && (wide_single_arithmetic(op, &self.fpr_plan)
                || (op.precision == Precision::Pair
                    && matches!(
                        op.op,
                        FloatOp::Mul
                            | FloatOp::MulScalar(_)
                            | FloatOp::Div
                            | FloatOp::Madd
                            | FloatOp::MaddScalar(_)
                            | FloatOp::Msub
                            | FloatOp::Nmadd
                            | FloatOp::Nmsub
                    )));
        let pair_sum = op.precision == Precision::Pair
            && !op.record
            && matches!(op.op, FloatOp::Add | FloatOp::Sub);
        let done = self.label("pfloat_done");
        if pair_sum {
            let exact = self.label("ps_sum_exact");
            self.play_wide_pair_sum(op, &exact, &done);
            self.at(&exact);
        }
        if checked_wide {
            let slow = self.label("pfloat_exact");
            self.native_float(op, &slow, true);
            self.br(&done);
            self.at(&slow);
        }
        // The arithmetic helpers read only the encoded FPRs. Publish the destination
        // too: a scalar result can leave its other lane intact. An abort publishes
        // every outstanding register before returning to boundary dispatch.
        let mut operands = ((1u32 << op.a) | (1u32 << op.b) | (1u32 << op.c) | (1u32 << op.dst))
            & self.fpr_plan.written;
        while operands != 0 {
            self.play_flush_fpr(operands.trailing_zeros() as u8);
            operands &= operands - 1;
        }
        // The helper updates a CR field in place. V2 holds the other fields in
        // its region local, outside the ordinary emitter's pending-register mask.
        if op.record || matches!(op.op, FloatOp::Compare { .. } | FloatOp::MoveStatusField) {
            self.flush(DIRTY_CR);
        }
        self.exact_float(cx, op, word, offset, false);
        if self.fpr_plan.is_written(op.dst) {
            // The Play guard requires nearest rounding, exceptions disabled and PSE
            // for single arithmetic. Successful scalar singles therefore write both lanes.
            self.play_reload_fpr_from(op.dst, Some(op));
        }
        if checked_wide || pair_sum {
            self.br(&done);
            self.at(&done);
        }
        if matches!(
            op.op,
            FloatOp::WriteStatus(_)
                | FloatOp::SetStatusBit(_)
                | FloatOp::StatusImmediate
                | FloatOp::MoveStatusField
        ) {
            self.play_refresh_fp_ok();
            fp.checked = false;
        }
    }

    fn play_inline_float(&mut self, op: Float) {
        use FloatOp::*;
        let pair = op.precision == Precision::Pair;
        let double = op.precision == Precision::Double;

        match op.op {
            Compare { lane, .. } => {
                let a = self.play_read_f64(op.a, u32::from(lane));
                let b = self.play_read_f64(op.b, u32::from(lane));
                let lt = val!(self, "fcmp olt double {a}, {b}");
                let gt = val!(self, "fcmp ogt double {a}, {b}");
                let eq = val!(self, "fcmp oeq double {a}, {b}");
                let b_lt = val!(self, "select i1 {lt}, i32 8, i32 0");
                let b_gt = val!(self, "select i1 {gt}, i32 4, i32 0");
                let b_eq = val!(self, "select i1 {eq}, i32 2, i32 0");
                let ord = val!(self, "or i32 {b_lt}, {b_gt}");
                let ord = val!(self, "or i32 {ord}, {b_eq}");
                let un = val!(self, "icmp eq i32 {ord}, 0");
                let bits = val!(self, "select i1 {un}, i32 1, i32 {ord}");
                recipe::cr_field(self, op.dst >> 2, bits);
                return;
            }
            Convert(true) => {
                // fctiwz: truncate toward zero with saturation; NaN -> 0x80000000.
                let a = self.play_read_f64(op.b, 0);
                let sat = val!(self, "call i32 @llvm.fptosi.sat.i32.f64(double {a})");
                let is_nan = val!(self, "fcmp uno double {a}, {a}");
                let int = val!(self, "select i1 {is_nan}, i32 -2147483648, i32 {sat}");
                let low = val!(self, "zext i32 {int} to i64");
                let packed = val!(self, "or i64 {low}, {}", 0xfff8_0000_0000_0000u64 as i64);
                self.play_write_i64_lane(op.dst, 0, &packed);
                return;
            }
            Move | Abs | Neg | Nabs => {
                if pair && self.fpr_plan.kind[op.b as usize] == FprKind::DoublePair {
                    let pair = self.get("<2 x i64>", &format!("pf{}", op.b));
                    let mask = i64::MIN;
                    let raw = match op.op {
                        Move => pair,
                        Abs => val!(self, "and <2 x i64> {pair}, <i64 {0}, i64 {0}>", i64::MAX),
                        Neg => val!(self, "xor <2 x i64> {pair}, <i64 {mask}, i64 {mask}>"),
                        Nabs => val!(self, "or <2 x i64> {pair}, <i64 {mask}, i64 {mask}>"),
                        _ => unreachable!(),
                    };
                    self.play_put_fpr(op.dst, "<2 x i64>", &raw);
                } else if pair {
                    let v = self.play_read_v2f32(op.b);
                    let r = match op.op {
                        Move => v,
                        Abs => val!(self, "call <2 x float> @llvm.fabs.v2f32(<2 x float> {v})"),
                        Neg => val!(self, "fneg <2 x float> {v}"),
                        Nabs => {
                            let a =
                                val!(self, "call <2 x float> @llvm.fabs.v2f32(<2 x float> {v})");
                            val!(self, "fneg <2 x float> {a}")
                        }
                        _ => unreachable!(),
                    };
                    self.play_write_v2f32(op.dst, &r);
                } else if self.fpr_plan.kind[op.dst as usize] == FprKind::SinglePair
                    && self.fpr_plan.kind[op.b as usize] == FprKind::SinglePair
                {
                    let v = self.play_read_f32(op.b, 0);
                    let r = match op.op {
                        Move => v,
                        Abs => val!(self, "call float @llvm.fabs.f32(float {v})"),
                        Neg => val!(self, "fneg float {v}"),
                        Nabs => {
                            let a = val!(self, "call float @llvm.fabs.f32(float {v})");
                            val!(self, "fneg float {a}")
                        }
                        _ => unreachable!(),
                    };
                    self.play_write_f32_lane(op.dst, 0, &r);
                } else {
                    let bits = self.play_read_i64(op.b, 0);
                    let r = match op.op {
                        Move => bits,
                        Abs => val!(self, "and i64 {bits}, {}", i64::MAX),
                        Neg => val!(self, "xor i64 {bits}, {}", i64::MIN),
                        Nabs => val!(self, "or i64 {bits}, {}", i64::MIN),
                        _ => unreachable!(),
                    };
                    self.play_write_i64_lane(op.dst, 0, &r);
                }
                return;
            }
            Merge(l0, l1) if pair => {
                if self.fpr_plan.kind[op.dst as usize] == FprKind::DoublePair {
                    let a = self.play_read_i64(op.a, u32::from(l0));
                    let b = self.play_read_i64(op.b, u32::from(l1));
                    self.play_write_i64_lane(op.dst, 0, &a);
                    self.play_write_i64_lane(op.dst, 1, &b);
                    return;
                }
                let a = self.play_read_f32(op.a, u32::from(l0));
                let b = self.play_read_f32(op.b, u32::from(l1));
                let v0 = val!(self, "insertelement <2 x float> poison, float {a}, i32 0");
                let v1 = val!(self, "insertelement <2 x float> {v0}, float {b}, i32 1");
                self.play_write_v2f32(op.dst, &v1);
                return;
            }
            Select => {
                if pair {
                    let a = self.play_read_v2f32(op.a);
                    let c = self.play_read_v2f32(op.c);
                    let b = self.play_read_v2f32(op.b);
                    let pos = val!(self, "fcmp oge <2 x float> {a}, zeroinitializer");
                    let r = val!(
                        self,
                        "select <2 x i1> {pos}, <2 x float> {c}, <2 x float> {b}"
                    );
                    self.play_write_v2f32(op.dst, &r);
                } else if self.fpr_plan.kind[op.dst as usize] == FprKind::SinglePair
                    && self.fpr_plan.kind[op.b as usize] == FprKind::SinglePair
                    && self.fpr_plan.kind[op.c as usize] == FprKind::SinglePair
                {
                    let a = self.play_read_f32(op.a, 0);
                    let c = self.play_read_f32(op.c, 0);
                    let b = self.play_read_f32(op.b, 0);
                    let pos = val!(self, "fcmp oge float {a}, 0.0");
                    let r = val!(self, "select i1 {pos}, float {c}, float {b}");
                    self.play_write_f32_lane(op.dst, 0, &r);
                } else {
                    let a = self.play_read_f64(op.a, 0);
                    let c = self.play_read_i64(op.c, 0);
                    let b = self.play_read_i64(op.b, 0);
                    let pos = val!(self, "fcmp oge double {a}, 0.0");
                    let r = val!(self, "select i1 {pos}, i64 {c}, i64 {b}");
                    self.play_write_i64_lane(op.dst, 0, &r);
                }
                return;
            }
            Round => {
                let mut f = self.play_read_f32(op.b, 0);
                if self.fpr_plan.kind[op.b as usize] == FprKind::SinglePair {
                    // Reading an existing single skips the conversion that would quiet
                    // a signalling NaN. frsp is arithmetic, unlike a load or a move.
                    let nan = val!(self, "fcmp uno float {f}, {f}");
                    f = val!(self, "select i1 {nan}, float 0x7FF8000000000000, float {f}");
                }
                self.play_write_f32_splat_arith(op.dst, &f);
                return;
            }
            Sum(lane) if pair => {
                let a = self.play_read_f32(op.a, 0);
                let b = self.play_read_f32(op.b, 1);
                let sum = val!(self, "fadd float {a}, {b}");
                let other_lane = 1 - u32::from(lane);
                if self.fpr_plan.kind[op.dst as usize] == FprKind::DoublePair {
                    // Copy C's lane as raw bits: a binary32 round trip would quiet a
                    // signalling NaN or drop a wide payload, and C may be unproven.
                    // The sum is an arithmetic result, never a signalling NaN.
                    let other = self.play_read_i64(op.c, other_lane);
                    let wide = val!(self, "fpext float {sum} to double");
                    let sum = val!(self, "bitcast double {wide} to i64");
                    let (l0, l1) = if lane == 0 {
                        (&sum, &other)
                    } else {
                        (&other, &sum)
                    };
                    let v0 = val!(self, "insertelement <2 x i64> poison, i64 {l0}, i32 0");
                    let v1 = val!(self, "insertelement <2 x i64> {v0}, i64 {l1}, i32 1");
                    self.play_put_fpr(op.dst, "<2 x i64>", &v1);
                    return;
                }
                // The plan's copy edge from C makes the destination wide whenever C is,
                // so a single destination has a single C whose lane extracts exactly.
                debug_assert_eq!(self.fpr_plan.kind[op.c as usize], FprKind::SinglePair);
                let other = self.play_read_f32(op.c, other_lane);
                let (l0, l1) = if lane == 0 {
                    (&sum, &other)
                } else {
                    (&other, &sum)
                };
                let v0 = val!(self, "insertelement <2 x float> poison, float {l0}, i32 0");
                let v1 = val!(self, "insertelement <2 x float> {v0}, float {l1}, i32 1");
                self.play_write_v2f32(op.dst, &v1);
                return;
            }
            _ => {}
        }

        // Core arithmetic: Single (`float`), Pair (`<2 x float>`), or Double (`double`).
        if double {
            let result = match op.op {
                Add | Sub | Div => {
                    let a = self.play_read_f64(op.a, 0);
                    let b = self.play_read_f64(op.b, 0);
                    let inst = match op.op {
                        Sub => "fsub",
                        Div => "fdiv",
                        _ => "fadd",
                    };
                    val!(self, "{inst} double {a}, {b}")
                }
                Mul => {
                    let a = self.play_read_f64(op.a, 0);
                    let c = self.play_read_f64(op.c, 0);
                    val!(self, "fmul double {a}, {c}")
                }
                Madd | Msub | Nmadd | Nmsub => {
                    let a = self.play_read_f64(op.a, 0);
                    let c = self.play_read_f64(op.c, 0);
                    let b = self.play_read_f64(op.b, 0);
                    let sub = matches!(op.op, Msub | Nmsub);
                    let b = if sub {
                        val!(self, "fneg double {b}")
                    } else {
                        b
                    };
                    let r = val!(
                        self,
                        "call double @llvm.fma.f64(double {a}, double {c}, double {b})"
                    );
                    if matches!(op.op, Nmadd | Nmsub) {
                        self.negated_result("double", "f64", &r)
                    } else {
                        r
                    }
                }
                _ => unreachable!(),
            };
            self.play_write_f64_lane(op.dst, 0, &result);
        } else if pair {
            let splat = |f: &mut Self, r: u8, lane: u32| {
                let s = f.play_read_f32(r, lane);
                let v0 = val!(f, "insertelement <2 x float> poison, float {s}, i32 0");
                val!(
                    f,
                    "shufflevector <2 x float> {v0}, <2 x float> poison, <2 x i32> zeroinitializer"
                )
            };
            let result = match op.op {
                Add | Sub | Div => {
                    let a = self.play_read_v2f32(op.a);
                    let b = self.play_read_v2f32(op.b);
                    let inst = match op.op {
                        Sub => "fsub",
                        Div => "fdiv",
                        _ => "fadd",
                    };
                    val!(self, "{inst} <2 x float> {a}, {b}")
                }
                Mul | MulScalar(_) => {
                    let a = self.play_read_v2f32(op.a);
                    let c = match op.op {
                        MulScalar(i) => splat(self, op.c, u32::from(i)),
                        _ => self.play_read_v2f32(op.c),
                    };
                    val!(self, "fmul <2 x float> {a}, {c}")
                }
                Madd | Msub | Nmadd | Nmsub | MaddScalar(_) => {
                    let a = self.play_read_v2f32(op.a);
                    let c = match op.op {
                        MaddScalar(i) => splat(self, op.c, u32::from(i)),
                        _ => self.play_read_v2f32(op.c),
                    };
                    let b = self.play_read_v2f32(op.b);
                    let sub = matches!(op.op, Msub | Nmsub);
                    let b = if sub {
                        val!(self, "fneg <2 x float> {b}")
                    } else {
                        b
                    };
                    let r = {
                        val!(
                            self,
                            "call <2 x float> @llvm.fma.v2f32(<2 x float> {a}, <2 x float> {c}, <2 x float> {b})"
                        )
                    };
                    if matches!(op.op, Nmadd | Nmsub) {
                        self.negated_result("<2 x float>", "v2f32", &r)
                    } else {
                        r
                    }
                }
                _ => unreachable!(),
            };
            self.play_write_v2f32_arith(op.dst, &result);
        } else {
            // The inputs are proven singles here. HID2[PSE] allows the result in both lanes.
            let result = match op.op {
                Add | Sub | Div => {
                    let a = self.play_read_f32(op.a, 0);
                    let b = self.play_read_f32(op.b, 0);
                    let inst = match op.op {
                        Sub => "fsub",
                        Div => "fdiv",
                        _ => "fadd",
                    };
                    val!(self, "{inst} float {a}, {b}")
                }
                Mul => {
                    let a = self.play_read_f32(op.a, 0);
                    let c = self.play_read_f32(op.c, 0);
                    val!(self, "fmul float {a}, {c}")
                }
                Madd | Msub | Nmadd | Nmsub => {
                    let a = self.play_read_f32(op.a, 0);
                    let c = self.play_read_f32(op.c, 0);
                    let b = self.play_read_f32(op.b, 0);
                    let sub = matches!(op.op, Msub | Nmsub);
                    let b = if sub { val!(self, "fneg float {b}") } else { b };
                    let r = {
                        val!(
                            self,
                            "call float @llvm.fma.f32(float {a}, float {c}, float {b})"
                        )
                    };
                    if matches!(op.op, Nmadd | Nmsub) {
                        self.negated_result("float", "f32", &r)
                    } else {
                        r
                    }
                }
                _ => unreachable!(),
            };
            self.play_write_f32_splat_arith(op.dst, &result);
        }
    }

    /// The rounded result `r` of a fused operation, negated. LLVM may turn a plain `fneg` of it
    /// into arm64's `fnmadd`, which negates the operands, and an exact cancellation would then
    /// give +0 in place of -0. The fence keeps the two apart.
    fn negated_result(&mut self, ty: &str, suffix: &str, r: &str) -> String {
        let r = val!(self, "call {ty} @llvm.arithmetic.fence.{suffix}({ty} {r})");
        val!(self, "fneg {ty} {r}")
    }

    /// Play block body emitter: hoists multi-access MEM1 base-pointer groups, avoids per-op
    /// `commit()` flushes, checks FP/PSE/FPSCR once per block, and emits lean Play memory/FP ops.
    pub(super) fn play_body(&mut self, cx: &Cx, ops: &[Instruction]) {
        let mut fp = BlockFp {
            checked: false,
            singles: self.fpr_plan.must_single_in[self.block] | self.fpr_plan.single_pair_mask(),
        };
        let can_hoist = !self.compact && !self.idle_ram_checks && self.polls[self.block].is_none();
        let mut offset = 0;
        while offset < ops.len() {
            if can_hoist && let Some(run) = self.play_run(&ops[offset..], fp.singles) {
                let len = run.at.len();
                if ops[offset..offset + run.reach].iter().any(uses_fp) {
                    self.play_ensure_fp_ok(cx, offset, &mut fp.checked);
                }
                self.play_emit_hoisted_group(cx, offset, &ops[offset..offset + len], &run, &mut fp);
                offset += len;
                continue;
            }
            self.play_emit_one(cx, &ops[offset], offset, &mut fp);
            offset += 1;
        }
    }

    /// The accesses and inline float operations that `ops` starts with, if one test can cover
    /// them. `singles` are the registers known to hold single values.
    fn play_run(&self, ops: &[Instruction], mut singles: u32) -> Option<Run> {
        let limits = Limits {
            span: 4096,
            store_span: 4096,
            copies: false,
            multiples: self.direct_play,
        };
        run(ops, &limits, 4, |ins| {
            let joins = match ins.op {
                Op::Float(op) => {
                    is_inline_play_float(op, &self.fpr_plan)
                        || single_arithmetic_inputs(op).is_some_and(|mask| mask & !singles == 0)
                }
                _ => true,
            };
            singles = transfer_singles(ins, singles, FRSP);
            joins
        })
    }

    fn play_emit_one(&mut self, cx: &Cx, ins: &Instruction, offset: usize, fp: &mut BlockFp) {
        match ins.op {
            Op::Memory(op) => {
                if matches!(
                    op.kind,
                    TransferKind::Float(_)
                        | TransferKind::FloatInteger
                        | TransferKind::Quantized { .. }
                ) {
                    self.play_ensure_fp_ok(cx, offset, &mut fp.checked);
                    if !op.store {
                        fp.define(
                            op.register,
                            matches!(
                                op.kind,
                                TransferKind::Float(4) | TransferKind::Quantized { .. }
                            ),
                        );
                    }
                }
                if let Some(width) = analysis::scalar_width(op.kind) {
                    if op.store {
                        self.play_store(cx, op, offset, width);
                    } else {
                        self.play_load(cx, op, offset, width);
                    }
                } else if let TransferKind::Quantized { gqr, single } = op.kind {
                    if op.store {
                        self.play_psq_store(cx, op, offset, gqr, single);
                    } else {
                        self.play_psq_load(cx, op, offset, gqr, single);
                    }
                } else if op.kind == TransferKind::Multiple {
                    let address = self.address(op.address);
                    if op.store {
                        // Flush registers `op.register..32` before pprt_store_multiple.
                        let mask = !((1u64 << op.register) - 1) & 0xffff_ffff;
                        self.flush(mask);
                        let ok = val!(
                            self,
                            "call i32 @pprt_store_multiple(ptr %m, i32 {address}, i32 {})",
                            op.register
                        );
                        let failed = val!(self, "icmp eq i32 {ok}, 0");
                        self.abort_if(&failed, cx, offset);
                    } else {
                        let ok = val!(
                            self,
                            "call i32 @pprt_load_multiple(ptr %m, i32 {address}, i32 {})",
                            op.register
                        );
                        let failed = val!(self, "icmp eq i32 {ok}, 0");
                        self.abort_if(&failed, cx, offset);
                        for r in op.register..32 {
                            let (local, name, slot) = self.slot(Reg::Gpr(r));
                            if local {
                                let value = self.mload("i32", slot);
                                self.set("i32", &name, &value);
                            }
                        }
                    }
                } else {
                    self.abort(cx, offset, false);
                }
            }
            Op::Special {
                reg,
                special: Special::Spr(spr @ (268 | 269)),
                write: false,
            } => {
                let base = if self.direct_play {
                    let offset_cycles = (offset as u64 * self.cost) as u32;
                    self.play_time_base(&cx.time, offset_cycles)
                } else {
                    let executed = self.executed_at(&cx.time);
                    let executed = val!(self, "add i32 {executed}, {offset}");
                    val!(self, "call i64 @pprt_time_base(ptr %m, i32 {executed})")
                };
                let base = val!(self, "lshr i64 {base}, {}", if spr == 269 { 32 } else { 0 });
                let value = val!(self, "trunc i64 {base} to i32");
                self.write(Reg::Gpr(reg), &value);
            }
            Op::Float(op) => {
                if !matches!(
                    op.op,
                    FloatOp::WriteStatus(_)
                        | FloatOp::SetStatusBit(_)
                        | FloatOp::MoveStatusField
                        | FloatOp::StatusImmediate
                        | FloatOp::ReadStatus
                ) {
                    self.play_ensure_fp_ok(cx, offset, &mut fp.checked);
                } else {
                    // Check MSR[FP] for FPSCR ops when not already checked.
                    let msr = self.mload("i32", self.lay.msr);
                    let fp = val!(self, "and i32 {msr}, {}", c32(MSR_FP));
                    let off = val!(self, "icmp eq i32 {fp}, 0");
                    self.abort_if(&off, cx, offset);
                }
                self.play_float(cx, op, ins.word, offset, fp);
            }
            _ if analysis::is_plain_special(&ins.op) => {
                let msr = self.mload("i32", self.lay.msr);
                let user = val!(self, "and i32 {msr}, {}", c32(MSR_PR));
                let user = self.nonzero(&user);
                self.abort_if(&user, cx, offset);
                self.plain_special(&ins.op);
                if let Op::Special {
                    special: Special::Spr(spr @ 912..=919),
                    write: true,
                    ..
                } = ins.op
                {
                    self.play_refresh_gqr((spr - 912) as u8);
                }
            }
            _ => {
                recipe::emit(self, &ins.op);
            }
        }
    }

    /// Where the span of `len` bytes at the folded effective address `first` past 0x8000_0000
    /// lies: in MEM1, or else in the directly mapped part of MEM2. Branches to `miss` when it
    /// is in neither, or when its bank lacks a memory-mask bit in `required` ([MEM1, MEM2]).
    /// MEM1 is tested first and the two hits join through phis, as in `ram_path_merged`, so a
    /// span in MEM1 costs one test and no selects.
    fn play_mem2_root_span(
        &mut self,
        first: String,
        len: i32,
        required: [u32; 2],
        miss: &str,
    ) -> RootSpan {
        let (from1, test2, from2, join) = (
            self.label("hg_one"),
            self.label("hg_test_two"),
            self.label("hg_two"),
            self.label("hg_span"),
        );
        let mask = self.get("i32", "mem_mask");
        let hit = |s: &mut Self, offset: &str, size: u32, required: u32| {
            let inside = val!(s, "icmp ule i32 {offset}, {}", size as i32 - len);
            let bits = val!(s, "and i32 {mask}, {required}");
            let mapped = val!(s, "icmp eq i32 {bits}, {required}");
            val!(s, "and i1 {inside}, {mapped}")
        };
        let hit1 = hit(self, &first, MEM1_SPAN, required[0]);
        self.br_if(&hit1, &from1, &test2, LIKELY);
        self.at(&from1);
        self.br(&join);
        // A span in MEM1 that lacks a mask bit comes here too, and is outside MEM2.
        self.at(&test2);
        let first2 = val!(
            self,
            "xor i32 {first}, {}",
            crate::emit::llvm::MEM2_FROM_MEM1
        );
        let mem2_len = self.lay.mem2_fast_len;
        let hit2 = hit(self, &first2, mem2_len, required[1]);
        self.br_if(&hit2, &from2, miss, "");
        self.at(&from2);
        let linear2 = val!(self, "add i32 {first2}, {MEM1_SPAN}");
        self.br(&join);
        self.at(&join);
        let bank = val!(self, "phi ptr [ %mem1, %{from1} ], [ %mem2, %{from2} ]");
        let offset = val!(
            self,
            "phi i32 [ {first}, %{from1} ], [ {first2}, %{from2} ]"
        );
        let linear = val!(
            self,
            "phi i32 [ {first}, %{from1} ], [ {linear2}, %{from2} ]"
        );
        let in_mem2 = val!(self, "phi i1 [ false, %{from1} ], [ true, %{from2} ]");
        RootSpan {
            start: 0,
            bank,
            offset,
            linear,
            physical: first,
            in_mem2: Some(in_mem2),
        }
    }

    fn play_emit_hoisted_group(
        &mut self,
        cx: &Cx,
        start_offset: usize,
        ops: &[Instruction],
        run: &Run,
        fp: &mut BlockFp,
    ) {
        let cfg = self.play_cfg();
        let (fast_pages, fast_body, fallback, done) = (
            self.label("hg_pg"),
            self.label("hg_fast"),
            self.label("hg_slow"),
            self.label("hg_done"),
        );

        let used = || (run.roots.iter().enumerate()).filter(|(_, root)| root.accesses > 0);
        // A root that is only read through goes by the view: its first and last access are
        // read here and their values tested, so its span needs no test of its own.
        let view = self.reads_view();
        let views: Vec<bool> = (run.roots.iter())
            .map(|root| view && root.accesses > 0 && root.loads && root.stores.is_none())
            .collect();
        let has_loads = used().any(|(index, root)| root.loads && !views[index]);
        let has_stores = used().any(|(_, root)| root.stores.is_some());
        let formats = used().fold(0, |formats, (_, root)| formats | root.formats);
        let mut bad = "false".to_owned();
        let required =
            (if has_loads { self.lay.checked_read1 } else { 0 }) | (if has_stores { 2 } else { 0 });
        // On the Wii each span may lie in MEM2 instead; its bank's bits are tested with it.
        let required2 =
            (if has_loads { self.lay.checked_read2 } else { 0 }) | (if has_stores { 8 } else { 0 });
        let mask = self.get("i32", "mem_mask");
        if !self.wii {
            let bits = val!(self, "and i32 {mask}, {required}");
            let unmapped = val!(self, "icmp ne i32 {bits}, {required}");
            bad = val!(self, "or i1 {bad}, {unmapped}");
        }

        for (mask, flag) in [(7 << 16, "play_gqr_ld0"), (7, "play_gqr_st0")] {
            if formats & mask != 0 {
                let ok = self.get("i1", flag);
                let not_ok = val!(self, "xor i1 {ok}, true");
                bad = val!(self, "or i1 {bad}, {not_ok}");
            }
        }

        // Snapshot entry GPR values for all roots before any step writes to them.
        let mut root_vals: BTreeMap<usize, String> = BTreeMap::new();
        let mut root_offsets: BTreeMap<usize, RootSpan> = BTreeMap::new();
        for (index, root) in used() {
            let span = &root.span;
            let base = match index.checked_sub(1) {
                Some(r) => self.read(Reg::Gpr(r as u8)),
                None => "0".to_owned(),
            };
            let start_addr = add_imm(self, &base, span.start);
            if let Some(align_mod) = root.aligned {
                let align_addr = add_imm(self, &base, align_mod);
                let low = val!(self, "and i32 {align_addr}, 3");
                let unaligned = self.nonzero(&low);
                bad = val!(self, "or i1 {bad}, {unaligned}");
            }
            let len = span.end - span.start;
            if views[index] {
                // Both ends in RAM then means one bank holds them and all between.
                assert!((len as u32) < VIEW_GAP);
                let bank = self.view();
                root_vals.insert(index, base);
                root_offsets.insert(
                    index,
                    RootSpan {
                        start: span.start,
                        bank,
                        ..RootSpan::mem1(start_addr)
                    },
                );
                continue;
            }
            let folded = val!(self, "and i32 {start_addr}, {}", c32(0xbfff_ffff));
            let first = val!(self, "sub i32 {folded}, {}", c32(0x8000_0000));
            let rs = if self.wii {
                self.play_mem2_root_span(first, len, [required, required2], &fallback)
            } else {
                let outside = val!(self, "icmp ugt i32 {first}, {}", MEM1_SPAN as i32 - len);
                bad = val!(self, "or i1 {bad}, {outside}");
                RootSpan::mem1(first)
            };
            root_vals.insert(index, base);
            root_offsets.insert(
                index,
                RootSpan {
                    start: span.start,
                    ..rs
                },
            );
        }

        let mut probes: Vec<Probe> = Vec::new();
        for (index, root) in used().filter(|(index, _)| views[*index]) {
            let mut ends: [Option<(i32, i32, &'static str)>; 2] = [None; 2];
            for (ins, place) in ops.iter().zip(&run.at) {
                let (&Op::Memory(op), &Some((r, at))) = (&ins.op, place) else {
                    continue;
                };
                if r != index {
                    continue;
                }
                let (len, ty) = view_access(op);
                let words = if op.kind == TransferKind::Multiple {
                    32 - i32::from(op.register)
                } else {
                    1
                };
                for (end, at) in [(0, at), (1, at + len * (words - 1))] {
                    let edge = if end == 0 {
                        at == root.span.start
                    } else {
                        at + len == root.span.end
                    };
                    // Prefer the widest: a byte of real data is the pattern more often.
                    if edge && ends[end].is_none_or(|(_, l, _)| l < len) {
                        ends[end] = Some((at, len, ty));
                    }
                }
            }
            let [Some(low), Some(high)] = ends else {
                unreachable!("an access starts and one ends the span");
            };
            for (at, _, ty) in [low, high].into_iter().take(1 + usize::from(low != high)) {
                let address = add_imm(
                    self,
                    &root_offsets[&index].offset.clone(),
                    at - root.span.start,
                );
                let raw = self.view_load(&address, ty);
                let next = self.label("hg_view");
                self.view_test(&raw, ty, &next, &fallback);
                self.at(&next);
                probes.push(Probe {
                    root: index,
                    at,
                    ty,
                    raw,
                });
            }
        }

        if has_loads {
            // `loose-copy-loads`: the group reads RAM without testing for pending EFB copies.
            self.br_if(&bad, &fallback, &fast_pages, UNLIKELY);
            self.at(&fast_pages);
            bad = "false".to_owned();
        }
        if has_stores {
            if !has_loads {
                self.br_if(&bad, &fallback, &fast_pages, UNLIKELY);
                self.at(&fast_pages);
            }
            // As for loads: where a page flag is set, test the watched blocks the stores
            // cover, the blocks single stores test.
            let mut page_bad = "false".to_owned();
            let mut spans = Vec::new();
            for (index, root) in used() {
                let Some(stores) = &root.stores else {
                    continue;
                };
                let rs = &root_offsets[&index];
                let (linear, offset, in_mem2) =
                    (rs.linear.clone(), rs.offset.clone(), rs.in_mem2.clone());
                let skip = stores.start - rs.start;
                let lo = add_imm(self, &linear, skip);
                let page = if stores.end - stores.start <= 1 << cfg.play_lay.watch_page_shift {
                    self.play_page_pair_flag(&lo, 0xff, cfg.play_lay)
                } else {
                    let first_page = self.play_page_flag(&lo, false, 0xff, cfg.play_lay);
                    let hi = add_imm(self, &linear, stores.end - 1 - rs.start);
                    let last_page = self.play_page_flag(&hi, false, 0xff, cfg.play_lay);
                    val!(self, "or i1 {first_page}, {last_page}")
                };
                page_bad = val!(self, "or i1 {page_bad}, {page}");
                let lo = add_imm(self, &offset, skip);
                spans.push((lo, in_mem2, stores.end - stores.start, page));
            }
            let blocks = self.label("hg_blocks");
            self.br_if(&page_bad, &blocks, &fast_body, UNLIKELY);
            self.at(&blocks);
            let mut watched = "false".to_owned();
            for (lo, in_mem2, len, page) in spans {
                let hit = if len <= WATCHED_SPAN_LIMIT {
                    let watched1 = self.mbuffer(self.lay.watched1);
                    let map = match in_mem2 {
                        Some(in_mem2) => {
                            let watched2 = self.mbuffer(self.lay.watched2);
                            val!(self, "select i1 {in_mem2}, ptr {watched2}, ptr {watched1}")
                        }
                        None => watched1,
                    };
                    self.play_watched_blocks(&map, &lo, len)
                } else {
                    page
                };
                watched = val!(self, "or i1 {watched}, {hit}");
            }
            self.br_if(&watched, &fallback, &fast_body, UNLIKELY);
        } else {
            self.br_if(&bad, &fallback, &fast_body, UNLIKELY);
        }

        // Fast straight-line body: zero bounds checks, zero watched checks, zero branches!
        self.at(&fast_body);
        for (ins, place) in ops.iter().zip(&run.at) {
            match (&ins.op, *place) {
                (&Op::Memory(op), Some((root, at))) => {
                    let rs = &root_offsets[&root];
                    let (offset, bank) = (rs.offset.clone(), rs.bank.clone());
                    let off = add_imm(self, &offset, at - rs.start);
                    let ptr = self.guest_pointer(&bank, &off);
                    self.play_emit_hoisted_mem(op, &ptr, |ty, skip| {
                        (probes.iter())
                            .find(|p| (p.root, p.at, p.ty) == (root, at + skip, ty))
                            .map(|p| p.raw.clone())
                    });
                    if op.store {
                        // It may have changed what the probes read.
                        probes.clear();
                    }
                    if op.update {
                        let base = op.address.base.expect("update form has base");
                        let updated = add_imm(self, &root_vals[&root], at);
                        self.write(Reg::Gpr(base), &updated);
                    }
                }
                (&Op::Float(op), _) => self.play_inline_float(op),
                _ => recipe::emit(self, &ins.op),
            }
        }
        if has_stores {
            let dsp_dirty = self.get("i1", "play_dsp_dirty");
            let dsp_mark = self.label("hg_dsp");
            self.br_if(&dsp_dirty, &dsp_mark, &done, UNLIKELY);
            self.at(&dsp_mark);
            for (index, root) in used() {
                let Some(stores) = &root.stores else {
                    continue;
                };
                let rs = &root_offsets[&index];
                let (physical, skip) = (rs.physical.clone(), stores.start - rs.start);
                // The helper takes a physical address, MEM1 or MEM2.
                let lo = add_imm(self, &physical, skip);
                let len = stores.end - stores.start;
                ins!(
                    self,
                    "call void @pprt_play_mark_dsp_mem1(ptr %m, i32 {lo}, i32 {len})"
                );
            }
            self.br(&done);
        } else {
            self.br(&done);
        }

        // Cold fallback: emit the group's instructions one at a time. Each access then takes
        // its own RAM / checked-copy / FIFO / out-of-line store path and stays compiled;
        // aborting here instead would unwind every direct-call caller and interpret the rest
        // of the block, which on GX-heavy code (FIFO port stores, pending EFB copies) costs far
        // more than the duplicated IR.
        self.at(&fallback);
        // Both alternatives execute the same guest definitions. Propagate their
        // precision facts once, while emitting the per-instruction alternative.
        for (i, ins) in ops.iter().enumerate() {
            self.play_emit_one(cx, ins, start_offset + i, fp);
        }
        self.br(&done);
        self.at(&done);
    }

    /// `known` gives the raw value of a load of the type at the distance from the access, if
    /// it was read before.
    fn play_emit_hoisted_mem(
        &mut self,
        op: Transfer,
        ptr: &str,
        known: impl Fn(&'static str, i32) -> Option<String>,
    ) {
        match op.kind {
            TransferKind::Multiple => {
                // The group checked the span, alignment and watches once for all words.
                // Loads and stores are in ascending register order, as the helper's are.
                for (index, register) in (op.register..32).enumerate() {
                    let word = val!(
                        self,
                        "getelementptr inbounds i8, ptr {ptr}, i64 {}",
                        4 * index
                    );
                    if op.store {
                        let value = self.read(Reg::Gpr(register));
                        let raw = val!(self, "call i32 @llvm.bswap.i32(i32 {value})");
                        ins!(self, "store i32 {raw}, ptr {word}, align 4, {TBAA_GUEST}");
                    } else {
                        let raw = known("i32", 4 * index as i32).unwrap_or_else(|| {
                            val!(self, "load i32, ptr {word}, align 4, {TBAA_GUEST}")
                        });
                        let value = val!(self, "call i32 @llvm.bswap.i32(i32 {raw})");
                        self.write(Reg::Gpr(register), &value);
                    }
                }
            }
            TransferKind::Quantized { single, .. } => {
                if op.store {
                    if single {
                        let bits = self.play_store_single_bits(op.register, 0, true);
                        let raw = val!(self, "call i32 @llvm.bswap.i32(i32 {bits})");
                        ins!(self, "store i32 {raw}, ptr {ptr}, align 4, {TBAA_GUEST}");
                    } else {
                        let bits = self.play_store_pair_bits(op.register);
                        let raw = val!(self, "call <2 x i32> @play_bswap_v2i32(<2 x i32> {bits})");
                        ins!(
                            self,
                            "store <2 x i32> {raw}, ptr {ptr}, align 4, {TBAA_GUEST}"
                        );
                    }
                } else if single {
                    let raw = known("i32", 0).unwrap_or_else(|| {
                        val!(self, "load i32, ptr {ptr}, align 4, {TBAA_GUEST}")
                    });
                    let swapped = val!(self, "call i32 @llvm.bswap.i32(i32 {raw})");
                    self.play_load_quantized_bits(op.register, &swapped, true);
                } else {
                    let raw = known("<2 x i32>", 0).unwrap_or_else(|| {
                        val!(self, "load <2 x i32>, ptr {ptr}, align 4, {TBAA_GUEST}")
                    });
                    let swapped = val!(self, "call <2 x i32> @play_bswap_v2i32(<2 x i32> {raw})");
                    self.play_load_quantized_bits(op.register, &swapped, false);
                }
            }
            _ => {
                let width = analysis::scalar_width(op.kind).expect("hoisted mem has scalar width");
                let bits = u32::from(width) * 8;
                if op.store {
                    let data = match op.kind {
                        TransferKind::Float(4) => {
                            self.play_store_single_bits(op.register, 0, false)
                        }
                        TransferKind::Float(_) => self.play_read_i64(op.register, 0),
                        TransferKind::FloatInteger => {
                            let raw = self.play_read_i64(op.register, 0);
                            val!(self, "trunc i64 {raw} to i32")
                        }
                        TransferKind::Reverse(2) => {
                            let v = self.read(Reg::Gpr(op.register));
                            let h = val!(self, "trunc i32 {v} to i16");
                            self.play_swap(2, &h)
                        }
                        TransferKind::Reverse(_) => {
                            let v = self.read(Reg::Gpr(op.register));
                            self.play_swap(4, &v)
                        }
                        _ => {
                            let v = self.read(Reg::Gpr(op.register));
                            if width == 4 {
                                v
                            } else {
                                val!(self, "trunc i32 {v} to i{bits}")
                            }
                        }
                    };
                    let raw = self.play_swap(width, &data);
                    ins!(
                        self,
                        "store i{bits} {raw}, ptr {ptr}, align 1, {TBAA_GUEST}"
                    );
                } else {
                    let raw = known(view_access(op).1, 0).unwrap_or_else(|| {
                        val!(self, "load i{bits}, ptr {ptr}, align 1, {TBAA_GUEST}")
                    });
                    let swapped = self.play_swap(width, &raw);
                    match op.kind {
                        TransferKind::Float(4) => {
                            self.play_load_single_bits(op.register, &swapped);
                        }
                        TransferKind::Float(_) => {
                            self.play_write_i64_lane(op.register, 0, &swapped);
                        }
                        TransferKind::SignedHalf => {
                            let v = val!(self, "sext i16 {swapped} to i32");
                            self.write(Reg::Gpr(op.register), &v);
                        }
                        TransferKind::Reverse(2) => {
                            let h = self.play_swap(2, &swapped);
                            let v = val!(self, "zext i16 {h} to i32");
                            self.write(Reg::Gpr(op.register), &v);
                        }
                        TransferKind::Reverse(_) => {
                            let v = self.play_swap(4, &swapped);
                            self.write(Reg::Gpr(op.register), &v);
                        }
                        _ => {
                            let v = if width == 4 {
                                swapped
                            } else {
                                val!(self, "zext i{bits} {swapped} to i32")
                            };
                            self.write(Reg::Gpr(op.register), &v);
                        }
                    }
                }
            }
        }
    }
}

/// A load made ahead of a hoisted group to test its value, and what it read.
struct Probe {
    root: usize,
    at: i32,
    ty: &'static str,
    raw: String,
}

/// The size and IR type of the access, or of one word of a multiple transfer.
fn view_access(op: Transfer) -> (i32, &'static str) {
    match op.kind {
        TransferKind::Multiple | TransferKind::Quantized { single: true, .. } => (4, "i32"),
        TransferKind::Quantized { .. } => (8, "<2 x i32>"),
        kind => match analysis::scalar_width(kind).expect("hoisted mem has scalar width") {
            1 => (1, "i8"),
            2 => (2, "i16"),
            4 => (4, "i32"),
            _ => (8, "i64"),
        },
    }
}

/// Where a load has its value once its address or value is known to be good.
enum LoadPath {
    /// Read already, through the view.
    Read(String),
    /// At an offset in a bank.
    At(String, String),
}

impl Func<'_> {
    /// Whether loads read through the view of guest memory (`guest_ram` in the runtime): in
    /// programs with two banks of RAM. With one bank the address test it saves is as cheap.
    pub(super) fn reads_view(&self) -> bool {
        self.wii && self.direct_play && !self.compact && !self.idle_ram_checks
    }

    fn view(&mut self) -> String {
        let view = self.get("i64", "load_view");
        val!(self, "inttoptr i64 {view} to ptr")
    }

    /// The bytes at a guest address, or the pattern where there is no RAM.
    fn view_load(&mut self, address: &str, ty: &str) -> String {
        let view = self.view();
        let pointer = self.guest_pointer(&view, address);
        val!(self, "load {ty}, ptr {pointer}, align 1, {TBAA_GUEST}")
    }

    /// The blocks a load of RAM goes on in, or else in `slow`, and where each has its value.
    fn load_paths(
        &mut self,
        address: &str,
        width: u8,
        ty: &str,
        slow: &str,
    ) -> Vec<(String, LoadPath)> {
        if self.reads_view() {
            let raw = self.view_load(address, ty);
            let hit = self.label("ram");
            self.view_test(&raw, ty, &hit, slow);
            return vec![(hit, LoadPath::Read(raw))];
        }
        let paths = self.ram_paths(address, width, false, slow);
        (paths.into_iter())
            .map(|(hit, base, offset, _)| (hit, LoadPath::At(base, offset)))
            .collect()
    }

    /// The value of a load, in the block `load_paths` gave for it.
    fn path_value(&mut self, from: LoadPath, ty: &str) -> String {
        match from {
            LoadPath::Read(raw) => raw,
            LoadPath::At(base, offset) => {
                let pointer = self.guest_pointer(&base, &offset);
                val!(self, "load {ty}, ptr {pointer}, align 1, {TBAA_GUEST}")
            }
        }
    }

    /// Branch to `slow` if `raw` may come from outside RAM, else to `ram`.
    fn view_test(&mut self, raw: &str, ty: &str, ram: &str, slow: &str) {
        let (raw, bits) = match ty {
            "<2 x i32>" => (val!(self, "bitcast <2 x i32> {raw} to i64"), 64),
            "i64" => (raw.to_owned(), 64),
            "i32" => (raw.to_owned(), 32),
            "i16" => (raw.to_owned(), 16),
            _ => (raw.to_owned(), 8),
        };
        let pattern = u64::from_ne_bytes([PATTERN; 8]) as i64 >> (64 - bits);
        let other = if bits >= 32 {
            let rest = val!(self, "xor i{bits} {raw}, {pattern}");
            val!(self, "icmp eq i{bits} {rest}, 0")
        } else {
            val!(self, "icmp eq i{bits} {raw}, {pattern}")
        };
        self.br_if(&other, slow, ram, UNLIKELY);
    }
}

/// The longest store span of a hoisted group tested block by block: 63 blocks of 32 bytes
/// keep the span's blocks within two bitmap words. Longer spans test their 64 KiB pages.
const WATCHED_SPAN_LIMIT: i32 = 32 * 63;

/// The size of MEM1, and so the offset of MEM2 in the maps that list both banks.
const MEM1_SPAN: u32 = 0x0180_0000;

/// Where a hoisted group's span for one base register lies, as the entry checks found it.
struct RootSpan {
    /// The span's first byte relative to the group's footprint for the root.
    start: i32,
    /// The bank that holds the span (`%mem1` or `%mem2`) and the span's offset in it.
    bank: String,
    offset: String,
    /// The offset in the watched-page and copy-line maps, which list MEM1's pages and lines
    /// and then MEM2's: the MEM1 offset, or the MEM2 offset plus 0x0180_0000.
    linear: String,
    /// The physical address of the span.
    physical: String,
    /// Wii only: whether the span is in MEM2.
    in_mem2: Option<String>,
}

impl RootSpan {
    fn mem1(first: String) -> Self {
        Self {
            start: 0,
            bank: "%mem1".to_owned(),
            offset: first.clone(),
            linear: first.clone(),
            physical: first,
            in_mem2: None,
        }
    }
}

fn add_imm(f: &mut Func<'_>, value: &str, imm: i32) -> String {
    if imm == 0 {
        value.to_owned()
    } else {
        val!(f, "add i32 {value}, {imm}")
    }
}

fn uses_fp(ins: &Instruction) -> bool {
    match ins.op {
        Op::Float(_) => true,
        Op::Memory(op) => matches!(
            op.kind,
            TransferKind::Float(_) | TransferKind::Quantized { .. }
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const F1: u32 = 1 << 1;
    const F2: u32 = 1 << 2;
    const F10: u32 = 1 << 10;
    const F11: u32 = 1 << 11;

    /// `ps_sum0`/`ps_sum1 frD,frA,frC,frB`.
    fn ps_sum(lane: u8, d: u32, a: u32, c: u32, b: u32) -> u32 {
        let xo = 10 + u32::from(lane);
        (4 << 26) | (d << 21) | (a << 16) | (b << 11) | (c << 6) | (xo << 1)
    }

    fn ps_add(d: u32, a: u32, b: u32) -> u32 {
        (4 << 26) | (d << 21) | (a << 16) | (b << 11) | (21 << 1)
    }

    /// `lfs` (single) or `lfd` (wide) `frD,0(r1)`.
    fn load(single: bool, d: u32) -> u32 {
        ((if single { 48 } else { 50 }) << 26) | (d << 21) | (1 << 16)
    }

    fn float(word: u32) -> Float {
        match alchemii_ppc::lower(word) {
            Op::Float(op) => op,
            other => panic!("{word:#010x} lowers to {other:?}"),
        }
    }

    fn block(offset: u32, words: &[u32], fallthrough_target: Option<u8>) -> RegionBlock {
        RegionBlock {
            split_branch: false,
            split_fallthrough: false,
            offset,
            insns: words
                .iter()
                .map(|&word| Instruction {
                    word,
                    op: alchemii_ppc::lower(word),
                })
                .collect(),
            fast: true,
            branch_target: None,
            fallthrough_target,
        }
    }

    #[test]
    fn single_helpers_trim_only_arithmetic_nan_payloads() {
        let wide = 0xfff8_1234_5678_9abcu64 as i64;
        let single = 0xfff8_1234_4000_0000u64 as i64;
        for lane in 0..2 {
            for dst in [1, 2, 10, 11] {
                let word = ps_sum(lane, dst, 10, 1, 11);
                let op = float(word);
                let mask = single_helper_mask(op).unwrap();
                assert_eq!(wide & mask[lane as usize], single);
                assert_eq!(mask[1 - lane as usize], -1);
                assert_eq!(single_helper_mask(float(word | 1)), None);
                // Either A or B can supply a wide NaN to the sum.
                for proofs in [F1 | F10, F1 | F11] {
                    assert!(float_produces_single(op, proofs));
                    assert_ne!(single_arithmetic_inputs(op).unwrap() & !proofs, 0);
                }
            }
        }
        for opcode in [4, 59] {
            let word = (opcode << 26) | (2 << 21) | (10 << 16) | (11 << 11) | (21 << 1);
            let mask = single_helper_mask(float(word)).unwrap();
            assert_eq!(mask.map(|m| wide & m), [single; 2]);
        }
        let double_add = (63 << 26) | (2 << 21) | (10 << 16) | (11 << 11) | (21 << 1);
        assert_eq!(single_helper_mask(float(double_add)), None);
    }

    #[test]
    fn a_paired_sum_is_single_only_when_operand_c_is() {
        for lane in 0..2 {
            let op = float(ps_sum(lane, 2, 10, 1, 11));
            assert_eq!(op.op, FloatOp::Sum(lane));
            assert_eq!((op.dst, op.a, op.b, op.c), (2, 10, 11, 1));
            // The sum lane is rounded, but the copied lane is C's and C may be wide.
            assert!(!float_produces_single(op, F10 | F11));
            assert!(float_produces_single(op, F1 | F10 | F11));

            // The destination aliases C: the copied lane is the old C lane.
            let alias_c = float(ps_sum(lane, 1, 10, 1, 11));
            assert!(!float_produces_single(alias_c, F10 | F11));
            assert!(float_produces_single(alias_c, F1 | F10 | F11));

            // The destination aliases A or B but not C: C still decides.
            let alias_a = float(ps_sum(lane, 10, 10, 1, 11));
            assert!(!float_produces_single(alias_a, F10 | F11));
            let alias_b = float(ps_sum(lane, 11, 10, 1, 11));
            assert!(!float_produces_single(alias_b, F10 | F11));

            // All three operands the same register.
            let same = float(ps_sum(lane, 1, 1, 1, 1));
            assert!(!float_produces_single(same, 0));
            assert!(float_produces_single(same, F1));

            // The record form goes to the exact helper and proves nothing.
            let record = float(ps_sum(lane, 2, 10, 1, 11) | 1);
            assert!(record.record);
            assert!(!float_produces_single(record, F1 | F10 | F11));
        }
    }

    #[test]
    fn a_paired_sum_needs_proofs_only_for_the_lanes_it_adds() {
        for lane in 0..2 {
            let op = float(ps_sum(lane, 2, 10, 1, 11));
            assert_eq!(single_arithmetic_inputs(op), Some(F10 | F11));
            // A wide C is copied as raw bits, so single A and B still inline the sum.
            let mut plan = FprPlan::default();
            plan.kind[1] = FprKind::DoublePair;
            plan.kind[2] = FprKind::DoublePair;
            plan.kind[10] = FprKind::SinglePair;
            plan.kind[11] = FprKind::SinglePair;
            assert!(is_inline_play_float(op, &plan), "lane {lane}");
            // A wide added operand still needs a proof or the exact helper.
            plan.kind[10] = FprKind::DoublePair;
            assert!(!is_inline_play_float(op, &plan), "lane {lane}");
        }
    }

    #[test]
    fn a_paired_sum_in_a_block_keeps_the_proof_of_operand_c() {
        for lane in 0..2 {
            for c_single in [false, true] {
                let words = [load(c_single, 1), ps_sum(lane, 2, 10, 1, 11)];
                let out = transfer_block_singles(&block(0, &words, None), F10 | F11);
                assert_eq!(out & F1 != 0, c_single, "lane {lane}");
                assert_eq!(out & F2 != 0, c_single, "lane {lane}");
            }
            // C unknown on entry and not written in the block.
            let words = [ps_sum(lane, 2, 10, 1, 11)];
            let out = transfer_block_singles(&block(0, &words, None), F2 | F10 | F11);
            assert_eq!(out & F2, 0, "lane {lane}");
        }
    }

    #[test]
    fn a_call_even_to_a_preserving_callee_ends_incoming_single_proofs() {
        let callee = crate::emit::summary::FuncSummary {
            direct_callable: true,
            ..Default::default()
        };
        let link = Links {
            branch: Some(1 << crate::lift::PLAY_REGION_BLOCK_BITS),
            ..Default::default()
        };
        // bl .+4 just obtains the PC. A real bl returns through a call continuation.
        // Check both the explicit proof mask and the implicit SinglePair proof.
        for (only_single, branch, kind, expected) in [
            (false, 0x4800_0005, FprKind::DoublePair, F2),
            (false, 0x4800_0041, FprKind::DoublePair, 0),
            (true, 0x4800_0005, FprKind::SinglePair, F2),
            (true, 0x4800_0041, FprKind::DoublePair, 0),
        ] {
            let region = CompiledRegion {
                blocks: vec![
                    block(0, &[load(only_single, 2), load(true, 2), branch], Some(1)),
                    block(12, &[ps_add(5, 2, 2)], None),
                ],
                loops: Vec::new(),
                span_bytes: 16,
            };
            let plan = FprPlan::analyze_direct(
                &region,
                &[link, Links::default()],
                std::slice::from_ref(&callee),
            );
            assert_eq!(plan.kind[2], kind);
            let proofs = plan.must_single_in[1] | plan.single_pair_mask();
            assert_eq!(proofs & F2, expected);
        }
    }

    #[test]
    fn a_call_on_an_interior_entry_path_also_cuts_proofs_at_a_join() {
        // The branch from b0 skips b1. The direct driver can enter b1 separately,
        // in which case the caller may have supplied a wide value in f2.
        let mut first = block(0, &[load(true, 2), 0x4800_0008], None);
        first.branch_target = Some(2);
        let region = CompiledRegion {
            blocks: vec![
                first,
                block(8, &[0x4800_0041], Some(2)),
                block(12, &[ps_add(5, 2, 2)], None),
            ],
            loops: Vec::new(),
            span_bytes: 16,
        };
        let mut links = [Links::default(); 3];
        links[1].branch = Some(1 << crate::lift::PLAY_REGION_BLOCK_BITS);
        let callee = crate::emit::summary::FuncSummary {
            direct_callable: true,
            ..Default::default()
        };
        let plan = FprPlan::analyze_direct(&region, &links, &[callee]);
        assert_eq!(plan.kind[2], FprKind::DoublePair);
        assert_eq!(plan.must_single_in[2] & F2, 0);
    }

    #[test]
    fn a_call_returning_to_an_inline_cache_block_keeps_later_reads_live() {
        let dcbz = (31 << 26) | (3 << 11) | (1014 << 1);
        let mut cache = block(8, &[dcbz], Some(2));
        cache.fast = false;
        assert!(analysis::inline_cache(&cache).is_some());
        let region = CompiledRegion {
            blocks: vec![
                block(0, &[load(true, 2), 0x4800_0041], Some(1)),
                cache,
                block(12, &[ps_add(5, 2, 2)], None),
            ],
            loops: Vec::new(),
            span_bytes: 16,
        };
        let plan = FprPlan::analyze_direct(&region, &[Links::default(); 3], &[]);
        assert_eq!(plan.block_live_in[1] & F2, F2);
        assert_eq!(plan.kind[2], FprKind::DoublePair);
        assert_eq!(plan.must_single_in[2] & F2, 0);
    }

    #[test]
    fn a_paired_sum_carries_a_proof_to_the_next_block_only_when_operand_c_is_single() {
        for lane in 0..2 {
            for c_single in [false, true] {
                // lfd f2 keeps f2 wide in the plan; the later sum is what may prove it.
                let region = CompiledRegion {
                    blocks: vec![
                        block(
                            0,
                            &[
                                load(false, 2),
                                load(true, 10),
                                load(true, 11),
                                load(c_single, 1),
                                ps_sum(lane, 2, 10, 1, 11),
                            ],
                            Some(1),
                        ),
                        block(20, &[ps_add(5, 2, 12)], None),
                    ],
                    loops: Vec::new(),
                    span_bytes: 24,
                };
                let plan = FprPlan::analyze_direct(&region, &[], &[]);
                assert_eq!(plan.kind[2], FprKind::DoublePair);
                assert_eq!(
                    plan.must_single_in[1] & F2 != 0,
                    c_single,
                    "lane {lane}, C single {c_single}"
                );
            }
        }
    }
}
