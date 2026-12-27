//! Play v2 direct calls and back-edge service at guest event deadlines.
//!
//! Each `direct_callable` Play region is emitted once as an external-linkage function:
//!   `define i32 @alchemii_play_f{id}(ptr %m, i32 %entry, i32 %cd, i32 %base_pc, i32 %expected_lr, i32 %host_depth)`
//!
//! The run deadline isn't passed. The driver stores it in `PlayState`, and direct code reads
//! it on the cold paths that need it. Nor does a function read the code generation at its
//! entry: the driver clears `PlayState::stale`, which the runtime sets wherever code
//! bindings or visibility change.
//!
//! Static calls use direct symbols and the callee register effects from `FuncSummary`.
//! Calls through LR or CTR use the active binding to look up an eligible function.
//!
//! Timing uses an i32 countdown checked before each bulk block and direct call, unwinding cleanly on service/interrupt/exception/`icbi`/mismatched LR.

use super::super::summary::FuncSummary;
use super::*;
use alchemii_runtime::region_abi::{PLAY_SERVICE_EDGE, PlayUnwind};
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) const PRELUDE: &str = r#"declare hidden ptr @alchemii_play_indirect(ptr, i32)
declare i32 @pprt_play_enter_slice(ptr, i64) #0
declare void @pprt_play_sync_exit(ptr, i32) #0
declare i32 @pprt_play_service(ptr, i32, i64, i32, i32) #1
declare i32 @pprt_play_block_service(ptr, i32, i64, i32, i32, i32) #1
declare i32 @pprt_play_copy_loop(ptr, i32, i32, i32) #1
declare void @pprt_play_abort(ptr, i32, i64, i32, i32, i32) #1
declare i32 @pprt_play_after_unwind(ptr, i64, i32) #0
declare i64 @pprt_play_time_base(ptr, i32, i32) #0
declare i32 @pprt_play_mtmsr_ee(ptr, i32, i32, i64) #0
declare i32 @pprt_play_rfi(ptr, i32, i64, i32, i32) #0
declare i32 @pprt_play_rfi_enter(ptr, i64, i32, i32) #0
declare hidden { ptr, i32 } @alchemii_play_resume(i32, i32)
declare hidden { ptr, i32 } @alchemii_play_call(i32, i32)
declare hidden i32 @alchemii_play_drive(ptr, ptr, i32, i32, i64, i32)

define internal i1 @play_check_fpr_mask(ptr noalias noundef nonnull %fpr_base, i32 noundef %mask) cold noinline nounwind {
entry:
  %empty = icmp eq i32 %mask, 0
  br i1 %empty, label %done, label %loop
loop:
  %m = phi i32 [ %mask, %entry ], [ %m_next, %loop ]
  %ok = phi i1 [ true, %entry ], [ %ok_next, %loop ]
  %r = call i32 @llvm.cttz.i32(i32 %m, i1 true)
  %r64 = zext i32 %r to i64
  %ptr = getelementptr inbounds <2 x i64>, ptr %fpr_base, i64 %r64
  %wide = load <2 x i64>, ptr %ptr, align 8
  %dbl = bitcast <2 x i64> %wide to <2 x double>
  %flt = fptrunc <2 x double> %dbl to <2 x float>
  %back = fpext <2 x float> %flt to <2 x double>
  %back_bits = bitcast <2 x double> %back to <2 x i64>
  %eq = icmp eq <2 x i64> %back_bits, %wide
  %both = call i1 @llvm.vector.reduce.and.v2i1(<2 x i1> %eq)
  %ok_next = and i1 %ok, %both
  %m_sub = add i32 %m, -1
  %m_next = and i32 %m, %m_sub
  %more = icmp ne i32 %m_next, 0
  br i1 %more, label %loop, label %done
done:
  %res = phi i1 [ true, %entry ], [ %ok_next, %loop ]
  ret i1 %res
}
"#;

/// Precise register tracking in native Play v2 direct functions.
///
/// A register local is *dirty* where the function may have written it since entry: only
/// there can it differ from the machine's copy. Elsewhere the machine holds the register's
/// current value: the function loaded the local from it at entry, and reloads it after every
/// call or helper that changes the machine's copy. So write-backs store only dirty locals,
/// and outside loops a read of a clean register loads the machine's copy where it is used.
/// The entry loads, spills and post-call reloads whose values nothing else reads then die.
///
/// `dirty` grows with each write while a block is emitted, so a path that leaves the main
/// line keeps a superset of what it may have written. Each block starts from the union of
/// what its predecessors may have written (`dirty_in`, from the region's edges); every
/// branch to a block checks that its set is covered, and a function where one is not is
/// emitted again without precise tracking.
#[derive(Default)]
pub(super) struct Precise {
    pub on: bool,
    pub dirty: u64,
    pub dirty_in: Vec<u64>,
    pub loops: Vec<bool>,
    pub in_loop: bool,
    pub violated: bool,
    /// Every register local the function writes, as `DIRTY_*` bits.
    pub written: u64,
}

/// Precise tracking statistics since the last `take_precise_stats`: functions emitted with
/// it, functions emitted again without it, reads of clean registers from the machine, and
/// register stores left out of write-backs.
static PRECISE_STATS: [AtomicU64; 4] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

pub(super) fn take_precise_stats() -> [u64; 4] {
    PRECISE_STATS
        .each_ref()
        .map(|count| count.swap(0, Ordering::Relaxed))
}

/// The registers each block may write, as `DIRTY_*` bits.
fn block_writes(block: &RegionBlock) -> u64 {
    let single = CompiledRegion {
        blocks: vec![block.clone()],
        loops: Vec::new(),
        span_bytes: 0,
    };
    let locals = RegionLocals::analyze(&single);
    let flag = |set: bool, bit: u64| if set { bit } else { 0 };
    // The block alone counts an `lmw` target as written only if the block also uses it; the
    // whole function may use it elsewhere and keep it in a local that the `lmw` writes.
    let loaded = block.insns.iter().fold(0u64, |loaded, ins| match &ins.op {
        Op::Memory(op) if op.kind == TransferKind::Multiple && !op.store => {
            loaded | (u64::from(u32::MAX) >> op.register << op.register)
        }
        _ => loaded,
    });
    u64::from(locals.gpr_written)
        | loaded
        | flag(locals.cr_written, DIRTY_CR)
        | flag(locals.lr_written, DIRTY_LR)
        | flag(locals.ctr_written, DIRTY_CTR)
        | flag(locals.xer_written, DIRTY_XER)
}

/// For each block, the registers a path from the function's entry may have written when it
/// reaches the block, and whether the block lies in a loop.
fn precise_plan(region: &CompiledRegion) -> (Vec<u64>, Vec<bool>) {
    let blocks = &region.blocks;
    let writes: Vec<u64> = blocks.iter().map(block_writes).collect();
    let successors: Vec<Vec<usize>> = blocks
        .iter()
        .enumerate()
        .map(|(index, block)| {
            let mut next: Vec<usize> = [block.fallthrough_target, block.branch_target]
                .into_iter()
                .flatten()
                .map(usize::from)
                .collect();
            if let Some(Op::Branch(branch)) = block.insns.last().map(|ins| &ins.op)
                && branch.target == Target::Count
            {
                // Forward switch cases through CTR (`play_direct_taken`).
                let last_off = block.offset + 4 * (block.insns.len() as u32 - 1);
                let limit = last_off + crate::lift::PLAY_SWITCH_WORDS as u32 * 4;
                next.extend(
                    (index + 1..blocks.len()).take_while(|&case| blocks[case].offset <= limit),
                );
            }
            next
        })
        .collect();
    let mut dirty_in = vec![0u64; blocks.len()];
    loop {
        let mut changed = false;
        for (index, next) in successors.iter().enumerate() {
            let out = dirty_in[index] | writes[index];
            for &target in next {
                if dirty_in[target] | out != dirty_in[target] {
                    dirty_in[target] |= out;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    let mut loops = vec![false; blocks.len()];
    for &(header, tail) in &region.loops {
        let end = usize::from(tail).min(blocks.len() - 1);
        if let Some(inside) = loops.get_mut(usize::from(header)..=end) {
            inside.fill(true);
        }
    }
    (dirty_in, loops)
}

impl Func<'_> {
    /// Whether a read of the register `bit` loads the machine's copy instead of the local.
    pub(super) fn precise_reads_machine(&mut self, bit: u64) -> bool {
        let p = &self.precise;
        let machine = p.on && !p.in_loop && p.dirty & bit == 0;
        if machine {
            PRECISE_STATS[2].fetch_add(1, Ordering::Relaxed);
        }
        machine
    }

    /// The registers of `mask` a write-back must store here.
    pub(super) fn precise_mask(&mut self, mask: u64) -> u64 {
        if !self.precise.on {
            return mask;
        }
        let kept = mask & self.precise.dirty;
        let skipped = (mask & !kept & self.precise.written).count_ones();
        PRECISE_STATS[3].fetch_add(u64::from(skipped), Ordering::Relaxed);
        kept
    }

    /// Check a branch to `label` against the target block's entry set.
    pub(super) fn precise_edge(&mut self, label: &str) {
        if !self.precise.on {
            return;
        }
        let Some(block) = label
            .strip_prefix('b')
            .filter(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|digits| digits.parse::<usize>().ok())
        else {
            return;
        };
        match self.precise.dirty_in.get(block) {
            Some(&covered) if self.precise.dirty & !covered == 0 => {}
            _ => self.precise.violated = true,
        }
    }

    /// Before an abort: record which locals the shared abort write-back stores, and give the
    /// others no value on this path, so no clean register's entry value lives on to it.
    pub(super) fn precise_abort(&mut self) {
        if !self.precise.on {
            return;
        }
        let dirty = self.precise.dirty & self.precise.written;
        self.set("i64", "abort_dirty", &dirty.to_string());
        for (reg, bit, _, written) in self.registers() {
            if written && dirty & bit == 0 {
                let (_, name, _) = self.slot(reg);
                self.set("i32", &name, "poison");
            }
        }
    }

    /// Store the written register locals that the i64 `mask` names, each by selecting the
    /// local or the machine's own copy, so one sequence serves paths with different sets.
    pub(super) fn precise_flush_selected(&mut self, mask: &str) {
        for (reg, bit, _, written) in self.registers() {
            if !written {
                continue;
            }
            let (_, name, offset) = self.slot(reg);
            let local = self.get("i32", &name);
            let machine = self.mload("i32", offset);
            let set = val!(self, "and i64 {mask}, {bit}");
            let set = val!(self, "icmp ne i64 {set}, 0");
            let value = val!(self, "select i1 {set}, i32 {local}, i32 {machine}");
            self.mstore("i32", &value, offset);
        }
    }

    fn precise_enter_block(&mut self, index: usize) {
        if self.precise.on {
            self.precise.dirty = self.precise.dirty_in[index];
            self.precise.in_loop = self.precise.loops[index];
        }
    }
}

/// A counted byte-copy or fill loop (spec 05b §2.1, §2.2) that a block ends with its
/// backward branch: the loop head's block, the block after the loop, the registers its body
/// may read or write and those it may write, as `DIRTY_*` bits, and the test that tells
/// translated code an entry has too few iterations left for the runtime to take.
#[derive(Clone, Copy)]
pub(super) struct CopyLoopSite {
    head: usize,
    exit: usize,
    uses: u64,
    writes: u64,
    gate: Option<alchemii_runtime::MemLoopGate>,
}

/// The registers each block may read or write, as `DIRTY_*` bits.
fn block_uses(block: &RegionBlock) -> u64 {
    let single = CompiledRegion {
        blocks: vec![block.clone()],
        loops: Vec::new(),
        span_bytes: 0,
    };
    let locals = RegionLocals::analyze(&single);
    let flag = |set: bool, bit: u64| if set { bit } else { 0 };
    u64::from(locals.gpr_used)
        | flag(locals.cr_used, DIRTY_CR)
        | flag(locals.lr_used, DIRTY_LR)
        | flag(locals.ctr_used, DIRTY_CTR)
        | flag(locals.xer_used, DIRTY_XER)
        | block_writes(block)
}

/// For each block, the byte-copy or fill loop it ends, where the loop runs straight from its
/// head block to it and leaves to a block of the function.
fn copy_loop_sites(region: &CompiledRegion) -> Vec<Option<CopyLoopSite>> {
    let blocks = &region.blocks;
    let site = |index: usize, block: &RegionBlock| {
        let Op::Branch(branch) = block.insns.last()?.op else {
            return None;
        };
        let head = usize::from(block.branch_target?);
        let exit = usize::from(block.fallthrough_target?);
        if branch.link || head > index {
            return None;
        }
        let mut words = Vec::new();
        let mut next = blocks[head].offset;
        for body in &blocks[head..=index] {
            if body.offset != next {
                return None;
            }
            words.extend(body.insns.iter().map(|ins| ins.word));
            next = body.offset + 4 * body.insns.len() as u32;
        }
        let start = blocks[head].offset;
        let latch = next - 4;
        let shape = alchemii_runtime::mem_loop(start, latch, |at| {
            words.get((at.checked_sub(start)? / 4) as usize).copied()
        })?;
        let body = &blocks[head..=index];
        Some(CopyLoopSite {
            head,
            exit,
            uses: body.iter().fold(0, |uses, body| uses | block_uses(body)),
            writes: body
                .iter()
                .fold(0, |writes, body| writes | block_writes(body)),
            gate: shape.gate,
        })
    };
    blocks
        .iter()
        .enumerate()
        .map(|(index, block)| site(index, block))
        .collect()
}

impl Func<'_> {
    fn copy_loop_site(&self, index: usize) -> Option<CopyLoopSite> {
        self.copy_loops.get(index).copied().flatten()
    }

    /// Each byte-copy or fill loop's flag: armed while the runtime may be asked at its next
    /// backward branch, which is so on entering the function, after leaving the loop and
    /// after a service, when `play-mem` (`LIBRARY_LOOPS`) is selected.
    pub(super) fn copy_loop_allocas(&mut self) {
        if self.copy_loops.iter().all(Option::is_none) {
            return;
        }
        let options = self.mload("i8", self.lay.library_options);
        let memory = val!(
            self,
            "and i8 {options}, {}",
            alchemii_runtime::LIBRARY_LOOPS
        );
        ins!(self, "%copy_loops_on = icmp ne i8 {memory}, 0");
        for index in 0..self.copy_loops.len() {
            if self.copy_loop_site(index).is_some() {
                ins!(self, "%cl{index} = alloca i1");
                self.copy_loop_rearm(index);
            }
        }
    }

    fn copy_loop_rearm(&mut self, index: usize) {
        self.set("i1", &format!("cl{index}"), "%copy_loops_on");
    }

    /// Whether the entry state lets `gate` pass: it fails only for entries the runtime
    /// rejects as below break-even.
    fn copy_loop_gate(&mut self, gate: alchemii_runtime::MemLoopGate) -> String {
        use alchemii_runtime::MemLoopGate;
        match gate {
            MemLoopGate::Ctr { minimum } => {
                let ctr = self.read(Reg::Ctr);
                val!(self, "icmp uge i32 {ctr}, {minimum}")
            }
            MemLoopGate::Difference {
                a,
                b,
                negate,
                below,
            } => {
                let mut value = |(base, offset): (Option<u8>, i32)| match base {
                    Some(reg) => {
                        let reg = self.read(Reg::Gpr(reg));
                        val!(self, "add i32 {reg}, {offset}")
                    }
                    None => offset.to_string(),
                };
                let (a, b) = (value(a), value(b));
                let difference = if negate {
                    val!(self, "sub i32 {b}, {a}")
                } else {
                    val!(self, "sub i32 {a}, {b}")
                };
                val!(self, "icmp uge i32 {difference}, {below}")
            }
        }
    }

    /// At the taken backward branch of the byte-copy or fill loop that block `index` ends,
    /// with the countdown in `%cd` above zero: if armed, disarm and let `pprt_play_copy_loop`
    /// run the iterations that end before the countdown runs out, then go on at the loop head
    /// or after the loop where the runtime left the guest, re-armed for the next entry there.
    /// An entry with too few iterations left for the runtime to take disarms without asking,
    /// since the count only falls until the loop is left. Only the registers the loop uses
    /// are written back for the runtime, which reads no others. Every other path goes to
    /// the head.
    fn play_copy_loop_hook(&mut self, index: usize, site: CopyLoopSite, head: u32, latch: u32) {
        let armed_name = format!("cl{index}");
        let armed = self.get("i1", &armed_name);
        let (attempt, ran) = (self.label("pcl_try"), self.label("pcl_ran"));
        let head_label = format!("b{}", site.head);
        self.br_if(&armed, &attempt, &head_label, UNLIKELY);
        self.at(&attempt);
        self.set("i1", &armed_name, "false");
        if let Some(gate) = site.gate {
            let call = self.label("pcl_call");
            let enough = self.copy_loop_gate(gate);
            self.br_if(&enough, &call, &head_label, "");
            self.at(&call);
        }
        self.flush(site.uses);
        let cd = self.get("i32", "cd");
        let head_pc = self.pc(head);
        let latch_pc = self.pc(latch);
        let left = val!(
            self,
            "call i32 @pprt_play_copy_loop(ptr %m, i32 {cd}, i32 {head_pc}, i32 {latch_pc})"
        );
        let copied = val!(self, "icmp sgt i32 {left}, 0");
        self.br_if(&copied, &ran, &head_label, "");
        self.at(&ran);
        self.set("i32", "cd", &left);
        let writes = site.writes;
        self.play_reload_subset(
            writes as u32,
            writes & DIRTY_CR != 0,
            false,
            writes & DIRTY_CTR != 0,
            writes & DIRTY_XER != 0,
            0,
        );
        self.play_reload_mem_mask();
        let pc = self.mload("i32", self.lay.pc);
        let at_head = val!(self, "icmp eq i32 {pc}, {head_pc}");
        let done = self.label("pcl_done");
        self.br_if(&at_head, &head_label, &done, "");
        self.at(&done);
        // The copy finished the loop: the next entry may copy again.
        self.copy_loop_rearm(index);
        self.br(&format!("b{}", site.exit));
    }
}

/// Unwind sentinel returned by a direct Play function instead of its remaining budget.
const PLAY_UNWIND: &str = "-2147483648";

pub(super) fn play_symbol(id: usize) -> String {
    format!("@alchemii_play_f{id}")
}

impl Func<'_> {
    /// The run deadline: a parameter of ordinary regions, read from the machine in direct
    /// functions.
    pub(super) fn deadline(&mut self) -> String {
        if self.direct_play {
            self.mload("i64", self.play_cfg().play_lay.deadline)
        } else {
            "%deadline".to_owned()
        }
    }

    /// 1 in a nested direct call, 0 in the outermost one. Only unwind counters use it, so
    /// it is computed on their cold paths.
    fn nested(&mut self) -> String {
        let nested = val!(self, "icmp ne i32 %host_depth, 0");
        val!(self, "zext i1 {nested} to i64")
    }

    /// Compute guest cycle at intra-block instruction `offset` when running in direct Play mode.
    pub(super) fn play_direct_access_time(&mut self, cx: &Cx, offset: usize) -> String {
        let cfg = self.play_cfg();
        let slice_end = self.mload("i64", cfg.play_lay.slice_end);
        let cd64 = val!(self, "sext i32 {} to i64", cx.time);
        let base = val!(self, "sub i64 {slice_end}, {cd64}");
        if offset == 0 {
            base
        } else {
            val!(self, "add i64 {base}, {}", offset as u64 * self.cost)
        }
    }

    /// Flush only the written GPR/CR/LR/CTR/XER and written FPR locals intersecting the given masks.
    /// `hot` paths that need every written register store them in place (`play_flush_all_hot`).
    #[allow(clippy::too_many_arguments)]
    fn play_flush_subset(
        &mut self,
        hot: bool,
        gpr_mask: u32,
        cr: bool,
        lr: bool,
        ctr: bool,
        xer: bool,
        fpr_mask: u32,
    ) {
        let mut reg_bits = u64::from(gpr_mask);
        if cr {
            reg_bits |= DIRTY_CR;
        }
        if lr {
            reg_bits |= DIRTY_LR;
        }
        if ctr {
            reg_bits |= DIRTY_CTR;
        }
        if xer {
            reg_bits |= DIRTY_XER;
        }
        if self.outline_play_flush()
            && self.fpr_plan.written & !fpr_mask == 0
            && self
                .registers()
                .all(|(_, bit, _, written)| !written || reg_bits & bit != 0)
        {
            if hot {
                self.play_flush_all_hot();
            } else {
                self.play_flush_all();
            }
            return;
        }
        self.flush(reg_bits);
        for r in 0..32u8 {
            if fpr_mask & (1 << r) != 0 && self.fpr_plan.is_written(r) {
                self.play_flush_fpr(r);
            }
        }
    }

    /// Reload only the used GPR/CR/LR/CTR/XER and used FPR locals intersecting the given masks.
    fn play_reload_subset(
        &mut self,
        gpr_mask: u32,
        cr: bool,
        lr: bool,
        ctr: bool,
        xer: bool,
        fpr_mask: u32,
    ) {
        let mut reg_bits = u64::from(gpr_mask);
        if cr {
            reg_bits |= DIRTY_CR;
        }
        if lr {
            reg_bits |= DIRTY_LR;
        }
        if ctr {
            reg_bits |= DIRTY_CTR;
        }
        if xer {
            reg_bits |= DIRTY_XER;
        }
        for (reg, bit, used, _) in self.registers() {
            if used && reg_bits & bit != 0 {
                let (_, name, offset) = self.slot(reg);
                let value = self.mload("i32", offset);
                self.set("i32", &name, &value);
            }
        }
        for r in 0..32u8 {
            if fpr_mask & (1 << r) != 0 && self.fpr_plan.is_used(r) {
                if self.fpr_plan.kind[r as usize] == play::FprKind::SinglePair {
                    // Any SinglePair FPR written by a callee is guaranteed dead after the call
                    // (live ones stay DoublePair); clear dirty so exit never clobbers callee output.
                    if self.fpr_plan.is_written(r) {
                        self.set("i1", &format!("dpf{r}"), "false");
                    }
                } else {
                    self.play_reload_fpr(r);
                }
            }
        }
    }

    fn count_unwind(&mut self, cause: PlayUnwind) {
        let offset = self.play_cfg().play_lay.unwinds + 8 * cause as u32;
        let count = self.mload("i64", offset);
        let nested = self.nested();
        let next = val!(self, "add i64 {count}, {nested}");
        self.mstore("i64", &next, offset);
    }

    pub(super) fn play_reload_mem_mask(&mut self) {
        if self.locals.has_memory {
            let mask = self.mload("i8", self.lay.fast_mem_mask);
            let mask = val!(self, "zext i8 {mask} to i32");
            let mask = val!(self, "and i32 {mask}, {}", !self.lay.fifo_mapped as i32);
            self.set("i32", "mem_mask", &mask);
            if self.reads_view() {
                let view = self.mload("i64", self.play_cfg().play_lay.load_view);
                self.set("i64", "load_view", &view);
            }
            let dirty = self.mload("i64", self.lay.dsp_dirty);
            let tracked = val!(self, "icmp ne i64 {dirty}, 0");
            self.set("i1", "play_dsp_dirty", &tracked);
        }
    }

    /// `count_unwind(cause)`, then `play_direct_unwind_to_pc`; a compact function calls the
    /// shared helper.
    fn play_unwind_exit(&mut self, cause: PlayUnwind, cd: &str, target: &str) {
        if self.compact {
            self.compact_unwind(cause, cd, target);
            return;
        }
        self.count_unwind(cause);
        self.play_direct_unwind_to_pc(cd, target);
    }

    fn play_direct_unwind_to_pc(&mut self, cd: &str, target: &str) {
        self.play_flush_all();
        ins!(self, "call void @pprt_play_sync_exit(ptr %m, i32 {cd})");
        self.mstore("i32", target, self.lay.pc);

        self.ret(PLAY_UNWIND);
    }

    /// Continue only if the binding needs no entry check and no code binding or visibility
    /// changed since the outermost direct call began (`PlayState::stale`). A change made
    /// before a nested frame was entered also unwinds it, which only returns to dispatch
    /// earlier.
    fn play_check_continuation(&mut self, cd: &str, pc: &str) {
        let stale = self.mload("i32", self.play_cfg().play_lay.stale);
        let check = self.mload("i8", self.lay.entry_check_needed);
        let check = val!(self, "zext i8 {check} to i32");
        let either = val!(self, "or i32 {stale}, {check}");
        let ok = val!(self, "icmp eq i32 {either}, 0");
        let (resume, leave) = (self.label("pcontinue"), self.label("pinvalid"));
        self.br_if(&ok, &resume, &leave, LIKELY);
        self.at(&leave);
        self.play_unwind_exit(PlayUnwind::Invalidation, cd, pc);
        self.at(&resume);
    }

    fn check_block_budget(&mut self, cx: &Cx, cd_start: &str, block_cycles: i32) -> String {
        let fits = val!(self, "icmp sge i32 {cd_start}, {block_cycles}");

        let (run, service) = (self.label("pblock"), self.label("pbservice"));
        self.br_if(&fits, &run, &service, LIKELY);
        self.at(&service);
        let pc = self.pc(cx.off);
        let flags = (cx.total as u32) << 16;
        self.play_service_in_place(cd_start, &pc, block_cycles, flags, PlayUnwind::Service);
        self.br(&run);
        self.at(&run);
        self.get("i32", "cd")
    }

    /// Publish every register and call `pprt_play_block_service` for `pc`. Unwinds (counted
    /// as `cause`) when it refuses, which it also does when the function's code may have
    /// changed (what `play_check_continuation` tests after a back-edge service); otherwise
    /// leaves the fresh countdown in `%cd` and continues the emission there.
    fn play_service_in_place(
        &mut self,
        cd: &str,
        pc: &str,
        cycles: i32,
        flags: u32,
        cause: PlayUnwind,
    ) {
        if self.compact {
            self.compact_service(cd, pc, cycles, flags, cause);
            return;
        }
        self.play_flush_all();
        let deadline = self.deadline();
        let fresh = val!(
            self,
            "call i32 @pprt_play_block_service(ptr %m, i32 {cd}, i64 {deadline}, i32 {pc}, i32 {cycles}, i32 {})",
            c32(flags)
        );
        let refused = val!(self, "icmp eq i32 {fresh}, {PLAY_UNWIND}");
        let (leave, stay) = (self.label("psvc_stop"), self.label("psvc_stay"));
        self.br_if(&refused, &leave, &stay, UNLIKELY);
        // The runtime has left the machine where dispatch goes on.
        self.at(&leave);
        self.count_unwind(cause);
        self.ret(PLAY_UNWIND);
        self.at(&stay);
        self.set("i32", "cd", &fresh);
        self.play_reload_mem_mask();
    }

    fn play_direct_block(&mut self, cx: &mut Cx, blocks: &[RegionBlock], link: Links) {
        let block = &blocks[cx.index];
        let total = cx.total;
        let cd_start = self.get("i32", "cd");
        let block_cycles = (total as u64 * self.cost) as i32;
        let cd_start = self.check_block_budget(cx, &cd_start, block_cycles);
        let cd_next = val!(self, "sub i32 {cd_start}, {block_cycles}");
        cx.time = cd_start.clone();

        let last = &block.insns[total - 1].op;
        let tail_branch = match *last {
            Op::Branch(branch) => Some(branch),
            _ => None,
        };
        let tail_mtmsr = match *last {
            Op::Special {
                reg,
                special: Special::Msr,
                write: true,
            } => Some(reg),
            _ => None,
        };
        let body_len = if tail_branch.is_some() || tail_mtmsr.is_some() {
            total - 1
        } else {
            total
        };
        self.play_body(cx, &block.insns[..body_len]);

        let next_off = cx.off + total as u32 * 4;
        let last_off = next_off - 4;

        if let Some(branch) = tail_branch {
            if branch.link && matches!(branch.target, Target::Relative(4)) {
                let lr = self.pc(next_off);
                self.write(Reg::Lr, &lr);
                self.set("i32", "cd", &cd_next);
                self.play_direct_fallthrough(cx, block, link, &cd_next);
                return;
            }
            let target = if branch.link || block.branch_target.is_none() {
                Some(match branch.target {
                    Target::Relative(delta) => self.pc(last_off.wrapping_add_signed(delta)),
                    Target::Absolute(address) => c32(address).to_string(),
                    Target::Link | Target::Count => {
                        let register = if matches!(branch.target, Target::Link) {
                            Reg::Lr
                        } else {
                            Reg::Ctr
                        };
                        let value = self.read(register);
                        val!(self, "and i32 {value}, -4")
                    }
                })
            } else {
                None
            };
            if branch.link {
                let lr = self.pc(next_off);
                self.write(Reg::Lr, &lr);
            }
            let condition = self.branch_condition(branch);
            let skip = condition.map(|condition| {
                let (taken, skip) = (self.label("ptaken"), self.label("pskip"));
                self.br_if(&condition, &taken, &skip, "");
                self.at(&taken);
                skip
            });
            // Record the service interval only on the taken path. The
            // countdown already prevents bulk execution across an event.
            let reset = self.play_cfg().play_lay.reset_cd;
            if let Some(internal) = block.branch_target {
                if usize::from(internal) <= cx.index {
                    self.mstore("i32", &cd_next, reset);
                }
            } else if let Target::Relative(delta) = branch.target {
                // A fixed distance: forward leaves the origin alone.
                if delta <= 0 {
                    self.mstore("i32", &cd_next, reset);
                }
            } else {
                let last = self.pc(last_off);
                let dest = target
                    .as_deref()
                    .expect("external branch computes its target");
                let back = val!(self, "icmp ule i32 {dest}, {last}");
                let prior = self.mload("i32", reset);
                let origin = val!(self, "select i1 {back}, i32 {cd_next}, i32 {prior}");
                self.mstore("i32", &origin, reset);
            }
            if branch.link {
                let target = target.as_deref().expect("calls compute their target");
                self.play_direct_call(cx, block, branch, link, target, &cd_next);
            } else {
                self.play_direct_taken(cx, blocks, branch, link, target.as_deref(), &cd_next);
            }
            if let Some(skip) = skip {
                self.at(&skip);
                if self.copy_loop_site(cx.index).is_some() {
                    // The loop is left: the next entry may copy again.
                    self.copy_loop_rearm(cx.index);
                }
                self.set("i32", "cd", &cd_next);
                self.play_direct_fallthrough(cx, block, link, &cd_next);
            }
        } else if let Some(reg) = tail_mtmsr {
            let value = self.read(Reg::Gpr(reg));
            let msr = val!(self, "and i32 {value}, {}", c32(MSR_MASK));
            // A write that changes nothing the runtime must service is applied in place;
            // anything else calls the helper, which then sees the unchanged machine.
            // The test is `region_abi::play_inline_mtmsr`.
            let (inline, call, done) = (
                self.label("pmsr_inline"),
                self.label("pmsr_call"),
                self.label("pmsr_done"),
            );
            let old = self.mload("i32", self.lay.msr);
            let changed = val!(self, "xor i32 {old}, {msr}");
            let other = val!(self, "and i32 {changed}, {}", c32(!(MSR_EE | MSR_RI)));
            let user = val!(self, "and i32 {old}, {MSR_PR}");
            let ee_changed = val!(self, "and i32 {changed}, {MSR_EE}");
            let ee_same = val!(self, "icmp eq i32 {ee_changed}, 0");
            let ee_on = val!(self, "and i32 {msr}, {MSR_EE}");
            let ee_off = val!(self, "icmp eq i32 {ee_on}, 0");
            let play_lay = self.play_cfg().play_lay;
            let quiet = self.mload("i32", play_lay.mtmsr_quiet);
            let quiet = val!(self, "icmp ne i32 {quiet}, 0");
            // Setting EE goes in place where `fast_mtmsr_ee` would neither refuse nor move the
            // back limit: the instruction ends before the decrementer cycle the runtime
            // checked everything else for, and the limit does not reach past that cycle.
            let back_limit = self.mload("i64", self.lay.back_limit);
            let slice_end = self.mload("i64", play_lay.slice_end);
            let due = self.mload("i64", play_lay.mtmsr_due);
            let cd64 = val!(self, "sext i32 {cd_next} to i64");
            let now = val!(self, "sub i64 {slice_end}, {cd64}");
            let before_due = val!(self, "icmp ult i64 {now}, {due}");
            let limit_due = val!(self, "icmp ule i64 {back_limit}, {due}");
            let set_ok = val!(self, "and i1 {before_due}, {limit_due}");
            let transition_ok = val!(self, "select i1 {ee_off}, i1 {quiet}, i1 {set_ok}");
            let ee_ok = val!(self, "or i1 {ee_same}, {transition_ok}");
            let plain = val!(self, "or i32 {other}, {user}");
            let plain = val!(self, "icmp eq i32 {plain}, 0");
            let ok = val!(self, "and i1 {plain}, {ee_ok}");
            // The slice must not already reach past the limit the helper would shorten it to.
            let positive = val!(self, "icmp ne i64 {back_limit}, 0");
            let below = val!(self, "sub i64 {back_limit}, 1");
            let limit = val!(self, "select i1 {positive}, i64 {below}, i64 0");
            let reaches = val!(self, "icmp ult i64 {limit}, {slice_end}");
            let within = val!(self, "xor i1 {reaches}, true");
            let ok = val!(self, "and i1 {ok}, {within}");
            self.br_if(&ok, &inline, &call, LIKELY);
            self.at(&inline);
            let prior = self.mload("i32", play_lay.reset_cd);
            let origin = val!(self, "select i1 {ee_same}, i32 {prior}, i32 {cd_next}");
            self.mstore("i32", &origin, play_lay.reset_cd);
            self.mstore("i32", &msr, self.lay.msr);
            self.set("i32", "cd", &cd_next);
            self.br(&done);
            self.at(&call);
            let deadline = self.deadline();
            let res = val!(
                self,
                "call i32 @pprt_play_mtmsr_ee(ptr %m, i32 {cd_next}, i32 {msr}, i64 {deadline})"
            );
            let refused = val!(self, "icmp eq i32 {res}, {PLAY_UNWIND}");
            self.abort_if(&refused, cx, body_len);
            self.set("i32", "cd", &res);
            self.br(&done);
            self.at(&done);
            let cd_after = self.get("i32", "cd");
            self.play_refresh_fp_ok();
            self.play_direct_fallthrough(cx, block, link, &cd_after);
        } else {
            self.set("i32", "cd", &cd_next);
            self.play_direct_fallthrough(cx, block, link, &cd_next);
        }
    }

    fn play_direct_fallthrough(
        &mut self,
        cx: &Cx,
        block: &RegionBlock,
        link: Links,
        cd_next: &str,
    ) {
        if let Some(next) = block.fallthrough_target {
            self.br(&format!("b{next}"));
        } else {
            let next_pc = self.pc(cx.off + cx.total as u32 * 4);
            let cause = if block.split_fallthrough {
                PlayUnwind::RegionCapacity
            } else {
                PlayUnwind::ExternalFallthrough
            };
            if !self.play_tail_target(
                link.fallthrough,
                link.fallthrough_entry_offset,
                &next_pc,
                cd_next,
            ) {
                self.play_unwind_exit(cause, cd_next, &next_pc);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn play_direct_call(
        &mut self,
        cx: &Cx,
        block: &RegionBlock,
        branch: Branch,
        link: Links,
        target: &str,
        cd_next: &str,
    ) {
        let block_mask = (1u32 << PLAY_REGION_BLOCK_BITS) - 1;
        let callee_idx = if matches!(branch.target, Target::Relative(_))
            && let Some(id) = link.branch
            && id >= (1u32 << PLAY_REGION_BLOCK_BITS)
        {
            let idx = ((id >> PLAY_REGION_BLOCK_BITS) - 1) as usize;
            self.summaries
                .get(idx)
                .is_some_and(|s| {
                    s.direct_callable && (id & block_mask == 0 || s.any_entry && !self.compact)
                })
                .then_some(idx)
        } else {
            None
        };

        // The callee, what it touches, the block it starts at and the PC of its first block.
        let (sym, callee, entry, base) = if let Some(index) = callee_idx {
            let entry = link.branch.unwrap_or(0) & block_mask;
            let base = if entry == 0 {
                target.to_owned()
            } else {
                val!(self, "sub i32 {target}, {}", link.branch_entry_offset)
            };
            let callee = self.summaries[index].clone();
            (play_symbol(index + 1), callee, entry.to_string(), base)
        } else if matches!(branch.target, Target::Count | Target::Link) || link.branch.is_none() {
            // Also a call to code the translation has no link to, as in another section.
            let (function, entry, base) = if self.compact {
                let function = val!(
                    self,
                    "call ptr @alchemii_play_indirect(ptr %m, i32 {target})"
                );
                (function, "0".to_owned(), target.to_owned())
            } else {
                self.play_lookup(target)
            };
            let known = val!(self, "icmp ne ptr {function}, null");
            let (hit, miss) = (self.label("pindirect"), self.label("pindirect_miss"));
            self.br_if(&known, &hit, &miss, LIKELY);
            self.at(&miss);
            self.play_unwind_exit(PlayUnwind::IndirectCall, cd_next, target);
            self.at(&hit);
            let mut effects = FuncSummary::default();
            effects.set_conservative();
            (function, effects, entry, base)
        } else {
            self.play_unwind_exit(PlayUnwind::IneligibleCallee, cd_next, target);
            return;
        };
        let ret_pc = self.pc(cx.off + cx.total as u32 * 4);
        if self.compact {
            self.set("i32", "cd", cd_next);
            let new_cd = self.compact_call(&sym, cd_next, target, &ret_pc);
            self.set("i32", "cd", &new_cd);
            self.play_reload_call_results(&callee);
            self.play_direct_fallthrough(cx, block, link, &new_cd);
            return;
        }
        let check = self.mload("i8", self.lay.entry_check_needed);
        let direct_ok = val!(self, "icmp eq i8 {check}, 0");
        let (fast_call, guard) = (self.label("pdcall"), self.label("pdc_guard"));
        self.set("i32", "cd", cd_next);
        // Every callee checks its own first block before doing any work.
        self.br_if(&direct_ok, &fast_call, &guard, LIKELY);
        self.at(&guard);
        self.play_unwind_exit(PlayUnwind::CallGuard, cd_next, target);

        // Pass only the registers the callee can observe.
        self.at(&fast_call);
        let cd_next = &self.get("i32", "cd");
        let touch_gpr = callee.gpr_read | callee.gpr_write;
        let touch_fpr = callee.fpr_read | callee.fpr_write;
        let touch_cr = callee.cr_read | callee.cr_write;
        // Always flush caller's LR (`%ret_pc`) before calling so any abort/interpreter
        // fallback inside the callee sees the exact architectural return address.
        let touch_lr = true;
        let touch_ctr = callee.ctr_read | callee.ctr_write;
        let touch_xer = callee.xer_read | callee.xer_write;
        self.play_flush_subset(
            true, touch_gpr, touch_cr, touch_lr, touch_ctr, touch_xer, touch_fpr,
        );

        if callee_idx.is_some() && inline_leaf(&callee) {
            INLINE_STATS[0].fetch_add(1, Ordering::Relaxed);
        }
        let new_cd = val!(
            self,
            "call i32 {sym}(ptr %m, i32 {entry}, i32 {cd_next}, i32 {base}, i32 {ret_pc}, i32 %next_depth)"
        );
        let unwound = val!(self, "icmp eq i32 {new_cd}, {PLAY_UNWIND}");
        let (unwind_lbl, resume_lbl) = (self.label("pdc_unw"), self.label("pdc_ret"));
        self.br_if(&unwound, &unwind_lbl, &resume_lbl, UNLIKELY);

        // On unwind the callee has already published every register in its effect set.
        self.at(&unwind_lbl);
        self.play_flush_subset(
            false, !touch_gpr, !touch_cr, !touch_lr, !touch_ctr, !touch_xer, !touch_fpr,
        );

        self.ret(PLAY_UNWIND);

        // The remaining locals retain their pre-call values.
        self.at(&resume_lbl);
        self.set("i32", "cd", &new_cd);
        self.play_reload_call_results(&callee);
        self.play_check_continuation(&new_cd, &ret_pc);
        self.play_direct_fallthrough(cx, block, link, &new_cd);
    }

    fn play_reload_call_results(&mut self, callee: &FuncSummary) {
        self.play_reload_subset(
            callee.gpr_write,
            callee.cr_write,
            callee.lr_write,
            callee.ctr_write,
            callee.xer_write,
            callee.fpr_write,
        );
        if callee.writes_fp_ctrl {
            self.play_refresh_fp_ok();
        }
        if callee.writes_gqr != 0 {
            let needed = (self.fpr_plan.gqr_load | self.fpr_plan.gqr_store) & callee.writes_gqr;
            for g in 0..8u8 {
                if needed & (1 << g) != 0 {
                    self.play_refresh_gqr(g);
                }
            }
        }
        if callee.may_change_mem_mask {
            self.play_reload_mem_mask();
        }
    }

    fn play_direct_taken(
        &mut self,
        cx: &Cx,
        blocks: &[RegionBlock],
        branch: Branch,
        link: Links,
        target: Option<&str>,
        cd_next: &str,
    ) {
        let block = &blocks[cx.index];
        let last_off = cx.off + (cx.total as u32 - 1) * 4;
        if let Some(internal) = block.branch_target.map(usize::from) {
            if internal > cx.index {
                self.set("i32", "cd", cd_next);
                self.br(&format!("b{internal}"));
                return;
            }
            let Target::Relative(delta) = branch.target else {
                unreachable!("internal backward branch must be relative");
            };
            self.set("i32", "cd", cd_next);
            let idle = if internal == cx.index {
                analysis::idle_shape(&block.insns)
            } else {
                None
            };
            let due = val!(self, "icmp sle i32 {cd_next}, 0");
            let (service, again) = (self.label("pserv"), self.label("pagain"));
            self.br_if(&due, &service, &again, UNLIKELY);
            let copy_loop = if idle.is_none() {
                self.copy_loop_site(cx.index)
            } else {
                None
            };

            self.at(&again);
            if let Some(idle) = &idle {
                self.play_flush_all();
                ins!(
                    self,
                    "call void @pprt_play_sync_exit(ptr %m, i32 {cd_next})"
                );
                let target_pc = self.pc(last_off.wrapping_add_signed(delta));
                self.mstore("i32", &target_pc, self.lay.pc);
                self.skip_idle(idle, cx.total);
                let deadline = self.deadline();
                let fresh = val!(
                    self,
                    "call i32 @pprt_play_enter_slice(ptr %m, i64 {deadline})"
                );
                let stop = val!(self, "icmp sle i32 {fresh}, 0");
                let (idle_stop, idle_go) = (self.label("pidle_st"), self.label("pidle_go"));
                self.br_if(&stop, &idle_stop, &idle_go, UNLIKELY);
                self.at(&idle_stop);
                self.count_unwind(PlayUnwind::Service);

                self.ret(PLAY_UNWIND);
                self.at(&idle_go);
                self.play_check_continuation(&fresh, &target_pc);
                self.set("i32", "cd", &fresh);
                self.play_reload_mem_mask();
            }
            match copy_loop {
                Some(site) => {
                    let head = blocks[internal].offset;
                    self.play_copy_loop_hook(cx.index, site, head, last_off);
                }
                None => self.br(&format!("b{internal}")),
            }

            self.at(&service);
            self.play_flush_all();
            let last_pc = self.pc(last_off);
            let target_pc = self.pc(last_off.wrapping_add_signed(delta));
            let deadline = self.deadline();
            let fresh = val!(
                self,
                "call i32 @pprt_play_service(ptr %m, i32 {cd_next}, i64 {deadline}, i32 {last_pc}, i32 {target_pc})"
            );
            let stop = val!(self, "icmp slt i32 {fresh}, 0");
            let (leave, stay) = (self.label("pstop"), self.label("pstay"));
            self.br_if(&stop, &leave, &stay, UNLIKELY);
            self.at(&leave);
            self.count_unwind(PlayUnwind::Service);
            self.ret(PLAY_UNWIND);
            self.at(&stay);
            self.play_check_continuation(&fresh, &target_pc);
            self.set("i32", "cd", &fresh);
            self.play_reload_mem_mask();
            if copy_loop.is_some() {
                // A copy may go on with the fresh countdown.
                self.copy_loop_rearm(cx.index);
                self.br(&again);
            } else {
                self.br(&format!("b{internal}"));
            }
            return;
        }

        if matches!(branch.target, Target::Link) {
            self.set("i32", "cd", cd_next);
            self.play_flush_all_hot();

            let target = target.expect("blr computes its target");
            let matched = val!(self, "icmp eq i32 {target}, %expected_lr");
            let (fast_ret, mismatch) = (self.label("pblr_ok"), self.label("pblr_mis"));
            self.br_if(&matched, &fast_ret, &mismatch, LIKELY);
            self.at(&fast_ret);
            self.ret(cd_next);
            self.at(&mismatch);
            self.count_unwind(PlayUnwind::ReturnTarget);
            ins!(
                self,
                "call void @pprt_play_sync_exit(ptr %m, i32 {cd_next})"
            );
            self.mstore("i32", target, self.lay.pc);
            self.ret(PLAY_UNWIND);
            return;
        }

        let target = target.expect("external branch computes its target");
        if branch.target == Target::Count {
            let cases: String = blocks
                .iter()
                .enumerate()
                .skip(cx.index + 1)
                .take_while(|(_, b)| {
                    b.offset <= last_off + (crate::lift::PLAY_SWITCH_WORDS as u32) * 4
                })
                .map(|(idx, b)| format!(" i32 {}, label %b{idx}", b.offset))
                .collect();
            if !cases.is_empty() {
                // CTR is guest data. Only a match on an actual forward block entry can
                // stay in this verified region. Every other target uses ordinary dispatch.
                let offset = val!(self, "sub i32 {target}, %base_pc");
                let miss = self.label("pswitch_miss");
                self.set("i32", "cd", cd_next);
                for (index, _) in
                    blocks
                        .iter()
                        .enumerate()
                        .skip(cx.index + 1)
                        .take_while(|(_, b)| {
                            b.offset <= last_off + (crate::lift::PLAY_SWITCH_WORDS as u32) * 4
                        })
                {
                    self.precise_edge(&format!("b{index}"));
                }
                ins!(self, "switch i32 {offset}, label %{miss} [{cases} ]");
                self.open = false;
                self.at(&miss);
            }
        }
        let cause = if block.split_branch {
            PlayUnwind::RegionCapacity
        } else {
            PlayUnwind::ExternalBranch
        };
        if !self.play_tail_target(link.branch, link.branch_entry_offset, target, cd_next) {
            if matches!(branch.target, Target::Count | Target::Absolute(_)) {
                self.play_tail_lookup(target, cd_next);
            }
            self.play_unwind_exit(cause, cd_next, target);
        }
    }

    /// Continue an already resolved static edge with the original caller's return PC.
    /// A later blr checks the actual LR, including when this edge entered a shared tail.
    /// On failure, leave the slow path open for the caller to unwind.
    fn play_tail_target(&mut self, id: Option<u32>, offset: u32, target: &str, cd: &str) -> bool {
        let Some(id) = id else { return false };
        let callee = (id >> PLAY_REGION_BLOCK_BITS) as usize;
        if !self.summaries[callee - 1].direct_callable {
            return false;
        }
        let entry = id & ((1 << PLAY_REGION_BLOCK_BITS) - 1);

        let check = self.mload("i8", self.lay.entry_check_needed);
        let bound = val!(self, "icmp eq i8 {check}, 0");
        let positive = val!(self, "icmp sgt i32 {cd}, 0");
        let safe = val!(self, "and i1 {positive}, {bound}");
        let (tail, slow, service, leave) = (
            self.label("ptail"),
            self.label("ptail_slow"),
            self.label("ptail_svc"),
            self.label("ptail_exit"),
        );
        self.set("i32", "cd", cd);
        self.br_if(&safe, &tail, &slow, LIKELY);
        // With the budget exhausted, service in place and transfer with a fresh countdown.
        self.at(&slow);
        self.br_if(&bound, &service, &leave, LIKELY);
        self.at(&service);
        let flags = PLAY_SERVICE_EDGE;
        self.play_service_in_place(cd, target, 1, flags, PlayUnwind::Service);
        self.br(&tail);
        self.at(&tail);
        let cd = self.get("i32", "cd");
        self.play_flush_all_hot();
        let base = val!(self, "sub i32 {target}, {offset}");
        if inline_leaf(&self.summaries[callee - 1]) {
            INLINE_STATS[0].fetch_add(1, Ordering::Relaxed);
        }
        let sym = play_symbol(callee);
        let next = val!(
            self,
            "musttail call i32 {sym}(ptr %m, i32 {entry}, i32 {cd}, i32 {base}, i32 %expected_lr, i32 %host_depth)"
        );
        self.ret(&next);
        self.at(&leave);
        false
    }

    /// The direct function that has `target` as an entry, null if none does, the block the
    /// entry is and the PC of the function's first block.
    fn play_lookup(&mut self, target: &str) -> (String, String, String) {
        let id = val!(
            self,
            "call i32 @pprt_dispatch_next_id(ptr %m, i32 {target})"
        );
        let resume = val!(
            self,
            "call {{ ptr, i32 }} @alchemii_play_call(i32 {id}, i32 {target})"
        );
        let function = val!(self, "extractvalue {{ ptr, i32 }} {resume}, 0");
        let base = val!(self, "extractvalue {{ ptr, i32 }} {resume}, 1");
        let entry = val!(
            self,
            "and i32 {id}, {}",
            (1u32 << PLAY_REGION_BLOCK_BITS) - 1
        );
        (function, entry, base)
    }

    /// Continue at a target known only at run time, as `play_tail_target` does at a static
    /// one: through the table of direct functions (`alchemii_play_call`), which enters any
    /// block of a function. Without a direct function there, or with the budget exhausted,
    /// leave the slow path open for the caller to unwind.
    fn play_tail_lookup(&mut self, target: &str, cd: &str) {
        let check = self.mload("i8", self.lay.entry_check_needed);
        let bound = val!(self, "icmp eq i8 {check}, 0");
        let positive = val!(self, "icmp sgt i32 {cd}, 0");
        let safe = val!(self, "and i1 {positive}, {bound}");
        let (look, tail, leave) = (
            self.label("plook"),
            self.label("plook_tail"),
            self.label("plook_exit"),
        );
        self.set("i32", "cd", cd);
        self.br_if(&safe, &look, &leave, LIKELY);
        self.at(&look);
        let (function, entry, base) = self.play_lookup(target);
        let found = val!(self, "icmp ne ptr {function}, null");
        self.br_if(&found, &tail, &leave, LIKELY);

        self.at(&tail);
        self.play_flush_all_hot();
        let next = val!(
            self,
            "musttail call i32 {function}(ptr %m, i32 {entry}, i32 {cd}, i32 {base}, i32 %expected_lr, i32 %host_depth)"
        );
        self.ret(&next);
        self.at(&leave);
    }

    /// A singleton `rfi` or `isync` block: run the instruction in the runtime
    /// (`pprt_play_rfi`), which decides as dispatch would whether translated code may go on at
    /// the target (SRR0, or the next instruction after `isync`), and then transfer there in
    /// this host frame, as a native tail transfer does: through the table of direct functions
    /// (`alchemii_play_resume`), entering any block of the target's function with a fresh
    /// slice. The caller's return check stays with the transfer, so a later `blr` back to it
    /// returns here as usual. Everything else unwinds to dispatch with the machine already
    /// where dispatch goes on.
    fn play_direct_rfi(&mut self, cx: &Cx, block: &RegionBlock) {
        let word = block.insns[0].word;
        if matches!(block.insns[0].op, Op::InstructionSync) {
            ISYNC_SITES.fetch_add(1, Ordering::Relaxed);
        } else {
            RFI_SITES.fetch_add(1, Ordering::Relaxed);
        }
        // The runtime and the target read every register from the machine.
        self.play_flush_all_hot();
        let cd = self.get("i32", "cd");
        let pc = self.pc(cx.off);
        let deadline = self.deadline();
        let id = val!(
            self,
            "call i32 @pprt_play_rfi(ptr %m, i32 {cd}, i64 {deadline}, i32 {pc}, i32 {})",
            c32(word)
        );
        let refused = val!(self, "icmp eq i32 {id}, 0");
        let (lookup, tail, unwind) = (
            self.label("prfi_look"),
            self.label("prfi_tail"),
            self.label("prfi_unw"),
        );
        self.br_if(&refused, &unwind, &lookup, UNLIKELY);

        self.at(&lookup);
        let target = self.mload("i32", self.lay.pc);
        let resume = val!(
            self,
            "call {{ ptr, i32 }} @alchemii_play_resume(i32 {id}, i32 {target})"
        );
        let function = val!(self, "extractvalue {{ ptr, i32 }} {resume}, 0");
        let base = val!(self, "extractvalue {{ ptr, i32 }} {resume}, 1");
        let found = val!(self, "icmp ne ptr {function}, null");
        let found = val!(self, "zext i1 {found} to i32");
        let deadline = self.deadline();
        let fresh = val!(
            self,
            "call i32 @pprt_play_rfi_enter(ptr %m, i64 {deadline}, i32 {found}, i32 {})",
            c32(word)
        );
        let entered = val!(self, "icmp sgt i32 {fresh}, 0");
        self.br_if(&entered, &tail, &unwind, LIKELY);

        self.at(&tail);
        let entry = val!(
            self,
            "and i32 {id}, {}",
            (1u32 << PLAY_REGION_BLOCK_BITS) - 1
        );
        let next = val!(
            self,
            "musttail call i32 {function}(ptr %m, i32 {entry}, i32 {fresh}, i32 {base}, i32 %expected_lr, i32 %host_depth)"
        );
        self.ret(&next);

        // The runtime has charged the time and left the machine where dispatch goes on.
        self.at(&unwind);
        self.count_unwind(PlayUnwind::SlowInstruction);
        self.ret(PLAY_UNWIND);
    }

    fn play_direct_slow_block(&mut self, cx: &Cx, block: &RegionBlock) {
        self.count_unwind(PlayUnwind::SlowInstruction);
        let ins = &block.insns[0];
        self.play_flush_all();
        let cd = self.get("i32", "cd");
        let pc = self.pc(cx.off);
        ins!(
            self,
            "call void @pprt_play_abort(ptr %m, i32 {cd}, i64 0, i32 {pc}, i32 {}, i32 2)",
            c32(ins.word)
        );

        self.ret(PLAY_UNWIND);
    }

    fn play_direct_cache_block(
        &mut self,
        cx: &Cx,
        block: &RegionBlock,
        link: Links,
        kind: Cache,
        address: Address,
    ) {
        let (slow, done) = (self.label("pcache_slow"), self.label("pcache_done"));
        let cd_start = self.get("i32", "cd");
        let cd_start = self.check_block_budget(cx, &cd_start, self.cost as i32);
        let cd_next = val!(self, "sub i32 {cd_start}, {}", self.cost as i32);

        let address = self.address(address);
        let msr = self.mload("i32", self.lay.msr);
        let dr = val!(self, "and i32 {msr}, {MSR_DR}");
        let mapped = self.nonzero(&dr);
        let page = val!(self, "lshr i32 {address}, 17");
        let table = self.mbuffer(self.lay.dbat_cache);
        let pointer = self.guest_pointer(&table, &page);
        let flags = val!(self, "load i8, ptr {pointer}, {TBAA_MACHINE}");
        let bit = match kind {
            Cache::Probe => self.lay.cache_probe,
            Cache::InvalidateData => self.lay.cache_invalidate,
            Cache::Zero => self.lay.cache_zero,
            _ => unreachable!("checked by inline_cache"),
        };
        let allowed = val!(self, "and i8 {flags}, {bit}");
        let allowed = val!(self, "icmp ne i8 {allowed}, 0");
        let safe = if kind == Cache::InvalidateData {
            let pr = val!(self, "and i32 {msr}, {MSR_PR}");
            let supervisor = val!(self, "icmp eq i32 {pr}, 0");
            let real = val!(self, "xor i1 {mapped}, true");
            let allowed = val!(self, "or i1 {real}, {allowed}");
            val!(self, "and i1 {supervisor}, {allowed}")
        } else {
            val!(self, "and i1 {mapped}, {allowed}")
        };

        if kind == Cache::Zero {
            let store = self.label("pcache_store");
            self.br_if(&safe, &store, &slow, LIKELY);
            self.at(&store);
            let line = val!(self, "and i32 {address}, -32");
            for (hit, base, offset, mem2) in self.ram_paths(&line, 32, true, &slow) {
                self.at(&hit);
                let pending = self.pending_copy(&offset, &mem2);
                let write = self.label("pcache_write");
                self.br_if(&pending, &slow, &write, UNLIKELY);
                self.at(&write);
                let pointer = self.guest_pointer(&base, &offset);
                ins!(
                    self,
                    "store <32 x i8> zeroinitializer, ptr {pointer}, align 1, {TBAA_GUEST}"
                );
                self.finish_ram_store(&offset, 32, &mem2, &done);
            }
        } else {
            self.br_if(&safe, &done, &slow, LIKELY);
        }

        self.at(&done);
        self.set("i32", "cd", &cd_next);
        self.play_direct_fallthrough(cx, block, link, &cd_next);
        self.at(&slow);
        self.play_direct_slow_block(cx, block);
    }
}

/// Whether the direct function of a region is always inlined into its direct callers: a
/// native, acyclic leaf of at most `INLINE_LEAF_INSNS` guest instructions. Inlining keeps the
/// callee's code as it is (entry, depth check, budget, exits); it only removes the host call.
pub(super) fn inline_leaf(summary: &FuncSummary) -> bool {
    summary.direct_callable
        && summary.is_leaf
        && !summary.in_cycle
        && summary.insn_count <= INLINE_LEAF_INSNS
}

/// The largest leaf, in guest instructions, that direct callers inline.
const INLINE_LEAF_INSNS: usize = 16;

/// `rfi` blocks of direct functions that continue at their target through the table, since
/// the last `take_rfi_sites`.
static RFI_SITES: AtomicU64 = AtomicU64::new(0);

pub(super) fn take_rfi_sites() -> u64 {
    RFI_SITES.swap(0, Ordering::Relaxed)
}

/// `isync` blocks of direct functions that continue at the next instruction through the
/// table, since the last `take_isync_sites`.
static ISYNC_SITES: AtomicU64 = AtomicU64::new(0);

pub(super) fn take_isync_sites() -> u64 {
    ISYNC_SITES.swap(0, Ordering::Relaxed)
}

/// Direct calls and tail transfers to leaves that callers inline, and copies of such leaves
/// emitted into other shards, since the last `take_inline_stats`.
static INLINE_STATS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

pub(super) fn take_inline_stats() -> [u64; 2] {
    INLINE_STATS
        .each_ref()
        .map(|count| count.swap(0, Ordering::Relaxed))
}

pub(super) fn count_leaf_copy() {
    INLINE_STATS[1].fetch_add(1, Ordering::Relaxed);
}

/// Emit a direct-callable Play function `@alchemii_play_f{id}` AND its thin `RegionFn` trampoline.
/// Native functions use precise register tracking (`Precise`) unless a branch the tracking
/// did not foresee makes the emitter fall back to the plain form.
///
/// With `copy`, emit only the function, as an `available_externally` definition for another
/// shard to inline (the region's own shard defines the symbol and the trampoline).
#[allow(clippy::too_many_arguments)]
pub(super) fn write_direct_play_region(
    out: &mut String,
    shard: usize,
    id: usize,
    region: &CompiledRegion,
    links: &[Links],
    summaries: &[FuncSummary],
    cost: u64,
    wii: bool,
    play: PlayConfig,
    lay: &Layout,
    copy: bool,
    compact: bool,
) {
    if compact {
        // Guest registers stay in the machine: there is nothing to track.
        write_direct_play_function(
            out, shard, id, region, links, summaries, cost, wii, play, lay, false, copy, true,
        );
        return;
    }

    let mut text = String::new();
    if write_direct_play_function(
        &mut text, shard, id, region, links, summaries, cost, wii, play, lay, true, copy, false,
    ) {
        PRECISE_STATS[0].fetch_add(1, Ordering::Relaxed);
        out.push_str(&text);
        return;
    }
    PRECISE_STATS[1].fetch_add(1, Ordering::Relaxed);
    // The block edges `precise_plan` follows should cover every branch the emitter
    // makes; tests (debug builds) treat a function that needs the fallback as a bug.
    debug_assert!(
        false,
        "Play v2 function {id} fell back from precise registers"
    );

    write_direct_play_function(
        out, shard, id, region, links, summaries, cost, wii, play, lay, false, copy, false,
    );
}

/// The body of `write_direct_play_region`; false when precise tracking met a branch it
/// did not cover (the text is then incomplete and must be discarded).
#[allow(clippy::too_many_arguments)]
fn write_direct_play_function(
    out: &mut String,
    shard: usize,
    id: usize,
    region: &CompiledRegion,
    links: &[Links],
    summaries: &[FuncSummary],
    cost: u64,
    wii: bool,
    play: PlayConfig,
    lay: &Layout,
    precise: bool,
    copy: bool,
    compact: bool,
) -> bool {
    let summary = &summaries[id - 1];
    let mut locals = RegionLocals::analyze(region);
    if compact {
        locals = RegionLocals {
            needs_reload: locals.needs_reload,
            has_direct_call: locals.has_direct_call,
            has_blr: locals.has_blr,
            has_memory: locals.has_memory,
            has_multiple: locals.has_multiple,
            ..RegionLocals::default()
        };
    }
    // Multiple-register transfers join memory groups here, which need the memory pointers.
    locals.has_memory |= locals.has_multiple;
    let fpr_plan = play::FprPlan::analyze_direct(region, links, summaries);
    let blocks = region.blocks.len();

    let single_mask = fpr_plan.single_pair_mask();
    let mut entry_check_masks: Vec<u32> = Vec::new();
    let mut union_reload_sp = 0u32;
    let mut any_entry_check = false;
    if blocks > 1 {
        let offsets: Vec<_> = region
            .blocks
            .iter()
            .map(|block| format!("i32 {}", compact::block_word(block, compact)))
            .collect();
        writeln!(
            out,
            "@f{id}.offsets = private unnamed_addr constant [{blocks} x i32] [{}]",
            offsets.join(", ")
        )
        .expect("writing to a string cannot fail");
        entry_check_masks.resize(blocks, 0);
        for (block, entry_mask) in entry_check_masks.iter_mut().enumerate().skip(1) {
            let reload_sp = fpr_plan.block_live_in[block] & single_mask & !fpr_plan.live_in;
            let check_dp = fpr_plan.must_single_in[block];
            let mask = reload_sp | check_dp;
            *entry_mask = mask;
            union_reload_sp |= reload_sp;
            any_entry_check |= mask != 0;
        }
        if any_entry_check {
            let masks: Vec<_> = entry_check_masks
                .iter()
                .map(|mask| format!("i32 {}", c32(*mask)))
                .collect();
            writeln!(
                out,
                "@f{id}.check_masks = private unnamed_addr constant [{blocks} x i32] [{}]",
                masks.join(", ")
            )
            .expect("writing to a string cannot fail");
        }
    }

    // 1. Direct-call Play function `@alchemii_play_f{id}`.
    let attr = if compact {
        "#4"
    } else if inline_leaf(summary) {
        // `alwaysinline nounwind`: without it LLVM's cost model keeps most of these calls.
        "#2"
    } else if summary.is_leaf && summary.insn_count <= 48 && !summary.in_cycle {
        "#3"
    } else {
        "#0"
    };
    let psym = play_symbol(id);
    let linkage = if copy { "available_externally " } else { "" };
    writeln!(
        out,
        "define {linkage}i32 {psym}(ptr noalias noundef nonnull %m, i32 noundef %entry, i32 noundef %cd_in, i32 noundef %base_pc, i32 noundef %expected_lr, i32 noundef %host_depth) {attr} {{\nstart:"
    )
    .expect("writing to a string cannot fail");

    let mut f = Func {
        text: String::new(),
        next: 0,
        open: true,
        lay,
        locals: &locals,
        cost,
        wii,
        fast_float: true,
        play: Some(play),
        direct_play: true,
        compact,
        summaries,
        fpr_plan,
        has_device: false,
        id,
        shard,
        polls: vec![None; blocks],
        block: 0,
        idle_ram: None,
        idle_ram_checks: false,
        idle_leaf_until: None,
        pending: 0,
        through: false,
        precise: Precise::default(),
        copy_loops: copy_loop_sites(region),
    };

    for (reg, _, used, _) in f.registers() {
        if used {
            let (_, name, _) = f.slot(reg);
            ins!(f, "%{name} = alloca i32");
        }
    }
    if precise {
        let (dirty_in, loops) = precise_plan(region);
        let written = f
            .registers()
            .filter(|&(_, _, _, written)| written)
            .fold(0, |bits, (_, bit, _, _)| bits | bit);
        f.precise = Precise {
            on: true,
            dirty_in,
            loops,
            written,
            ..Precise::default()
        };
        ins!(f, "%abort_dirty = alloca i64");
        f.set("i64", "abort_dirty", &written.to_string());
    }
    f.play_allocas();
    f.copy_loop_allocas();
    if compact {
        for name in ["cd", "mem_mask", "abort_code"] {
            ins!(f, "%{name} = alloca i32");
        }
        ins!(f, "%scratch = alloca i64");
        f.set("i32", "cd", "%cd_in");
        f.set("i32", "abort_code", "0");
    } else {
        for (ty, name) in [
            ("i32", "cd"),
            ("i32", "mem_mask"),
            ("i64", "load_view"),
            ("i64", "scratch"),
            ("i32", "abort_pc"),
            ("i32", "abort_info"),
            ("i32", "device_exit"),
        ] {
            ins!(f, "%{name} = alloca {ty}");
        }
        f.set("i32", "cd", "%cd_in");
        f.set("i32", "abort_pc", "0");
        f.set("i32", "abort_info", "0");
        f.set("i32", "device_exit", "0");
    }

    ins!(f, "%next_depth = add i32 %host_depth, 1");
    // `leaf-depth`: a native leaf calls nothing and transfers nowhere, so it adds one frame
    // at most to a depth its caller already checked.
    if !summary.is_leaf {
        let limit = 64;
        let deep = val!(f, "icmp uge i32 %host_depth, {limit}");
        f.br_if(&deep, "depth_bail", "depth_ok", UNLIKELY);
        f.at("depth_bail");

        if compact {
            f.compact_bail(blocks);
        } else {
            f.count_unwind(PlayUnwind::Depth);
            ins!(f, "call void @pprt_play_sync_exit(ptr %m, i32 %cd_in)");
            if blocks == 1 {
                f.mstore("i32", "%base_pc", lay.pc);
            } else {
                let idx = val!(f, "zext i32 %entry to i64");
                let off_ptr = val!(
                    f,
                    "getelementptr inbounds [{blocks} x i32], ptr @f{id}.offsets, i64 0, i64 {idx}"
                );
                let off_val = val!(f, "load i32, ptr {off_ptr}");
                let cur_pc = val!(f, "add i32 %base_pc, {off_val}");
                f.mstore("i32", &cur_pc, lay.pc);
            }
            f.ret(PLAY_UNWIND);
        }
        f.at("depth_ok");
    }

    if locals.has_memory {
        let mem1 = f.mload("i64", lay.mem1);
        ins!(f, "%mem1 = inttoptr i64 {mem1} to ptr");
        let mem2 = f.mload("i64", lay.mem2);
        ins!(f, "%mem2 = inttoptr i64 {mem2} to ptr");
        f.play_load_pointers();
        f.play_reload_mem_mask();
    }
    f.reload();

    if blocks == 1 {
        f.br("b0");
    } else {
        let is_zero = val!(f, "icmp eq i32 %entry, 0");
        // Coming back to where a call or an event left is as common as a first entry.
        f.br_if(&is_zero, "b0", "entry_switch", "");
        f.at("entry_switch");
        if any_entry_check {
            let valid = val!(f, "icmp ult i32 %entry, {blocks}");
            f.br_if(&valid, "esw_ok", "bad_entry", LIKELY);
            f.at("esw_ok");
            let idx = val!(f, "zext i32 %entry to i64");
            let mptr = val!(
                f,
                "getelementptr inbounds [{blocks} x i32], ptr @f{id}.check_masks, i64 0, i64 {idx}"
            );
            let mask = val!(f, "load i32, ptr {mptr}");
            let need = val!(f, "icmp ne i32 {mask}, 0");
            f.br_if(&need, "esw_chk", "esw_go", "");
            f.at("esw_chk");
            let fpr_base = f.mptr(lay.fpr);
            let chk = val!(
                f,
                "call i1 @play_check_fpr_mask(ptr {fpr_base}, i32 {mask})"
            );
            let prev = f.get("i1", "play_fpr_ok");
            let ok = val!(f, "and i1 {prev}, {chk}");
            f.set("i1", "play_fpr_ok", &ok);
            f.play_refresh_fp_ok();
            let mut reload = union_reload_sp;
            while reload != 0 {
                let r = reload.trailing_zeros() as u8;
                reload &= reload - 1;
                f.play_reload_single_unchecked(r);
            }
            f.br("esw_go");
            f.at("esw_go");
        }
        let cases: String = (1..blocks)
            .map(|block| format!(" i32 {block}, label %b{block}"))
            .collect();
        ins!(f, "switch i32 %entry, label %bad_entry [{cases} ]");
        f.open = false;
        f.at("bad_entry");

        f.ret(PLAY_UNWIND);
    }

    for (index, block) in region.blocks.iter().enumerate() {
        f.block = index;
        f.at(&format!("b{index}"));
        f.precise_enter_block(index);
        let mut cx = Cx {
            index,
            off: block.offset,
            total: block.insns.len(),
            time: String::new(),
        };
        if analysis::uses_block_body(block) {
            f.play_direct_block(&mut cx, &region.blocks, links[index]);
        } else if let Some((kind, address)) = analysis::inline_cache(block) {
            f.play_direct_cache_block(&cx, block, links[index], kind, address);
        } else if matches!(
            block.insns[0].op,
            Op::ReturnFromInterrupt | Op::InstructionSync
        ) {
            f.play_direct_rfi(&cx, block);
        } else {
            f.play_direct_slow_block(&cx, block);
        }
        if f.open {
            let cd_cur = f.get("i32", "cd");
            f.play_direct_fallthrough(&cx, block, links[index], &cd_cur);
        }
    }

    f.at("abort");
    if f.precise.on {
        f.play_flush_abort();
    } else {
        f.play_flush_all();
    }
    if compact {
        f.compact_abort_exit(region);
    } else {
        let cd_now = f.get("i32", "cd");
        let abort_pc = f.get("i32", "abort_pc");
        let abort_info = f.get("i32", "abort_info");
        let device_exit = f.get("i32", "device_exit");
        let device = val!(f, "icmp eq i32 {device_exit}, 1");
        // Only the originating frame counts the unwind, even if many callers propagate it.
        let kind = val!(
            f,
            "select i1 {device}, i64 {}, i64 {}",
            PlayUnwind::Device as u32,
            PlayUnwind::BlockAbort as u32
        );
        let base = f.mptr(play.play_lay.unwinds);
        let counter = val!(f, "getelementptr i64, ptr {base}, i64 {kind}");
        let count = val!(f, "load i64, ptr {counter}");
        let nested = f.nested();
        let next = val!(f, "add i64 {count}, {nested}");
        ins!(f, "store i64 {next}, ptr {counter}");

        ins!(
            f,
            "call void @pprt_play_abort(ptr %m, i32 {cd_now}, i64 0, i32 {abort_pc}, i32 {abort_info}, i32 {device_exit})"
        );

        f.ret(PLAY_UNWIND);
    }

    if f.precise.violated {
        return false;
    }
    out.push_str(&f.text);
    out.push_str("}\n\n");
    if copy {
        // The owning shard emits the shared write-back (never outlined for an inlined leaf)
        // and the trampoline.
        debug_assert!(!f.outline_play_flush());
        return true;
    }

    if f.outline_play_flush() {
        let slots = f.play_flush_slots();
        write!(out, "define internal fastcc void @play_flush_{id}(ptr %m")
            .expect("writing to a String cannot fail");
        if f.precise.on {
            out.push_str(", i64 %dirty");
        }
        for (ty, name) in &slots {
            write!(out, ", {ty} %in_{name}").expect("writing to a String cannot fail");
        }
        out.push_str(") cold noinline nounwind {\nstart:\n");
        f.text.clear();
        f.open = true;
        for (ty, name) in slots {
            ins!(f, "%{name} = alloca {ty}");
            f.set(ty, &name, &format!("%in_{name}"));
        }
        if f.precise.on {
            // Store the register locals `%dirty` names; the others keep the machine's copy.
            f.precise_flush_selected("%dirty");
            for r in 0..32u8 {
                if f.fpr_plan.is_written(r) {
                    f.play_flush_fpr(r);
                }
            }
        } else {
            f.play_inline_flush_all();
        }
        out.push_str(&f.text);
        out.push_str("  ret void\n}\n\n");
    }

    // 2. Thin `RegionFn` trampoline for dispatch table entry (`run_regions` / indirect calls).
    writeln!(
        out,
        "define internal i32 {}(ptr noalias noundef nonnull %m, i32 noundef %entry, i64 noundef %deadline, i32 noundef %depth) #0 {{\nstart:",
        symbol(shard, id)
    )
    .expect("writing to a string cannot fail");
    let mut t = Func {
        text: String::new(),
        next: 0,
        open: true,
        lay,
        locals: &locals,
        cost,
        wii,
        fast_float: true,
        play: Some(play),
        direct_play: false,
        compact: false,
        summaries,
        fpr_plan: play::FprPlan::default(),
        has_device: false,
        id,
        shard,
        polls: Vec::new(),
        block: 0,
        idle_ram: None,
        idle_ram_checks: false,
        idle_leaf_until: None,
        pending: 0,
        through: false,
        precise: Precise::default(),
        copy_loops: Vec::new(),
    };
    let pc = t.mload("i32", lay.pc);
    if blocks == 1 {
        ins!(t, "%base_pc = add i32 {pc}, 0");
    } else {
        let valid = val!(t, "icmp ult i32 %entry, {blocks}");
        t.br_if(&valid, "known", "nothing", LIKELY);
        t.at("known");
        let idx = val!(t, "zext i32 %entry to i64");
        let off_ptr = val!(
            t,
            "getelementptr inbounds [{blocks} x i32], ptr @f{id}.offsets, i64 0, i64 {idx}"
        );
        let off_val = val!(t, "load i32, ptr {off_ptr}");
        let off_val = compact::block_offset(&mut t, &off_val, compact);
        ins!(t, "%base_pc = sub i32 {pc}, {off_val}");
    }
    let check = t.mload("i8", lay.entry_check_needed);
    let check = val!(t, "icmp ne i8 {check}, 0");
    t.br_if(&check, "verify", "enter", UNLIKELY);
    t.at("verify");
    let end = t.pc(region.span_bytes.saturating_sub(4));
    let valid = val!(
        t,
        "call i32 @pprt_verify_region_entry(ptr %m, i32 %base_pc, i32 {end}, i32 {id}, i32 %entry)"
    );
    let valid = t.nonzero(&valid);
    t.br_if(&valid, "enter", "refused", LIKELY);
    t.at("refused");
    ins!(t, "call void @pprt_boundary_step(ptr %m, i64 %deadline)");
    t.ret("0");

    t.at("enter");
    // The shared driver enters the slice, calls the function and dispatches what follows
    // (`play_drive`).
    let next = val!(
        t,
        "tail call i32 @alchemii_play_drive(ptr %m, ptr {psym}, i32 %entry, i32 %base_pc, i64 %deadline, i32 %depth)"
    );
    t.ret(&next);
    t.at("nothing");
    t.ret("0");

    out.push_str(&t.text);
    out.push_str("}\n\n");
    true
}

/// `@alchemii_play_drive`, which every direct Play function's trampoline calls once it has
/// checked the entry: what each trampoline did before, and the dispatch loop of
/// `run_regions` for the direct functions that follow.
///
/// It enters a slice (`pprt_play_enter_slice`; at zero the boundary path steps, as before),
/// records the dispatch depth (`PlayState::entry_depth`) and calls the function with its
/// caller's return address. After a normal return `pprt_play_return`, else
/// `pprt_play_redispatch`, does what the trampoline then did and returns the next dispatch
/// id. At dispatch depth zero, with entry checks off, it has also started the slice that
/// the next region's trampoline would start first (`Machine::play_redispatch`): when that
/// region has a direct function (`alchemii_play_resume`) the driver goes on with it here,
/// exactly as `run_regions` would after calling its trampoline, which would have checked
/// nothing else. Every other id goes back to the caller.
///
/// Direct functions read the run deadline (`PlayState::deadline`), which the driver stores
/// before its first call, and the stale flag (`PlayState::stale`), which it clears before
/// each call. On the way out it puts the deadline back and leaves the flag set if it was set
/// before or code bindings changed meanwhile, so direct frames of an enclosing run, if
/// runtime code under them reached this driver, see both as if it had not run.
pub(super) fn play_drive(lay: &Layout, play: PlayConfig) -> String {
    let mask = (1u32 << PLAY_REGION_BLOCK_BITS) - 1;
    let (lr, pc, depth) = (lay.lr, lay.pc, play.play_lay.entry_depth);
    let (deadline, stale, code_dirty) = (
        play.play_lay.deadline,
        play.play_lay.stale,
        play.play_lay.code_dirty,
    );
    format!(
        "declare i32 @pprt_play_enter_slice(ptr, i64)
declare void @pprt_boundary_step(ptr, i64)
declare i64 @pprt_play_return(ptr, i32, i32, i64, i32)
declare i64 @pprt_play_redispatch(ptr, i64, i32)
define hidden i32 @alchemii_play_drive(ptr noalias noundef nonnull %m, ptr %function, i32 %entry, i32 %base_pc, i64 %deadline, i32 %depth) nounwind {{
start:
  %deadline_slot = getelementptr inbounds i8, ptr %m, i64 {deadline}
  %saved_deadline = load i64, ptr %deadline_slot
  store i64 %deadline, ptr %deadline_slot
  %stale_slot = getelementptr inbounds i8, ptr %m, i64 {stale}
  %saved_stale = load i32, ptr %stale_slot
  %code_slot = getelementptr inbounds i8, ptr %m, i64 {code_dirty}
  %saved_code = load i32, ptr %code_slot
  %first = call i32 @pprt_play_enter_slice(ptr %m, i64 %deadline)
  br label %check
check:
  %f = phi ptr [ %function, %start ], [ %next_function, %resume ]
  %e = phi i32 [ %entry, %start ], [ %next_entry, %resume ]
  %b = phi i32 [ %base_pc, %start ], [ %next_base, %resume ]
  %cd = phi i32 [ %first, %start ], [ %next_cd, %resume ]
  %ready = icmp sgt i32 %cd, 0
  br i1 %ready, label %go, label %refused, !prof !0
refused:
  call void @pprt_boundary_step(ptr %m, i64 %deadline)
  br label %finish
go:
  %depth_slot = getelementptr inbounds i8, ptr %m, i64 {depth}
  store i32 %depth, ptr %depth_slot
  store i32 0, ptr %stale_slot
  %lr_slot = getelementptr inbounds i8, ptr %m, i64 {lr}
  %lr = load i32, ptr %lr_slot
  %top_lr = and i32 %lr, -4
  %ret_cd = call i32 %f(ptr %m, i32 %e, i32 %cd, i32 %b, i32 %top_lr, i32 0)
  %normal = icmp ne i32 %ret_cd, {PLAY_UNWIND}
  br i1 %normal, label %returned, label %unwound
returned:
  %after_return = call i64 @pprt_play_return(ptr %m, i32 %ret_cd, i32 %top_lr, i64 %deadline, i32 %depth)
  br label %after
unwound:
  %after_unwind = call i64 @pprt_play_redispatch(ptr %m, i64 %deadline, i32 %depth)
  br label %after
after:
  %packed = phi i64 [ %after_return, %returned ], [ %after_unwind, %unwound ]
  %next = trunc i64 %packed to i32
  %high = lshr i64 %packed, 32
  %started = trunc i64 %high to i32
  %entered = icmp ne i32 %started, 0
  br i1 %entered, label %lookup, label %leave, !prof !0
lookup:
  %pc_slot = getelementptr inbounds i8, ptr %m, i64 {pc}
  %target = load i32, ptr %pc_slot
  %found = call {{ ptr, i32 }} @alchemii_play_resume(i32 %next, i32 %target)
  %next_function = extractvalue {{ ptr, i32 }} %found, 0
  %direct = icmp ne ptr %next_function, null
  br i1 %direct, label %resume, label %leave, !prof !0
resume:
  %next_base = extractvalue {{ ptr, i32 }} %found, 1
  %next_entry = and i32 %next, {mask}
  %next_cd = sub i32 %started, 1
  br label %check
leave:
  br label %finish
finish:
  %result = phi i32 [ 0, %refused ], [ %next, %leave ]
  store i64 %saved_deadline, ptr %deadline_slot
  %code = load i32, ptr %code_slot
  %moved = icmp ne i32 %code, %saved_code
  %moved32 = zext i1 %moved to i32
  %stale_out = or i32 %saved_stale, %moved32
  store i32 %stale_out, ptr %stale_slot
  ret i32 %result
}}
!0 = !{{!\"branch_weights\", i32 4095, i32 1}}
"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn a_load_multiple_writes_its_registers_for_the_blocks_after_it() {
        // lmw r28,0(r1) | addi r3,r28,1; blr
        let region = CompiledRegion {
            blocks: vec![
                block(0, &[0xbb81_0000], Some(1)),
                block(4, &[0x387c_0001, 0x4e80_0020], None),
            ],
            loops: Vec::new(),
            span_bytes: 12,
        };
        let r28_to_r31 = 0xf000_0000;
        assert_eq!(block_writes(&region.blocks[0]) & r28_to_r31, r28_to_r31);
        let (dirty_in, _) = precise_plan(&region);
        assert_eq!(dirty_in[1] & r28_to_r31, r28_to_r31);
    }
}
