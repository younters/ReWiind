//! Direct Play regions (spec 05g §4). The countdown describes the beginning
//! of the block until its last instruction succeeds. Full-tier loops keep integer
//! registers in Wasm locals across iterations, and small looping regions throughout.
use super::{
    loops::{LoopPlan, Test, plan_loop},
    residency::{block_int_masks, float_arithmetic_inline, single_arithmetic_inputs, switch_cases},
    *,
};
use crate::emit::wasm::{
    Function, I32, I64, ObjectBuilder, Play,
    play_targets::{ACCESS, DIRECT, DRIVE, MASK, PAIRS, compact_accesses},
};
use crate::lift::PLAY_REGION_BLOCK_BITS as BITS;
use alchemii_ppc::{MSR_EE, MSR_RI};
use alchemii_runtime::region_abi::{PLAY_SERVICE_EDGE, PlayUnwind as Cause};
use std::{collections::HashMap, ops::Range};

pub(super) const CD: u32 = 2;
pub(super) const BASE: u32 = 3;
const EXPECTED: u32 = 4;
const DEPTH: u32 = 5;
/// The most blocks a loop with inner branches may have to be emitted as one Wasm loop.
const MAX_LOOP_BLOCKS: usize = 17;

pub(in crate::emit::wasm) struct Shard<'a> {
    pub(in crate::emit::wasm) play: Play<'a>,
    compiled: &'a [&'a CompiledRegion],
    all_links: &'a [Vec<Links>],
    pub(in crate::emit::wasm) slots: HashMap<usize, usize>,
    functions: HashMap<usize, Function>,
    signature: u32,
    table: SymIdx,
    drive: Function,
    indirect: Function,
    tail_lookup: Function,
    call_lookup: Function,
    resume: Function,
    unwind: Function,
    abort: Function,
    block_service: Function,
    service: Function,
    sync: Function,
    enter: Function,
    mtmsr: Function,
    time_base: Function,
    quantized_single: Function,
    fma_fixup: Function,
    rsqrte_odd: Function,
    check_singles: Function,
    pub(super) load_cold: Function,
    pub(super) store_cold: Function,
    rfi: Function,
    rfi_enter: Function,
    copy_loop: Function,
    run_region: Function,
    compact: Compact,
}

/// Byte-swap each 32-bit lane: one instruction (`rev32`) where the engine recognises it.
const SWAP_WORDS: [u8; 16] = [3, 2, 1, 0, 7, 6, 5, 4, 11, 10, 9, 8, 15, 14, 13, 12];

/// What the region's shared exit does with the recorded cause. Other values are abort kinds.
const EXIT_UNWIND: i32 = -1;
/// A callee already recorded why it stopped.
const EXIT_UNWOUND: i32 = -2;

struct Compact {
    call: Function,
    call_at: Function,
    memory: HashMap<(TransferKind, bool), Function>,
    /// The paired load and store.
    pairs: [Function; 2],
}

impl<'a> Shard<'a> {
    pub(in crate::emit::wasm) fn declare(
        obj: &mut ObjectBuilder,
        play: Play<'a>,
        range: Range<usize>,
        compiled: &'a [&'a CompiledRegion],
        links: &'a [Vec<Links>],
    ) -> Self {
        let mut functions = HashMap::new();
        // Encounter order, never hash iteration order, determines the import indices.
        for link in links[range.clone()].iter().flatten() {
            for edge in [link.branch, link.fallthrough].into_iter().flatten() {
                let id = (edge >> BITS) as usize;
                if id != 0 && !range.contains(&(id - 1)) && play.summaries[id - 1].direct_callable {
                    functions.entry(id).or_insert_with(|| {
                        obj.import_func(&format!("alchemii_play_f{id}"), DIRECT, &[I32])
                    });
                }
            }
        }
        let compact = Compact {
            call: obj.import_func("play_compact_call", &[I32; 6], &[I32]),
            call_at: obj.import_func("play_compact_call_at", &[I32; 8], &[I32]),
            memory: compact_accesses()
                .map(|(name, kind, store)| ((kind, store), obj.import_func(&name, ACCESS, &[I32])))
                .collect(),
            pairs: PAIRS.map(|(name, params)| obj.import_func(name, params, &[I32])),
        };
        Self {
            play,
            compiled,
            all_links: links,
            slots: HashMap::new(),
            functions,
            compact,
            signature: obj.intern_type(DIRECT, &[I32]),
            table: obj.indirect_table_sym(),
            drive: obj.import_func("alchemii_play_drive", DRIVE, &[I32]),
            indirect: obj.import_func("alchemii_play_indirect", &[I32, I32], &[I32]),
            tail_lookup: obj.import_func("alchemii_play_tail_lookup", &[I32; 5], &[I32]),
            call_lookup: obj.import_func("alchemii_play_call_lookup", &[I32; 5], &[I32]),
            resume: obj.import_func("alchemii_play_resume", &[I32, I32], &[I32, I32]),
            unwind: obj.import_func("alchemii_play_unwind", &[I32; 5], &[I32]),
            abort: obj.import_func("alchemii_play_abort", &[I32; 6], &[I32]),
            block_service: obj.import_func(
                "pprt_play_block_service",
                &[I32, I32, I64, I32, I32, I32],
                &[I32],
            ),
            service: obj.import_func("pprt_play_service", &[I32, I32, I64, I32, I32], &[I32]),
            sync: obj.import_func("pprt_play_sync_exit", &[I32, I32], &[]),
            enter: obj.import_func("pprt_play_enter_slice", &[I32, I64], &[I32]),
            mtmsr: obj.import_func("pprt_play_mtmsr_ee", &[I32, I32, I32, I64], &[I32]),
            quantized_single: obj.import_func("alchemii_play_quantized_single", &[I64], &[I32]),
            fma_fixup: obj.import_func(
                "alchemii_play_fma_fixup",
                &[ValType::V128; 3],
                &[ValType::V128],
            ),
            rsqrte_odd: obj.import_func("alchemii_play_rsqrte_odd", &[I64, I64], &[I32]),
            check_singles: obj.import_func("alchemii_play_check_singles", &[I32, I32], &[I32]),
            load_cold: obj.import_func("alchemii_play_load_cold", &[I32; 5], &[I32, I64]),
            store_cold: obj.import_func(
                "alchemii_play_store_cold",
                &[I32, I32, I64, I32, I32, I32, I32],
                &[I32],
            ),
            time_base: obj.import_func("pprt_play_time_base", &[I32; 3], &[I64]),
            rfi: obj.import_func("pprt_play_rfi", &[I32, I32, I64, I32, I32], &[I32]),
            rfi_enter: obj.import_func("pprt_play_rfi_enter", &[I32, I64, I32, I32], &[I32]),
            copy_loop: obj.import_func("pprt_play_copy_loop", &[I32; 4], &[I32]),
            run_region: obj.import_func("pprt_play_run_region", &[I32; 5], &[I32]),
        }
    }
    /// Whether the dispatch id names a region that this backend's functions run through the
    /// runtime, because it has no direct function.
    fn runs_in_place(&self, id: u32) -> bool {
        ((id >> BITS) as usize)
            .checked_sub(1)
            .and_then(|index| self.play.summaries.get(index))
            .is_some_and(|summary| summary.runs_in_place())
    }

    /// One block of integer work and plain integer loads and stores, with no branches or LR
    /// writes before the final `blr`. An access that cannot finish in place aborts exactly
    /// as in the leaf's own function. The call and the final blr still count as guest
    /// transfers.
    fn pure_leaf_insns(&self, edge: u32) -> Option<&'a [Instruction]> {
        if edge & MASK != 0 {
            return None;
        }
        let idx = ((edge >> BITS) as usize).checked_sub(1)?;
        if !self.play.summaries[idx].direct_callable || self.all_links[idx][0].library_options != 0
        {
            return None;
        }
        let block = self.compiled[idx].blocks.first()?;
        let (last, body) = block.insns.split_last()?;
        (body.len() < 16
            && analysis::uses_block_body(block)
            && matches!(
                last.op,
                Op::Branch(Branch {
                    target: Target::Link,
                    link: false,
                    options: 20,
                    ..
                })
            )
            && body.iter().all(|i| {
                matches!(
                    i.op,
                    Op::Noop { supervisor: false }
                        | Op::Assign(_)
                        | Op::Rotate { .. }
                        | Op::Compare { .. }
                        | Op::CrBit { .. }
                        | Op::CrField { .. }
                ) || matches!(i.op, Op::Memory(op) if inline_access(op))
            }))
        .then_some(body)
    }

    /// Whether the leaves that a full-tier region runs itself load or store memory.
    pub(super) fn inlined_accesses(
        &self,
        region: &CompiledRegion,
        links: &[Links],
    ) -> (bool, bool) {
        region
            .blocks
            .iter()
            .zip(links)
            .filter(|(block, _)| analysis::uses_block_body(block))
            .filter_map(|(block, link)| match block.insns.last()?.op {
                Op::Branch(br) if br.link => self.inlined_leaf(br, *link),
                _ => None,
            })
            .flatten()
            .fold((false, false), |found, ins| match ins.op {
                Op::Memory(op) => (true, found.1 | op.store),
                _ => found,
            })
    }

    /// The body of the leaf that a full-tier caller runs itself at this call, and its edge.
    pub(super) fn inlined_leaf(&self, br: Branch, link: Links) -> Option<&'a [Instruction]> {
        matches!(br.target, Target::Relative(_))
            .then_some(link.branch)?
            .filter(|id| id & MASK == 0)
            .and_then(|edge| self.pure_leaf_insns(edge))
    }

    pub(in crate::emit::wasm) fn define_functions(
        &mut self,
        obj: &mut ObjectBuilder,
        range: Range<usize>,
    ) {
        for i in range {
            if self.play.summaries[i].direct_callable {
                let id = i + 1;
                let (slot, sym, idx) = obj.declare_defined_func_hidden(
                    &format!("alchemii_play_f{id}"),
                    DIRECT,
                    &[I32],
                );
                self.slots.insert(id, slot);
                self.functions.insert(id, (sym, idx));
            }
        }
    }

    pub(in crate::emit::wasm) fn trampoline(
        &self,
        id: usize,
        region: &CompiledRegion,
        offsets: Option<(SymIdx, i32)>,
        lay: &Layout,
        imports: &Imports,
    ) -> FuncBody {
        let mut f = FuncBody::new(4);
        let base = f.alloc_local(I32);
        f.block(BlockType::Empty);
        if offsets.is_some() {
            f.local_get(P_ENTRY);
            f.i32_const(region.blocks.len() as i32);
            f.i32_ge_u();
            f.br_if(0);
        }
        f.local_get(P_M);
        f.i32_load(2, lay.pc);
        if let Some(offsets) = offsets {
            entry_offset(&mut f, offsets);
            f.i32_sub();
        }
        f.local_set(base);
        f.local_get(P_M);
        f.i32_load8_u(0, lay.entry_check_needed);
        f.if_(BlockType::Empty);
        f.cold();
        f.args(&[P_M, base, base]);
        f.i32_const(region.span_bytes.saturating_sub(4) as i32);
        f.i32_add();
        f.i32_const(id as i32);
        f.local_get(P_ENTRY);
        f.invoke(imports.verify_region_entry);
        f.i32_eqz();
        f.if_(BlockType::Empty);
        f.args(&[P_M, P_DEADLINE]);
        f.invoke(imports.boundary_step);
        f.br(2);
        f.end();
        f.end();
        f.local_get(P_M);
        f.i32_const_table_index(self.functions[&id].0);
        f.args(&[P_ENTRY, base, P_DEADLINE, P_DEPTH]);
        f.invoke(self.drive);
        f.return_();
        f.end();
        f.i32_const(0);
        f
    }
}

/// A transfer that a leaf's caller may make for it: one aligned-or-not integer of up to a
/// word, without a base update.
fn inline_access(op: Transfer) -> bool {
    !op.update
        && matches!(
            op.kind,
            TransferKind::Unsigned(1 | 2 | 4) | TransferKind::SignedHalf
        )
}

fn entry_offset(f: &mut FuncBody, (sym, addend): (SymIdx, i32)) {
    f.i32_const_memory_addr(sym, addend);
    f.local_get(P_ENTRY);
    f.i32_const(2);
    f.i32_shl();
    f.i32_add();
    f.i32_load(2, 0);
}

impl<'a> Lowerer<'a> {
    fn direct(&self) -> &'a Shard<'a> {
        self.shard.expect("direct Play function")
    }
    fn compact_helpers(&self) -> &'a Compact {
        &self.direct().compact
    }
    pub(super) fn compact_pair(&self, store: bool) -> Function {
        self.compact_helpers().pairs[usize::from(store)]
    }
    // Compact functions keep all guest registers in Machine. The shared
    // helper can therefore commit the result, update RA and report a precise
    // partial-block exit without a site-local copy of any of those paths.
    pub(super) fn compact_access(&mut self, cx: &Cx, op: Transfer, offset: usize) {
        if !self.compact {
            // The helper finds a stored value in `Machine`. A load it completes before it
            // stops must not be overwritten by a pending older value.
            let r = op.register;
            if !matches!(op.kind, TransferKind::Float(_)) {
                let pending = self.regs.pending & (1u64 << r);
                self.store_reg_mask(pending);
                self.regs.pending &= !pending;
            }
        }
        let helper = self.compact_helpers().memory[&(op.kind, op.store)];
        self.f.local_get(P_M);
        self.push_address(op.address);
        self.f.local_get(CD);
        self.push_pc(cx.off);
        self.f.i32_const(((cx.total << 16) | offset) as i32);
        self.f.local_get(DEPTH);
        self.f.i32_const(i32::from(op.register));
        let update = op.address.base.filter(|_| op.update).map_or(-1, i32::from);
        self.f.i32_const(update);
        self.f.invoke(helper);
        if self.compact {
            self.f.br_if_rare(self.f.rel_depth(self.d_abort));
        } else {
            self.f.if_(BlockType::Empty);
            self.f.cold();
            self.f.i32_const(EXIT_UNWOUND); // helper already recorded the abort
            self.f.local_set(self.loc.tmp_i32_c);
            self.leave();
            self.f.end();
            // Full-tier windows cache GPRs across the join.
            debug_assert!(!op.update);
            if !op.store {
                // The helper wrote `Machine`. The next use reloads the local.
                if matches!(op.kind, TransferKind::Float(_)) {
                    self.forget_fprs(1u32 << op.register);
                } else {
                    self.known[usize::from(op.register)] = None;
                    self.regs.valid &= !(1u64 << op.register);
                }
            }
            self.play_reload_mem_and_dsp();
        }
    }

    pub(super) fn play_memory_setup(&mut self, has_store: bool) {
        self.mload_ptr(self.lay.mem1);
        self.f.local_set(self.loc.mem1);

        if has_store {
            self.mload_ptr(self.lay.watched1);
            self.f.local_set(self.loc.watched1);
            self.has_watched_setup = true;
            if self.loc.dsp_dirty.is_none() {
                self.loc.dsp_dirty = Some(self.f.alloc_local(I32));
            }
        }
        if self.wii {
            self.mload_ptr(self.lay.mem2);
            self.f.local_set(self.loc.mem2);
            if has_store {
                self.mload_ptr(self.lay.watched2);
                self.f.local_set(self.loc.watched2);
            }
        }
        self.has_mem_setup = true;
        self.play_reload_controls();
    }

    pub(super) fn play_reload_mem_mask(&mut self) {
        if self.has_mem_setup {
            self.mload_i8(self.lay.fast_mem_mask);
            self.f.i32_const((!self.lay.fifo_mapped) as i32);
            self.f.i32_and();
            self.f.local_set(self.loc.mem_mask);
            self.close_pointers();
        }
    }

    pub(super) fn play_reload_mem_and_dsp(&mut self) {
        self.play_reload_mem_mask();
        if self.has_mem_setup
            && let Some(loc) = self.loc.dsp_dirty
        {
            self.mload_i64(self.lay.dsp_dirty);
            self.f.i64_const(0);
            self.f.i64_ne();
            self.f.local_set(loc);
        }
    }

    pub(super) fn play_reload_controls(&mut self) {
        self.play_reload_mem_and_dsp();
        if let Some(loc) = self.loc.hid2_pse {
            self.mload_i32(self.lay.spr + 4 * 920);
            self.f.i32_const(HID2_PSE as i32);
            self.f.i32_and();
            self.f.local_set(loc);
        }
    }

    fn deadline(&mut self) {
        self.mload_i64(self.direct().play.config.play_lay.deadline);
    }

    /// Bring the registers to the state every block of the region starts with.
    pub(super) fn match_targets(&mut self, targets: &[usize]) {
        for &target in targets {
            debug_assert_eq!(
                self.proven_at(target) & !self.regs.proven_single,
                0,
                "edge without its single proofs"
            );
        }
        self.publish_unheld();
        self.load_regs(self.held.valid & !self.regs.valid);
    }

    /// Publish every pending register that the region does not hold across its blocks.
    fn publish_unheld(&mut self) {
        let store = self.regs.pending & !self.held.pending;
        self.store_reg_mask(store);
        self.regs.pending &= !store;
    }

    /// Hold every integer register of a small looping region in its local throughout, and
    /// treat each one it writes as pending. Calls would make every block publish and reload
    /// them, and a large region would keep them live past too many cold paths.
    fn hold_for_region(&mut self, blocks: &[RegionBlock]) {
        let loops = blocks
            .iter()
            .enumerate()
            .any(|(index, b)| b.branch_target.is_some_and(|t| usize::from(t) <= index));
        let gives_up = blocks
            .iter()
            .flat_map(|b| &b.insns)
            .any(|ins| match ins.op {
                Op::Branch(br) => br.link && br.target != Target::Relative(4),
                Op::Memory(op) => op.kind == TransferKind::Multiple,
                _ => false,
            });
        if self.compact || !(2..=12).contains(&blocks.len()) || !loops || gives_up {
            return;
        }
        let (read, written) = blocks
            .iter()
            .map(block_int_masks)
            .fold((0, 0), |sum, masks| (sum.0 | masks.0, sum.1 | masks.1));
        if (read | written).count_ones() <= 16 {
            self.load_regs(read | written);
            self.held = RegState {
                valid: self.regs.valid,
                pending: self.regs.valid & written,
                ..RegState::default()
            };
        }
    }

    /// Publish every pending register and leave through the region's shared exit.
    fn leave(&mut self) {
        self.store_pending();
        self.f.br(self.f.rel_depth(self.d_abort));
    }

    /// Service may have run guest code or changed registers from outside, so nothing it
    /// returns to is proven (spec 05 §10.3). Confirm what the code at `offset` relies on, or
    /// go back to dispatch. Every register is in `Machine` here.
    fn confirm_singles(&mut self, mask: u32, offset: u32) {
        if mask == 0 {
            return;
        }
        self.f.local_get(P_M);
        if self.lay.fpr != 0 {
            self.f.i32_const(self.lay.fpr as i32);
            self.f.i32_add();
        }
        self.f.i32_const(mask as i32);
        self.f.invoke(self.direct().check_singles);
        self.f.i32_eqz();
        self.f.if_(BlockType::Empty);
        self.push_pc(offset);
        self.f.local_set(self.loc.exit_target);
        self.unwind(Cause::Service);
        self.f.end();
    }

    fn unwind(&mut self, cause: Cause) {
        self.f.cold();
        if self.play_abort_trampoline {
            self.f.i32_const(cause as i32);
            self.f.local_set(self.loc.tmp_i32_a);
            self.f.i32_const(EXIT_UNWIND);
            self.f.local_set(self.loc.tmp_i32_c);
            self.leave();
            return;
        }
        self.store_pending();
        self.f.args(&[P_M, CD, self.loc.exit_target]);
        self.f.i32_const(cause as i32);
        self.f.local_get(DEPTH);
        self.f.invoke(self.direct().unwind);
        self.f.return_();
    }

    // Runtime service already synchronized time and PC on this path.
    fn stop(&mut self, cause: Cause) {
        self.f.cold();
        let off = self.direct().play.config.play_lay.unwinds + 8 * cause as u32;
        self.f.local_get(DEPTH);
        self.f.if_(BlockType::Empty);
        self.mstore_i64_val(off, |s| {
            s.mload_i64(off);
            s.f.i64_const(1);
            s.f.i64_add();
        });
        self.f.end();
        self.ret_const(i32::MIN);
    }

    pub(super) fn play_abort(&mut self, cx: &Cx, completed: usize, kind: u32) {
        self.record_abort(cx.off, ((cx.total as u32) << 16) | completed as u32, kind);
    }

    /// For a slow instruction (kind 2) the info word is the instruction
    /// itself. Other aborts pack the block length and retired prefix.
    fn record_abort(&mut self, off: u32, info: u32, kind: u32) {
        self.f.cold();
        if self.play_abort_trampoline {
            self.push_pc(off);
            self.f.local_set(self.loc.tmp_i32_a);
            self.f.i32_const(info as i32);
            self.f.local_set(self.loc.tmp_i32_b);
            self.f.i32_const(kind as i32);
            self.f.local_set(self.loc.tmp_i32_c);
            self.leave();
            return;
        }
        self.store_pending();
        self.f.args(&[P_M, CD]);
        self.push_pc(off);
        self.f.i32_const(info as i32);
        self.f.i32_const(kind as i32);
        self.f.local_get(DEPTH);
        self.f.invoke(self.direct().abort);
        self.f.return_();
    }

    fn check_continuation(&mut self, offset: u32) {
        self.mload_i32(self.direct().play.config.play_lay.stale);
        self.mload_i8(self.lay.entry_check_needed);
        self.f.i32_or();
        self.f.if_(BlockType::Empty);
        self.push_pc(offset);
        self.f.local_set(self.loc.exit_target);
        self.unwind(Cause::Invalidation);
        self.f.end();
    }

    fn service(&mut self, cycles: i32, flags: u32, cause: Cause) {
        self.f.cold();
        self.store_pending();

        self.f.args(&[P_M, CD]);
        self.deadline();
        self.f.local_get(self.loc.exit_target);
        self.f.i32_const(cycles);
        self.f.i32_const(flags as i32);
        self.f.invoke(self.direct().block_service);
        self.f.local_tee(CD);
        self.f.i32_const(i32::MIN);
        self.f.i32_eq();
        self.f.if_(BlockType::Empty);
        self.stop(cause);
        self.f.end();
        self.play_reload_controls();
    }

    pub(super) fn play_body(
        &mut self,
        region: &CompiledRegion,
        links: &[Links],
        offsets: Option<(SymIdx, i32)>,
        single_checks: Option<(SymIdx, i32)>,
        plan: Option<&SinglePlan>,
    ) {
        self.f.local_get(DEPTH);
        self.f
            .i32_const(alchemii_runtime::WASM_PLAY_CALL_DEPTH as i32);
        self.f.i32_ge_u();
        self.f.if_(BlockType::Empty);
        if self.direct().play.config.warm_profile {
            // The profile warmer never supplies a Machine.
            self.f.local_get(DEPTH);
            self.f.i32_const(-1);
            self.f.i32_eq();
            self.f.if_(BlockType::Empty);
            self.ret_const(0);
            self.f.end();
        }
        self.f.local_get(BASE);
        if let Some(offsets) = offsets {
            entry_offset(&mut self.f, offsets);
            self.f.i32_add();
        }
        self.f.local_set(self.loc.exit_target);
        self.unwind(Cause::Depth);
        self.f.end();

        let blocks = &region.blocks;
        // Interior entries carrying proven-single expectations must confirm all
        // 64 bits of each expected register before entering (spec 05 §10.3).
        if let (Some(sc), Some(offsets)) = (single_checks, offsets) {
            self.f.local_get(P_ENTRY);
            self.f.if_(BlockType::Empty);
            self.f.local_get(P_ENTRY);
            self.f.i32_const(blocks.len() as i32);
            self.f.i32_lt_u();
            self.f.if_(BlockType::Empty);
            self.f.i32_const_memory_addr(sc.0, sc.1);
            self.f.local_get(P_ENTRY);
            self.f.i32_const(3);
            self.f.i32_shl();
            self.f.i32_add();
            self.f.local_tee(self.loc.tmp_i32_a);
            self.f.i32_load(2, 0);
            self.f.local_tee(self.loc.tmp_i32_b);
            self.f.if_(BlockType::Empty);
            self.f.local_get(P_M);
            if self.lay.fpr != 0 {
                self.f.i32_const(self.lay.fpr as i32);
                self.f.i32_add();
            }
            self.f.local_get(self.loc.tmp_i32_b);
            self.f.invoke(self.direct().check_singles);
            self.f.i32_eqz();
            self.f.if_(BlockType::Empty);
            self.f.local_get(P_M);
            self.f.local_get(CD);
            self.f.local_get(BASE);
            entry_offset(&mut self.f, offsets);
            self.f.i32_add();
            self.f.local_get(self.loc.tmp_i32_a);
            self.f.i32_load(2, 4);
            self.f.i32_const(0);
            self.f.local_get(DEPTH);
            self.f.invoke(self.direct().abort);
            self.f.return_();
            self.f.end();
            self.f.end();
            self.f.end();
            self.f.end();
        }
        let has_dcbz = blocks
            .iter()
            .any(|b| analysis::inline_cache(b).is_some_and(|(k, _)| k == Cache::Zero));
        // Same region predicate as LLVM FprPlan::uses_ps. Even scalar
        // single transfers use the second lane when PSE is enabled.
        self.play_requires_pse = blocks
            .iter()
            .filter(|b| analysis::uses_block_body(b))
            .flat_map(|b| &b.insns)
            .any(|ins| match ins.op {
                Op::Memory(op) => matches!(
                    op.kind,
                    TransferKind::Float(4) | TransferKind::Quantized { .. }
                ),
                Op::Float(op) => op.precision != Precision::Double,
                _ => false,
            });
        if self.play_requires_pse && !self.compact {
            let loc = self.f.alloc_local(I32);
            self.loc.hid2_pse = Some(loc);
            if !self.reg_locals.has_memory && !has_dcbz {
                self.mload_i32(self.lay.spr + 4 * 920);
                self.f.i32_const(HID2_PSE as i32);
                self.f.i32_and();
                self.f.local_set(loc);
            }
        }
        let leaf_store = !self.compact && self.direct().inlined_accesses(region, links).1;
        if (!self.compact && self.reg_locals.has_memory) || has_dcbz {
            let has_store = has_dcbz
                || leaf_store
                || blocks
                    .iter()
                    .flat_map(|b| &b.insns)
                    .any(|i| matches!(i.op, Op::Memory(op) if op.store));
            self.play_memory_setup(has_store);
        }
        self.fpr_resident = !self.compact;
        // Only a transfer to the same or an earlier block needs the dispatch loop. Without
        // one, the region is a straight chain of blocks that its entry may join anywhere.
        let goes_back = blocks.iter().enumerate().any(|(index, b)| {
            [b.branch_target, b.fallthrough_target]
                .into_iter()
                .flatten()
                .any(|target| usize::from(target) <= index)
        });
        if let Some(plan) = plan {
            self.entries = plan.blocks.clone();
            self.hold_for_region(blocks);
        }
        // Full code packs every abort and unwind here.
        self.d_abort = self.f.block(BlockType::Empty);
        self.play_abort_trampoline = !self.compact;
        self.d_dispatch = 0;
        if goes_back {
            self.d_dispatch = self.f.loop_(BlockType::Empty);
        }
        if blocks.len() > 1 {
            let invalid = self.f.block(BlockType::Empty);
            self.forward = blocks
                .iter()
                .map(|_| self.f.block(BlockType::Empty))
                .collect();
            self.forward.reverse();
            // Calls and tail transfers enter at block 0, so test for it ahead of the switch.
            self.f.local_get(P_ENTRY);
            self.f.i32_eqz();
            self.f.br_if(self.f.rel_depth(self.forward[0]));
            self.f.local_get(P_ENTRY);
            self.f.br_table(
                &(0..blocks.len() as u32).collect::<Vec<_>>(),
                self.f.rel_depth(invalid),
            );
        }
        for index in 0..blocks.len() {
            if blocks.len() > 1 {
                self.f.end();
                self.forward[index] = 0;
            }
            self.enter_planned(index);
            self.play_block(blocks, links, index);
        }
        if blocks.len() > 1 {
            self.f.end();
        }
        if goes_back {
            self.f.end();
        }
        if self.compact {
            self.f.end(); // end compact access exit
            self.ret_const(i32::MIN);
        } else {
            self.ret_const(i32::MIN);
            self.play_abort_trampoline = false;
            self.f.end(); // close d_abort
            let (a, b, kind) = (self.loc.tmp_i32_a, self.loc.tmp_i32_b, self.loc.tmp_i32_c);
            self.f.local_get(kind);
            self.f.i32_const(0);
            self.f.i32_lt_s();
            self.f.if_(BlockType::Empty);
            self.f.local_get(kind);
            self.f.i32_const(EXIT_UNWIND);
            self.f.i32_eq();
            self.f.if_(BlockType::Empty);
            self.f.args(&[P_M, CD, self.loc.exit_target, a, DEPTH]);
            self.f.invoke(self.direct().unwind);
            self.f.return_();
            self.f.end();
            self.ret_const(i32::MIN);
            self.f.end();
            self.f.args(&[P_M, CD, a, b, kind, DEPTH]);
            self.f.invoke(self.direct().abort);
            self.f.return_();
        }
    }

    /// Start a block with what every edge into it provides.
    fn enter_planned(&mut self, index: usize) {
        self.known = [None; 32];
        self.regs = RegState {
            proven_single: self.proven_at(index),
            ..self.held
        };
    }

    fn proven_at(&self, index: usize) -> u32 {
        self.entries.get(index).copied().unwrap_or_default()
    }

    fn play_block(&mut self, blocks: &[RegionBlock], links: &[Links], index: usize) {
        let b = &blocks[index];
        let cx = Cx {
            off: b.offset,
            total: b.insns.len(),
        };
        let cache = analysis::inline_cache(b);
        if !analysis::uses_block_body(b) && cache.is_none() {
            let ins = &b.insns[0];
            if matches!(ins.op, Op::ReturnFromInterrupt | Op::InstructionSync) {
                self.rfi(&cx, ins.word);
            } else {
                self.record_abort(cx.off, ins.word, 2);
            }
            return;
        }
        let cycles = (cx.total as u64 * self.cost) as i32;
        if self.try_self_loop(blocks, index, &cx, links[index], cycles) {
            return;
        }
        self.try_multi_block_loop(blocks, links, index);

        self.f.local_get(CD);
        self.f.i32_const(cycles);
        self.f.i32_lt_s();
        self.f.if_(BlockType::Empty);
        self.play_abort(&cx, 0, 3);
        self.f.end();

        if let Some((kind, address)) = cache {
            let slow = self.f.block(BlockType::Empty);
            let before = self.regs;
            self.cache_access(kind, address, slow);
            self.debit(cycles);
            self.fallthrough(b, links[index]);
            self.f.end();
            self.regs = before;
            self.record_abort(cx.off, b.insns[0].word, 2);
            return;
        }
        let last = &b.insns[cx.total - 1].op;
        let separate = matches!(
            last,
            Op::Branch(_)
                | Op::Special {
                    special: Special::Msr,
                    write: true,
                    ..
                }
        );
        self.emit_body(&cx, &b.insns[..cx.total - usize::from(separate)]);
        match *last {
            Op::Branch(branch) => {
                self.debit(cycles);
                self.branch(blocks, index, branch, links[index]);
            }
            Op::Special {
                special: Special::Msr,
                write: true,
                reg,
            } => {
                self.mtmsr(&cx, reg, cycles);
                self.fallthrough(b, links[index]);
            }
            _ => {
                self.debit(cycles);
                self.fallthrough(b, links[index]);
            }
        }
    }

    /// Push whether `branch` is taken, from the values its condition field compares.
    fn push_test(&mut self, test: Test, branch: Branch) {
        let bit = branch.condition & 3;
        let when_set = branch.options & 8 != 0;
        self.push_operand(test.a);
        if bit == 2 && test.b == Value::Imm(0) {
            if when_set {
                self.f.i32_eqz();
            } else {
                self.f.i32_const(0);
                self.f.i32_ne();
            }
            return;
        }
        self.push_operand(test.b);
        match (bit, when_set, test.signed) {
            (0, true, true) => self.f.i32_lt_s(),
            (0, true, false) => self.f.i32_lt_u(),
            (0, false, true) => self.f.i32_ge_s(),
            (0, false, false) => self.f.i32_ge_u(),
            (1, true, true) => self.f.i32_gt_s(),
            (1, true, false) => self.f.i32_gt_u(),
            (1, false, true) => self.f.i32_le_s(),
            (1, false, false) => self.f.i32_le_u(),
            (2, true, _) => self.f.i32_eq(),
            (2, false, _) => self.f.i32_ne(),
            _ => unreachable!("the overflow bit is not a comparison"),
        }
    }

    /// Push whether the branch that ends block `j` of a planned loop is taken. Returns false
    /// without pushing anything if it always is.
    fn push_loop_condition(&mut self, plan: &LoopPlan, j: usize, branch: Branch) -> bool {
        match plan.tests[j] {
            Some(test) => {
                self.push_test(test, branch);
                true
            }
            None => self.emit_branch_condition(branch),
        }
    }

    fn make_deferred(&mut self, plan: &LoopPlan) {
        if let Some(Test {
            field,
            a,
            b,
            signed,
        }) = plan.deferred
        {
            self.emit_pure(&Op::Compare {
                field,
                a,
                b,
                signed,
            });
        }
    }

    /// Emit a direct structured Wasm `loop` for a self-looping basic block
    /// (`b.branch_target == Some(index)`), keeping all block GPR/CR/LR/CTR/XER
    /// values resident in Wasm locals across iterations, merging budget checks,
    /// and fusing a trailing `cmp` + conditional branch when safe.
    fn try_self_loop(
        &mut self,
        blocks: &[RegionBlock],
        index: usize,
        cx: &Cx,
        link: Links,
        cycles: i32,
    ) -> bool {
        let b = &blocks[index];
        if self.compact
            || analysis::inline_cache(b).is_some()
            || !analysis::uses_block_body(b)
            || b.branch_target.map(usize::from) != Some(index)
        {
            return false;
        }
        let Some(Op::Branch(br)) = b.insns.last().map(|i| &i.op) else {
            return false;
        };
        let br = *br;
        if br.link {
            return false;
        }
        let next = b.offset + 4 * cx.total as u32;
        if analysis::idle_shape(&b.insns).is_some() {
            return false;
        }
        if b.fallthrough_target.is_some()
            && alchemii_runtime::mem_loop(b.offset, next - 4, |pc| {
                b.insns.get(((pc - b.offset) / 4) as usize).map(|i| i.word)
            })
            .is_some()
        {
            return false;
        }
        // Skip blocks containing LoadMultiple/StoreMultiple so lmw reload rules stay trivial.
        if b.insns.iter().any(|i| {
            matches!(
                i.op,
                Op::Memory(Transfer {
                    kind: TransferKind::Multiple,
                    ..
                })
            )
        }) {
            return false;
        }

        // Check if we can fuse trailing `Op::Compare` + pure CR conditional `Op::Branch`.
        let fused_cmp = if cx.total >= 2
            && (br.options & 0b10100) == 0b00100
            && (br.condition & 3) < 3
            && let Op::Compare {
                field,
                a,
                b: rhs,
                signed,
            } = b.insns[cx.total - 2].op
            && (br.condition >> 2) == field
            && b.insns[..cx.total - 2].iter().all(|i| {
                matches!(
                    i.op,
                    Op::Noop { supervisor: false } | Op::Assign(_) | Op::Rotate { .. }
                )
            }) {
            Some((field, a, rhs, signed))
        } else {
            None
        };

        let body_end = cx.total - if fused_cmp.is_some() { 2 } else { 1 };

        // Iteration-0 budget check BEFORE entering the loop (so fused CR is untouched if it aborts).
        self.f.local_get(CD);
        self.f.i32_const(cycles);
        self.f.i32_lt_s();
        self.f.if_(BlockType::Empty);
        self.play_abort(cx, 0, 3);
        self.f.end();

        self.hold_for_loop(std::slice::from_ref(b));
        if fused_cmp.is_none() {
            self.try_fp_self_loop(b, index, cx, link, br, cycles);
        }
        let held = self.regs;

        let lp = self.f.loop_(BlockType::Empty);
        self.known = [None; 32];
        self.emit_body(cx, &b.insns[..body_end]);
        self.debit(cycles);

        let conditional = if let Some((field, a, b, signed)) = fused_cmp {
            self.push_test(
                Test {
                    field,
                    a,
                    b,
                    signed,
                },
                br,
            );
            true
        } else {
            self.emit_branch_condition(br)
        };

        let exit = self.regs;
        if conditional {
            self.f.if_(BlockType::Empty);
        }
        // Single merged back-edge budget/service check:
        // If `cd < cycles` (when checking budget) or `cd <= 0`:
        // materialize deferred CR (if fused), flush pending regs, run service if `cd <= 0`,
        // and abort/service if still `cd < cycles`.
        self.reset_poll();
        let threshold = cycles;
        self.f.local_get(CD);
        self.f.i32_const(threshold);
        self.f.i32_lt_s();
        self.f.if_(BlockType::Empty);
        self.f.cold();
        if let Some((field, a, rhs, signed)) = fused_cmp {
            self.emit_pure(&Op::Compare {
                field,
                a,
                b: rhs,
                signed,
            });
        }
        self.store_pending();
        self.f.local_get(CD);
        self.f.i32_const(0);
        self.f.i32_le_s();
        self.f.if_(BlockType::Empty);
        self.f.args(&[P_M, CD]);
        self.deadline();
        self.push_pc(next - 4);
        self.push_pc(b.offset);
        self.f.invoke(self.direct().service);
        self.f.local_tee(CD);
        self.f.i32_const(0);
        self.f.i32_lt_s();
        self.f.if_(BlockType::Empty);
        self.stop(Cause::Service);
        self.f.end();
        self.check_continuation(b.offset);
        self.confirm_singles(self.proven_at(index), b.offset);
        self.play_reload_controls();
        self.f.end();

        self.f.local_get(CD);
        self.f.i32_const(cycles);
        self.f.i32_lt_s();
        self.f.if_(BlockType::Empty);
        self.play_abort(cx, 0, 3);
        self.f.end();

        self.f.end();
        self.rejoin_loop(held);
        debug_assert_eq!(
            held.proven_single & !self.regs.proven_single,
            0,
            "back edge without its single proofs"
        );
        let rel = self.f.rel_depth(lp);
        self.f.br(rel);
        if conditional {
            self.f.end();
        }
        self.f.end(); // end lp
        self.known = [None; 32];
        self.regs = exit;

        // Loop exit (fallthrough): materialize deferred CR if fused.
        if let Some((field, a, rhs, signed)) = fused_cmp {
            self.emit_pure(&Op::Compare {
                field,
                a,
                b: rhs,
                signed,
            });
        }
        if conditional {
            self.fallthrough(b, link);
        } else {
            self.f.unreachable();
        }
        true
    }

    /// Load every register the loop `body` uses, and treat every register it writes as
    /// pending from its first iteration, so one state holds at every point of the loop.
    fn hold_for_loop(&mut self, body: &[RegionBlock]) {
        let (mut used, mut written) = (0u64, 0u64);
        for block in body {
            let (r, w) = block_int_masks(block);
            used |= r | w;
            written |= w;
        }
        self.load_regs(used & !self.regs.valid);
        self.regs.drop_fprs(u32::MAX);
        self.regs.pending |= written;
        self.regs.check();
    }

    /// Bring the locals back to the state a held loop keeps at every block boundary.
    fn rejoin_loop(&mut self, held: RegState) {
        let extra = self.regs.pending & !held.pending;
        self.store_reg_mask(extra);
        self.load_regs(held.valid & !self.regs.valid);
        self.regs = RegState {
            proven_single: self.regs.proven_single,
            ..held
        };
    }

    /// Specialized fast-FP self-loop: keeps both GPR/CTR and `f32x4` FPR values
    /// resident in Wasm locals across iterations, hoists `FPSCR`/`HID2`/`GQR`/
    /// live-in FPR validation before the loop, and hoists MEM1 `psq_l`/`psq_st`
    /// guards so paired-single load-compute-store loops run with zero
    /// `Machine.fpr` or `Machine.gpr` traffic inside the loop body. Anything it
    /// does not handle falls out to the general loop the caller emits next. The
    /// caller has made every register of the block resident.
    fn try_fp_self_loop(
        &mut self,
        b: &RegionBlock,
        index: usize,
        cx: &Cx,
        link: Links,
        br: Branch,
        cycles: i32,
    ) {
        let body = &b.insns[..cx.total - 1];
        let mut has_fp = false;
        let mut has_pair = false;
        let mut gqr_mask = 0u8;
        let mut psq_base: Option<u8> = None;
        let mut psq_min = i32::MAX;
        let mut psq_max = i32::MIN;
        let mut psq_has_load = false;
        let mut psq_has_store = false;
        let mut saw_store = false;
        // Track FPR live-in / written separately for Pair vs Single (reject if one FPR mixes modes).
        let mut pair_live_in = 0u32;
        let mut pair_written = 0u32;
        let mut single_live_in = 0u32;
        let mut single_written = 0u32;

        let fp_reads = |op: Float| -> Option<u32> {
            if op.record {
                return None;
            }
            let pair = match op.precision {
                Precision::Pair => true,
                Precision::Single => false,
                Precision::Double => return None,
            };
            match op.op {
                FloatOp::Add | FloatOp::Sub | FloatOp::Div => Some((1 << op.a) | (1 << op.b)),
                FloatOp::Mul => Some((1 << op.a) | (1 << op.c)),
                FloatOp::MulScalar(_) if pair => Some((1 << op.a) | (1 << op.c)),
                FloatOp::Madd | FloatOp::Msub | FloatOp::Nmadd | FloatOp::Nmsub => {
                    Some((1 << op.a) | (1 << op.b) | (1 << op.c))
                }
                FloatOp::MaddScalar(_) | FloatOp::Sum(_) if pair => {
                    Some((1 << op.a) | (1 << op.b) | (1 << op.c))
                }
                FloatOp::Move | FloatOp::Neg | FloatOp::Abs | FloatOp::Nabs => Some(1 << op.b),
                FloatOp::Merge(_, _) if pair => Some((1 << op.a) | (1 << op.b)),
                _ => None,
            }
        };

        let mut saw_gpr_write = false;
        for ins in body {
            match ins.op {
                Op::Float(op) => {
                    if saw_store || saw_gpr_write {
                        return;
                    }
                    let Some(reads) = fp_reads(op) else {
                        return;
                    };
                    has_fp = true;
                    if op.precision == Precision::Pair {
                        has_pair = true;
                        pair_live_in |= reads & !pair_written;
                        pair_written |= 1 << op.dst;
                    } else {
                        single_live_in |= reads & !single_written;
                        single_written |= 1 << op.dst;
                    }
                }
                Op::Memory(op) => {
                    let TransferKind::Quantized { gqr, single: false } = op.kind else {
                        return;
                    };
                    if op.update {
                        return;
                    }
                    let Some(base) = op.address.base else {
                        return;
                    };
                    let Value::Imm(off) = op.address.offset else {
                        return;
                    };
                    if let Some(prev) = psq_base {
                        if prev != base {
                            return;
                        }
                    } else {
                        psq_base = Some(base);
                    }
                    let off = off as i32;
                    // A single alignment guard must prove every lane access.
                    if off & 3 != 0 || saw_gpr_write {
                        return;
                    }
                    psq_min = psq_min.min(off);
                    psq_max = psq_max.max(off.saturating_add(8));
                    if psq_max.saturating_sub(psq_min) > 32 {
                        return;
                    }
                    gqr_mask |= 1 << gqr;
                    has_pair = true;
                    if op.store {
                        saw_store = true;
                        psq_has_store = true;
                        pair_live_in |= (1 << op.register) & !pair_written;
                    } else {
                        if saw_store || saw_gpr_write {
                            return;
                        }
                        psq_has_load = true;
                        pair_written |= 1 << op.register;
                    }
                }
                Op::Assign(_) | Op::Rotate { .. } => saw_gpr_write = true,
                Op::Noop { supervisor: false } => {}
                _ => return,
            }
        }
        if !has_fp {
            return;
        }
        // Keep Pair and Single FPR sets disjoint so each local has a single clear representation.
        let pair_all = pair_live_in | pair_written;
        let single_all = single_live_in | single_written;
        if pair_all & single_all != 0 {
            return;
        }
        // For loop-carried registers (written AND read on a subsequent iteration), include them in live_in.
        pair_live_in |= pair_written & Self::fp_reads_all(body, true);
        single_live_in |= single_written & Self::fp_reads_all(body, false);

        let mut fp_checked = false;
        let mut pse_checked = false;
        self.emit_fp_available(cx, 0, true, has_pair, &mut fp_checked, &mut pse_checked);

        let next = b.offset + 4 * cx.total as u32;
        let held = self.regs;

        let span_ptr = psq_base.map(|_| self.f.alloc_local(I32));
        let did_iter = self.f.alloc_local(I32);
        let mut saved_fpr = [None; 32];
        for r in 0..32u8 {
            if (pair_written | single_written) & (1 << r) != 0 {
                saved_fpr[usize::from(r)] = Some(self.f.alloc_local(ValType::V128));
            }
        }
        let flush_fprs = |s: &mut Self, pair_mask: u32, single_mask: u32| {
            for r in 0..32u8 {
                if (pair_mask | single_mask) & (1 << r) != 0 {
                    let loc = s.fpr_v128_local(r);
                    s.f.local_get(loc);
                    s.f.f64x2_promote_low_f32x4();
                    s.store_fpr_v128_from_stack(r);
                }
            }
        };

        let fallback_entry = self.f.block(BlockType::Empty);

        // The FP control guard above also covers the loop.
        for gqr in 0..8u8 {
            if gqr_mask & (1 << gqr) != 0 {
                let mask =
                    (if psq_has_store { 7 } else { 0 }) | (if psq_has_load { 7 << 16 } else { 0 });
                self.mload_i32(self.lay.spr + 4 * (912 + u32::from(gqr)));
                self.f.i32_const(mask);
                self.f.i32_and();
                self.f.br_if(0);
            }
        }
        // Preload and validate all live-in Pair and Single FPRs once before the loop.
        for r in 0..32u8 {
            if pair_live_in & (1 << r) != 0 {
                let loc = self.fpr_v128_local(r);
                self.push_fpr_v128(r);
                self.f.local_tee(self.loc.tmp_v128_a);
                self.f.f32x4_demote_f64x2_zero();
                self.f.local_tee(loc);
                self.f.local_get(loc);
                self.f
                    .i8x16_shuffle([0, 1, 2, 3, 4, 5, 6, 7, 0, 1, 2, 3, 4, 5, 6, 7]);
                self.f.local_tee(loc);
                self.f.f64x2_promote_low_f32x4();
                self.f.local_get(self.loc.tmp_v128_a);
                self.f.f64x2_ne();
                self.f.v128_any_true();
                self.f.br_if(0);
            } else if single_live_in & (1 << r) != 0 {
                let loc = self.fpr_v128_local(r);
                self.push_fpr_lane_f64(r, 0);
                self.f.f64x2_splat();
                self.f.local_tee(self.loc.tmp_v128_a);
                self.f.f32x4_demote_f64x2_zero();
                self.f.local_tee(loc);
                self.f.local_get(loc);
                self.f
                    .i8x16_shuffle([0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3]);
                self.f.local_tee(loc);
                self.f.f64x2_promote_low_f32x4();
                self.f.local_get(self.loc.tmp_v128_a);
                self.f.f64x2_ne();
                self.f.v128_any_true();
                self.f.br_if(0);
            }
        }

        // Fast-FP structured self-loop.
        self.f.i32_const(0);
        self.f.local_set(did_iter);
        let iter_bail = self.f.block(BlockType::Empty);
        let lp = self.f.loop_(BlockType::Empty);

        // Save carried FPRs before this iteration modifies them (typically 0-1 v128 copies).
        for r in 0..32u8 {
            if let Some(save) = saved_fpr[usize::from(r)] {
                let loc = self.fpr_v128_local(r);
                self.f.local_get(loc);
                self.f.local_set(save);
            }
        }

        // Hoisted MEM1 + alignment + watched1 guard for all psq ops in the iteration.
        if let (Some(base), Some(sp_loc)) = (psq_base, span_ptr) {
            let span_len = (psq_max - psq_min) as u32;
            let rel_bail = self.f.rel_depth(iter_bail);
            self.push_reg(Reg::Gpr(base));
            if psq_min != 0 {
                self.f.i32_const(psq_min);
                self.f.i32_add();
            }
            self.f.local_tee(self.loc.tmp_i32_a);
            // Alignment check (psq requires 4-byte aligned address on fast path).
            self.f.i32_const(3);
            self.f.i32_and();
            self.f.br_if(rel_bail);
            self.f.local_get(self.loc.tmp_i32_a);
            self.f.i32_const(0xbfff_ffffu32 as i32);
            self.f.i32_and();
            self.f.i32_const(0x8000_0000u32 as i32);
            self.f.i32_sub();
            self.f.local_tee(self.loc.tmp_i32_c);
            self.f.i32_const((0x0180_0000 - span_len) as i32);
            self.f.i32_gt_u();
            self.f.br_if(rel_bail);
            let req_mask = (if psq_has_load {
                self.lay.checked_read1
            } else {
                0
            }) | (if psq_has_store { 2 } else { 0 });
            self.f.local_get(self.loc.mem_mask);
            self.f.i32_const(req_mask as i32);
            self.f.i32_and();
            self.f.i32_const(req_mask as i32);
            self.f.i32_ne();
            self.f.br_if(rel_bail);

            if psq_has_store {
                self.push_dsp_dirty();
                self.f.local_get(self.loc.watched1);
                self.f.local_get(self.loc.tmp_i32_c);
                self.f.i32_const(8);
                self.f.i32_shr_u();
                self.f.i32_add();
                self.f.i32_load16_u(0, 0);
                self.f.local_get(self.loc.tmp_i32_c);
                self.f.i32_const(5);
                self.f.i32_shr_u();
                self.f.i32_const(7);
                self.f.i32_and();
                self.f.i32_shr_u();
                self.f.i32_const(3);
                self.f.i32_and();
                self.f.i32_or();
                self.f.br_if(rel_bail);
            }
            self.f.local_get(self.loc.mem1);
            self.f.local_get(self.loc.tmp_i32_c);
            self.f.i32_add();
            self.f.local_set(sp_loc);
        }

        // Emit body purely in Wasm locals (0 Machine.fpr and 0 Machine.gpr memory ops!).
        let mut checked_nan = false;
        let emit_nan_check = |s: &mut Self, bail_depth: u32| {
            let mut any = false;
            for r in 0..32u8 {
                if (pair_written | single_written) & (1 << r) != 0 {
                    let loc = s.fpr_v128_local(r);
                    s.f.local_get(loc);
                    s.f.local_get(loc);
                    s.f.f32x4_ne();
                    if any {
                        s.f.v128_or();
                    }
                    any = true;
                }
            }
            if any {
                s.f.v128_any_true();
                let rel = s.f.rel_depth(bail_depth);
                s.f.br_if(rel);
            }
        };

        for ins in body {
            match ins.op {
                Op::Memory(op) => {
                    let sp_loc = span_ptr.expect("psq span pointer");
                    let Value::Imm(off) = op.address.offset else {
                        unreachable!();
                    };
                    let rel = (off as i32 - psq_min) as u32;
                    let loc = self.fpr_v128_local(op.register);
                    if op.store {
                        if !checked_nan {
                            emit_nan_check(self, iter_bail);
                            checked_nan = true;
                        }
                        self.f.local_get(sp_loc);
                        self.f.local_get(loc);
                        self.f.local_get(loc);
                        self.f
                            .i8x16_shuffle([3, 2, 1, 0, 7, 6, 5, 4, 0, 0, 0, 0, 0, 0, 0, 0]);
                        self.f.i64x2_extract_lane(0);
                        self.f.i64_store(0, rel);
                    } else {
                        self.f.local_get(sp_loc);
                        self.f.i64_load(0, rel);
                        self.f.i64x2_splat();
                        self.f.local_tee(self.loc.tmp_v128_a);
                        self.f.local_get(self.loc.tmp_v128_a);
                        self.f
                            .i8x16_shuffle([3, 2, 1, 0, 7, 6, 5, 4, 3, 2, 1, 0, 7, 6, 5, 4]);
                        self.f.local_tee(loc);
                        self.f.local_get(loc);
                        self.f.f32x4_ne();
                        self.f.v128_any_true();
                        let rel_bail = self.f.rel_depth(iter_bail);
                        self.f.br_if(rel_bail);
                    }
                }
                Op::Float(op) => {
                    let pair = op.precision == Precision::Pair;
                    self.emit_fp_v128_op(op, pair, iter_bail);
                }
                Op::Noop { .. } => {}
                _ => {
                    if !checked_nan {
                        emit_nan_check(self, iter_bail);
                        checked_nan = true;
                    }
                    self.emit_pure(&ins.op);
                }
            }
        }
        if !checked_nan {
            emit_nan_check(self, iter_bail);
        }

        self.debit(cycles);
        let conditional = self.emit_branch_condition(br);
        if conditional {
            self.f.if_(BlockType::Empty);
        }
        self.reset_poll();
        let threshold = cycles;
        self.f.local_get(CD);
        self.f.i32_const(threshold);
        self.f.i32_lt_s();
        self.f.if_(BlockType::Empty);
        self.f.cold();
        // Cold service/abort boundary: flush both FPRs and GPRs.
        flush_fprs(self, pair_written, single_written);
        self.store_pending();
        self.f.local_get(CD);
        self.f.i32_const(0);
        self.f.i32_le_s();
        self.f.if_(BlockType::Empty);
        self.f.args(&[P_M, CD]);
        self.deadline();
        self.push_pc(next - 4);
        self.push_pc(b.offset);
        self.f.invoke(self.direct().service);
        self.f.local_tee(CD);
        self.f.i32_const(0);
        self.f.i32_lt_s();
        self.f.if_(BlockType::Empty);
        self.stop(Cause::Service);
        self.f.end();
        self.check_continuation(b.offset);
        self.play_reload_controls();
        // Service ends the proof for cached single-precision values.
        self.confirm_singles(self.proven_at(index), b.offset);
        self.f.br(self.f.rel_depth(fallback_entry));
        self.f.end();

        self.f.local_get(CD);
        self.f.i32_const(cycles);
        self.f.i32_lt_s();
        self.f.if_(BlockType::Empty);
        self.play_abort(cx, 0, 3);
        self.f.end();

        self.f.end();
        self.f.i32_const(1);
        self.f.local_set(did_iter);
        let rel = self.f.rel_depth(lp);
        self.f.br(rel);
        if conditional {
            self.f.end();
        }
        self.f.end(); // end lp

        // Normal loop exit: the pair locals take the loop's results.
        if conditional {
            flush_fprs(self, pair_written, single_written);
            self.regs.proven_single |= pair_written | single_written;
            self.fallthrough(b, link);
        } else {
            self.f.unreachable();
        }
        self.regs = held;
        self.f.end(); // end iter_bail

        // Mid-iteration bailout (before any psq_st or GPR write): if at least
        // one full iteration completed, restore end-of-previous-iteration FPRs
        // before entering the general loop.
        self.f.local_get(did_iter);
        self.f.if_(BlockType::Empty);
        for r in 0..32u8 {
            if let Some(save) = saved_fpr[usize::from(r)] {
                let loc = self.fpr_v128_local(r);
                self.f.local_get(save);
                self.f.local_set(loc);
            }
        }
        flush_fprs(self, pair_written, single_written);
        self.f.end();
        self.f.end(); // end fallback_entry
        self.regs = held;
        self.known = [None; 32];
    }

    fn fp_v128_reads(op: Float) -> Option<u32> {
        if op.record {
            return None;
        }
        let pair = match op.precision {
            Precision::Pair => true,
            Precision::Single => false,
            Precision::Double => return None,
        };
        match op.op {
            FloatOp::Add | FloatOp::Sub | FloatOp::Div => Some((1 << op.a) | (1 << op.b)),
            FloatOp::Mul => Some((1 << op.a) | (1 << op.c)),
            FloatOp::MulScalar(_) if pair => Some((1 << op.a) | (1 << op.c)),
            FloatOp::Madd | FloatOp::Msub | FloatOp::Nmadd | FloatOp::Nmsub => {
                Some((1 << op.a) | (1 << op.b) | (1 << op.c))
            }
            FloatOp::MaddScalar(_) | FloatOp::Sum(_) if pair => {
                Some((1 << op.a) | (1 << op.b) | (1 << op.c))
            }
            FloatOp::Move | FloatOp::Neg | FloatOp::Abs | FloatOp::Nabs if pair => Some(1 << op.b),
            FloatOp::Merge(_, _) if pair => Some((1 << op.a) | (1 << op.b)),
            _ => None,
        }
    }

    /// Emit inline paired-single `psq_l`/`psq_st` directly to/from `loc.fpr_v128[r]`
    /// inside a multi-block FP loop where `MSR_FP`, `HID2_PSE`, and float `GQR`
    /// have already been hoisted before the loop.
    fn emit_fp_loop_psq(&mut self, op: Transfer, bail_depth: u32) {
        let base = op.address.base.expect("psq base register");
        let Value::Imm(off) = op.address.offset else {
            unreachable!("psq immediate offset");
        };
        let off = off as i32;
        self.push_reg(Reg::Gpr(base));
        if off != 0 {
            self.f.i32_const(off);
            self.f.i32_add();
        }
        self.f.local_tee(self.loc.tmp_i32_a);
        self.f.i32_const(3);
        self.f.i32_and();
        self.f.br_if(self.f.rel_depth(bail_depth));

        self.f.local_get(self.loc.tmp_i32_a);
        self.f.i32_const(0xbfff_ffffu32 as i32);
        self.f.i32_and();
        self.f.local_set(self.loc.tmp_i32_b);

        let span_ready = self.f.block(BlockType::Empty);
        let banks: &[(u32, u32, u32, u32, u32, u32)] = if self.wii {
            &[
                (
                    0x8000_0000,
                    0x0180_0000,
                    self.lay.checked_read1,
                    2,
                    self.loc.mem1,
                    self.loc.watched1,
                ),
                (
                    0x9000_0000,
                    self.lay.mem2_fast_len,
                    self.lay.checked_read2,
                    8,
                    self.loc.mem2,
                    self.loc.watched2,
                ),
            ]
        } else {
            &[(
                0x8000_0000,
                0x0180_0000,
                self.lay.checked_read1,
                2,
                self.loc.mem1,
                self.loc.watched1,
            )]
        };
        for &(bank_base, bank_size, read_bit, store_bit, mem_loc, watched) in banks {
            let req_mask = if op.store { store_bit } else { read_bit };
            self.f.local_get(self.loc.tmp_i32_b);
            self.f.i32_const(bank_base as i32);
            self.f.i32_sub();
            self.f.local_tee(self.loc.tmp_i32_c);
            self.f.i32_const((bank_size - 8) as i32);
            self.f.i32_le_u();
            self.f.local_get(self.loc.mem_mask);
            self.f.i32_const(req_mask as i32);
            self.f.i32_and();
            self.f.i32_const(req_mask as i32);
            self.f.i32_eq();
            self.f.i32_and();
            self.f.if_(BlockType::Empty);

            if op.store {
                self.push_dsp_dirty();
                self.f.local_get(watched);
                self.f.local_get(self.loc.tmp_i32_c);
                self.f.i32_const(8);
                self.f.i32_shr_u();
                self.f.i32_add();
                self.f.i32_load16_u(0, 0);
                self.f.local_get(self.loc.tmp_i32_c);
                self.f.i32_const(5);
                self.f.i32_shr_u();
                self.f.i32_const(7);
                self.f.i32_and();
                self.f.i32_shr_u();
                self.f.i32_const(3);
                self.f.i32_and();
                self.f.i32_or();
                self.f.br_if(self.f.rel_depth(bail_depth));
            }
            self.f.local_get(mem_loc);
            self.f.local_get(self.loc.tmp_i32_c);
            self.f.i32_add();
            self.f.local_set(self.loc.tmp_i32_a);
            self.f.br(self.f.rel_depth(span_ready));
            self.f.end();
        }
        self.f.br(self.f.rel_depth(bail_depth));
        self.f.end(); // end span_ready

        let loc = self.fpr_v128_local(op.register);
        if op.store {
            self.f.local_get(self.loc.tmp_i32_a);
            self.f.local_get(loc);
            self.f.local_get(loc);
            self.f.i8x16_shuffle(SWAP_WORDS);
            self.f.v128_store64_lane(0, 0, 0);
        } else {
            self.f.local_get(self.loc.tmp_i32_a);
            self.f.v128_load64_splat(0, 0);
            self.f.local_tee(self.loc.tmp_v128_a);
            self.f.local_get(self.loc.tmp_v128_a);
            self.f.i8x16_shuffle(SWAP_WORDS);
            self.f.local_tee(self.loc.tmp_v128_a);
            self.f.local_get(self.loc.tmp_v128_a);
            self.f.f32x4_ne();
            self.f.v128_any_true();
            self.f.br_if(self.f.rel_depth(bail_depth));
            self.f.local_get(self.loc.tmp_v128_a);
            self.f.local_set(loc);
        }
    }

    /// Emit a structured direct Wasm `loop` for a multi-block natural loop
    /// `head..=latch` (`head < latch`), keeping GPR/CR/CTR/LR/XER and (when
    /// eligible) `f32x4` Pair/Single FPRs resident in Wasm locals across all
    /// blocks of the loop without per-iteration `br_table` dispatch or
    /// per-block budget checks. Falls through to standard cold block `head`
    /// on entry guard miss or bails directly to cold block `k` on mid-loop
    /// FP/memory edge cases.
    fn try_multi_block_loop(&mut self, blocks: &[RegionBlock], links: &[Links], head: usize) {
        if self.compact || head + 1 >= blocks.len() {
            return;
        }
        let max_latch = blocks.len().min(head + MAX_LOOP_BLOCKS);
        let Some(latch) = ((head + 1)..max_latch)
            .rev()
            .find(|&k| blocks[k].branch_target.map(usize::from) == Some(head))
        else {
            return;
        };
        let total_loop_insns: usize = blocks[head..=latch].iter().map(|b| b.insns.len()).sum();
        if total_loop_insns > 64 {
            return;
        }
        let latch_b = &blocks[latch];
        let Some(Op::Branch(latch_br)) = latch_b.insns.last().map(|i| &i.op) else {
            return;
        };
        let latch_br = *latch_br;
        if latch_br.link {
            return;
        }
        let latch_pc = latch_b.offset + 4 * (latch_b.insns.len() - 1) as u32;
        if latch_b.fallthrough_target.is_some()
            && alchemii_runtime::mem_loop(blocks[head].offset, latch_pc, |pc| {
                let slice = &blocks[head..=latch];
                let block = &slice[slice.partition_point(|b| b.offset <= pc).checked_sub(1)?];
                block
                    .insns
                    .get(((pc - block.offset) / 4) as usize)
                    .map(|i| i.word)
            })
            .is_some()
        {
            return;
        }

        // Validate CFG structure across `head..=latch`: strictly forward DAG inside
        // the loop, back-edge only at `latch -> head`, no calls/mtmsr/rfi/lmw.
        let mut break_targets: Vec<usize> = Vec::new();
        for (k, b) in blocks.iter().enumerate().take(latch + 1).skip(head) {
            if !analysis::uses_block_body(b) || analysis::inline_cache(b).is_some() {
                return;
            }
            for ins in &b.insns {
                if matches!(
                    ins.op,
                    Op::Memory(Transfer {
                        kind: TransferKind::Multiple,
                        ..
                    }) | Op::ReturnFromInterrupt
                        | Op::InstructionSync
                        | Op::Special {
                            special: Special::Msr,
                            write: true,
                            ..
                        }
                ) {
                    return;
                }
                if let Op::Branch(br) = ins.op
                    && br.link
                {
                    return;
                }
            }
            let last = &b.insns[b.insns.len() - 1].op;
            if k < latch {
                if let Op::Branch(br) = *last {
                    let Some(t) = b.branch_target.map(usize::from) else {
                        return;
                    };
                    if t <= k {
                        return;
                    }
                    if t > latch && !break_targets.contains(&t) {
                        break_targets.push(t);
                    }
                    if (br.options & 20) != 20 {
                        let Some(f) = b.fallthrough_target.map(usize::from) else {
                            return;
                        };
                        if f <= k {
                            return;
                        }
                        if f > latch && !break_targets.contains(&f) {
                            break_targets.push(f);
                        }
                    }
                } else {
                    let Some(f) = b.fallthrough_target.map(usize::from) else {
                        return;
                    };
                    if f <= k {
                        return;
                    }
                    if f > latch && !break_targets.contains(&f) {
                        break_targets.push(f);
                    }
                }
            } else if (latch_br.options & 20) != 20
                && let Some(f) = b.fallthrough_target.map(usize::from)
                && f <= latch
            {
                return;
            }
        }
        break_targets.sort_unstable();

        // Analyze FP eligibility across `head..=latch`.
        let n = latch - head + 1;
        let mut has_fp = false;
        let mut fp_ok = true;
        let mut gqr_load_mask = 0u8;
        let mut gqr_store_mask = 0u8;
        let mut pair_live_in = 0u32;
        let mut pair_written = 0u32;
        let mut single_live_in = 0u32;
        let mut single_written = 0u32;
        let mut head_pair_def = 0u32;
        let mut head_single_def = 0u32;
        let mut blk_fp_written = vec![0u32; n];
        let mut blk_fp_float_written = vec![0u32; n];
        let mut blk_has_bail = vec![false; n];

        for j in 0..n {
            let b = &blocks[head + j];
            let separate = matches!(b.insns.last().map(|i| &i.op), Some(Op::Branch(_)));
            let body = &b.insns[..b.insns.len() - usize::from(separate)];
            let mut saw_store = false;
            let mut saw_int_write = false;
            let mut blk_pair_def = 0u32;
            let mut blk_single_def = 0u32;
            for ins in body {
                match ins.op {
                    Op::Float(op) => {
                        if saw_store || saw_int_write {
                            fp_ok = false;
                            break;
                        }
                        let Some(reads) = Self::fp_v128_reads(op) else {
                            fp_ok = false;
                            break;
                        };
                        has_fp = true;
                        blk_has_bail[j] = true;
                        blk_fp_written[j] |= 1 << op.dst;
                        blk_fp_float_written[j] |= 1 << op.dst;
                        if op.precision == Precision::Pair {
                            let def = if j == 0 {
                                head_pair_def
                            } else {
                                head_pair_def | blk_pair_def
                            };
                            pair_live_in |= reads & !def;
                            pair_written |= 1 << op.dst;
                            blk_pair_def |= 1 << op.dst;
                            if j == 0 {
                                head_pair_def |= 1 << op.dst;
                            }
                        } else {
                            let def = if j == 0 {
                                head_single_def
                            } else {
                                head_single_def | blk_single_def
                            };
                            single_live_in |= reads & !def;
                            single_written |= 1 << op.dst;
                            blk_single_def |= 1 << op.dst;
                            if j == 0 {
                                head_single_def |= 1 << op.dst;
                            }
                        }
                    }
                    Op::Memory(op) => {
                        if matches!(
                            op.kind,
                            TransferKind::Float(_)
                                | TransferKind::FloatInteger
                                | TransferKind::Quantized { .. }
                        ) {
                            let TransferKind::Quantized { gqr, single: false } = op.kind else {
                                fp_ok = false;
                                break;
                            };
                            if op.update
                                || op.address.base.is_none()
                                || !matches!(op.address.offset, Value::Imm(_))
                                || saw_store
                                || saw_int_write
                            {
                                fp_ok = false;
                                break;
                            }
                            blk_has_bail[j] = true;
                            if op.store {
                                saw_store = true;
                                gqr_store_mask |= 1 << gqr;
                                let def = if j == 0 {
                                    head_pair_def
                                } else {
                                    head_pair_def | blk_pair_def
                                };
                                pair_live_in |= (1 << op.register) & !def;
                            } else {
                                gqr_load_mask |= 1 << gqr;
                                pair_written |= 1 << op.register;
                                blk_fp_written[j] |= 1 << op.register;
                                blk_pair_def |= 1 << op.register;
                                if j == 0 {
                                    head_pair_def |= 1 << op.register;
                                }
                            }
                        } else {
                            // Reject non-quantized memory ops inside `fp_mode` so an
                            // aborting integer load/store cannot bypass FPR flush.
                            fp_ok = false;
                            break;
                        }
                    }
                    Op::Noop { supervisor: false } => {}
                    Op::Assign(_)
                    | Op::Rotate { .. }
                    | Op::Compare { .. }
                    | Op::CrBit { .. }
                    | Op::CrField { .. } => {
                        saw_int_write = true;
                    }
                    _ => {
                        fp_ok = false;
                        break;
                    }
                }
            }
            if !fp_ok {
                break;
            }
        }
        let pair_all = pair_live_in | pair_written;
        let single_all = single_live_in | single_written;
        let fp_mode = fp_ok && has_fp && (pair_all & single_all == 0);

        let mut block_cycles = vec![0i32; n];
        let mut max_iter_cycles = 0i32;
        for j in 0..n {
            let cyc = (blocks[head + j].insns.len() as u64 * self.cost) as i32;
            block_cycles[j] = cyc;
            max_iter_cycles = max_iter_cycles.saturating_add(cyc);
        }
        let plan = plan_loop(blocks, head, latch);
        self.hold_for_loop(&blocks[head..=latch]);
        let held = self.regs;

        let always_flush_pair = pair_written & pair_live_in;
        let cond_flush_pair = pair_written & !pair_live_in;
        let always_flush_single = single_written & single_live_in;
        let cond_flush_single = single_written & !single_live_in;

        let dirty_fpr_mask = (fp_mode && (cond_flush_pair | cond_flush_single) != 0)
            .then(|| self.f.alloc_local(I32));
        let bail_idx = fp_mode.then(|| self.f.alloc_local(I32));
        let break_idx = (!break_targets.is_empty()).then(|| self.f.alloc_local(I32));
        let mut saved_fpr = [None; 32];
        if fp_mode {
            // Even a single load can precede a faulting store in the same block.
            for r in 0..32u8 {
                if (pair_written | single_written) & (1 << r) != 0 {
                    saved_fpr[usize::from(r)] = Some(self.f.alloc_local(ValType::V128));
                }
            }
        }
        let emit_flush_fprs = |s: &mut Self| {
            if !fp_mode {
                return;
            }
            for r in 0..32u8 {
                if (always_flush_pair | always_flush_single) & (1 << r) != 0 {
                    let loc = s.fpr_v128_local(r);
                    s.f.local_get(loc);
                    s.f.f64x2_promote_low_f32x4();
                    s.store_fpr_v128_from_stack(r);
                }
            }
            if let Some(dmask) = dirty_fpr_mask {
                for r in 0..32u8 {
                    if (cond_flush_pair | cond_flush_single) & (1 << r) != 0 {
                        s.f.local_get(dmask);
                        s.f.i32_const((1u32 << r) as i32);
                        s.f.i32_and();
                        s.f.if_(BlockType::Empty);
                        let loc = s.fpr_v128_local(r);
                        s.f.local_get(loc);
                        s.f.f64x2_promote_low_f32x4();
                        s.store_fpr_v128_from_stack(r);
                        s.f.end();
                    }
                }
            }
        };

        // Structure:
        //   block $fall_to_cold_head
        //     block $bail_block
        //       block $exit_break        (if !break_targets.is_empty())
        //         block $exit_latch
        //           <entry guards -> br $fall_to_cold_head>
        //           loop $lp
        //             <blocks head..=latch>
        //           end
        //         end $exit_latch
        //         <settle FPRs, fallthrough(latch)>
        //       end $exit_break
        //       <settle FPRs, dispatch break_idx>
        //     end $bail_block
        //     <settle FPRs, dispatch bail_idx -> cold head or self.forward[k]>
        //   end $fall_to_cold_head
        let fall_to_cold_head = self.f.block(BlockType::Empty);
        let bail_block = self.f.block(BlockType::Empty);
        let exit_break = (!break_targets.is_empty()).then(|| self.f.block(BlockType::Empty));
        let exit_latch = self.f.block(BlockType::Empty);

        // --- Loop-entry guards (miss falls directly to cold block `head`, zero state modified) ---

        self.f.local_get(CD);
        self.f.i32_const(max_iter_cycles);
        self.f.i32_lt_s();
        self.f.br_if(self.f.rel_depth(fall_to_cold_head));

        if fp_mode {
            self.push_play_fp_disabled();
            self.f.br_if(self.f.rel_depth(fall_to_cold_head));
            // Check GQR float formats.
            for gqr in 0..8u8 {
                let mut mask = 0i32;
                if gqr_store_mask & (1 << gqr) != 0 {
                    mask |= 7;
                }
                if gqr_load_mask & (1 << gqr) != 0 {
                    mask |= 7 << 16;
                }
                if mask != 0 {
                    self.mload_i32(self.lay.spr + 4 * (912 + u32::from(gqr)));
                    self.f.i32_const(mask);
                    self.f.i32_and();
                    self.f.br_if(self.f.rel_depth(fall_to_cold_head));
                }
            }
            // Preload & validate live-in Pair and Single FPRs.
            for r in 0..32u8 {
                if pair_live_in & (1 << r) != 0 {
                    let loc = self.fpr_v128_local(r);
                    self.push_fpr_v128(r);
                    self.f.local_tee(self.loc.tmp_v128_a);
                    self.f.f32x4_demote_f64x2_zero();
                    self.f.local_tee(loc);
                    self.f.f64x2_promote_low_f32x4();
                    self.f.local_get(self.loc.tmp_v128_a);
                    self.f.i64x2_eq();
                    self.f.i64x2_all_true();
                    self.f.i32_eqz();
                    self.f.br_if(self.f.rel_depth(fall_to_cold_head));
                    self.f.local_get(loc);
                    self.f.local_get(loc);
                    self.f.f32x4_ne();
                    self.f.v128_any_true();
                    self.f.br_if(self.f.rel_depth(fall_to_cold_head));
                    self.f.local_get(loc);
                    self.f.local_get(loc);
                    self.f
                        .i8x16_shuffle([0, 1, 2, 3, 4, 5, 6, 7, 0, 1, 2, 3, 4, 5, 6, 7]);
                    self.f.local_set(loc);
                } else if single_live_in & (1 << r) != 0 {
                    let loc = self.fpr_v128_local(r);
                    self.push_fpr_lane_i64(r, 0);
                    self.f.i64x2_splat();
                    self.f.local_tee(self.loc.tmp_v128_a);
                    self.f.f32x4_demote_f64x2_zero();
                    self.f.local_tee(loc);
                    self.f.f64x2_promote_low_f32x4();
                    self.f.local_get(self.loc.tmp_v128_a);
                    self.f.i64x2_eq();
                    self.f.i64x2_all_true();
                    self.f.i32_eqz();
                    self.f.br_if(self.f.rel_depth(fall_to_cold_head));
                    self.f.local_get(loc);
                    self.f.local_get(loc);
                    self.f.f32x4_ne();
                    self.f.v128_any_true();
                    self.f.br_if(self.f.rel_depth(fall_to_cold_head));
                    self.f.local_get(loc);
                    self.f.local_get(loc);
                    self.f
                        .i8x16_shuffle([0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3]);
                    self.f.local_set(loc);
                }
            }
            if let Some(dmask) = dirty_fpr_mask {
                self.f.i32_const(0);
                self.f.local_set(dmask);
            }
        }

        // --- Structured multi-block loop body ---
        let lp = self.f.loop_(BlockType::Empty);
        // Open forward block labels for interior targets `j in 1..n` in reverse order.
        let mut inner_fwd = vec![0u32; n];
        for j in (1..n).rev() {
            inner_fwd[j] = self.f.block(BlockType::Empty);
        }

        let emit_jump_target = |s: &mut Self, target: usize, current_j: usize| {
            if target <= latch {
                let tj = target - head;
                if tj != current_j + 1 {
                    s.f.br(s.f.rel_depth(inner_fwd[tj]));
                }
            } else {
                let b_idx = break_idx.expect("break_idx local");
                let eb = exit_break.expect("exit_break block");
                s.f.i32_const(target as i32);
                s.f.local_set(b_idx);
                s.f.br(s.f.rel_depth(eb));
            }
        };

        for j in 0..n {
            if j > 0 {
                self.f.end(); // close inner_fwd[j]
            }
            self.known = [None; 32];
            self.regs = held;
            let k = head + j;
            self.regs.proven_single = self.proven_at(k);
            let b = &blocks[k];
            let cx = Cx {
                off: b.offset,
                total: b.insns.len(),
            };
            let body = &plan.bodies[j][..];

            if fp_mode && blk_has_bail[j] {
                let blk_ok = self.f.block(BlockType::Empty);
                let blk_bail = self.f.block(BlockType::Empty);
                if blk_fp_written[j] != 0 {
                    for r in 0..32u8 {
                        if blk_fp_written[j] & (1 << r) != 0
                            && let Some(save) = saved_fpr[usize::from(r)]
                        {
                            let loc = self.fpr_v128_local(r);
                            self.f.local_get(loc);
                            self.f.local_set(save);
                        }
                    }
                }
                let mut checked_nan = false;
                let emit_blk_nan = |s: &mut Self, bail_d: u32| {
                    let mask = blk_fp_float_written[j];
                    if mask == 0 {
                        return;
                    }
                    let mut first = true;
                    for r in 0..32u8 {
                        if mask & (1 << r) != 0 {
                            let loc = s.fpr_v128_local(r);
                            s.f.local_get(loc);
                            s.f.local_get(loc);
                            s.f.f32x4_ne();
                            if !first {
                                s.f.v128_or();
                            }
                            first = false;
                        }
                    }
                    if !first {
                        s.f.v128_any_true();
                        s.f.br_if(s.f.rel_depth(bail_d));
                    }
                };
                let mut i = 0;
                while i < body.len() {
                    match body[i].op {
                        Op::Float(op) => {
                            let pair = op.precision == Precision::Pair;
                            self.emit_fp_v128_op(op, pair, blk_bail);
                            i += 1;
                        }
                        Op::Memory(op)
                            if matches!(op.kind, TransferKind::Quantized { single: false, .. }) =>
                        {
                            if op.store && !checked_nan {
                                emit_blk_nan(self, blk_bail);
                                checked_nan = true;
                            }
                            self.emit_fp_loop_psq(op, blk_bail);
                            i += 1;
                        }
                        Op::Noop { .. } => i += 1,
                        _ => {
                            if !checked_nan {
                                emit_blk_nan(self, blk_bail);
                                checked_nan = true;
                            }
                            self.emit_pure(&body[i].op);
                            i += 1;
                        }
                    }
                }
                if !checked_nan {
                    emit_blk_nan(self, blk_bail);
                }
                self.f.br(self.f.rel_depth(blk_ok));
                self.f.end(); // end blk_bail
                if blk_fp_written[j] != 0 {
                    for r in 0..32u8 {
                        if blk_fp_written[j] & (1 << r) != 0
                            && let Some(save) = saved_fpr[usize::from(r)]
                        {
                            let loc = self.fpr_v128_local(r);
                            self.f.local_get(save);
                            self.f.local_set(loc);
                        }
                    }
                }
                let bi = bail_idx.expect("bail_idx");
                let bb = bail_block;
                self.f.i32_const(k as i32);
                self.f.local_set(bi);
                self.f.br(self.f.rel_depth(bb));
                self.f.end(); // end blk_ok
                let blk_cond = blk_fp_written[j] & (cond_flush_pair | cond_flush_single);
                if blk_cond != 0
                    && let Some(dmask) = dirty_fpr_mask
                {
                    self.f.local_get(dmask);
                    self.f.i32_const(blk_cond as i32);
                    self.f.i32_or();
                    self.f.local_set(dmask);
                }
            } else {
                self.emit_body(&cx, body);
            }

            self.rejoin_loop(held);
            self.debit(block_cycles[j]);

            if k < latch {
                if let Op::Branch(br) = b.insns[cx.total - 1].op {
                    let target = usize::from(b.branch_target.expect("interior branch target"));
                    let conditional = self.push_loop_condition(&plan, j, br);
                    if conditional {
                        let fall = usize::from(b.fallthrough_target.expect("interior fallthrough"));
                        if target <= latch && target - head != j + 1 {
                            self.f.br_if(self.f.rel_depth(inner_fwd[target - head]));
                            emit_jump_target(self, fall, j);
                        } else {
                            self.f.if_(BlockType::Empty);
                            emit_jump_target(self, target, j);
                            self.f.end();
                            emit_jump_target(self, fall, j);
                        }
                    } else {
                        emit_jump_target(self, target, j);
                    }
                } else {
                    let fall = usize::from(b.fallthrough_target.expect("interior fallthrough"));
                    emit_jump_target(self, fall, j);
                }
            } else {
                // Latch block: conditional or unconditional back-edge to `head` (`lp`).
                let conditional = self.push_loop_condition(&plan, j, latch_br);
                if conditional {
                    self.f.if_(BlockType::Empty);
                }
                self.reset_poll();
                let threshold = max_iter_cycles;
                self.f.local_get(CD);
                self.f.i32_const(threshold);
                self.f.i32_lt_s();
                self.f.if_(BlockType::Empty);
                self.make_deferred(&plan);
                emit_flush_fprs(self);
                self.store_pending();
                self.f.local_get(CD);
                self.f.i32_const(0);
                self.f.i32_le_s();
                self.f.if_(BlockType::Empty);
                self.f.args(&[P_M, CD]);
                self.deadline();
                self.push_pc(latch_pc);
                self.push_pc(blocks[head].offset);
                self.f.invoke(self.direct().service);
                self.f.local_tee(CD);
                self.f.i32_const(0);
                self.f.i32_lt_s();
                self.f.if_(BlockType::Empty);
                self.stop(Cause::Service);
                self.f.end();
                self.check_continuation(blocks[head].offset);
                self.confirm_singles(self.proven_at(head), blocks[head].offset);
                self.play_reload_controls();
                if fp_mode {
                    self.f.br(self.f.rel_depth(fall_to_cold_head));
                }
                self.f.end();

                self.f.local_get(CD);
                self.f.i32_const(max_iter_cycles);
                self.f.i32_lt_s();
                self.f.if_(BlockType::Empty);
                if let Some(bi) = bail_idx {
                    self.f.i32_const(head as i32);
                    self.f.local_set(bi);
                }
                let bb = bail_block;
                self.f.br(self.f.rel_depth(bb));
                self.f.end();

                self.f.end();
                self.f.br(self.f.rel_depth(lp));
                if conditional {
                    self.f.end();
                    self.f.br(self.f.rel_depth(exit_latch));
                }
            }
        }
        self.f.end(); // end lp

        // --- Normal exit via latch fallthrough ---
        self.f.end(); // end exit_latch
        // The plan proves singles from the instructions, so its proofs hold for the values
        // these exits carry whichever way the loop computed them.
        let leaving = RegState {
            proven_single: u32::MAX,
            ..held
        };
        self.regs = leaving;
        if (latch_br.options & 20) != 20 {
            self.make_deferred(&plan);
            emit_flush_fprs(self);
            self.fallthrough(latch_b, links[latch]);
        } else {
            self.f.unreachable();
        }

        // --- Normal exit via interior `break` to `t > latch` ---
        if exit_break.is_some() {
            self.f.end(); // end exit_break
            self.regs = leaving;
            emit_flush_fprs(self);
            let b_idx = break_idx.expect("break_idx");
            let (&last, rest) = break_targets.split_last().expect("a break target");
            for &t in rest {
                self.f.local_get(b_idx);
                self.f.i32_const(t as i32);
                self.f.i32_eq();
                self.f.if_(BlockType::Empty);
                let before = self.regs;
                self.jump_block(t);
                self.regs = before;
                self.f.end();
            }
            self.jump_block(last);
        }

        // --- Mid-loop bailout handler ---

        self.f.end(); // end bail_block
        self.regs = leaving;
        emit_flush_fprs(self);
        if let Some(bi) = bail_idx {
            let inner: Vec<usize> = ((head + 1)..=latch).collect();
            let to_head = self.f.block(BlockType::Empty);
            let targets: Vec<u32> = inner
                .iter()
                .map(|_| self.f.block(BlockType::Empty))
                .collect();
            self.f.local_get(bi);
            self.f.i32_const((head + 1) as i32);
            self.f.i32_sub();
            let depths: Vec<u32> = targets.iter().map(|&d| self.f.rel_depth(d)).collect();
            self.f.br_table(&depths, self.f.rel_depth(to_head));
            for &k in inner.iter().rev() {
                self.f.end();
                let before = self.regs;
                self.jump_block(k);
                self.regs = before;
            }
            self.f.end(); // end to_head
        }
        self.f.br(self.f.rel_depth(fall_to_cold_head));

        self.f.end(); // end fall_to_cold_head
        self.known = [None; 32];
        self.regs = held;
    }

    fn fp_reads_all(body: &[Instruction], pair: bool) -> u32 {
        let mut mask = 0u32;
        for ins in body {
            match ins.op {
                Op::Float(op) if (op.precision == Precision::Pair) == pair => {
                    mask |= match op.op {
                        FloatOp::Add | FloatOp::Sub | FloatOp::Div | FloatOp::Merge(_, _) => {
                            (1 << op.a) | (1 << op.b)
                        }
                        FloatOp::Mul | FloatOp::MulScalar(_) => (1 << op.a) | (1 << op.c),
                        FloatOp::Madd
                        | FloatOp::Msub
                        | FloatOp::Nmadd
                        | FloatOp::Nmsub
                        | FloatOp::MaddScalar(_)
                        | FloatOp::Sum(_) => (1 << op.a) | (1 << op.b) | (1 << op.c),
                        FloatOp::Move | FloatOp::Neg | FloatOp::Abs | FloatOp::Nabs => 1 << op.b,
                        _ => 0,
                    };
                }
                Op::Memory(op)
                    if pair && op.store && matches!(op.kind, TransferKind::Quantized { .. }) =>
                {
                    mask |= 1 << op.register;
                }
                _ => {}
            }
        }
        mask
    }

    fn emit_fp_v128_op(&mut self, op: Float, pair: bool, bail_depth: u32) {
        let dst = self.fpr_v128_local(op.dst);
        match op.op {
            FloatOp::Add | FloatOp::Sub | FloatOp::Mul | FloatOp::Div => {
                let a = self.fpr_v128_local(op.a);
                let rhs = self.fpr_v128_local(if op.op == FloatOp::Mul { op.c } else { op.b });
                self.f.local_get(a);
                self.f.local_get(rhs);
                match op.op {
                    FloatOp::Add => self.f.f32x4_add(),
                    FloatOp::Sub => self.f.f32x4_sub(),
                    FloatOp::Mul => self.f.f32x4_mul(),
                    FloatOp::Div => self.f.f32x4_div(),
                    _ => unreachable!(),
                }
                self.f.local_set(dst);
            }
            FloatOp::MulScalar(lane) => {
                let a = self.fpr_v128_local(op.a);
                let c = self.fpr_v128_local(op.c);
                let o = 4 * lane;
                self.f.local_get(a);
                self.f.local_get(c);
                self.f.local_get(c);
                self.f.i8x16_shuffle([
                    o,
                    o + 1,
                    o + 2,
                    o + 3,
                    o,
                    o + 1,
                    o + 2,
                    o + 3,
                    o,
                    o + 1,
                    o + 2,
                    o + 3,
                    o,
                    o + 1,
                    o + 2,
                    o + 3,
                ]);
                self.f.f32x4_mul();
                self.f.local_set(dst);
            }
            FloatOp::Sum(lane) => {
                let a = self.fpr_v128_local(op.a);
                let b = self.fpr_v128_local(op.b);
                let c = self.fpr_v128_local(op.c);
                self.f.local_get(a);
                self.f.local_get(b);
                self.f.local_get(b);
                self.f
                    .i8x16_shuffle([4, 5, 6, 7, 4, 5, 6, 7, 4, 5, 6, 7, 4, 5, 6, 7]);
                self.f.f32x4_add();
                self.f.local_set(self.loc.tmp_v128_a);
                if lane == 0 {
                    self.f.local_get(self.loc.tmp_v128_a);
                    self.f.local_get(c);
                    self.f
                        .i8x16_shuffle([0, 1, 2, 3, 20, 21, 22, 23, 0, 1, 2, 3, 20, 21, 22, 23]);
                } else {
                    self.f.local_get(c);
                    self.f.local_get(self.loc.tmp_v128_a);
                    self.f
                        .i8x16_shuffle([0, 1, 2, 3, 16, 17, 18, 19, 0, 1, 2, 3, 16, 17, 18, 19]);
                }
                self.f.local_set(dst);
            }
            FloatOp::Move => {
                let b = self.fpr_v128_local(op.b);
                self.f.local_get(b);
                self.f.local_set(dst);
            }
            FloatOp::Neg => {
                let b = self.fpr_v128_local(op.b);
                self.f.local_get(b);
                self.f.f32x4_neg();
                self.f.local_set(dst);
            }
            FloatOp::Abs => {
                let b = self.fpr_v128_local(op.b);
                self.f.local_get(b);
                self.f.f32x4_abs();
                self.f.local_set(dst);
            }
            FloatOp::Nabs => {
                let b = self.fpr_v128_local(op.b);
                self.f.local_get(b);
                self.f.f32x4_abs();
                self.f.f32x4_neg();
                self.f.local_set(dst);
            }
            FloatOp::Merge(first, second) => {
                let a = self.fpr_v128_local(op.a);
                let b = self.fpr_v128_local(op.b);
                let ao = 4 * first;
                let bo = 16 + 4 * second;
                self.f.local_get(a);
                self.f.local_get(b);
                self.f.i8x16_shuffle([
                    ao,
                    ao + 1,
                    ao + 2,
                    ao + 3,
                    bo,
                    bo + 1,
                    bo + 2,
                    bo + 3,
                    ao,
                    ao + 1,
                    ao + 2,
                    ao + 3,
                    bo,
                    bo + 1,
                    bo + 2,
                    bo + 3,
                ]);
                self.f.local_set(dst);
            }
            FloatOp::Madd
            | FloatOp::Msub
            | FloatOp::Nmadd
            | FloatOp::Nmsub
            | FloatOp::MaddScalar(_) => {
                let a = self.fpr_v128_local(op.a);
                let b = self.fpr_v128_local(op.b);
                let c = self.fpr_v128_local(op.c);
                let sub = matches!(op.op, FloatOp::Msub | FloatOp::Nmsub);
                let neg = matches!(op.op, FloatOp::Nmadd | FloatOp::Nmsub);
                self.f.local_get(a);
                self.f.f64x2_promote_low_f32x4();
                self.f.local_get(c);
                if let FloatOp::MaddScalar(lane) = op.op {
                    let o = 4 * lane;
                    self.f.local_get(c);
                    self.f.i8x16_shuffle([
                        o,
                        o + 1,
                        o + 2,
                        o + 3,
                        o,
                        o + 1,
                        o + 2,
                        o + 3,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                    ]);
                }
                self.f.f64x2_promote_low_f32x4();
                self.f.f64x2_mul();
                self.f.local_tee(self.loc.tmp_v128_a);
                self.f.local_get(b);
                self.f.f64x2_promote_low_f32x4();
                if sub {
                    self.f.f64x2_neg();
                }
                self.f.local_tee(self.loc.tmp_v128_b);
                self.f.f64x2_add();
                self.f.local_set(dst);
                self.guard_fused_v128_to(
                    self.loc.tmp_v128_a,
                    self.loc.tmp_v128_b,
                    dst,
                    neg,
                    bail_depth,
                );
                self.f.local_get(dst);
                if neg {
                    self.f.f64x2_neg();
                }
                self.f.f32x4_demote_f64x2_zero();
                self.f.local_tee(dst);
                self.f.local_get(dst);
                if pair {
                    self.f
                        .i8x16_shuffle([0, 1, 2, 3, 4, 5, 6, 7, 0, 1, 2, 3, 4, 5, 6, 7]);
                } else {
                    self.f
                        .i8x16_shuffle([0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3]);
                }
                self.f.local_set(dst);
            }
            _ => unreachable!("checked fp op"),
        }
    }

    fn guard_fused_v128_to(
        &mut self,
        p_loc: u32,
        b_loc: u32,
        sum_loc: u32,
        reject_zero: bool,
        bail_depth: u32,
    ) {
        const HALF_MIN: u64 = (1023 - 150) << 53;
        const MIN_NORMAL: u64 = (1023 - 126) << 53;
        const UPPER: u32 = ((MIN_NORMAL - HALF_MIN) >> 32) as u32;
        let u64x2 = |x: u64| {
            let b = x.to_le_bytes();
            [
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[0], b[1], b[2], b[3], b[4], b[5],
                b[6], b[7],
            ]
        };
        let u32x4 = |a: u32, b: u32| {
            let ab = a.to_le_bytes();
            let bb = b.to_le_bytes();
            [
                ab[0], ab[1], ab[2], ab[3], bb[0], bb[1], bb[2], bb[3], ab[0], ab[1], ab[2], ab[3],
                bb[0], bb[1], bb[2], bb[3],
            ]
        };
        self.f.local_get(sum_loc);
        self.f.local_get(sum_loc);
        self.f.f64x2_ne();
        self.f.local_get(sum_loc);
        self.f.i32_const(1);
        self.f.i64x2_shl();
        self.f.v128_const(u64x2(HALF_MIN));
        self.f.i64x2_sub();
        self.f.v128_const(u32x4(0, UPPER));
        self.f.i32x4_lt_u();
        self.f.v128_or();
        if reject_zero {
            self.f.local_get(sum_loc);
            self.f.v128_const([0; 16]);
            self.f.f64x2_eq();
            self.f.v128_or();
        }
        self.f.v128_any_true();
        let rel = self.f.rel_depth(bail_depth);
        self.f.br_if(rel);
        self.f.local_get(sum_loc);
        self.f.v128_const(u64x2(0x1fff_ffff));
        self.f.v128_and();
        self.f.v128_const(u64x2(0x1000_0000));
        self.f.i64x2_eq();
        self.f.v128_any_true();
        self.f.if_(BlockType::Empty);
        self.f.args(&[p_loc, b_loc, sum_loc]);
        self.f.invoke(self.direct().fma_fixup);
        self.f.local_set(sum_loc);
        self.f.end();
    }

    fn debit(&mut self, cycles: i32) {
        self.f.local_get(CD);
        self.f.i32_const(cycles);
        self.f.i32_sub();
        self.f.local_set(CD);
    }

    fn fallthrough(&mut self, b: &RegionBlock, link: Links) {
        if let Some(next) = b.fallthrough_target {
            self.jump_block(next.into());
        } else {
            self.push_pc(b.offset + 4 * b.insns.len() as u32);
            self.f.local_set(self.loc.exit_target);
            self.tail(
                link.fallthrough,
                link.fallthrough_entry_offset,
                if b.split_fallthrough {
                    Cause::RegionCapacity
                } else {
                    Cause::ExternalFallthrough
                },
            );
        }
    }

    fn branch(&mut self, blocks: &[RegionBlock], index: usize, br: Branch, link: Links) {
        let b = &blocks[index];
        let next = b.offset + 4 * b.insns.len() as u32;
        if br.link && br.target == Target::Relative(4) {
            // Even with the same successor on both paths, BO can decrement CTR.
            if self.emit_branch_condition(br) {
                self.f.drop_();
            }
            self.push_pc(next);
            self.store_reg_from_stack(Reg::Lr);
            self.fallthrough(b, link);
            return;
        }
        if br.link || b.branch_target.is_none() {
            match br.target {
                Target::Relative(delta) => self.push_pc((next - 4).wrapping_add_signed(delta)),
                Target::Absolute(addr) => self.f.i32_const(addr as i32),
                Target::Link | Target::Count => {
                    self.push_reg(if br.target == Target::Link {
                        Reg::Lr
                    } else {
                        Reg::Ctr
                    });
                    self.f.i32_const(-4);
                    self.f.i32_and();
                }
            }
            self.f.local_set(self.loc.exit_target);
        }
        if br.link {
            self.push_pc(next);
            self.store_reg_from_stack(Reg::Lr);
        }
        let conditional = if !self.compact
            && b.insns.len() >= 2
            && (br.options & 0b10100) == 0b00100
            && (br.condition & 3) < 3
            && let Op::Compare {
                field,
                a,
                b: rhs,
                signed,
            } = b.insns[b.insns.len() - 2].op
            && field == br.condition >> 2
        {
            let bit = br.condition & 3;
            let branch_if_true = (br.options & 8) != 0;
            if bit == 2 && rhs == Value::Imm(0) {
                self.push_operand(a);
                if branch_if_true {
                    self.f.i32_eqz();
                }
            } else {
                self.push_operand(a);
                self.push_operand(rhs);
                match (bit, branch_if_true, signed) {
                    (0, true, true) => self.f.i32_lt_s(),
                    (0, true, false) => self.f.i32_lt_u(),
                    (0, false, true) => self.f.i32_ge_s(),
                    (0, false, false) => self.f.i32_ge_u(),
                    (1, true, true) => self.f.i32_gt_s(),
                    (1, true, false) => self.f.i32_gt_u(),
                    (1, false, true) => self.f.i32_le_s(),
                    (1, false, false) => self.f.i32_le_u(),
                    (2, true, _) => self.f.i32_eq(),
                    (2, false, _) => self.f.i32_ne(),
                    _ => unreachable!(),
                }
            }
            true
        } else {
            self.emit_branch_condition(br)
        };
        if conditional {
            // Both edges publish these registers, so store them once, ahead of both.
            self.publish_unheld();
        }
        let not_taken = self.regs;
        if conditional {
            self.f.if_(BlockType::Empty);
        }
        // Only a taken backward transfer resets the poll interval, even
        // when the call, return or tail immediately unwinds to dispatch.
        if !br.link
            && let Some(dest) = b.branch_target
        {
            if usize::from(dest) <= index {
                self.reset_poll();
            }
        } else if let Target::Relative(distance) = br.target {
            // A fixed distance: forward leaves the interval alone.
            if distance <= 0 {
                self.reset_poll();
            }
        } else {
            self.f.local_get(self.loc.exit_target);
            self.push_pc(next - 4);
            self.f.i32_le_u();
            self.f.if_(BlockType::Empty);
            self.reset_poll();
            self.f.end();
        }
        let mut copy_disarmed = None;
        if br.link {
            self.play_call(br, link, next);
            self.fallthrough(b, link);
        } else if let Some(dest) = b.branch_target {
            let head = usize::from(dest);
            if head <= index {
                copy_disarmed = self.back_edge(blocks, index, head, next - 4);
            }
            self.jump_block(head);
        } else if br.target == Target::Link {
            self.commit();
            self.f.args(&[self.loc.exit_target, EXPECTED]);
            self.f.i32_eq();
            self.f.if_(BlockType::Empty);
            self.f.local_get(CD);
            self.f.return_();
            self.f.end();
            self.unwind(Cause::ReturnTarget);
        } else {
            if br.target == Target::Count {
                // CTR is aligned guest data. Holes in the switch and all
                // out-of-range values must leave through ordinary dispatch.
                let entered: Vec<usize> = switch_cases(blocks, index).collect();
                self.match_targets(&entered);
                let miss = self.f.block(BlockType::Empty);
                let mut cases = Vec::new();
                for i in entered {
                    let slot = ((blocks[i].offset - next) / 4) as usize;
                    cases.resize(slot + 1, 0);
                    cases[slot] = self.f.rel_depth(self.forward[i]);
                }
                if !cases.is_empty() {
                    self.f.local_get(self.loc.exit_target);
                    self.push_pc(next);
                    self.f.i32_sub();
                    self.f.i32_const(2);
                    self.f.i32_shr_u();
                    self.f.br_table(&cases, self.f.rel_depth(miss));
                }
                self.f.end();
                self.tail_lookup();
            } else if matches!(br.target, Target::Absolute(_)) {
                self.tail_lookup();
            } else {
                self.tail(
                    link.branch,
                    link.branch_entry_offset,
                    if b.split_branch {
                        Cause::RegionCapacity
                    } else {
                        Cause::ExternalBranch
                    },
                );
            }
        }
        if conditional {
            self.f.end();
            self.regs = not_taken;
            if let Some(disarmed) = copy_disarmed {
                self.f.i32_const(0);
                self.f.local_set(disarmed);
            }
            self.fallthrough(b, link);
        }
    }

    /// Go on at `exit_target` through the table of direct functions, or through dispatch.
    fn tail_lookup(&mut self) {
        self.commit();
        self.f
            .args(&[P_M, CD, self.loc.exit_target, EXPECTED, DEPTH]);
        let lookup = self.direct().tail_lookup;
        self.f.return_call(lookup.0, lookup.1);
    }

    fn guard_edge(&mut self, cause: Cause, tail: bool) {
        self.mload_i8(self.lay.entry_check_needed);
        self.f.if_(BlockType::Empty);
        self.unwind(cause);
        self.f.end();
        if tail {
            self.f.local_get(CD);
            self.f.i32_const(0);
            self.f.i32_le_s();
            self.f.if_(BlockType::Empty);
            self.service(1, PLAY_SERVICE_EDGE, Cause::Service);
            self.f.end();
        }
    }

    fn reset_poll(&mut self) {
        let reset = self.direct().play.config.play_lay.reset_cd;
        self.mstore_i32_val(reset, |s| s.f.local_get(CD));
    }

    fn next_depth(&mut self) {
        self.f.local_get(DEPTH);
        self.f.i32_const(1);
        self.f.i32_add();
    }

    fn tail(&mut self, edge: Option<u32>, offset: u32, cause: Cause) {
        let Some((id, callee)) = edge.and_then(|id| {
            self.direct()
                .functions
                .get(&((id >> BITS) as usize))
                .map(|&f| (id, f))
        }) else {
            if let Some(id) = edge.filter(|&id| self.direct().runs_in_place(id)) {
                self.commit();
                self.run_region(id, |s| s.f.local_get(EXPECTED));
                // It is back where this function's caller expects it.
                self.f.local_get(CD);
                self.f.return_();
                return;
            }
            self.unwind(cause);
            return;
        };
        self.commit();
        self.guard_edge(cause, true);

        self.f.local_get(P_M);
        self.f.i32_const((id & MASK) as i32);
        self.f.args(&[CD, self.loc.exit_target]);
        if offset != 0 {
            self.f.i32_const(offset as i32);
            self.f.i32_sub();
        }
        // The callee takes over this host frame, so a chain of transfers adds no depth.
        self.f.args(&[EXPECTED, DEPTH]);
        self.f.return_call(callee.0, callee.1);
    }

    /// Have the runtime run the region `id` at `exit_target`, which has no direct function,
    /// and go on only if it came back to the address that `expected` pushes. Every register is
    /// in `Machine`.
    fn run_region(&mut self, id: u32, expected: impl FnOnce(&mut Self)) {
        self.f.args(&[P_M, CD, self.loc.exit_target]);
        expected(self);
        self.f.i32_const(id as i32);
        self.f.invoke(self.direct().run_region);
        self.f.local_tee(CD);
        self.f.i32_const(i32::MIN);
        self.f.i32_eq();
        self.f.if_(BlockType::Empty);
        self.leave_unwound();
        self.f.end();
    }

    /// Return to dispatch after something else recorded the reason and published everything.
    fn leave_unwound(&mut self) {
        if self.compact {
            self.ret_const(i32::MIN);
        } else {
            self.f.i32_const(EXIT_UNWOUND);
            self.f.local_set(self.loc.tmp_i32_c);
            self.leave();
        }
    }

    fn play_call(&mut self, br: Branch, link: Links, next: u32) {
        self.known = [None; 32];
        let shard = self.direct();
        if !self.compact
            && let Some(leaf_ops) = shard.inlined_leaf(br, link)
        {
            self.guard_edge(Cause::CallGuard, false);
            let leaf_cycles = ((leaf_ops.len() + 1) as u64 * self.cost) as i32;

            self.f.local_get(CD);
            self.f.i32_const(leaf_cycles);
            self.f.i32_lt_s();
            self.f.if_(BlockType::Empty);
            self.unwind(Cause::Service);
            self.f.end();

            // The leaf runs in the caller's locals. What the caller's own code never
            // writes goes straight to `Machine`, because its exits would not publish it.
            self.inline_leaf = true;
            let Target::Relative(distance) = br.target else {
                unreachable!("an inlined leaf has a fixed address");
            };
            if leaf_ops.iter().any(|ins| matches!(ins.op, Op::Memory(_))) {
                let leaf = Cx {
                    off: (next - 4).wrapping_add(distance as u32),
                    total: leaf_ops.len() + 1,
                };
                self.emit_body(&leaf, leaf_ops);
            } else {
                for ins in leaf_ops {
                    self.emit_pure(&ins.op);
                }
            }
            self.inline_leaf = false;
            self.debit(leaf_cycles);
            // The leaf's own return goes backward when the leaf lies after the call.
            if distance + 4 * leaf_ops.len() as i32 >= 4 {
                self.reset_poll();
            }
            return;
        }
        let func = self.loc.tmp_i32_c;
        let callee_info = match br.target {
            Target::Relative(_) => link.branch.and_then(|id| {
                let region_id = (id >> BITS) as usize;
                let function = shard.functions.get(&region_id).copied()?;
                let summary = &shard.play.summaries[region_id - 1];
                (id & MASK == 0 || summary.any_entry).then_some((function, summary))
            }),
            _ => None,
        };
        let callee = callee_info.map(|(f, _)| f);
        let (reload_mem, reload_fp_ctrl) = callee_info.map_or((true, true), |(_, s)| {
            (s.may_change_mem_mask, s.writes_fp_ctrl)
        });
        // Also a call to code the translation has no link to, as in another section, looks its
        // target up.
        let looked_up = matches!(br.target, Target::Link | Target::Count) || link.branch.is_none();
        if callee.is_none() && !looked_up {
            if let Some(id) = link.branch.filter(|&id| shard.runs_in_place(id)) {
                self.commit();
                self.run_region(id, |s| s.push_pc(next));
                self.regs = RegState::default();
                self.play_reload_controls();
                return;
            }
            self.unwind(Cause::IneligibleCallee);
            return;
        }
        self.commit();
        if callee.is_none() {
            if !self.compact {
                // 1-entry monomorphic inline cache per dynamic call site:
                // zero-initialized locals miss on first entry, hit on repeated
                // C++ virtual/function-pointer calls inside loops. Any code
                // invalidation unwinds the frame via `guard_edge`/`check_continuation`.
                let ic_pc = self.f.alloc_local(I32);
                let ic_fn = self.f.alloc_local(I32);
                self.f.args(&[self.loc.exit_target, ic_pc]);
                self.f.i32_eq();
                self.f.local_get(ic_fn);
                self.f.i32_const(0);
                self.f.i32_ne();
                self.f.i32_and();
                self.f.if_(BlockType::Empty);
                self.f.local_get(ic_fn);
                self.f.local_set(func);
                self.f.else_();
                self.f.args(&[P_M, self.loc.exit_target]);
                self.f.invoke(shard.indirect);
                self.f.local_tee(func);
                self.f.local_set(ic_fn);
                self.f.local_get(self.loc.exit_target);
                self.f.local_set(ic_pc);
                self.f.end();
            } else {
                self.f.args(&[P_M, self.loc.exit_target]);
                self.f.invoke(shard.indirect);
                self.f.local_set(func);
            }
        }
        let shared = self.compact;
        if !shared {
            self.guard_edge(Cause::CallGuard, false);
        }
        if callee.is_none() {
            self.f.local_get(func);
            self.f.if_(BlockType::I32);
        }
        // The callee's block, and the PC of its first block.
        let entry = callee.and(link.branch).unwrap_or(0) & MASK;
        let base = |s: &mut Self| {
            s.f.local_get(s.loc.exit_target);
            if entry != 0 {
                s.f.i32_const(link.branch_entry_offset as i32);
                s.f.i32_sub();
            }
        };
        self.f.local_get(P_M);
        if shared {
            if let Some((sym, _)) = callee {
                self.f.i32_const_table_index(sym);
            } else {
                self.f.local_get(func);
            }
            self.f.args(&[CD, self.loc.exit_target]);
            self.push_pc(next);
            self.f.local_get(DEPTH);
            if entry == 0 {
                self.f.invoke(self.compact_helpers().call);
            } else {
                self.f.i32_const(entry as i32);
                base(self);
                self.f.invoke(self.compact_helpers().call_at);
            }
        } else {
            self.f.i32_const(entry as i32);
            self.f.local_get(CD);
            base(self);
            self.push_pc(next);
            self.next_depth();
            if let Some(callee) = callee {
                self.f.invoke(callee);
            } else {
                self.f.local_get(func);
                self.f.call_indirect(shard.signature, shard.table);
            }
        }
        if callee.is_none() {
            // No function starts at the target, but one may have it as a later block.
            self.f.else_();
            self.f.cold();
            self.f.args(&[P_M, CD, self.loc.exit_target]);
            self.push_pc(next);
            self.f.local_get(DEPTH);
            self.f.invoke(shard.call_lookup);
            self.f.end();
        }
        self.f.local_tee(CD);
        self.f.i32_const(i32::MIN);
        self.f.i32_eq();
        self.f.if_(BlockType::Empty);
        // The callee published what it changed and recorded the reason.
        self.leave_unwound();
        self.f.end();
        self.regs = RegState::default();
        if reload_mem {
            self.play_reload_mem_and_dsp();
        }
        if reload_fp_ctrl && let Some(loc) = self.loc.hid2_pse {
            self.mload_i32(self.lay.spr + 4 * 920);
            self.f.i32_const(HID2_PSE as i32);
            self.f.i32_and();
            self.f.local_set(loc);
        }
        if !shared {
            self.check_continuation(next);
        }
        self.known = [None; 32];
    }

    fn rfi(&mut self, cx: &Cx, word: u32) {
        self.store_pending();
        let shard = self.direct();
        let (id, func, base) = (self.loc.tmp_i32_a, self.loc.tmp_i32_b, self.loc.tmp_i32_c);
        self.f.block(BlockType::Empty);
        self.f.args(&[P_M, CD]);
        self.deadline();
        self.push_pc(cx.off);
        self.f.i32_const(word as i32);
        self.f.invoke(shard.rfi);
        self.f.local_tee(id);
        self.f.i32_eqz();
        self.f.br_if(0);
        self.f.local_get(id);
        self.mload_i32(self.lay.pc);
        self.f.invoke(shard.resume);
        self.f.local_set(base);
        self.f.local_set(func);
        self.f.local_get(P_M);
        self.deadline();
        self.f.local_get(func);
        self.f.i32_const(0);
        self.f.i32_ne();
        self.f.i32_const(word as i32);
        self.f.invoke(shard.rfi_enter);
        self.f.local_tee(CD);
        self.f.i32_const(0);
        self.f.i32_le_s();
        self.f.br_if(0);

        self.f.args(&[P_M, id]);
        self.f.i32_const(MASK as i32);
        self.f.i32_and();
        self.f.args(&[CD, base, EXPECTED]);
        self.f.local_get(DEPTH);
        self.f.local_get(func);
        self.f.return_call_indirect(shard.signature, shard.table);
        self.f.end();
        self.stop(Cause::SlowInstruction);
    }

    /// Try a recognized copy or fill at most once per loop entry or fresh
    /// slice. A zero-initialized local is armed on first entry.
    fn back_edge(
        &mut self,
        blocks: &[RegionBlock],
        index: usize,
        head: usize,
        latch: u32,
    ) -> Option<u32> {
        let start = blocks[head].offset;
        let b = &blocks[index];
        let idle = (head == index)
            .then(|| analysis::idle_shape(&b.insns))
            .flatten();
        let copy = if idle.is_none() && b.fallthrough_target.is_some() {
            alchemii_runtime::mem_loop(start, latch, |pc| {
                let body = &blocks[head..=index];
                let block = &body[body.partition_point(|b| b.offset <= pc).checked_sub(1)?];
                block
                    .insns
                    .get(((pc - block.offset) / 4) as usize)
                    .map(|i| i.word)
            })
        } else {
            None
        };
        let disarmed = copy.map(|_| self.f.alloc_local(I32));
        self.f.local_get(CD);
        self.f.i32_const(0);
        self.f.i32_le_s();
        self.f.if_(BlockType::Empty);
        self.store_pending();
        self.f.args(&[P_M, CD]);
        self.deadline();
        self.push_pc(latch);
        self.push_pc(start);
        self.f.invoke(self.direct().service);
        self.f.local_tee(CD);
        self.f.i32_const(0);
        self.f.i32_lt_s();
        self.f.if_(BlockType::Empty);
        self.stop(Cause::Service);
        self.f.end();
        self.check_continuation(start);
        self.confirm_singles(self.proven_at(head), start);
        if let Some(local) = disarmed {
            self.f.i32_const(0);
            self.f.local_set(local);
        }
        if let Some(idle) = idle {
            self.f.else_();
            let before = self.regs;
            self.store_pending();
            self.f.args(&[P_M, CD]);
            self.f.invoke(self.direct().sync);
            self.mstore_i32_val(self.lay.pc, |s| s.push_pc(start));
            self.emit_skip_idle(&idle, b.insns.len());
            self.f.local_get(P_M);
            self.deadline();
            self.f.invoke(self.direct().enter);
            self.f.local_tee(CD);
            self.f.i32_const(0);
            self.f.i32_le_s();
            self.f.if_(BlockType::Empty);
            self.stop(Cause::Service);
            self.f.end();
            self.regs = before;
            self.check_continuation(start);
            self.confirm_singles(self.proven_at(head), start);
        }
        // A back edge only resumes here when service ran no guest code.
        // DSP tracking and HID2[PSE] are unchanged across that continuation.
        self.play_reload_mem_mask();
        self.f.end();
        if let (Some(shape), Some(exit), Some(local)) = (copy, b.fallthrough_target, disarmed) {
            use alchemii_runtime::MemLoopGate;
            self.f.block(BlockType::Empty);
            self.f.local_get(local);
            self.f.br_if(0);
            self.f.i32_const(1);
            self.f.local_set(local);
            self.store_pending();
            self.mload_i8(self.lay.library_options);
            self.f.i32_const(alchemii_runtime::LIBRARY_LOOPS.into());
            self.f.i32_and();
            self.f.i32_eqz();
            self.f.br_if(0);
            match shape.gate {
                Some(MemLoopGate::Ctr { minimum }) => {
                    self.mload_i32(self.lay.ctr);
                    self.f.i32_const(minimum as i32);
                    self.f.i32_lt_u();
                    self.f.br_if(0);
                }
                Some(MemLoopGate::Difference {
                    a,
                    b,
                    negate,
                    below,
                }) => {
                    for (base, off) in if negate { [b, a] } else { [a, b] } {
                        self.f.i32_const(off);
                        if let Some(r) = base {
                            self.mload_i32(self.lay.gpr + 4 * u32::from(r));
                            self.f.i32_add();
                        }
                    }
                    self.f.i32_sub();
                    self.f.i32_const(below as i32);
                    self.f.i32_lt_u();
                    self.f.br_if(0);
                }
                None => {}
            }
            self.f.args(&[P_M, CD]);
            self.push_pc(start);
            self.push_pc(latch);
            self.f.invoke(self.direct().copy_loop);
            self.f.local_tee(self.loc.tmp_i32_a);
            self.f.i32_const(0);
            self.f.i32_le_s();
            self.f.br_if(0);
            self.f.local_get(self.loc.tmp_i32_a);
            self.f.local_set(CD);
            self.play_reload_controls();
            // The host loop moves bytes through integer registers only.
            self.load_regs(self.regs.valid);
            self.mload_i32(self.lay.pc);
            self.push_pc(start);
            self.f.i32_eq();
            self.f.br_if(0);
            self.f.i32_const(0);
            self.f.local_set(local);
            let before = self.regs;
            self.jump_block(exit.into());
            self.regs = before;
            self.f.end();
        }
        disarmed
    }

    /// Float GQR transfers use the same RAM banks and post-store hooks as
    /// scalar accesses. Other formats and device misses go to the runtime.
    pub(super) fn play_quantized(&mut self, op: Transfer, gqr: u8, single: bool, done: u32) {
        let slow = self.f.block(BlockType::Empty);
        self.mload_i32(self.lay.spr + 4 * (912 + u32::from(gqr)));
        self.f.i32_const(if op.store { 7 } else { 7 << 16 });
        self.f.i32_and();
        self.f.local_get(self.loc.tmp_i32_a);
        self.f.i32_const(3);
        self.f.i32_and();
        self.f.i32_or();
        self.f.br_if(0);
        let width = if single { 4 } else { 8 };
        if op.store {
            if let Some(image) = self.fpr_image(op.register) {
                self.f.local_get(image);
                if single {
                    self.f.i32x4_extract_lane(0);
                    self.f.i64_extend_i32_u();
                } else {
                    self.f.local_get(image);
                    self.f
                        .i8x16_shuffle([4, 5, 6, 7, 0, 1, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0]);
                    self.f.i64x2_extract_lane(0);
                }
            } else {
                self.push_quantized_bits(op.register, single);
            }
            self.f.local_set(self.loc.tmp_i64_a);
            self.ram_store(width, done);
        } else {
            let loaded = self.f.block(BlockType::Empty);
            self.ram_load(width, loaded);
            self.f.br(self.f.rel_depth(slow));
            self.f.end();
            self.f.local_get(self.loc.tmp_i64_a);
            if single {
                self.f.i32_wrap_i64();
                self.f.i32x4_splat();
                self.f.i32_const(1f32.to_bits() as i32);
                self.f.i32x4_replace_lane(1);
            } else {
                self.f.i64_const(32);
                self.f.i64_rotl();
                self.f.i64x2_splat();
            }
            self.store_fpr_image_from_stack(op.register, false);
            self.f.br(self.f.rel_depth(done));
        }
        self.f.end();
        self.f.cold();
    }

    /// Push the bits that a float quantized store of doubles writes, ps0 above ps1.
    pub(super) fn push_quantized_bits(&mut self, r: u8, single: bool) {
        if single {
            self.push_fpr_lane_i64(r, 0);
            self.f.invoke(self.direct().quantized_single);
            self.f.i64_extend_i32_u();
            return;
        }
        self.push_fpr_v128(r);
        self.f.local_tee(self.loc.tmp_v128_a);
        self.f.local_get(self.loc.tmp_v128_a);
        self.f.f64x2_eq();
        self.f.i64x2_all_true();
        self.f.if_(BlockType::I64);
        self.f.local_get(self.loc.tmp_v128_a);
        self.f.f32x4_demote_f64x2_zero();
        self.f.local_tee(self.loc.tmp_v128_b);
        self.f.local_get(self.loc.tmp_v128_b);
        self.f
            .i8x16_shuffle([4, 5, 6, 7, 0, 1, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0]);
        self.f.i64x2_extract_lane(0);
        self.f.else_();
        self.f.cold();
        self.push_fpr_lane_i64(r, 0);
        self.f.invoke(self.direct().quantized_single);
        self.f.i64_extend_i32_u();
        self.f.i64_const(32);
        self.f.i64_shl();
        self.push_fpr_lane_i64(r, 1);
        self.f.invoke(self.direct().quantized_single);
        self.f.i64_extend_i32_u();
        self.f.i64_or();
        self.f.end();
    }

    /// Append only a partial gather line. Completing one must run device logic.
    pub(super) fn gather_store(&mut self, width: u8, done: u32) {
        let p = self.play.expect("Play memory path").play_lay;
        let buf = self.loc.tmp_i32_b;
        let len = self.loc.tmp_i32_c;
        let end = self.loc.tmp_i32_d;
        self.f.block(BlockType::Empty);
        self.f.local_get(self.loc.tmp_i32_a);
        self.f.i32_const(0xcc00_8000u32 as i32);
        self.f.i32_sub();
        self.f.i32_const(32 - i32::from(width));
        self.f.i32_gt_u();
        self.f.br_if(0);
        self.mload_ptr(p.gather);
        self.f.local_tee(buf);
        self.f.i32_eqz();
        self.f.br_if(0);
        self.f.args(&[P_M, buf]);
        self.f.i32_add();
        self.f.local_tee(buf);
        self.f.i32_load8_u(0, p.gather_len);
        self.f.local_tee(len);
        self.f.i32_const(width.into());
        self.f.i32_add();
        self.f.local_tee(end);
        self.f.i32_const(32);
        self.f.i32_ge_u();
        self.f.br_if(0);
        self.f.args(&[buf, len]);
        self.f.i32_add();
        self.write_be(width);
        self.f.args(&[buf, end]);
        self.f.i32_store8(0, p.gather_len);
        self.f.local_get(P_M);
        self.mload_ptr(p.gather_bytes);
        self.f.i32_add();
        self.f.local_tee(buf);
        self.f.local_get(buf);
        self.f.i64_load(0, 0);
        self.f.i64_const(width.into());
        self.f.i64_add();
        self.f.i64_store(0, 0);
        self.f.br(self.f.rel_depth(done));
        self.f.end();
    }

    /// region_abi::play_inline_time_base. Reject an overflowing sum as
    /// well as a sum above the fast limit (the runtime saturates it).
    pub(super) fn play_time_base(&mut self, offset: usize) {
        let p = self.direct().play.config.play_lay;
        let now = self.loc.tmp_i64_a;
        let cycles = self.loc.tmp_i64_b;
        self.push_access_time(offset);
        self.f.local_set(now);
        self.f.local_get(now);
        self.mload_i64(self.lay.time);
        self.f.i64_sub();
        self.f.i64_const(0);
        self.f.local_get(now);
        self.mload_i64(self.lay.time);
        self.f.i64_ge_u();
        self.f.select();
        self.mload_i64(self.lay.pending_clock_cycles);
        self.f.i64_add();
        self.f.local_tee(cycles);
        self.f.i64_const(0x0fff_ffff);
        self.f.i64_le_u();
        self.f.local_get(cycles);
        self.mload_i64(self.lay.pending_clock_cycles);
        self.f.i64_ge_u();
        self.f.i32_and();
        self.mload_i64(p.tb_quot);
        self.f.i64_const(1);
        self.f.i64_sub();
        self.f.local_tee(now);
        self.f.i64_const(12);
        self.f.i64_lt_u();
        self.f.i32_and();
        self.f.if_(BlockType::I64);
        self.mload_i64(p.tb_ticks);
        self.f.args(&[now, cycles]);
        self.f.i64_add();
        self.f.i64_const(12);
        self.f.i64_div_u();
        self.f.i64_add();
        self.f.else_();
        self.f.args(&[P_M, CD]);
        self.f.i32_const((offset as u64 * self.cost) as i32);
        self.f.invoke(self.direct().time_base);
        self.f.end();
    }

    fn mtmsr(&mut self, cx: &Cx, reg: u8, cycles: i32) {
        let p = self.direct().play.config.play_lay;
        let (msr, changed, next) = (self.loc.tmp_i32_a, self.loc.tmp_i32_b, self.loc.tmp_i32_c);
        self.f.local_get(CD);
        self.f.i32_const(cycles);
        self.f.i32_sub();
        self.f.local_set(next);
        self.push_reg(Reg::Gpr(reg));
        self.f.i32_const(MSR_MASK as i32);
        self.f.i32_and();
        self.f.local_tee(msr);
        self.mload_i32(self.lay.msr);
        self.f.i32_xor();
        self.f.local_tee(changed);
        self.f.i32_const(!(MSR_EE | MSR_RI) as i32);
        self.f.i32_and();
        self.mload_i32(self.lay.msr);
        self.f.i32_const(MSR_PR as i32);
        self.f.i32_and();
        self.f.i32_or();
        self.f.i32_eqz();
        self.f.local_get(changed);
        self.f.i32_const(MSR_EE as i32);
        self.f.i32_and();
        self.f.i32_eqz();
        self.f.local_get(msr);
        self.f.i32_const(MSR_EE as i32);
        self.f.i32_and();
        self.f.if_(BlockType::I32);
        self.mload_i64(p.slice_end);
        self.f.local_get(next);
        self.f.i64_extend_i32_s();
        self.f.i64_sub();
        self.mload_i64(p.mtmsr_due);
        self.f.i64_lt_u();
        self.mload_i64(self.lay.back_limit);
        self.mload_i64(p.mtmsr_due);
        self.f.i64_le_u();
        self.f.i32_and();
        self.f.else_();
        self.mload_i32(p.mtmsr_quiet);
        self.f.i32_const(0);
        self.f.i32_ne();
        self.f.end();
        self.f.i32_or();
        self.f.i32_and();
        self.mload_i64(self.lay.back_limit);
        self.mload_i64(p.slice_end);
        self.f.i64_gt_u();
        self.mload_i64(p.slice_end);
        self.f.i64_eqz();
        self.f.i32_or();
        self.f.i32_and();
        self.f.if_(BlockType::Empty);
        self.f.local_get(changed);
        self.f.i32_const(MSR_EE as i32);
        self.f.i32_and();
        self.f.if_(BlockType::Empty);
        self.mstore_i32_val(p.reset_cd, |s| s.f.local_get(next));
        self.f.end();
        self.mstore_i32_val(self.lay.msr, |s| s.f.local_get(msr));
        self.f.else_();
        self.f.args(&[P_M, next, msr]);
        self.deadline();
        self.f.invoke(self.direct().mtmsr);
        self.f.local_tee(next);
        self.f.i32_const(i32::MIN);
        self.f.i32_eq();
        self.emit_abort_if_top(cx, cx.total - 1);
        self.play_reload_controls();
        self.f.end();
        self.f.local_get(next);
        self.f.local_set(CD);
    }

    fn fpr_v128_local(&mut self, reg: u8) -> u32 {
        let slot = &mut self.loc.fpr_v128[usize::from(reg)];
        if let Some(idx) = *slot {
            idx
        } else {
            let idx = self.f.alloc_local(ValType::V128);
            *slot = Some(idx);
            idx
        }
    }

    /// Lower a contiguous window of `Pair` or `Single` FP ops together with
    /// leading/interleaved `lfs`/`psq_l` loads and trailing `stfs`/`psq_st`
    /// stores in Wasm `v128` (`f32x4`) locals. Checks `FPSCR`, `GQR`, MEM1/MEM2
    /// bounds, `dsp_dirty`/`watched`, and live-in registers once
    /// per window, verifies no NaN before any RAM store, and writes back each
    /// modified FPR to `Machine.fpr` at most once.
    pub(super) fn play_float_run(
        &mut self,
        cx: &Cx,
        ops: &[Instruction],
        start: usize,
        fp_checked: &mut bool,
        pse_checked: &mut bool,
    ) -> usize {
        let pair = match ops[start].op {
            Op::Float(op) => match op.precision {
                Precision::Pair => true,
                Precision::Single => false,
                Precision::Double => return 0,
            },
            Op::Memory(op)
                if !op.store && !op.update && matches!(op.kind, TransferKind::Quantized { .. }) =>
            {
                true
            }
            Op::Memory(op) if !op.store && !op.update && op.kind == TransferKind::Float(4) => {
                // Peek past leading `lfs` loads to find the first `Op::Float`.
                // Only enter Pair mode from `lfs` if `HID2_PSE` is already checked
                // so a missing `HID2_PSE` never aborts before earlier `lfs` retire.
                let mut found = None;
                for ins in &ops[start + 1..] {
                    match ins.op {
                        Op::Memory(m)
                            if !m.store && !m.update && m.kind == TransferKind::Float(4) => {}
                        Op::Float(f) => {
                            found = Some(f.precision);
                            break;
                        }
                        _ => break,
                    }
                }
                match found {
                    Some(Precision::Single) => false,
                    Some(Precision::Pair) if *pse_checked => true,
                    _ => return 0,
                }
            }
            _ => return 0,
        };
        let reads_of = |op: Float| -> Option<u32> {
            if op.record || (op.precision == Precision::Pair) != pair {
                return None;
            }
            if !pair && op.precision != Precision::Single {
                return None;
            }
            match op.op {
                FloatOp::Add | FloatOp::Sub | FloatOp::Div => Some((1 << op.a) | (1 << op.b)),
                FloatOp::Mul => Some((1 << op.a) | (1 << op.c)),
                FloatOp::MulScalar(_) if pair => Some((1 << op.a) | (1 << op.c)),
                FloatOp::Madd | FloatOp::Msub | FloatOp::Nmadd | FloatOp::Nmsub => {
                    Some((1 << op.a) | (1 << op.b) | (1 << op.c))
                }
                FloatOp::MaddScalar(_) | FloatOp::Sum(_) if pair => {
                    Some((1 << op.a) | (1 << op.b) | (1 << op.c))
                }
                FloatOp::Move | FloatOp::Neg | FloatOp::Abs | FloatOp::Nabs if pair => {
                    Some(1 << op.b)
                }
                FloatOp::Merge(_, _) if pair => Some((1 << op.a) | (1 << op.b)),
                _ => None,
            }
        };

        struct BaseSpan {
            base: u8,
            /// The root of the block's checked pointer, if the base has one.
            root: Option<usize>,
            min_off: i32,
            max_end: i32,
            has_load: bool,
            has_store: bool,
            /// The host pointers of `min_off` for loads and stores.
            ptr: [u32; 2],
        }
        let mut bases: Vec<BaseSpan> = Vec::new();
        let mut add_base =
            |base: u8, off: i32, width: i32, store: bool, root: Option<usize>| -> bool {
                let end_off = match off.checked_add(width) {
                    Some(e) => e,
                    None => return false,
                };
                if let Some(bs) = bases.iter_mut().find(|b| b.base == base && b.root == root) {
                    let nmin = bs.min_off.min(off);
                    let nmax = bs.max_end.max(end_off);
                    if root.is_none() && nmax.saturating_sub(nmin) > 64 {
                        return false;
                    }
                    bs.min_off = nmin;
                    bs.max_end = nmax;
                    bs.has_load |= !store;
                    bs.has_store |= store;
                    true
                } else {
                    if bases.len() >= 4 {
                        return false;
                    }
                    bases.push(BaseSpan {
                        base,
                        root,
                        min_off: off,
                        max_end: end_off,
                        has_load: !store,
                        has_store: store,
                        ptr: [0; 2],
                    });
                    true
                }
            };

        let mut live_in = 0u32;
        let mut written = 0u32;
        let mut fp_op_count = 0usize;
        let mut mem_op_count = 0usize;
        let mut gqr_load_mask = 0u8;
        let mut gqr_store_mask = 0u8;
        let mut seen_store = false;
        // Slow arms the operations would have on their own, and the proofs they leave.
        let mut slow_arms = 0usize;
        let mut proven = self.regs.proven_single;
        let mut last_base = None;
        let mut store_start = None;
        let mut end = start;
        while end < ops.len() {
            match ops[end].op {
                Op::Float(op) if !seen_store => {
                    let Some(reads) = reads_of(op) else {
                        break;
                    };
                    live_in |= reads & !written;
                    written |= 1 << op.dst;
                    fp_op_count += 1;
                    let fused = matches!(
                        op.op,
                        FloatOp::Madd
                            | FloatOp::Msub
                            | FloatOp::Nmadd
                            | FloatOp::Nmsub
                            | FloatOp::MaddScalar(_)
                    );
                    let checked = single_arithmetic_inputs(op).is_some_and(|n| n & !proven != 0);
                    slow_arms += usize::from(fused || checked);
                    proven = residency::update_proven_single(op, proven);
                    last_base = None;
                    end += 1;
                }
                Op::Memory(op) if !op.update => {
                    let (Some(base), Value::Imm(off_u)) = (op.address.base, op.address.offset)
                    else {
                        break;
                    };
                    let off = off_u as i32;
                    if (off & 3) != 0 {
                        break;
                    }
                    let (width, gqr_opt) = match op.kind {
                        TransferKind::Float(4) => (4i32, None),
                        TransferKind::Quantized { gqr, single } if pair => {
                            (if single { 4 } else { 8 }, Some(gqr))
                        }
                        _ => break,
                    };
                    // No instruction of the run changes a base register.
                    let root = self.pointer_place(start, end).map(|place| place.0);
                    if op.store {
                        if fp_op_count == 0 {
                            break;
                        }
                        if !add_base(base, off, width, true, root) {
                            break;
                        }
                        if let Some(gqr) = gqr_opt.filter(|_| root.is_none()) {
                            gqr_store_mask |= 1 << gqr;
                        }
                        live_in |= (1 << op.register) & !written;
                        if store_start.is_none() {
                            store_start = Some(end);
                        }
                        seen_store = true;
                        mem_op_count += 1;
                        slow_arms += usize::from(gqr_opt.is_some() || last_base != Some(base));
                        last_base = Some(base);
                        end += 1;
                    } else {
                        if seen_store {
                            break;
                        }
                        if !add_base(base, off, width, false, root) {
                            break;
                        }
                        if let Some(gqr) = gqr_opt.filter(|_| root.is_none()) {
                            gqr_load_mask |= 1 << gqr;
                        }
                        written |= 1 << op.register;
                        proven |= 1 << op.register;
                        mem_op_count += 1;
                        slow_arms += usize::from(gqr_opt.is_some() || last_base != Some(base));
                        last_base = Some(base);
                        end += 1;
                    }
                }
                _ => break,
            }
        }
        let count = end - start;
        if fp_op_count == 0 || slow_arms < 2 || (mem_op_count > 0 && !self.has_mem_setup) {
            return 0;
        }
        let store_idx = store_start.unwrap_or(end);
        self.emit_fp_available(cx, start, true, pair, fp_checked, pse_checked);
        self.pointers.now = end - 1;
        for bs in &mut bases {
            bs.ptr = if let Some(root) = bs.root {
                self.open_pointer(start, root);
                let span = self.pointer_start(root);
                [false, true].map(|store| self.pointer((root, span), store).0)
            } else {
                [self.f.alloc_local(I32); 2]
            };
        }

        // Both paths start from the same registers.
        let pointers = bases.iter().fold(0, |mask, b| mask | 1u64 << b.base);
        self.load_regs(pointers & !self.regs.valid);
        if pair {
            self.hold_fprs(live_in);
        }
        let before = self.regs;

        let done = self.f.block(BlockType::Empty);
        let fallback = self.f.block(BlockType::Empty); // fallback target (label 0)

        // Guard GQR float formats when psq_l / psq_st are included.
        for gqr in 0..8u8 {
            let mut mask = 0i32;
            if gqr_store_mask & (1 << gqr) != 0 {
                mask |= 7;
            }
            if gqr_load_mask & (1 << gqr) != 0 {
                mask |= 7 << 16;
            }
            if mask != 0 {
                self.mload_i32(self.lay.spr + 4 * (912 + u32::from(gqr)));
                self.f.i32_const(mask);
                self.f.i32_and();
                self.f.br_if(0);
            }
        }

        // Guard MEM1/MEM2 bounds, alignment, and dsp_dirty/watched per base.
        let banks: &[(u32, u32, u32, u32, u32, bool)] = if self.wii {
            &[
                (
                    0x8000_0000,
                    0x0180_0000,
                    self.lay.checked_read1,
                    2,
                    self.loc.mem1,
                    false,
                ),
                (
                    0x9000_0000,
                    self.lay.mem2_fast_len,
                    self.lay.checked_read2,
                    8,
                    self.loc.mem2,
                    true,
                ),
            ]
        } else {
            &[(
                0x8000_0000,
                0x0180_0000,
                self.lay.checked_read1,
                2,
                self.loc.mem1,
                false,
            )]
        };
        for bs in &bases {
            if bs.root.is_some() {
                self.f.local_get(bs.ptr[usize::from(bs.has_store)]);
                self.f.i32_eqz();
                self.f.br_if(self.f.rel_depth(fallback));
                continue;
            }
            let span_len = (bs.max_end - bs.min_off) as u32;
            self.push_reg(Reg::Gpr(bs.base));
            self.f.local_tee(self.loc.tmp_i32_a);
            self.f.i32_const(3);
            self.f.i32_and();
            self.f.br_if(self.f.rel_depth(fallback));
            self.f.local_get(self.loc.tmp_i32_a);
            if bs.min_off != 0 {
                self.f.i32_const(bs.min_off);
                self.f.i32_add();
            }
            self.f.i32_const(0xbfff_ffffu32 as i32);
            self.f.i32_and();
            self.f.local_set(self.loc.tmp_i32_b);

            let span_ready = self.f.block(BlockType::Empty);
            for &(bank_base, bank_size, read_bit, store_bit, mem_loc, mem2) in banks {
                let Some(max_off) = bank_size.checked_sub(span_len) else {
                    continue;
                };
                let req_mask = (if bs.has_load { read_bit } else { 0 })
                    | (if bs.has_store { store_bit } else { 0 });
                self.f.local_get(self.loc.tmp_i32_b);
                self.f.i32_const(bank_base as i32);
                self.f.i32_sub();
                self.f.local_tee(self.loc.tmp_i32_c); // ram_off
                self.f.i32_const(max_off as i32);
                self.f.i32_le_u();
                self.f.local_get(self.loc.mem_mask);
                self.f.i32_const(req_mask as i32);
                self.f.i32_and();
                self.f.i32_const(req_mask as i32);
                self.f.i32_eq();
                self.f.i32_and();
                self.f.if_(BlockType::Empty);

                if bs.has_store {
                    self.push_dsp_dirty();
                    self.f.local_get(if mem2 {
                        self.loc.watched2
                    } else {
                        self.loc.watched1
                    });
                    self.f.local_get(self.loc.tmp_i32_c);
                    self.f.i32_const(8);
                    self.f.i32_shr_u();
                    self.f.i32_add();
                    self.f.i32_load16_u(0, 0);
                    self.f.local_get(self.loc.tmp_i32_c);
                    self.f.i32_const(5);
                    self.f.i32_shr_u();
                    self.f.i32_const(7);
                    self.f.i32_and();
                    self.f.i32_shr_u();
                    self.f.i32_const(if span_len <= 32 { 3 } else { 7 });
                    self.f.i32_and();
                    self.f.i32_or();
                    self.f.br_if(self.f.rel_depth(fallback));
                }
                self.f.local_get(mem_loc);
                self.f.local_get(self.loc.tmp_i32_c);
                self.f.i32_add();
                self.f.local_set(bs.ptr[0]);
                self.f.br(self.f.rel_depth(span_ready));
                self.f.end();
            }
            self.f.br(self.f.rel_depth(fallback));
            self.f.end(); // end span_ready
        }

        // Copy what the run reads as `f32x4`, checking what is not already held as singles.
        // Lanes 2..3 mirror lanes 0..1 so `f32x4.div` never hits 0.0/0.0 and
        // `f32x4.ne` checks both active lanes cleanly.
        let mirror = if pair {
            [0, 1, 2, 3, 4, 5, 6, 7, 0, 1, 2, 3, 4, 5, 6, 7]
        } else {
            [0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3]
        };
        for r in (0..32u8).filter(|r| live_in & (1 << r) != 0) {
            let loc = self.fpr_v128_local(r);
            if let Some(image) = self.fpr_image(r) {
                self.f.args(&[image, image]);
                self.f.i8x16_shuffle(mirror);
                self.f.local_set(loc);
                continue;
            }
            if pair {
                self.push_fpr_v128(r);
            } else {
                self.push_fpr_lane_f64(r, 0);
                self.f.f64x2_splat();
            }
            self.f.local_tee(self.loc.tmp_v128_a);
            self.f.f32x4_demote_f64x2_zero();
            self.f.local_tee(loc);
            self.f.local_get(loc);
            self.f.i8x16_shuffle(mirror);
            self.f.local_tee(loc);
            self.f.f64x2_promote_low_f32x4();
            self.f.local_get(self.loc.tmp_v128_a);
            self.f.f64x2_ne();
            self.f.v128_any_true();
            self.f.br_if(0);
        }

        // The host pointer of an access and the offset from it.
        let place = |s: &Self, index: usize, op: Transfer| {
            let (Some(base), Value::Imm(offset)) = (op.address.base, op.address.offset) else {
                unreachable!("checked window address");
            };
            let root = s.pointer_place(start, index);
            let span = bases
                .iter()
                .find(|b| b.base == base && b.root == root.map(|place| place.0))
                .expect("base tracked in window");
            match root {
                Some(place) => s.pointer(place, op.store),
                None => (span.ptr[0], (offset as i32 - span.min_off) as u32),
            }
        };
        // Execute all loads and FP ops in Wasm `v128` locals (no RAM stores yet).
        let mut arith_written = 0u32;
        for (index, ins) in ops.iter().enumerate().take(store_idx).skip(start) {
            match ins.op {
                Op::Memory(op) => {
                    let (ptr, rel) = place(self, index, op);
                    let dst = self.fpr_v128_local(op.register);
                    // If an earlier arithmetic op wrote this FPR, check it for NaN before overwriting.
                    if arith_written & (1 << op.register) != 0 {
                        self.f.local_get(dst);
                        self.f.local_get(dst);
                        self.f.f32x4_ne();
                        self.f.v128_any_true();
                        self.f.br_if(0);
                        arith_written &= !(1 << op.register);
                    }
                    match op.kind {
                        TransferKind::Float(4) => {
                            self.f.local_get(ptr);
                            self.f.i32_load(0, rel);
                            self.emit_bswap32_inline();
                            self.f.i32x4_splat();
                            self.f.local_set(dst);
                        }
                        TransferKind::Quantized { single: true, .. } => {
                            self.f.local_get(ptr);
                            self.f.i32_load(0, rel);
                            self.emit_bswap32_inline();
                            self.f.i32x4_splat();
                            self.f.i32_const(0x3f80_0000);
                            self.f.i32x4_replace_lane(1);
                            self.f.i32_const(0x3f80_0000);
                            self.f.i32x4_replace_lane(3);
                            self.f.local_set(dst);
                        }
                        TransferKind::Quantized { .. } => {
                            // Both words in both halves, each byte-swapped in place.
                            self.f.local_get(ptr);
                            self.f.v128_load64_splat(0, rel);
                            self.f.local_tee(self.loc.tmp_v128_a);
                            self.f.local_get(self.loc.tmp_v128_a);
                            self.f.i8x16_shuffle(SWAP_WORDS);
                            self.f.local_set(dst);
                        }
                        _ => unreachable!("checked window load kind"),
                    }
                    continue;
                }
                Op::Float(_) => {}
                _ => unreachable!("checked float window"),
            }
            let Op::Float(op) = ins.op else {
                unreachable!("checked float run");
            };
            let dst = self.fpr_v128_local(op.dst);
            if matches!(
                op.op,
                FloatOp::Move | FloatOp::Neg | FloatOp::Abs | FloatOp::Nabs | FloatOp::Merge(_, _)
            ) {
                if arith_written & (1 << op.dst) != 0 {
                    self.f.local_get(dst);
                    self.f.local_get(dst);
                    self.f.f32x4_ne();
                    self.f.v128_any_true();
                    self.f.br_if(0);
                    arith_written &= !(1 << op.dst);
                }
            } else {
                arith_written |= 1 << op.dst;
            }
            self.emit_fp_v128_op(op, pair, fallback);
        }

        // Reject if any modified FPR ended up NaN (preserves exact PPC NaN payload).
        let mut any_nan = false;
        for r in 0..32u8 {
            if written & (1 << r) == 0 {
                continue;
            }
            let loc = self.fpr_v128_local(r);
            self.f.local_get(loc);
            self.f.local_get(loc);
            self.f.f32x4_ne();
            if any_nan {
                self.f.v128_or();
            }
            any_nan = true;
        }
        if any_nan {
            self.f.v128_any_true();
            self.f.br_if(0);
        }

        // Execute trailing `stfs`/`psq_st` stores directly from `v128` locals
        // (all guards and NaN checks have passed; zero Machine.fpr round-trips).
        for (index, ins) in ops.iter().enumerate().take(end).skip(store_idx) {
            let Op::Memory(op) = ins.op else {
                unreachable!("checked trailing window store");
            };
            let (ptr, rel) = place(self, index, op);
            let src = self.fpr_v128_local(op.register);
            match op.kind {
                TransferKind::Float(4) => {
                    self.f.local_get(ptr);
                    self.f.local_get(src);
                    self.f.i32x4_extract_lane(0);
                    self.emit_bswap32_inline();
                    self.f.i32_store(0, rel);
                }
                TransferKind::Quantized { single: true, .. } => {
                    self.f.local_get(ptr);
                    self.f.local_get(src);
                    self.f.i32x4_extract_lane(0);
                    self.emit_bswap32_inline();
                    self.f.i32_store(0, rel);
                }
                TransferKind::Quantized { .. } => {
                    self.f.local_get(ptr);
                    self.f.args(&[src, src]);
                    self.f.i8x16_shuffle(SWAP_WORDS);
                    self.f.v128_store64_lane(0, rel, 0);
                }
                _ => unreachable!("checked trailing store kind"),
            }
        }

        // PSE was checked before the run, so every result fills both lanes. One that the other
        // path may not leave as a single is widened here too.
        for r in (0..32u8).filter(|r| written & (1 << r) != 0) {
            let loc = self.fpr_v128_local(r);
            self.f.local_get(loc);
            if proven & (1 << r) != 0 {
                self.store_fpr_image_from_stack(r, true);
            } else {
                self.f.f64x2_promote_low_f32x4();
                self.store_fpr_v128_from_stack(r);
            }
        }
        self.regs.proven_single = proven;
        self.f.br(self.f.rel_depth(done));
        self.f.end(); // end fallback
        self.f.cold();

        // Cold exact fallback: the fast path has changed no guest state yet.
        let fast = std::mem::replace(&mut self.regs, before);
        self.cold = true;
        for (i, ins) in ops[start..end].iter().enumerate() {
            match ins.op {
                Op::Float(op) => {
                    let masked = single_arithmetic_inputs(op).is_some();
                    self.emit_exact_float_inner(cx, op, ins.word, start + i, false, masked);
                    self.regs.proven_single =
                        residency::update_proven_single(op, self.regs.proven_single);
                }
                Op::Memory(op) if matches!(op.kind, TransferKind::Quantized { .. }) => {
                    self.emit_memory(cx, op, start + i);
                }
                Op::Memory(op) => self.compact_access(cx, op, start + i),
                _ => unreachable!("checked window fallback op"),
            }
        }
        self.cold = false;
        self.regs.proven_single = proven;
        self.later_singles = residency::later_singles(&ops[end..]);
        self.meet(fast);
        self.f.end(); // end done
        count
    }

    /// Reject binary32 midpoints, binary32 subnormals, and NaNs on a binary64
    /// value whose bits are on top of the stack (leaves bits in `tmp_i64_a`).
    /// Accepts ±0.0, all normal binary32 values, and ±inf (matching `llvm.rs`).
    fn guard_single_lane(&mut self, reject_zero: bool) {
        const HALF_MIN: u64 = (1023 - 150) << 53;
        const MIN_NORMAL: u64 = (1023 - 126) << 53;
        self.f.local_tee(self.loc.tmp_i64_a);
        // NaN check: (bits << 1) >_u (0x7ff0_0000_0000_0000 << 1)
        self.f.i64_const(1);
        self.f.i64_shl();
        self.f.local_tee(self.loc.tmp_i64_b); // magnitude = bits << 1
        self.f.i64_const((f64::INFINITY.to_bits() << 1) as i64);
        self.f.i64_gt_u();
        self.f.br_if(0);
        if reject_zero {
            self.f.local_get(self.loc.tmp_i64_b);
            self.f.i64_eqz();
            self.f.br_if(0);
        }
        // Binary32 subnormal range: (magnitude - HALF_MIN) <_u (MIN_NORMAL - HALF_MIN)
        self.f.local_get(self.loc.tmp_i64_b);
        self.f.i64_const(HALF_MIN as i64);
        self.f.i64_sub();
        self.f.i64_const((MIN_NORMAL - HALF_MIN) as i64);
        self.f.i64_lt_u();
        self.f.br_if(0);
        // Binary32 midpoint: (bits & 0x1fff_ffff) == 0x1000_0000
        self.f.local_get(self.loc.tmp_i64_a);
        self.f.i32_wrap_i64();
        self.f.i32_const(0x1fff_ffff);
        self.f.i32_and();
        self.f.i32_const(0x1000_0000);
        self.f.i32_eq();
        self.f.br_if(0);
    }

    /// Check that a binary64 value in `reg[lane]` is an exact binary32 normal or
    /// ±0.0 so that `a * c` is exact in binary64 without rounding.
    fn check_exact_single_or_zero_local(&mut self, reg: u8, lane: u8) {
        self.push_fpr_lane_i64(reg, lane);
        self.f.local_tee(self.loc.tmp_i64_a);
        self.f.i32_wrap_i64();
        self.f.i32_const(0x1fff_ffff);
        self.f.i32_and();
        self.f.br_if(0);
        // Zero passes; otherwise require normal binary32 exponent 897..=1150.
        self.f.local_get(self.loc.tmp_i64_a);
        self.f.i64_const(1);
        self.f.i64_shl();
        self.f.local_tee(self.loc.tmp_i64_b);
        self.f.i64_const(0);
        self.f.i64_ne();
        self.f.if_(BlockType::Empty);
        self.f.local_get(self.loc.tmp_i64_b);
        self.f.i64_const(53);
        self.f.i64_shr_u();
        self.f.i32_wrap_i64();
        self.f.i32_const(897);
        self.f.i32_sub();
        self.f.i32_const(1150 - 897);
        self.f.i32_gt_u();
        self.f.br_if(1);
        self.f.end();
    }

    pub(super) fn play_float(&mut self, cx: &Cx, op: Float, word: u32, offset: usize) {
        if !float_arithmetic_inline(op) {
            self.emit_exact_float(cx, op, word, offset, false);
            return;
        }
        let single = op.precision != Precision::Double;
        let pair = op.precision == Precision::Pair;
        let proven_inputs = single_arithmetic_inputs(op)
            .is_some_and(|need| (self.regs.proven_single & need) == need);

        // Spec 05 §10.3: when all operand lanes read by scalar single or paired-single
        // add/sub/mul/div are proven singles under fast conditions, binary32 arithmetic
        // is exact in a single rounding step (including subnormals) with no fallback.
        if proven_inputs {
            match op.op {
                FloatOp::Add | FloatOp::Sub | FloatOp::Mul | FloatOp::Div => {
                    let rhs = if op.op == FloatOp::Mul { op.c } else { op.b };
                    if pair {
                        self.ensure_singles((1u32 << op.a) | (1u32 << rhs));
                        let inputs = [op.a, rhs].map(|r| self.fpr_sp_local(r));
                        self.f.args(&inputs);
                    } else {
                        self.push_fpr_f32(op.a);
                        self.push_fpr_f32(rhs);
                    }
                    match (op.op, pair) {
                        (FloatOp::Add, true) => self.f.f32x4_add(),
                        (FloatOp::Sub, true) => self.f.f32x4_sub(),
                        (FloatOp::Mul, true) => self.f.f32x4_mul(),
                        (_, true) => self.f.f32x4_div(),
                        (FloatOp::Add, false) => self.f.f32_add(),
                        (FloatOp::Sub, false) => self.f.f32_sub(),
                        (FloatOp::Mul, false) => self.f.f32_mul(),
                        (_, false) => self.f.f32_div(),
                    }
                    if !pair {
                        self.f.f32x4_splat();
                    }
                    self.store_fpr_image_from_stack(op.dst, true);
                    return;
                }
                FloatOp::MulScalar(lane) => {
                    self.ensure_singles((1u32 << op.a) | (1u32 << op.c));
                    let (a, c) = (self.fpr_sp_local(op.a), self.fpr_sp_local(op.c));
                    self.f.args(&[a, c]);
                    self.f.f32x4_extract_lane(lane);
                    self.f.f32x4_splat();
                    self.f.f32x4_mul();
                    self.store_fpr_image_from_stack(op.dst, true);
                    return;
                }
                FloatOp::Sum(lane) => {
                    self.ensure_singles((1u32 << op.a) | (1u32 << op.b));
                    let copied = self.regs.proven_single & (1u32 << op.c) != 0;
                    if copied {
                        self.ensure_images(1u32 << op.c);
                        let c = self.fpr_sp_local(op.c);
                        self.f.local_get(c);
                    } else {
                        self.ensure_fprs(1u32 << op.c);
                        self.push_fpr_v128(op.c);
                    }
                    let (a, b) = (self.fpr_sp_local(op.a), self.fpr_sp_local(op.b));
                    self.f.local_get(a);
                    self.f.f32x4_extract_lane(0);
                    self.f.local_get(b);
                    self.f.f32x4_extract_lane(1);
                    self.f.f32_add();
                    if copied {
                        self.f.f32x4_replace_lane(lane);
                        let quiet = self.regs.quiet & (1u32 << op.c) != 0;
                        self.store_fpr_image_from_stack(op.dst, quiet);
                    } else {
                        self.f.f64_promote_f32();
                        self.f.i64_reinterpret_f64();
                        self.f.i64x2_replace_lane(lane);
                        self.store_fpr_v128_from_stack(op.dst);
                    }
                    return;
                }
                _ => {}
            }
        }

        // The fused operations compute in double precision either way.
        let reads = residency::float_read_mask(op);
        if !pair {
            // Half a pair is loaded where it is used. Loading all of it would wait for an
            // `lfd` that has just written that half.
            self.ensure_fprs(reads & self.regs.fprs());
        } else if proven_inputs {
            self.hold_fprs(reads);
        } else {
            self.ensure_fprs(reads);
        }
        let before = self.regs;
        let apply_single_mask = single && single_arithmetic_inputs(op).is_some();
        let done = self.f.block(BlockType::Empty);
        let fallback = self.f.block(BlockType::Empty);
        match op.op {
            FloatOp::Add | FloatOp::Sub | FloatOp::Mul | FloatOp::Div | FloatOp::Reciprocal => {
                // Binary64 rounds the exact result once, for any operands. Rounding that to
                // single is the same as rounding the exact result unless the binary64 result
                // is a binary32 midpoint, which the exact one may only be near, or is in the
                // binary32 subnormal range. `guard_single_lane` sends both, and NaNs, to the
                // runtime, so wide single operands need no check. `fres` divides one by B.
                let inputs = match op.op {
                    FloatOp::Mul => [Some(op.a), Some(op.c)],
                    FloatOp::Reciprocal => [None, Some(op.b)],
                    _ => [Some(op.a), Some(op.b)],
                };
                for input in inputs {
                    match (input, pair) {
                        (Some(reg), true) => self.push_fpr_v128(reg),
                        (Some(reg), false) => self.push_fpr_lane_f64(reg, 0),
                        (None, true) => {
                            let one = 1f64.to_bits().to_le_bytes();
                            let mut bytes = [0; 16];
                            bytes[..8].copy_from_slice(&one);
                            bytes[8..].copy_from_slice(&one);
                            self.f.v128_const(bytes);
                        }
                        (None, false) => self.f.f64_const(1.),
                    }
                }
                type Emit = fn(&mut FuncBody);
                let ops: (Emit, Emit) = match op.op {
                    FloatOp::Add => (FuncBody::f64_add, FuncBody::f64x2_add),
                    FloatOp::Sub => (FuncBody::f64_sub, FuncBody::f64x2_sub),
                    FloatOp::Mul => (FuncBody::f64_mul, FuncBody::f64x2_mul),
                    FloatOp::Div | FloatOp::Reciprocal => (FuncBody::f64_div, FuncBody::f64x2_div),
                    _ => unreachable!("checked arithmetic"),
                };
                if pair {
                    ops.1(&mut self.f);
                    let result = self.loc.tmp_v128_a;
                    self.f.local_set(result);
                    for lane in 0..2 {
                        self.f.local_get(result);
                        self.f.i64x2_extract_lane(lane);
                        self.guard_single_lane(false);
                    }
                    self.f.local_get(result);
                    self.f.f32x4_demote_f64x2_zero();
                    self.store_fpr_image_from_stack(op.dst, true);
                } else {
                    ops.0(&mut self.f);
                    self.f.i64_reinterpret_f64();
                    if single {
                        self.guard_single_lane(false);
                        self.f.local_get(self.loc.tmp_i64_a);
                        self.f.f64_reinterpret_i64();
                        self.f.f32_demote_f64();
                        self.f.f32x4_splat();
                        self.store_fpr_image_from_stack(op.dst, true);
                    } else {
                        self.f.local_tee(self.loc.tmp_i64_a);
                        self.f.i64_const(1);
                        self.f.i64_shl();
                        self.f.i64_const((f64::INFINITY.to_bits() << 1) as i64);
                        self.f.i64_gt_u();
                        self.f.br_if(0);
                        self.f.local_get(self.loc.tmp_i64_a);
                        self.store_fpr_ps0_i64_from_stack(op.dst);
                    }
                }
            }
            FloatOp::MulScalar(lane) => {
                // Any operands, as for `Mul` above.
                self.push_fpr_v128(op.a);
                self.push_fpr_lane_f64(op.c, lane);
                self.f.f64x2_splat();
                self.f.f64x2_mul();
                let result = self.loc.tmp_v128_a;
                self.f.local_set(result);
                for l in 0..2 {
                    self.f.local_get(result);
                    self.f.i64x2_extract_lane(l);
                    self.guard_single_lane(false);
                }
                self.f.local_get(result);
                self.f.f32x4_demote_f64x2_zero();
                self.store_fpr_image_from_stack(op.dst, true);
            }
            FloatOp::Sum(lane) => {
                self.push_fpr_lane_f64(op.a, 0);
                self.push_fpr_lane_f64(op.b, 1);
                self.f.f64_add();
                self.f.i64_reinterpret_f64();
                self.guard_single_lane(false);
                let other = 1 - lane;
                self.push_fpr_lane_i64(op.c, other);
                self.f.local_set(self.loc.tmp_i64_b);
                self.f.local_get(self.loc.tmp_i64_a);
                self.f.f64_reinterpret_i64();
                self.f.f32_demote_f64();
                self.f.f64_promote_f32();
                self.f.f64x2_splat();
                self.f.local_get(self.loc.tmp_i64_b);
                self.f.i64x2_replace_lane(other);
                self.store_fpr_v128_from_stack(op.dst);
            }
            FloatOp::ReciprocalSqrt => {
                // `frsqrte` of a positive normal double is one over its binary64 square
                // root when that root is even, or odd and clear of the ties that the
                // runtime's integer root rounds differently. It writes ps0 alone.
                self.push_fpr_lane_i64(op.b, 0);
                self.f.local_tee(self.loc.tmp_i64_a);
                self.f.i64_const(1 << 52);
                self.f.i64_sub();
                self.f.i64_const(0x7fe0_0000_0000_0000);
                self.f.i64_ge_u();
                self.f.br_if(0);
                self.f.local_get(self.loc.tmp_i64_a);
                self.f.f64_reinterpret_i64();
                self.f.f64_sqrt();
                self.f.i64_reinterpret_f64();
                self.f.local_tee(self.loc.tmp_i64_b);
                self.f.i32_wrap_i64();
                self.f.i32_const(1);
                self.f.i32_and();
                self.f.if_(BlockType::Empty);
                self.f.args(&[self.loc.tmp_i64_a, self.loc.tmp_i64_b]);
                self.f.invoke(self.direct().rsqrte_odd);
                self.f.i32_eqz();
                self.f.br_if(self.f.rel_depth(fallback));
                self.f.end();
                self.f.f64_const(1.);
                self.f.local_get(self.loc.tmp_i64_b);
                self.f.f64_reinterpret_i64();
                self.f.f64_div();
                self.f.i64_reinterpret_f64();
                self.store_fpr_ps0_i64_from_stack(op.dst);
            }
            FloatOp::Round => {
                let proven = before.proven_single & (1u32 << op.b) != 0;
                self.push_fpr_lane_i64(op.b, 0);
                self.f.local_tee(self.loc.tmp_i64_a);
                self.f.i64_const(1);
                self.f.i64_shl();
                self.f.i64_const((f64::INFINITY.to_bits() << 1) as i64);
                self.f.i64_gt_u();
                self.f.br_if(0);
                self.f.local_get(self.loc.tmp_i64_a);
                self.f.f64_reinterpret_i64();
                self.f.f32_demote_f64();
                if proven {
                    self.f.f32x4_splat();
                    self.store_fpr_image_from_stack(op.dst, true);
                } else {
                    // The runtime keeps all of a NaN's payload, so the other arm may not
                    // produce a single.
                    self.f.f64_promote_f32();
                    self.f.f64x2_splat();
                    self.store_fpr_v128_from_stack(op.dst);
                }
            }
            FloatOp::Madd
            | FloatOp::Msub
            | FloatOp::Nmadd
            | FloatOp::Nmsub
            | FloatOp::MaddScalar(_) => {
                let scalar_lane = match op.op {
                    FloatOp::MaddScalar(l) => Some(l),
                    _ => None,
                };
                // The product of two singles is exact in binary64. TwoSum then gives the exact
                // error of adding any B, so only A and C must hold singles.
                if !proven_inputs {
                    for lane in 0..=u8::from(pair) {
                        self.check_exact_single_or_zero_local(op.a, lane);
                    }
                    if let Some(l) = scalar_lane {
                        self.check_exact_single_or_zero_local(op.c, l);
                    } else {
                        for lane in 0..=u8::from(pair) {
                            self.check_exact_single_or_zero_local(op.c, lane);
                        }
                    }
                }
                let sub = matches!(op.op, FloatOp::Msub | FloatOp::Nmsub);
                let neg = matches!(op.op, FloatOp::Nmadd | FloatOp::Nmsub);
                let p_loc = self.loc.tmp_v128_a;
                let b_loc = self.loc.tmp_v128_b;
                let sum_loc = self.tmp_v128_c_local();
                if pair {
                    self.push_fpr_operand(op.a);
                    if let Some(l) = scalar_lane {
                        self.push_fpr_lane_f64(op.c, l);
                        self.f.f64x2_splat();
                    } else {
                        self.push_fpr_operand(op.c);
                    }
                    self.f.f64x2_mul();
                    self.f.local_tee(p_loc);
                    self.push_fpr_operand(op.b);
                    if sub {
                        self.f.f64x2_neg();
                    }
                    self.f.local_tee(b_loc);
                    self.f.f64x2_add();
                    self.f.local_set(sum_loc);
                } else {
                    self.push_fpr_lane_f64(op.a, 0);
                    self.f.f64x2_splat();
                    self.push_fpr_lane_f64(op.c, 0);
                    self.f.f64x2_splat();
                    self.f.f64x2_mul();
                    self.f.local_tee(p_loc);
                    self.push_fpr_lane_f64(op.b, 0);
                    self.f.f64x2_splat();
                    if sub {
                        self.f.f64x2_neg();
                    }
                    self.f.local_tee(b_loc);
                    self.f.f64x2_add();
                    self.f.local_set(sum_loc);
                }
                // Exact single-rounded binary32 FMA via TwoSum midpoint fixup (spec 05 §10.3).
                self.guard_fused_v128_to(p_loc, b_loc, sum_loc, neg, fallback);
                self.f.local_get(sum_loc);
                if neg {
                    self.f.f64x2_neg();
                }
                self.f.f32x4_demote_f64x2_zero();
                self.store_fpr_image_from_stack(op.dst, true);
            }
            _ => unreachable!("checked supported"),
        }
        self.f.br(self.f.rel_depth(done));
        self.f.end(); // end fallback
        self.f.cold();
        let fast = std::mem::replace(&mut self.regs, before);
        self.emit_exact_float_inner(cx, op, word, offset, false, apply_single_mask);
        self.regs.proven_single = residency::update_proven_single(op, self.regs.proven_single);
        self.meet(fast);
        self.f.end(); // end done
    }
}
