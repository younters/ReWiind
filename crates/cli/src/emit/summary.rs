//! Whole-program call-graph register-effect summary and SCC analysis for Play Codegen v2
//! (spec 05 §10.3).
//!
//! Computes for every `CompiledRegion`:
//! - which GPRs, FPRs, CR, LR, CTR, XER, FP control regs, and GQRs the region and its
//!   transitive callees may read or write;
//! - whether the region can be invoked via the lean direct-call ABI `@alchemii_play_f{id}`;
//! - whether the region participates in a call-graph cycle (Tarjan SCC) and therefore
//!   needs a host stack depth check;
//! - whether the region is a small acyclic leaf eligible for LLVM inlining.

use super::{
    Links,
    analysis::{self, RegionLocals},
};
use crate::lift::{CompiledRegion, PLAY_REGION_BLOCK_BITS};
use alchemii_ppc::{FloatOp, Op, Special, Target, TransferKind};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FuncSummary {
    pub gpr_read: u32,
    pub gpr_write: u32,
    pub fpr_read: u32,
    pub fpr_write: u32,
    pub cr_read: bool,
    pub cr_write: bool,
    pub lr_read: bool,
    pub lr_write: bool,
    pub ctr_read: bool,
    pub ctr_write: bool,
    pub xer_read: bool,
    pub xer_write: bool,
    pub writes_fp_ctrl: bool,
    pub writes_gqr: u8,
    pub may_change_mem_mask: bool,
    pub has_indirect_or_slow: bool,
    pub is_leaf: bool,
    /// Whether the region makes any call, and its guest instructions in blocks reachable from
    /// block 0 (counters only; `insn_count` is all blocks).
    pub has_call: bool,
    pub reach_insns: usize,
    pub in_cycle: bool,
    pub direct_callable: bool,
    /// Whether direct calls may enter at any block (`enters_blocks`), not only the first.
    pub any_entry: bool,
    pub insn_count: usize,
    /// Why the effect sets are conservative, as `WHY_*` bits, including callees' reasons.
    /// Used only by the overhead counters.
    pub why: u8,
}

pub(crate) const WHY_SLOW: u8 = 1;
pub(crate) const WHY_TAIL: u8 = 2;
pub(crate) const WHY_UNRESOLVED: u8 = 4;
pub(crate) const WHY_NONDIRECT: u8 = 8;

impl FuncSummary {
    /// A region without a direct function that a direct function may run in place: one that
    /// makes no calls, so it adds at most its own host frame.
    pub fn runs_in_place(&self) -> bool {
        !self.direct_callable && !self.has_call
    }

    pub(super) fn set_conservative(&mut self) {
        self.gpr_read = u32::MAX;
        self.gpr_write = u32::MAX;
        self.fpr_read = u32::MAX;
        self.fpr_write = u32::MAX;
        self.cr_read = true;
        self.cr_write = true;
        self.lr_read = true;
        self.lr_write = true;
        self.ctr_read = true;
        self.ctr_write = true;
        self.xer_read = true;
        self.xer_write = true;
        self.writes_fp_ctrl = true;
        self.writes_gqr = 0xff;
        self.may_change_mem_mask = true;
        self.has_indirect_or_slow = true;
    }

    /// A path that never returns normally to a direct caller: it returns to dispatch first,
    /// after every frame has published its registers. It doesn't widen the effect sets.
    fn mark_opaque(&mut self, why: u8) {
        self.has_indirect_or_slow = true;
        self.why |= why;
    }

    fn merge_callee(&mut self, callee: &Self) -> bool {
        let before = self.clone();
        self.gpr_read |= callee.gpr_read;
        self.gpr_write |= callee.gpr_write;
        self.fpr_read |= callee.fpr_read;
        self.fpr_write |= callee.fpr_write;
        self.cr_read |= callee.cr_read;
        self.cr_write |= callee.cr_write;
        self.lr_read |= callee.lr_read;
        self.lr_write |= callee.lr_write;
        self.ctr_read |= callee.ctr_read;
        self.ctr_write |= callee.ctr_write;
        self.xer_read |= callee.xer_read;
        self.xer_write |= callee.xer_write;
        self.writes_fp_ctrl |= callee.writes_fp_ctrl;
        self.writes_gqr |= callee.writes_gqr;
        self.may_change_mem_mask |= callee.may_change_mem_mask;
        self.why |= callee.why;
        *self != before
    }
}

/// Whether a direct call may enter a region at any block: none of them is an entry that the
/// runtime's library routines may take.
pub(super) fn enters_blocks(links: &[Links]) -> bool {
    links.iter().all(|link| link.library_options == 0)
}

/// `runs_regions`: the backend's functions run a region without a direct function in place
/// (`FuncSummary::runs_in_place`) and go on after it, where others always unwind.
pub(crate) fn analyze(
    compiled: &[&CompiledRegion],
    links: &[Vec<Links>],
    runs_regions: bool,
) -> Vec<FuncSummary> {
    let n = compiled.len();
    let mut summaries = vec![FuncSummary::default(); n];
    let mut edges: Vec<Vec<usize>> = vec![Vec::new(); n];
    // Direct tail transfers return to this region's caller, so their effects are this
    // region's effects too. Calls also feed the cycle analysis; tails don't.
    let mut tails: Vec<Vec<usize>> = vec![Vec::new(); n];
    let region_of = |id: u32| {
        (id >> PLAY_REGION_BLOCK_BITS)
            .checked_sub(1)
            .map(|r| r as usize)
    };
    let block_mask = (1u32 << PLAY_REGION_BLOCK_BITS) - 1;

    // Pass 1: determine local effects and `direct_callable` eligibility for each region.
    for (i, region) in compiled.iter().enumerate() {
        let locals = RegionLocals::analyze(region);
        let region_links = &links[i];
        let mut s = FuncSummary {
            gpr_read: locals.gpr_used,
            gpr_write: locals.gpr_written,
            cr_read: locals.cr_used,
            cr_write: locals.cr_written,
            lr_read: locals.lr_used,
            lr_write: locals.lr_written,
            ctr_read: locals.ctr_used,
            ctr_write: locals.ctr_written,
            xer_read: locals.xer_used,
            xer_write: locals.xer_written,
            insn_count: region.instruction_count(),
            ..Default::default()
        };

        let has_idle_poll = region.blocks.iter().enumerate().any(|(idx, block)| {
            region_links[idx].idle_call
                || region_links[idx].idle_period != 0
                || region_links[idx].idle_leaf
                || (block.fast
                    && block.branch_target.map(usize::from) == Some(idx)
                    && analysis::idle_shape(&block.insns).is_none()
                    && analysis::fast_idle_loop(&block.insns).is_some())
        });
        let is_library_routine = region_links.first().is_some_and(|l| l.library_options != 0)
            && region.blocks.len() <= 3;

        let mut has_any_call = false;
        let mut has_slow_block = false;
        let mut has_external_tail = false;

        for (b_idx, block) in region.blocks.iter().enumerate() {
            if !analysis::uses_block_body(block) {
                has_slow_block = true;
                if analysis::inline_cache(block).is_some() {
                    // Its slow path unwinds; the inline path goes on like any block, so an
                    // external fallthrough is a tail transfer (checked below).
                    s.may_change_mem_mask = true;
                } else if matches!(
                    block.insns[0].op,
                    Op::ReturnFromInterrupt | Op::InstructionSync
                ) {
                    // `play_direct_rfi` goes on in whatever direct function holds the target,
                    // which can return normally to a direct caller.
                    s.set_conservative();
                    s.why |= WHY_SLOW;
                    continue;
                } else {
                    // A slow block records an abort and unwinds every direct frame.
                    s.mark_opaque(WHY_SLOW);
                    continue;
                }
            }
            for ins in &block.insns {
                match ins.op {
                    Op::Memory(op) => {
                        match op.kind {
                            TransferKind::Float(_) | TransferKind::Quantized { .. } => {
                                if op.store {
                                    s.fpr_read |= 1 << op.register;
                                } else {
                                    s.fpr_write |= 1 << op.register;
                                    s.fpr_read |= 1 << op.register;
                                }
                            }
                            TransferKind::FloatInteger => {
                                s.fpr_read |= 1 << op.register;
                            }
                            TransferKind::Multiple => {
                                let mask = !((1u32 << op.register).wrapping_sub(1));
                                if op.store {
                                    s.gpr_read |= mask;
                                } else {
                                    s.gpr_write |= mask;
                                }
                            }
                            _ => {}
                        }
                        if analysis::can_exit_for_device_access(op) {
                            s.may_change_mem_mask = true;
                        }
                    }
                    Op::Float(op) => match op.op {
                        FloatOp::Compare { .. } => {
                            s.fpr_read |= (1 << op.a) | (1 << op.b);
                        }
                        FloatOp::Convert(_)
                        | FloatOp::Round
                        | FloatOp::Reciprocal
                        | FloatOp::ReciprocalSqrt
                        | FloatOp::Move
                        | FloatOp::Abs
                        | FloatOp::Neg
                        | FloatOp::Nabs => {
                            s.fpr_read |= 1 << op.b;
                            s.fpr_write |= 1 << op.dst;
                        }
                        FloatOp::ReadStatus => {
                            s.fpr_write |= 1 << op.dst;
                        }
                        FloatOp::WriteStatus(_) => {
                            s.fpr_read |= 1 << op.b;
                            s.writes_fp_ctrl = true;
                        }
                        FloatOp::SetStatusBit(_)
                        | FloatOp::MoveStatusField
                        | FloatOp::StatusImmediate => {
                            s.writes_fp_ctrl = true;
                        }
                        FloatOp::Merge(_, _) | FloatOp::Add | FloatOp::Sub | FloatOp::Div => {
                            s.fpr_read |= (1 << op.a) | (1 << op.b);
                            s.fpr_write |= 1 << op.dst;
                        }
                        FloatOp::Mul | FloatOp::MulScalar(_) => {
                            s.fpr_read |= (1 << op.a) | (1 << op.c);
                            s.fpr_write |= 1 << op.dst;
                        }
                        FloatOp::Madd
                        | FloatOp::Msub
                        | FloatOp::Nmadd
                        | FloatOp::Nmsub
                        | FloatOp::MaddScalar(_)
                        | FloatOp::Sum(_)
                        | FloatOp::Select => {
                            s.fpr_read |= (1 << op.a) | (1 << op.b) | (1 << op.c);
                            s.fpr_write |= 1 << op.dst;
                        }
                    },
                    Op::Special {
                        special,
                        write: true,
                        ..
                    } => match special {
                        Special::Msr => {
                            s.writes_fp_ctrl = true;
                            s.may_change_mem_mask = true;
                        }
                        Special::Spr(spr @ 912..=919) => {
                            s.writes_gqr |= 1 << (spr - 912);
                        }
                        Special::Spr(920) => {
                            s.writes_fp_ctrl = true;
                        }
                        _ => {}
                    },
                    Op::Branch(branch) => {
                        if branch.link && !matches!(branch.target, Target::Relative(4)) {
                            has_any_call = true;
                            if let Target::Relative(_) = branch.target
                                && let Some(id) = region_links[b_idx].branch
                                && id >= (1u32 << PLAY_REGION_BLOCK_BITS)
                                && ((id & block_mask) == 0
                                    || region_of(id)
                                        .and_then(|region| links.get(region))
                                        .is_some_and(|links| enters_blocks(links)))
                            {
                                let callee = ((id >> PLAY_REGION_BLOCK_BITS) - 1) as usize;
                                if callee < n {
                                    edges[i].push(callee);
                                } else {
                                    s.mark_opaque(WHY_UNRESOLVED);
                                }
                            } else if matches!(branch.target, Target::Count | Target::Link)
                                || region_links[b_idx].branch.is_none()
                            {
                                // Any direct function can run behind a call through LR or CTR,
                                // or to code the translation has no link to.
                                s.set_conservative();
                                s.why |= WHY_UNRESOLVED;
                            } else {
                                // Other static calls without a direct callee unwind.
                                s.mark_opaque(WHY_UNRESOLVED);
                            }
                        } else if !branch.link
                            && block.branch_target.is_none()
                            && !matches!(branch.target, Target::Link)
                        {
                            // Tail branch or indirect branch out of region. Only a
                            // resolved direct target continues without unwinding.
                            has_external_tail = true;
                            s.mark_opaque(WHY_TAIL);
                            if matches!(branch.target, Target::Count | Target::Absolute(_)) {
                                // The target is looked up. Any direct function can run behind it and return to this
                                // region's caller.
                                s.set_conservative();
                            }
                            if let Some(callee) = region_links[b_idx].branch.and_then(region_of)
                                && callee < n
                            {
                                tails[i].push(callee);
                            }
                        }
                    }
                    _ => {}
                }
            }
            if block.fallthrough_target.is_none()
                && !matches!(block.insns.last().map(|i| &i.op), Some(Op::Branch(b)) if !b.link && b.options & 20 == 20)
            {
                has_external_tail = true;
                s.mark_opaque(WHY_TAIL);
                if let Some(callee) = region_links[b_idx].fallthrough.and_then(region_of)
                    && callee < n
                {
                    tails[i].push(callee);
                }
            }
        }

        // A leaf that only reads LR on `blr` doesn't need the caller to store LR into `%m.lr`
        // if it never moves LR to a GPR or modifies LR!
        if !has_any_call && !s.has_indirect_or_slow && !s.lr_write {
            let reads_lr_explicitly = region.blocks.iter().any(|b| {
                b.insns.iter().any(|ins| {
                    matches!(
                        ins.op,
                        Op::Special {
                            special: Special::Spr(8),
                            write: false,
                            ..
                        }
                    )
                })
            });
            if !reads_lr_explicitly {
                s.lr_read = false;
            }
        }

        s.has_call = has_any_call;
        s.reach_insns = reachable_instructions(region);
        s.is_leaf =
            !has_any_call && !has_slow_block && !has_external_tail && !s.has_indirect_or_slow;
        s.any_entry = enters_blocks(region_links);
        s.direct_callable = !region.blocks.is_empty()
            && analysis::uses_block_body(&region.blocks[0])
            && !(is_library_routine && !has_any_call)
            && !has_idle_poll;
        summaries[i] = s;
    }

    // Drop edges to non-direct-callable targets: calls and tails to them unwind.
    if runs_regions {
        for i in 0..n {
            let outside = links[i]
                .iter()
                .flat_map(|link| [link.branch, link.fallthrough])
                .flatten()
                .filter_map(region_of)
                .any(|callee| callee < n && summaries[callee].runs_in_place());
            if outside {
                summaries[i].set_conservative();
                summaries[i].why |= WHY_NONDIRECT;
            }
        }
    }
    for i in 0..n {
        let mut kept = Vec::new();
        for &callee in &edges[i] {
            if summaries[callee].direct_callable {
                kept.push(callee);
            } else {
                summaries[i].mark_opaque(WHY_NONDIRECT);
            }
        }
        kept.sort_unstable();
        kept.dedup();
        edges[i] = kept;
        tails[i].retain(|&callee| summaries[callee].direct_callable);
        tails[i].sort_unstable();
        tails[i].dedup();
    }

    // Pass 2: fixed-point propagation of callee read/write sets into callers.
    let mut changed = true;
    while changed {
        changed = false;
        for i in 0..n {
            for &callee in edges[i].iter().chain(&tails[i]) {
                if callee == i {
                    continue;
                }
                let callee_summary = summaries[callee].clone();
                if summaries[i].merge_callee(&callee_summary) {
                    changed = true;
                }
            }
        }
    }

    // Pass 3: Tarjan's SCC algorithm to identify recursive/cyclic call chains.
    mark_cycles(&edges, &mut summaries);
    summaries
}

/// Guest instructions in the blocks reachable from block 0 through in-region branches and
/// fallthroughs.
fn reachable_instructions(region: &CompiledRegion) -> usize {
    let mut seen = vec![false; region.blocks.len()];
    let mut work = vec![0usize];
    let mut total = 0;
    while let Some(index) = work.pop() {
        if index >= seen.len() || std::mem::replace(&mut seen[index], true) {
            continue;
        }
        let block = &region.blocks[index];
        total += block.insns.len();
        work.extend(block.branch_target.map(usize::from));
        work.extend(block.fallthrough_target.map(usize::from));
    }
    total
}

fn mark_cycles(edges: &[Vec<usize>], summaries: &mut [FuncSummary]) {
    let n = edges.len();
    let mut index = 0u32;
    let mut indices = vec![u32::MAX; n];
    let mut lowlink = vec![0u32; n];
    let mut on_stack = vec![false; n];
    let mut stack = Vec::new();

    // Iterative Tarjan's SCC so deep call graphs never overflow the compiler's Rust stack.
    let mut call_stack: Vec<(usize, usize)> = Vec::new();
    for start in 0..n {
        if indices[start] != u32::MAX {
            continue;
        }
        indices[start] = index;
        lowlink[start] = index;
        index += 1;
        stack.push(start);
        on_stack[start] = true;
        call_stack.push((start, 0));

        while let Some((v, next_edge)) = call_stack.last_mut() {
            let v = *v;
            if *next_edge < edges[v].len() {
                let w = edges[v][*next_edge];
                *next_edge += 1;
                if indices[w] == u32::MAX {
                    indices[w] = index;
                    lowlink[w] = index;
                    index += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    call_stack.push((w, 0));
                } else if on_stack[w] {
                    lowlink[v] = lowlink[v].min(indices[w]);
                }
            } else {
                call_stack.pop();
                if lowlink[v] == indices[v] {
                    let mut component = Vec::new();
                    while let Some(w) = stack.pop() {
                        on_stack[w] = false;
                        component.push(w);
                        if w == v {
                            break;
                        }
                    }
                    let cyclic =
                        component.len() > 1 || (component.len() == 1 && edges[v].contains(&v));
                    if cyclic {
                        for node in component {
                            summaries[node].in_cycle = true;
                        }
                    }
                }
                if let Some((parent, _)) = call_stack.last() {
                    lowlink[*parent] = lowlink[*parent].min(lowlink[v]);
                }
            }
        }
    }

    for s in summaries.iter_mut() {
        if s.has_indirect_or_slow {
            s.in_cycle = true;
        }
    }
}
