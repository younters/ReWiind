//! Play uses the aarch64 Linux template JIT for code discovered at run time.
//! Exact execution and unsupported hosts use the reference evaluator.

use crate::ppc;
use serde::Serialize;

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
mod a64;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
use a64 as backend;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
mod buffer;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
mod helpers;
#[cfg(all(
    test,
    target_arch = "aarch64",
    any(target_os = "linux", target_os = "macos")
))]
#[allow(clippy::unwrap_used)]
mod tests;

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
use crate::{U32BuildHasher, region_abi};
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
use std::collections::HashMap;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
use std::fs::{File, OpenOptions};
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
use std::io::Write as _;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
use std::path::PathBuf;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
use std::time::Instant;

/// Dynamic opcode bucket for instructions remaining in the reference evaluator while JIT is enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum EvalOpKind {
    Assign = 0,
    Compare = 1,
    Rotate = 2,
    Branch = 3,
    CrOp = 4,
    SpecialSupported = 5,
    MemScalar = 6,
    MemMultiple = 7,
    MemFloat = 8,
    NoopIsync = 9,
    FloatArith = 10,
    FloatPaired = 11,
    FloatFpscr = 12,
    MemQuantized = 13,
    MemFloatInt = 14,
    MemReserveCond = 15,
    MemStringExt = 16,
    CacheTouch = 17,
    CacheZero = 18,
    CacheProbe = 19,
    CacheIcbi = 20,
    SpecialMfmsr = 21,
    SpecialMtmsr = 22,
    SpecialTimeBase = 23,
    SpecialDec = 24,
    SpecialOtherSpr = 25,
    SystemCall = 26,
    Rfi = 27,
    Trap = 28,
    SupervisorNoop = 29,
    IllegalOrUnsupported = 30,
}

impl EvalOpKind {
    /// Total number of evaluator opcode buckets.
    pub const COUNT: usize = 31;

    /// All opcode buckets in enum order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::Assign,
        Self::Compare,
        Self::Rotate,
        Self::Branch,
        Self::CrOp,
        Self::SpecialSupported,
        Self::MemScalar,
        Self::MemMultiple,
        Self::MemFloat,
        Self::NoopIsync,
        Self::FloatArith,
        Self::FloatPaired,
        Self::FloatFpscr,
        Self::MemQuantized,
        Self::MemFloatInt,
        Self::MemReserveCond,
        Self::MemStringExt,
        Self::CacheTouch,
        Self::CacheZero,
        Self::CacheProbe,
        Self::CacheIcbi,
        Self::SpecialMfmsr,
        Self::SpecialMtmsr,
        Self::SpecialTimeBase,
        Self::SpecialDec,
        Self::SpecialOtherSpr,
        Self::SystemCall,
        Self::Rfi,
        Self::Trap,
        Self::SupervisorNoop,
        Self::IllegalOrUnsupported,
    ];

    /// Short stable label for `--stats` output.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Assign => "assign",
            Self::Compare => "compare",
            Self::Rotate => "rotate",
            Self::Branch => "branch",
            Self::CrOp => "cr_op",
            Self::SpecialSupported => "spr_lr_ctr_xer_cr_gqr",
            Self::MemScalar => "mem_scalar",
            Self::MemMultiple => "mem_multiple",
            Self::MemFloat => "mem_float",
            Self::NoopIsync => "noop_isync",
            Self::FloatArith => "float_arith",
            Self::FloatPaired => "float_paired",
            Self::FloatFpscr => "float_fpscr",
            Self::MemQuantized => "mem_psq",
            Self::MemFloatInt => "mem_stfiwx",
            Self::MemReserveCond => "mem_lwarx_stwcx",
            Self::MemStringExt => "mem_string_ext",
            Self::CacheTouch => "cache_touch",
            Self::CacheZero => "cache_dcbz",
            Self::CacheProbe => "cache_probe",
            Self::CacheIcbi => "cache_icbi",
            Self::SpecialMfmsr => "spr_mfmsr",
            Self::SpecialMtmsr => "spr_mtmsr",
            Self::SpecialTimeBase => "spr_mftb",
            Self::SpecialDec => "spr_dec",
            Self::SpecialOtherSpr => "spr_other",
            Self::SystemCall => "sc",
            Self::Rfi => "rfi",
            Self::Trap => "trap",
            Self::SupervisorNoop => "noop_supervisor",
            Self::IllegalOrUnsupported => "illegal_unsupported",
        }
    }

    /// Whether this opcode bucket is currently eligible for J2 template compilation.
    pub const fn j2_eligible(self) -> bool {
        matches!(
            self,
            Self::Assign
                | Self::Compare
                | Self::Rotate
                | Self::Branch
                | Self::CrOp
                | Self::SpecialSupported
                | Self::MemScalar
                | Self::MemMultiple
                | Self::MemFloat
                | Self::NoopIsync
                | Self::FloatArith
                | Self::FloatPaired
                | Self::FloatFpscr
                | Self::MemQuantized
                | Self::MemFloatInt
                | Self::CacheTouch
                | Self::CacheZero
                | Self::CacheProbe
                | Self::SpecialMfmsr
                | Self::SpecialMtmsr
                | Self::SpecialTimeBase
        )
    }

    /// Classify a PowerPC `Op` into its diagnostic bucket.
    #[inline]
    pub fn classify(op: &ppc::Op) -> Self {
        match op {
            ppc::Op::Assign(_) => Self::Assign,
            ppc::Op::Compare { .. } => Self::Compare,
            ppc::Op::Rotate { .. } => Self::Rotate,
            ppc::Op::Branch(_) => Self::Branch,
            ppc::Op::CrBit { .. } | ppc::Op::CrField { .. } => Self::CrOp,
            ppc::Op::Noop { supervisor: false } | ppc::Op::InstructionSync => Self::NoopIsync,
            ppc::Op::Noop { supervisor: true } => Self::SupervisorNoop,
            ppc::Op::Special { special, write, .. } => match special {
                ppc::Special::Spr(1 | 8 | 9 | 18 | 19 | 26 | 27 | 272..=275 | 912..=919)
                | ppc::Special::Cr
                | ppc::Special::CrMask(_)
                | ppc::Special::XerToCr(_) => Self::SpecialSupported,
                ppc::Special::Msr if !write => Self::SpecialMfmsr,
                ppc::Special::Msr => Self::SpecialMtmsr,
                ppc::Special::Spr(268 | 269) if !write => Self::SpecialTimeBase,
                ppc::Special::Spr(22) => Self::SpecialDec,
                ppc::Special::Spr(_)
                | ppc::Special::Segment(_)
                | ppc::Special::SegmentIndirect(_) => Self::SpecialOtherSpr,
            },
            ppc::Op::Memory(transfer) => match transfer.kind {
                ppc::TransferKind::Unsigned(1 | 2 | 4)
                | ppc::TransferKind::SignedHalf
                | ppc::TransferKind::Reverse(2 | 4) => Self::MemScalar,
                ppc::TransferKind::Multiple => Self::MemMultiple,
                ppc::TransferKind::Float(4 | 8) => Self::MemFloat,
                ppc::TransferKind::Quantized { .. } => Self::MemQuantized,
                ppc::TransferKind::FloatInteger => Self::MemFloatInt,
                ppc::TransferKind::Reserve | ppc::TransferKind::Conditional => Self::MemReserveCond,
                ppc::TransferKind::String(_)
                | ppc::TransferKind::External
                | ppc::TransferKind::Unsigned(_)
                | ppc::TransferKind::Reverse(_)
                | ppc::TransferKind::Float(_) => Self::MemStringExt,
            },
            ppc::Op::Float(f) => match f.op {
                ppc::FloatOp::ReadStatus
                | ppc::FloatOp::WriteStatus(_)
                | ppc::FloatOp::SetStatusBit(_)
                | ppc::FloatOp::MoveStatusField
                | ppc::FloatOp::StatusImmediate => Self::FloatFpscr,
                _ if f.precision == ppc::Precision::Pair => Self::FloatPaired,
                _ => Self::FloatArith,
            },
            ppc::Op::Cache { kind, .. } => match kind {
                ppc::Cache::Touch => Self::CacheTouch,
                ppc::Cache::Zero | ppc::Cache::ZeroLocked => Self::CacheZero,
                ppc::Cache::Probe | ppc::Cache::ProbeStore | ppc::Cache::InvalidateData => {
                    Self::CacheProbe
                }
                ppc::Cache::InvalidateInstruction => Self::CacheIcbi,
            },
            ppc::Op::SystemCall => Self::SystemCall,
            ppc::Op::ReturnFromInterrupt => Self::Rfi,
            ppc::Op::Trap { .. } => Self::Trap,
            ppc::Op::Illegal | ppc::Op::Unsupported(_) => Self::IllegalOrUnsupported,
        }
    }
}

/// Host execution counters for the opt-in template JIT, printed by `--stats`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct JitStats {
    /// Guest basic blocks compiled to host machine code.
    pub blocks_compiled: u64,
    /// Guest instructions compiled across those blocks.
    pub instructions_compiled: u64,
    /// Guest instructions retired by JIT-compiled blocks.
    pub instructions_executed: u64,
    /// Compiled blocks invalidated by `icbi`, `HID0[ICFI]`, binding, or restore.
    pub invalidations: u64,
    /// Failed W^X `mprotect` transitions that triggered cache retirement and rebuild.
    pub protect_failures: u64,
    /// Mid-block aborts or uncompilable hot entries handed back to the evaluator.
    pub fallbacks: u64,
    /// Total host nanoseconds spent compiling blocks.
    pub compile_time_ns: u64,
    /// Total host machine-code bytes emitted across compiled blocks.
    pub code_bytes_compiled: u64,
    /// Compiled blocks whose terminating or interior branches fused directly onto live NZCV flags.
    pub fused_branches: u64,
    /// Intra-block CR field materializations elided because overwritten before any read/abort.
    pub dead_cr_elided: u64,
    /// Compiled multi-branch linear superblocks (followed forward branches or conditional fallthroughs).
    pub superblocks_compiled: u64,
    /// Total conditional side-exit stubs emitted inside compiled superblocks.
    pub side_exits_compiled: u64,
    /// Compiled self-loop blocks/superblocks using pinned GPR register allocation.
    pub pinned_loops_compiled: u64,
    /// Dynamic self-loop iterations taken via pinned-register back-edges (zero GPR flush/reload).
    pub pinned_loop_iters: u64,
    /// Calls to `run_jit` that entered a compiled block.
    pub run_jit_entries: u64,
    /// Built functions called from JIT code without a return to the dispatcher.
    pub built_calls: u64,
    /// Those after which the dispatch table had the block to go on with.
    pub built_returns: u64,
    /// Total native compiled block invocations.
    pub block_invocations: u64,
    /// Compiled-to-compiled successor transitions inside `run_jit` (native links + cache + lookup).
    pub successor_hits: u64,
    /// Rust-side guarded successor-cache hits (avoiding full cache/map lookup).
    pub successor_cache_hits: u64,
    /// Direct native block-to-block transitions taken without returning to Rust (direct links + indirect dispatch).
    pub native_link_hits: u64,
    /// Native indirect-branch (`blr`/`bctr`) transitions resolved directly via the native dispatch table.
    pub native_indirect_hits: u64,
    /// Total direct exit slots patched to native branch targets.
    pub links_patched: u64,
    /// Block transitions that went through the dispatcher because the two blocks lie too far
    /// apart for a direct branch.
    pub links_refused: u64,
    /// Total patched direct exit slots unlinked on partial invalidation or replacement.
    pub link_unlinks: u64,
    /// Post-block transitions inside `run_jit` whose target was not compiled.
    pub successor_misses: u64,
    /// Outer probes from `run_slice` (after the bound-entry lookup) that missed the JIT cache.
    pub outer_probe_misses: u64,
    /// Outer probes rejected immediately by the cheap range/line negative filter.
    pub outer_probe_filtered: u64,
    /// Dynamic retirements per block invocation: `[0, 1, 2..=3, 4..=7, 8..=15, 16+]`.
    pub retire_len_buckets: [u64; 6],
    /// Block admission failures caused by slice deadline (or cycle overflow).
    pub admit_fail_deadline: u64,
    /// Block admission failures caused by `hardware_due`.
    pub admit_fail_hardware: u64,
    /// Block admission failures caused by the 2,048-instruction service interval.
    pub admit_fail_interval: u64,
    /// Retired blocks that ran again because the same instructions came back.
    pub blocks_reused: u64,
    /// Calls to `jit_note_undiscovered`.
    pub hot_notes: u64,
    /// Direct-mapped hot-table collisions (different PC overwrote an occupied slot).
    pub hot_collisions: u64,
    /// Warmup hit counts lost when colliding PCs evicted warming entries.
    pub hot_warmup_losses: u64,
    /// Distinct hot starts marked `UNCOMPILABLE` because instruction 0 was unsupported/unfetched.
    pub uncompilable_starts: u64,
    /// Subsequent dynamic hits on hot-table entries already marked `UNCOMPILABLE`.
    pub uncompilable_hits: u64,
    /// Block gathering stopped at a branch instruction.
    pub compile_stop_branch: u64,
    /// Block gathering hit `MAX_BLOCK_INSNS`.
    pub compile_stop_max_len: u64,
    /// Block gathering stopped at a 128 KiB BAT span boundary.
    pub compile_stop_page_cross: u64,
    /// Block gathering stopped at an AOT-bound entry.
    pub compile_stop_bound_aot: u64,
    /// Block gathering stopped at an unfetched instruction cache line.
    pub compile_stop_unfetched: u64,
    /// Block gathering stopped at an unsupported opcode.
    pub compile_stop_unsupported: u64,
    /// Block gathering stopped before an address where a section could still bind (an entry
    /// candidate that `compiled` has not yet probed), so the dispatcher probes it first.
    pub compile_stop_bindable: u64,
    /// Hot starts refused because they lie in a bound section (bound code always runs
    /// compiled) or at an address where a section could still bind.
    pub compile_skip_bound: u64,
    /// Compiled blocks that contain an entry candidate whose bind probe missed.
    pub bindable_blocks: u64,
    /// Such blocks retired because the bind-probe miss cache was cleared.
    pub bindable_retired: u64,
    /// Scalar loads retired on the inline direct MEM1 path.
    pub mem_load_direct: u64,
    /// Scalar loads that took `jit_load_slow` and succeeded.
    pub mem_load_slow_ok: u64,
    /// Scalar loads that took `jit_load_slow` and aborted back to the evaluator.
    pub mem_load_abort: u64,
    /// Scalar stores retired on the inline direct MEM1 path.
    pub mem_store_direct: u64,
    /// Scalar stores that took `jit_store_slow` and succeeded.
    pub mem_store_slow_ok: u64,
    /// Inline direct MEM1 stores that triggered the watched-block post-store hook.
    pub mem_store_watched: u64,
    /// Inline direct MEM1 stores that marked DSP dirty pages in place without calling the helper.
    pub mem_store_dsp_dirty_inline: u64,
    /// Scalar stores that took `jit_store_slow` and aborted back to the evaluator.
    pub mem_store_abort: u64,
    /// Scalar, float and paired-single stores that joined the graphics gather buffer.
    pub mem_store_port: u64,
    /// `lmw`/`stmw` helper calls that succeeded.
    pub mem_multiple_ok: u64,
    /// `lmw`/`stmw` helper calls (or invalid-base checks) that aborted.
    pub mem_multiple_abort: u64,
    /// Scalar FP load/store helper calls that succeeded.
    pub mem_float_ok: u64,
    /// Scalar FP load/store helper calls that aborted.
    pub mem_float_abort: u64,
    /// Quantized paired-single (`psq_l`/`psq_st`) helper calls that succeeded.
    pub op_psq_ok: u64,
    /// Quantized paired-single (`psq_l`/`psq_st`) helper calls that aborted.
    pub op_psq_abort: u64,
    /// Scalar/paired FP & FPSCR (`Op::Float`) helper calls that succeeded.
    pub op_float_ok: u64,
    /// Scalar/paired FP & FPSCR (`Op::Float`) helper calls that aborted.
    pub op_float_abort: u64,
    /// Data-cache (`dcbf`/`dcbst`/`dcbi`/`dcbz`/`dcbz_l`) helper calls that succeeded.
    pub op_cache_ok: u64,
    /// Data-cache (`dcbf`/`dcbst`/`dcbi`/`dcbz`/`dcbz_l`) helper calls that aborted.
    pub op_cache_abort: u64,
    /// Time-base read (`mftb`/`mftbu`) helper calls retired inside JIT blocks.
    pub op_tb_reads: u64,
    /// `mtmsr` retired inside JIT blocks (inline + helper, needing no service).
    pub op_mtmsr_ok: u64,
    /// `mtmsr` retired inline in native code without calling `jit_mtmsr` (no-op or quiet EE clear).
    pub op_mtmsr_inline: u64,
    /// `mtmsr` handed back to the evaluator (other MSR bits, or an interrupt or event due).
    pub op_mtmsr_refused: u64,
    /// Remaining dynamic instructions executed in the reference evaluator, by opcode bucket.
    pub eval_ops: [u64; EvalOpKind::COUNT],
}

impl Default for JitStats {
    fn default() -> Self {
        Self {
            blocks_compiled: 0,
            instructions_compiled: 0,
            instructions_executed: 0,
            invalidations: 0,
            protect_failures: 0,
            fallbacks: 0,
            compile_time_ns: 0,
            code_bytes_compiled: 0,
            fused_branches: 0,
            dead_cr_elided: 0,
            superblocks_compiled: 0,
            side_exits_compiled: 0,
            pinned_loops_compiled: 0,
            pinned_loop_iters: 0,
            run_jit_entries: 0,
            built_calls: 0,
            built_returns: 0,
            block_invocations: 0,
            successor_hits: 0,
            successor_cache_hits: 0,
            native_link_hits: 0,
            native_indirect_hits: 0,
            links_patched: 0,
            links_refused: 0,
            link_unlinks: 0,
            successor_misses: 0,
            outer_probe_misses: 0,
            outer_probe_filtered: 0,
            retire_len_buckets: [0; 6],
            admit_fail_deadline: 0,
            admit_fail_hardware: 0,
            admit_fail_interval: 0,
            hot_notes: 0,
            blocks_reused: 0,
            hot_collisions: 0,
            hot_warmup_losses: 0,
            uncompilable_starts: 0,
            uncompilable_hits: 0,
            compile_stop_branch: 0,
            compile_stop_max_len: 0,
            compile_stop_page_cross: 0,
            compile_stop_bound_aot: 0,
            compile_stop_unfetched: 0,
            compile_stop_unsupported: 0,
            compile_stop_bindable: 0,
            compile_skip_bound: 0,
            bindable_blocks: 0,
            bindable_retired: 0,
            mem_load_direct: 0,
            mem_load_slow_ok: 0,
            mem_load_abort: 0,
            mem_store_direct: 0,
            mem_store_slow_ok: 0,
            mem_store_watched: 0,
            mem_store_dsp_dirty_inline: 0,
            mem_store_abort: 0,
            mem_store_port: 0,
            mem_multiple_ok: 0,
            mem_multiple_abort: 0,
            mem_float_ok: 0,
            mem_float_abort: 0,
            op_psq_ok: 0,
            op_psq_abort: 0,
            op_float_ok: 0,
            op_float_abort: 0,
            op_cache_ok: 0,
            op_cache_abort: 0,
            op_tb_reads: 0,
            op_mtmsr_ok: 0,
            op_mtmsr_inline: 0,
            op_mtmsr_refused: 0,
            eval_ops: [0; EvalOpKind::COUNT],
        }
    }
}

impl JitStats {
    /// Component-wise difference `self - earlier` for phase-split diagnostics.
    pub fn delta(self, earlier: Self) -> Self {
        let retire_len_buckets = std::array::from_fn(|i| {
            self.retire_len_buckets[i].saturating_sub(earlier.retire_len_buckets[i])
        });
        let eval_ops =
            std::array::from_fn(|i| self.eval_ops[i].saturating_sub(earlier.eval_ops[i]));
        Self {
            blocks_compiled: self.blocks_compiled.saturating_sub(earlier.blocks_compiled),
            instructions_compiled: self
                .instructions_compiled
                .saturating_sub(earlier.instructions_compiled),
            instructions_executed: self
                .instructions_executed
                .saturating_sub(earlier.instructions_executed),
            invalidations: self.invalidations.saturating_sub(earlier.invalidations),
            protect_failures: self
                .protect_failures
                .saturating_sub(earlier.protect_failures),
            fallbacks: self.fallbacks.saturating_sub(earlier.fallbacks),
            compile_time_ns: self.compile_time_ns.saturating_sub(earlier.compile_time_ns),
            code_bytes_compiled: self
                .code_bytes_compiled
                .saturating_sub(earlier.code_bytes_compiled),
            fused_branches: self.fused_branches.saturating_sub(earlier.fused_branches),
            dead_cr_elided: self.dead_cr_elided.saturating_sub(earlier.dead_cr_elided),
            superblocks_compiled: self
                .superblocks_compiled
                .saturating_sub(earlier.superblocks_compiled),
            side_exits_compiled: self
                .side_exits_compiled
                .saturating_sub(earlier.side_exits_compiled),
            pinned_loops_compiled: self
                .pinned_loops_compiled
                .saturating_sub(earlier.pinned_loops_compiled),
            pinned_loop_iters: self
                .pinned_loop_iters
                .saturating_sub(earlier.pinned_loop_iters),
            run_jit_entries: self.run_jit_entries.saturating_sub(earlier.run_jit_entries),
            built_calls: self.built_calls.saturating_sub(earlier.built_calls),
            built_returns: self.built_returns.saturating_sub(earlier.built_returns),
            block_invocations: self
                .block_invocations
                .saturating_sub(earlier.block_invocations),
            successor_hits: self.successor_hits.saturating_sub(earlier.successor_hits),
            successor_cache_hits: self
                .successor_cache_hits
                .saturating_sub(earlier.successor_cache_hits),
            native_link_hits: self
                .native_link_hits
                .saturating_sub(earlier.native_link_hits),
            native_indirect_hits: self
                .native_indirect_hits
                .saturating_sub(earlier.native_indirect_hits),
            links_patched: self.links_patched.saturating_sub(earlier.links_patched),
            links_refused: self.links_refused.saturating_sub(earlier.links_refused),
            link_unlinks: self.link_unlinks.saturating_sub(earlier.link_unlinks),
            successor_misses: self
                .successor_misses
                .saturating_sub(earlier.successor_misses),
            outer_probe_misses: self
                .outer_probe_misses
                .saturating_sub(earlier.outer_probe_misses),
            outer_probe_filtered: self
                .outer_probe_filtered
                .saturating_sub(earlier.outer_probe_filtered),
            retire_len_buckets,
            admit_fail_deadline: self
                .admit_fail_deadline
                .saturating_sub(earlier.admit_fail_deadline),
            admit_fail_hardware: self
                .admit_fail_hardware
                .saturating_sub(earlier.admit_fail_hardware),
            admit_fail_interval: self
                .admit_fail_interval
                .saturating_sub(earlier.admit_fail_interval),
            hot_notes: self.hot_notes.saturating_sub(earlier.hot_notes),
            blocks_reused: self.blocks_reused.saturating_sub(earlier.blocks_reused),
            hot_collisions: self.hot_collisions.saturating_sub(earlier.hot_collisions),
            hot_warmup_losses: self
                .hot_warmup_losses
                .saturating_sub(earlier.hot_warmup_losses),
            uncompilable_starts: self
                .uncompilable_starts
                .saturating_sub(earlier.uncompilable_starts),
            uncompilable_hits: self
                .uncompilable_hits
                .saturating_sub(earlier.uncompilable_hits),
            compile_stop_branch: self
                .compile_stop_branch
                .saturating_sub(earlier.compile_stop_branch),
            compile_stop_max_len: self
                .compile_stop_max_len
                .saturating_sub(earlier.compile_stop_max_len),
            compile_stop_page_cross: self
                .compile_stop_page_cross
                .saturating_sub(earlier.compile_stop_page_cross),
            compile_stop_bound_aot: self
                .compile_stop_bound_aot
                .saturating_sub(earlier.compile_stop_bound_aot),
            compile_stop_unfetched: self
                .compile_stop_unfetched
                .saturating_sub(earlier.compile_stop_unfetched),
            compile_stop_unsupported: self
                .compile_stop_unsupported
                .saturating_sub(earlier.compile_stop_unsupported),
            compile_stop_bindable: self
                .compile_stop_bindable
                .saturating_sub(earlier.compile_stop_bindable),
            compile_skip_bound: self
                .compile_skip_bound
                .saturating_sub(earlier.compile_skip_bound),
            bindable_blocks: self.bindable_blocks.saturating_sub(earlier.bindable_blocks),
            bindable_retired: self
                .bindable_retired
                .saturating_sub(earlier.bindable_retired),
            mem_load_direct: self.mem_load_direct.saturating_sub(earlier.mem_load_direct),
            mem_load_slow_ok: self
                .mem_load_slow_ok
                .saturating_sub(earlier.mem_load_slow_ok),
            mem_load_abort: self.mem_load_abort.saturating_sub(earlier.mem_load_abort),
            mem_store_direct: self
                .mem_store_direct
                .saturating_sub(earlier.mem_store_direct),
            mem_store_slow_ok: self
                .mem_store_slow_ok
                .saturating_sub(earlier.mem_store_slow_ok),
            mem_store_watched: self
                .mem_store_watched
                .saturating_sub(earlier.mem_store_watched),
            mem_store_dsp_dirty_inline: self
                .mem_store_dsp_dirty_inline
                .saturating_sub(earlier.mem_store_dsp_dirty_inline),
            mem_store_abort: self.mem_store_abort.saturating_sub(earlier.mem_store_abort),
            mem_store_port: self.mem_store_port.saturating_sub(earlier.mem_store_port),
            mem_multiple_ok: self.mem_multiple_ok.saturating_sub(earlier.mem_multiple_ok),
            mem_multiple_abort: self
                .mem_multiple_abort
                .saturating_sub(earlier.mem_multiple_abort),
            mem_float_ok: self.mem_float_ok.saturating_sub(earlier.mem_float_ok),
            mem_float_abort: self.mem_float_abort.saturating_sub(earlier.mem_float_abort),
            op_psq_ok: self.op_psq_ok.saturating_sub(earlier.op_psq_ok),
            op_psq_abort: self.op_psq_abort.saturating_sub(earlier.op_psq_abort),
            op_float_ok: self.op_float_ok.saturating_sub(earlier.op_float_ok),
            op_float_abort: self.op_float_abort.saturating_sub(earlier.op_float_abort),
            op_cache_ok: self.op_cache_ok.saturating_sub(earlier.op_cache_ok),
            op_cache_abort: self.op_cache_abort.saturating_sub(earlier.op_cache_abort),
            op_tb_reads: self.op_tb_reads.saturating_sub(earlier.op_tb_reads),
            op_mtmsr_ok: self.op_mtmsr_ok.saturating_sub(earlier.op_mtmsr_ok),
            op_mtmsr_inline: self.op_mtmsr_inline.saturating_sub(earlier.op_mtmsr_inline),
            op_mtmsr_refused: self
                .op_mtmsr_refused
                .saturating_sub(earlier.op_mtmsr_refused),
            eval_ops,
        }
    }

    /// Mean guest instructions retired per native block invocation.
    pub fn mean_dynamic_block_len(&self) -> f64 {
        if self.block_invocations == 0 {
            0.0
        } else {
            self.instructions_executed as f64 / self.block_invocations as f64
        }
    }

    /// Print full `--stats` lines to stderr, optionally including a startup/rest phase split.
    #[cfg(feature = "desktop")]
    pub fn print_stats(&self, phase_split: Option<(u64, u64, &Self)>) {
        eprintln!(
            "jit_blocks_compiled={} jit_instructions_compiled={} jit_instructions_executed={} jit_invalidations={} jit_fallbacks={} jit_compile_time_ns={}",
            self.blocks_compiled,
            self.instructions_compiled,
            self.instructions_executed,
            self.invalidations,
            self.fallbacks,
            self.compile_time_ns
        );
        eprintln!(
            "jit_dispatch entries={} built_calls={} built_returns={} invocations={} mean_dyn_len={:.2} succ_hits={} succ_cache_hits={} native_link_hits={} native_indirect_hits={} pinned_loop_iters={} links_patched={} links_refused={} link_unlinks={} succ_misses={} outer_probe_misses={} outer_probe_filtered={}",
            self.run_jit_entries,
            self.built_calls,
            self.built_returns,
            self.block_invocations,
            self.mean_dynamic_block_len(),
            self.successor_hits,
            self.successor_cache_hits,
            self.native_link_hits,
            self.native_indirect_hits,
            self.pinned_loop_iters,
            self.links_patched,
            self.links_refused,
            self.link_unlinks,
            self.successor_misses,
            self.outer_probe_misses,
            self.outer_probe_filtered
        );
        eprintln!(
            "jit_retire_len_hist b0={} b1={} b2_3={} b4_7={} b8_15={} b16p={}",
            self.retire_len_buckets[0],
            self.retire_len_buckets[1],
            self.retire_len_buckets[2],
            self.retire_len_buckets[3],
            self.retire_len_buckets[4],
            self.retire_len_buckets[5]
        );
        eprintln!(
            "jit_admit_fail deadline={} hardware={} interval={}",
            self.admit_fail_deadline, self.admit_fail_hardware, self.admit_fail_interval
        );
        eprintln!(
            "jit_hot notes={} collisions={} warmup_losses={} uncompilable_starts={} uncompilable_hits={} reused={}",
            self.hot_notes,
            self.hot_collisions,
            self.hot_warmup_losses,
            self.uncompilable_starts,
            self.uncompilable_hits,
            self.blocks_reused
        );
        eprintln!(
            "jit_compile_stop branch={} max_len={} page_cross={} bound_aot={} bindable={} unfetched={} unsupported={} protect_failures={}",
            self.compile_stop_branch,
            self.compile_stop_max_len,
            self.compile_stop_page_cross,
            self.compile_stop_bound_aot,
            self.compile_stop_bindable,
            self.compile_stop_unfetched,
            self.compile_stop_unsupported,
            self.protect_failures
        );
        eprintln!(
            "jit_bound_guard skip_bound={} bindable_blocks={} bindable_retired={}",
            self.compile_skip_bound, self.bindable_blocks, self.bindable_retired
        );
        let bytes_per_insn = if self.instructions_compiled == 0 {
            0.0
        } else {
            self.code_bytes_compiled as f64 / self.instructions_compiled as f64
        };
        eprintln!(
            "jit_codegen bytes={} bytes_per_insn={:.1} fused_branches={} dead_cr_elided={} superblocks={} side_exits={} pinned_loops={}",
            self.code_bytes_compiled,
            bytes_per_insn,
            self.fused_branches,
            self.dead_cr_elided,
            self.superblocks_compiled,
            self.side_exits_compiled,
            self.pinned_loops_compiled
        );
        eprintln!(
            "jit_mem load_direct={} load_slow_ok={} load_abort={} store_direct={} store_slow_ok={} store_watched={} store_dsp_dirty_inline={} store_abort={} store_port={} multiple_ok={} multiple_abort={} float_ok={} float_abort={}",
            self.mem_load_direct,
            self.mem_load_slow_ok,
            self.mem_load_abort,
            self.mem_store_direct,
            self.mem_store_slow_ok,
            self.mem_store_watched,
            self.mem_store_dsp_dirty_inline,
            self.mem_store_abort,
            self.mem_store_port,
            self.mem_multiple_ok,
            self.mem_multiple_abort,
            self.mem_float_ok,
            self.mem_float_abort
        );
        eprintln!(
            "jit_ext float_ok={} float_abort={} psq_ok={} psq_abort={} cache_ok={} cache_abort={} tb_reads={} mtmsr_ok={} mtmsr_inline={} mtmsr_refused={}",
            self.op_float_ok,
            self.op_float_abort,
            self.op_psq_ok,
            self.op_psq_abort,
            self.op_cache_ok,
            self.op_cache_abort,
            self.op_tb_reads,
            self.op_mtmsr_ok,
            self.op_mtmsr_inline,
            self.op_mtmsr_refused
        );
        let mut eligible_total = 0u64;
        let mut ineligible_total = 0u64;
        let mut entries: Vec<(EvalOpKind, u64)> = EvalOpKind::ALL
            .into_iter()
            .filter_map(|kind| {
                let count = self.eval_ops[kind as usize];
                if count == 0 {
                    return None;
                }
                if kind.j2_eligible() {
                    eligible_total += count;
                } else {
                    ineligible_total += count;
                }
                Some((kind, count))
            })
            .collect();
        entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.name().cmp(b.0.name())));
        eprintln!(
            "jit_eval_ops total={} j2_eligible={} j2_ineligible={}",
            eligible_total + ineligible_total,
            eligible_total,
            ineligible_total
        );
        if !entries.is_empty() {
            let mut line = String::from("jit_eval_op_breakdown");
            for (kind, count) in entries {
                let tag = if kind.j2_eligible() { "yes" } else { "no" };
                line.push_str(&format!(" {}={}(j2:{})", kind.name(), count, tag));
            }
            eprintln!("{line}");
        }
        if let Some((startup_fields, total_fields, startup)) = phase_split {
            let rest = self.delta(*startup);
            let startup_eval: u64 = startup.eval_ops.iter().sum();
            let rest_eval: u64 = rest.eval_ops.iter().sum();
            eprintln!(
                "jit_phase_startup fields=0..{startup_fields} entries={} invocations={} mean_dyn_len={:.2} succ_hits={} native_link_hits={} native_indirect_hits={} outer_probe_misses={} outer_probe_filtered={} executed={} eval_ops={} compiled={} invalidations={} fallbacks={} admit_fail={}",
                startup.run_jit_entries,
                startup.block_invocations,
                startup.mean_dynamic_block_len(),
                startup.successor_hits,
                startup.native_link_hits,
                startup.native_indirect_hits,
                startup.outer_probe_misses,
                startup.outer_probe_filtered,
                startup.instructions_executed,
                startup_eval,
                startup.blocks_compiled,
                startup.invalidations,
                startup.fallbacks,
                startup.admit_fail_deadline
                    + startup.admit_fail_hardware
                    + startup.admit_fail_interval
            );
            eprintln!(
                "jit_phase_rest fields={startup_fields}..{total_fields} entries={} invocations={} mean_dyn_len={:.2} succ_hits={} native_link_hits={} native_indirect_hits={} outer_probe_misses={} outer_probe_filtered={} executed={} eval_ops={} compiled={} invalidations={} fallbacks={} admit_fail={}",
                rest.run_jit_entries,
                rest.block_invocations,
                rest.mean_dynamic_block_len(),
                rest.successor_hits,
                rest.native_link_hits,
                rest.native_indirect_hits,
                rest.outer_probe_misses,
                rest.outer_probe_filtered,
                rest.instructions_executed,
                rest_eval,
                rest.blocks_compiled,
                rest.invalidations,
                rest.fallbacks,
                rest.admit_fail_deadline + rest.admit_fail_hardware + rest.admit_fail_interval
            );
        }
    }
}

/// Whether this host target supports the native template JIT.
#[inline]
pub const fn supported() -> bool {
    cfg!(all(
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "macos")
    ))
}

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
fn perf_map_path() -> Option<PathBuf> {
    let enabled = std::env::var_os("ALCHEMII_JIT_PERF_MAP")
        .is_some_and(|value| value == "1" || value == "true");
    if !enabled {
        return None;
    }
    let dir = std::env::var_os("TMPDIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    Some(dir.join(format!("perf-{}.map", std::process::id())))
}

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
struct PerfMap {
    file: File,
}

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
impl PerfMap {
    fn from_env() -> Option<Self> {
        let path = perf_map_path()?;
        Self::open(path)
    }

    fn open(path: PathBuf) -> Option<Self> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok()?;
        Some(Self { file })
    }

    fn record(&mut self, addr: usize, size: usize, name: &str) {
        let _ = writeln!(self.file, "{addr:x} {size:x} {name}");
        let _ = self.file.flush();
    }
}

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
#[inline]
fn ea_filter_pos(ea: u32) -> (usize, u64) {
    let line = ((ea >> 5) as usize) & 511;
    (line >> 6, 1u64 << (line & 63))
}

/// How far `jit_compile_at` may go.
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Compile {
    /// Only bring back a retired block whose instructions are unchanged.
    Reuse,
    /// Compile, unless the block would be cut short by something later passes may lift.
    Early,
    Full,
}

/// Runs of a block start before it compiles.
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
const HOT_THRESHOLD: u16 = 64;
/// The same for an address where a block was compiled before: code rewritten in a hot place
/// is likely to be hot again.
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
const REWARM_THRESHOLD: u16 = 16;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
const MAX_BLOCK_INSNS: usize = 64;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
const MAX_SUPERBLOCK_INSNS: usize = 32;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
const MAX_SIDE_EXITS: usize = 6;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
const FAST_CACHE_SIZE: usize = 4096;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
const FAST_CACHE_MASK: usize = FAST_CACHE_SIZE - 1;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
const HOT_TABLE_SIZE: usize = 65536;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
/// Warm-up counts share sets of this many slots, so addresses that map to one set evict each
/// other only when it is full, the coldest first.
const HOT_WAYS: usize = 4;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
const UNCOMPILABLE: u16 = u16::MAX;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
const EMPTY_FAST_SLOT: (u32, usize) = (u32::MAX, usize::MAX);

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
#[derive(Clone, Copy)]
struct CachedSuccessor {
    target_ea: u32,
    target_id: usize,
    code_epoch: u64,
    msr_key: u32,
    ibat_gen: u64,
    code_gen: u64,
}

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
struct BlockExit {
    desc: helpers::LinkSlotDesc,
    linked_target_ea: Option<u32>,
}

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
#[derive(Clone, Copy)]
struct LinkEdge {
    src_id: usize,
    exit_idx: usize,
}

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
struct BlockRecord {
    ea: u32,
    /// The instruction words it was compiled from, in the order of `phys_ranges`.
    words: Box<[u32]>,
    phys_start: u32,
    phys_end: u32,
    phys_ranges: Vec<(u32, u32)>,
    len: u16,
    unlinked_exits: u16,
    load_mask: u64,
    store_mask: u64,
    msr_key: u32,
    ibat_gen: u64,
    code_gen: u64,
    code_epoch: u64,
    entry_addr: usize,
    /// Where code that has not checked the block's page enters it; `entry_addr` if not `paged`.
    checked_addr: usize,
    exits: Vec<BlockExit>,
    succ_cache: [Option<CachedSuccessor>; 2],
    alive: bool,
    // Contains an entry candidate whose bind probe missed: retired when the misses are cleared.
    bindable: bool,
    /// Fetched through the page table (01 §4): one 4 KiB page, entered only after the
    /// instruction TLB maps the entry address to `entry_phys` again (`Tlb::code_pages`). Links
    /// from another page and indirect branches go through the check at `checked_addr`. A link
    /// inside the page needs none: nothing in JIT code can change how instructions are mapped.
    paged: bool,
    entry_phys: u32,
}

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
impl BlockRecord {
    /// Whether both blocks are in one page and were compiled from one frame.
    fn same_code_page(&self, other: &Self) -> bool {
        self.paged
            && other.paged
            && self.ea >> 12 == other.ea >> 12
            && self.entry_phys >> 12 == other.entry_phys >> 12
    }
}

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
type NativeKey = (u32, u64, u64, u64);

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
struct NativeTable {
    entries: Box<[helpers::NativeDispatchEntry; helpers::NATIVE_DISPATCH_SIZE]>,
    /// The MSR bits, generations and code epoch its blocks were compiled under.
    key: NativeKey,
}

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
impl NativeTable {
    fn new() -> Self {
        Self {
            entries: vec![helpers::NativeDispatchEntry::EMPTY; helpers::NATIVE_DISPATCH_SIZE]
                .into_boxed_slice()
                .try_into()
                .expect("the table's length matches NATIVE_DISPATCH_SIZE"),
            key: (u32::MAX, 0, 0, 0),
        }
    }

    fn clear(&mut self) {
        self.entries.fill(helpers::NativeDispatchEntry::EMPTY);
        self.key = (u32::MAX, 0, 0, 0);
    }

    /// Enter a block compiled under `key`, if that is what the table holds.
    #[inline]
    fn put(&mut self, key: NativeKey, ea: u32, rec: &BlockRecord) {
        let slot = &mut self.entries[((ea >> 2) as usize) & helpers::NATIVE_DISPATCH_MASK];
        if self.key == key && slot.ea != ea {
            *slot = helpers::NativeDispatchEntry {
                ea,
                len: u32::from(rec.len),
                entry: rec.checked_addr,
            };
        }
    }
}

/// What `run_jit` needs to run a block.
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
#[derive(Clone, Copy)]
struct JitEntry {
    len: u16,
    /// Where the block starts, past the check of its page unless that is still to be made.
    entry: usize,
    trampoline: helpers::TrampolineFn,
    table: *const helpers::NativeDispatchEntry,
}

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
const BUILT_CACHE_SIZE: usize = 256;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
const BUILT_CACHE_MASK: usize = BUILT_CACHE_SIZE - 1;

/// The built functions JIT code called last, by address.
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
struct BuiltCache {
    entries: Box<[(u32, Option<crate::code::Entry>, u32); BUILT_CACHE_SIZE]>,
    /// The MSR bits, the BAT generation and the code generation they were found under.
    key: (u32, u64, u64),
}

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
impl BuiltCache {
    fn new() -> Self {
        Self {
            entries: Box::new([(u32::MAX, None, 0); BUILT_CACHE_SIZE]),
            key: (u32::MAX, 0, 0),
        }
    }

    fn clear(&mut self) {
        self.entries.fill((u32::MAX, None, 0));
    }
}

/// Which `NativeTable` serves an MSR key.
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
#[inline]
fn native_mode(msr_key: u32) -> usize {
    usize::from(msr_key & ppc::MSR_IR != 0)
}

/// Per-machine JIT state. Allocated only when opted in on a supported target.
pub(crate) struct Jit {
    // Keep the outer-probe negative filter at the front of `Jit` so misses in AOT-heavy
    // execution touch a single L1 cache line.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    min_ea: u32,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    max_ea: u32,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    ea_filter: [u64; 8],
    pub(crate) stats: JitStats,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    threshold: u16,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    trampoline_buf: buffer::CodeBuffer,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    trampoline: Option<helpers::TrampolineFn>,
    /// The routines after the trampoline for accesses outside MEM1.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    elsewhere: backend::Elsewhere,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    buffer: buffer::CodeBuffer,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    buffer_gen: u64,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    code_epoch: u64,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    perf_map: Option<PerfMap>,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    fast_cache: Box<[(u32, usize); FAST_CACHE_SIZE]>,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    /// Where compiled code finds the targets of its indirect branches: one table for code that
    /// runs with instruction translation off, one with it on, so that an interrupt handler does
    /// not cost the interrupted code its table.
    native: [NativeTable; 2],
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    built: BuiltCache,
    /// The link register when JIT code called the built code that runs now, else unaligned.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    waits_at: u32,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    records: Vec<BlockRecord>,
    /// The blocks with code in each 4 KiB physical page, retired ones included until the page
    /// is next looked at.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    pages: HashMap<u32, Vec<u32>, U32BuildHasher>,
    /// The last retired block at each address, whose code is still in the buffer: it runs again
    /// without a warm-up if the same instructions are there.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    retired: HashMap<u32, u32, U32BuildHasher>,
    /// Every address a block was compiled at. Code that was hot there and is rewritten is
    /// likely to be hot again, so it warms up faster.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    compiled_at: std::collections::HashSet<u32, U32BuildHasher>,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    ea_to_id: HashMap<u32, usize, U32BuildHasher>,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    incoming_links: HashMap<u32, Vec<LinkEdge>, U32BuildHasher>,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    hot: Box<[(u32, u16); HOT_TABLE_SIZE]>,
    /// The address after the last interpreted instruction, if that could only run on into it: a
    /// block that starts earlier would cover it, so it does not count as a start of its own.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    interior: u32,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    runs_on: bool,
    /// Where straight-line code goes on after the last block that stopped short of its end, or
    /// that left in the middle: a start of its own.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    continues: u32,
    /// Set when a block was refused because an event is due inside it: once that time is reached,
    /// the program goes on from the middle of the block, which is a start as well.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    split_at: u64,
    /// Count interpreted instructions by kind (`JitStats::eval_ops`).
    pub(crate) count_ops: bool,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    // Hot-table slots marked `UNCOMPILABLE`, forgotten at the next invalidation.
    uncompilable_slots: Vec<u32>,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    min_phys: u32,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    max_phys: u32,
    // The bind-probe epoch (`Code::probe_epoch`) the live bindable blocks were compiled in.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    probe_epoch: u64,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    bindable_live: u64,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    total_scalar_loads: u64,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    total_scalar_stores: u64,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    total_dsp_dirty_stores: u64,
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    pub(crate) dsp_dirty_store_slow_ok: u64,
}

impl Jit {
    pub(crate) fn new() -> Self {
        Self {
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            min_ea: u32::MAX,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            max_ea: 0,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            ea_filter: [0; 8],
            stats: JitStats::default(),
            count_ops: cfg!(test),
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            threshold: HOT_THRESHOLD,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            trampoline_buf: buffer::CodeBuffer::new(),
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            trampoline: None,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            elsewhere: backend::Elsewhere::default(),
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            buffer: buffer::CodeBuffer::in_one_range(),
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            buffer_gen: 1,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            code_epoch: 1,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            perf_map: PerfMap::from_env(),
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            fast_cache: vec![EMPTY_FAST_SLOT; FAST_CACHE_SIZE]
                .into_boxed_slice()
                .try_into()
                .expect("fast_cache length matches FAST_CACHE_SIZE"),
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            native: [NativeTable::new(), NativeTable::new()],
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            built: BuiltCache::new(),
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            waits_at: u32::MAX,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            records: Vec::new(),
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            pages: HashMap::with_hasher(U32BuildHasher),
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            retired: HashMap::with_hasher(U32BuildHasher),
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            compiled_at: std::collections::HashSet::with_hasher(U32BuildHasher),
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            ea_to_id: HashMap::with_hasher(U32BuildHasher),
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            incoming_links: HashMap::with_hasher(U32BuildHasher),
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            hot: vec![(u32::MAX, 0); HOT_TABLE_SIZE]
                .into_boxed_slice()
                .try_into()
                .expect("hot table length matches HOT_TABLE_SIZE"),
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            interior: u32::MAX,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            runs_on: false,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            continues: u32::MAX,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            split_at: u64::MAX,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            uncompilable_slots: Vec::new(),
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            min_phys: u32::MAX,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            max_phys: 0,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            probe_epoch: 0,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            bindable_live: 0,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            total_scalar_loads: 0,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            total_scalar_stores: 0,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            total_dsp_dirty_stores: 0,
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            dsp_dirty_store_slow_ok: 0,
        }
    }

    pub(crate) fn stats(&self) -> JitStats {
        #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
        {
            let mut stats = self.stats;
            stats.mem_load_direct = self
                .total_scalar_loads
                .saturating_sub(stats.mem_load_slow_ok);
            stats.mem_store_direct = self
                .total_scalar_stores
                .saturating_sub(stats.mem_store_slow_ok);
            stats.mem_store_dsp_dirty_inline = self
                .total_dsp_dirty_stores
                .saturating_sub(self.dsp_dirty_store_slow_ok);
            stats
        }
        #[cfg(not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos"))))]
        {
            self.stats
        }
    }

    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    /// The set of warm-up slots for `pc`.
    #[inline]
    fn hot_set(pc: u32) -> usize {
        let hash = (pc >> 2).wrapping_mul(0x9e37_79b1);
        (hash >> (32 - (HOT_TABLE_SIZE / HOT_WAYS).ilog2())) as usize * HOT_WAYS
    }

    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    /// The warm-up slot that holds `pc`.
    #[inline]
    fn hot_slot(&self, pc: u32) -> Option<usize> {
        let set = Self::hot_set(pc);
        (set..set + HOT_WAYS).find(|&slot| self.hot[slot].0 == pc)
    }

    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    /// The warm-up slot for `pc`, which takes the coldest one of its set if it has none.
    #[inline]
    fn hot_claim(&mut self, pc: u32) -> usize {
        if let Some(slot) = self.hot_slot(pc) {
            return slot;
        }
        let set = Self::hot_set(pc);
        let heat = |(ea, count): (u32, u16)| match (ea, count) {
            (u32::MAX, _) => 0,
            // Worth keeping, but a full set of these must not shut every other address out.
            (_, UNCOMPILABLE) => 1 + self.threshold / 2,
            _ => 1 + count,
        };
        let slot = (set..set + HOT_WAYS)
            .min_by_key(|&slot| heat(self.hot[slot]))
            .unwrap_or(set);
        let (ea, count) = self.hot[slot];
        if ea != u32::MAX {
            self.stats.hot_collisions += 1;
            if count != UNCOMPILABLE {
                self.stats.hot_warmup_losses += u64::from(count);
            }
        }
        self.hot[slot] = (pc, 0);
        slot
    }

    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[inline]
    fn may_contain_ea(&self, ea: u32) -> bool {
        if ea < self.min_ea || ea > self.max_ea {
            return false;
        }
        let (word, bit) = ea_filter_pos(ea);
        (self.ea_filter[word] & bit) != 0
    }

    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    fn ensure_trampoline(&mut self) -> Option<helpers::TrampolineFn> {
        if let Some(trampoline) = self.trampoline {
            return Some(trampoline);
        }
        let (bytes, elsewhere) = backend::emit_trampoline();
        let ptr = match self.trampoline_buf.emit(&bytes) {
            Ok(ptr) => ptr,
            Err(_) => {
                // Leave no page writable or half protected; the next call maps a fresh one.
                self.trampoline_buf.discard_all();
                return None;
            }
        };
        if let Some(perf_map) = self.perf_map.as_mut() {
            perf_map.record(ptr.addr(), bytes.len(), "jit_trampoline");
        }
        // SAFETY: `ptr` was returned by `CodeBuffer::emit` with valid RX aarch64 code
        // matching `helpers::TrampolineFn`'s C ABI signature.
        let func: helpers::TrampolineFn = unsafe { std::mem::transmute(ptr) };
        self.trampoline = Some(func);
        self.elsewhere = elsewhere.at(ptr.addr());
        Some(func)
    }

    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[inline]
    fn sync_native_dispatch(&mut self, msr_key: u32, ibat_gen: u64, code_gen: u64) {
        let key = (msr_key, ibat_gen, code_gen, self.code_epoch);
        if self.native[native_mode(msr_key)].key != key {
            self.rebuild_native_dispatch(key);
        }
    }

    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[cold]
    #[inline(never)]
    fn rebuild_native_dispatch(&mut self, key: NativeKey) {
        let table = &mut self.native[native_mode(key.0)];
        table.clear();
        table.key = key;
        for (&ea, &id) in &self.ea_to_id {
            let rec = &self.records[id];
            if rec.alive && (rec.msr_key, rec.ibat_gen, rec.code_gen, rec.code_epoch) == key {
                table.put(key, ea, rec);
            }
        }
    }

    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[inline]
    fn lookup_id(&mut self, ea: u32, msr_key: u32, ibat_gen: u64, code_gen: u64) -> Option<usize> {
        let slot = ((ea >> 2) as usize) & FAST_CACHE_MASK;
        let (cached_ea, cached_id) = self.fast_cache[slot];
        if cached_ea == ea
            && let Some(rec) = self.records.get(cached_id)
            && rec.alive
            && rec.code_epoch == self.code_epoch
            && rec.msr_key == msr_key
            && rec.ibat_gen == ibat_gen
            && rec.code_gen == code_gen
        {
            self.native[native_mode(msr_key)].put(
                (msr_key, ibat_gen, code_gen, self.code_epoch),
                ea,
                rec,
            );
            return Some(cached_id);
        }
        let &id = self.ea_to_id.get(&ea)?;
        let rec = &self.records[id];
        if rec.alive
            && rec.code_epoch == self.code_epoch
            && rec.msr_key == msr_key
            && rec.ibat_gen == ibat_gen
            && rec.code_gen == code_gen
        {
            self.fast_cache[slot] = (ea, id);
            self.native[native_mode(msr_key)].put(
                (msr_key, ibat_gen, code_gen, self.code_epoch),
                ea,
                rec,
            );
            Some(id)
        } else {
            None
        }
    }

    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    fn lookup_successor(
        &mut self,
        src_ea: u32,
        next_pc: u32,
        msr_key: u32,
        ibat_gen: u64,
        code_gen: u64,
    ) -> Result<Option<(usize, bool)>, ()> {
        let epoch = self.code_epoch;
        let src_id = {
            let slot = ((src_ea >> 2) as usize) & FAST_CACHE_MASK;
            let (cached_ea, cached_id) = self.fast_cache[slot];
            if cached_ea == src_ea
                && self
                    .records
                    .get(cached_id)
                    .is_some_and(|r| r.alive && r.code_epoch == epoch)
            {
                Some(cached_id)
            } else {
                self.ea_to_id.get(&src_ea).copied()
            }
        };

        // 1. Check versioned per-block guarded successor cache first.
        let mut from_cache = false;
        let mut next_id = None;
        if let Some(sid) = src_id {
            for cached in self.records[sid].succ_cache.iter().flatten() {
                if cached.target_ea == next_pc
                    && cached.code_epoch == epoch
                    && cached.msr_key == msr_key
                    && cached.ibat_gen == ibat_gen
                    && cached.code_gen == code_gen
                    && self
                        .records
                        .get(cached.target_id)
                        .is_some_and(|r| r.alive && r.code_epoch == epoch)
                {
                    next_id = Some(cached.target_id);
                    from_cache = true;
                    break;
                }
            }
        }

        // 2. Fallback to fast_cache / ea_to_id lookup and populate guarded successor cache.
        if next_id.is_none() {
            let Some(found_id) = self.lookup_id(next_pc, msr_key, ibat_gen, code_gen) else {
                return Ok(None);
            };
            next_id = Some(found_id);
            if let Some(sid) = src_id {
                let entry = CachedSuccessor {
                    target_ea: next_pc,
                    target_id: found_id,
                    code_epoch: epoch,
                    msr_key,
                    ibat_gen,
                    code_gen,
                };
                let cache = &mut self.records[sid].succ_cache;
                if cache[0].is_none()
                    || cache[0].is_some_and(|c| c.target_ea == next_pc || c.code_epoch != epoch)
                {
                    cache[0] = Some(entry);
                } else {
                    cache[1] = Some(entry);
                }
            }
        }

        let target_id = next_id.expect("next_id resolved");

        // Ensure `next_pc` is present in the native indirect dispatch table (e.g. after a
        // direct-mapped slot collision).
        self.native[native_mode(msr_key)].put(
            (msr_key, ibat_gen, code_gen, epoch),
            next_pc,
            &self.records[target_id],
        );

        // 3. Patch a direct static exit slot on `src_id` into a native branch to `target_id`.
        if let Some(sid) = src_id
            && self.records[sid].unlinked_exits != 0
        {
            let link_candidate = {
                let src = &self.records[sid];
                let dst = &self.records[target_id];
                if src.alive
                    && dst.alive
                    && src.msr_key == dst.msr_key
                    && src.ibat_gen == dst.ibat_gen
                    && src.code_gen == dst.code_gen
                {
                    src.exits
                        .iter()
                        .position(|exit| {
                            exit.desc.target_ea == next_pc && exit.linked_target_ea.is_none()
                        })
                        .map(|exit_idx| {
                            let slot_addr = src.entry_addr + src.exits[exit_idx].desc.slot_offset;
                            (
                                exit_idx,
                                src.exits[exit_idx].desc.clone(),
                                slot_addr,
                                if src.same_code_page(dst) {
                                    dst.entry_addr
                                } else {
                                    dst.checked_addr
                                },
                                dst.len,
                            )
                        })
                } else {
                    None
                }
            };
            if let Some((exit_idx, desc, slot_addr, target_addr, target_len)) = link_candidate {
                let Some(patch) =
                    backend::encode_link_patch(&desc, slot_addr, target_addr, target_len)
                else {
                    self.stats.links_refused += 1;
                    return Ok(Some((target_id, from_cache)));
                };
                match self.buffer.patch_bytes(slot_addr, &patch) {
                    Ok(()) => {
                        self.records[sid].exits[exit_idx].linked_target_ea = Some(next_pc);
                        self.records[sid].unlinked_exits -= 1;
                        self.incoming_links
                            .entry(next_pc)
                            .or_default()
                            .push(LinkEdge {
                                src_id: sid,
                                exit_idx,
                            });
                        self.stats.links_patched += 1;
                    }
                    Err(buffer::BufferError::ProtectFailed {
                        page_start,
                        page_end,
                    }) => {
                        self.recover_protect_failure(page_start, page_end);
                        return Err(());
                    }
                    Err(_) => {}
                }
            }
        }

        Ok(Some((target_id, from_cache)))
    }

    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    fn unlink_incoming_for(&mut self, target_ea: u32) -> Result<(), ()> {
        let Some(edges) = self.incoming_links.remove(&target_ea) else {
            return Ok(());
        };
        for edge in edges {
            let patch_info = self.records.get(edge.src_id).and_then(|src| {
                if !src.alive {
                    return None;
                }
                let exit = src.exits.get(edge.exit_idx)?;
                if exit.linked_target_ea != Some(target_ea) {
                    return None;
                }
                Some((
                    src.entry_addr + exit.desc.slot_offset,
                    exit.desc.unlinked_bytes.clone(),
                ))
            });
            if let Some((slot_addr, unlinked_bytes)) = patch_info {
                match self.buffer.patch_bytes(slot_addr, &unlinked_bytes) {
                    Ok(()) => {
                        self.records[edge.src_id].exits[edge.exit_idx].linked_target_ea = None;
                        self.records[edge.src_id].unlinked_exits += 1;
                        self.stats.link_unlinks += 1;
                    }
                    Err(buffer::BufferError::ProtectFailed {
                        page_start,
                        page_end,
                    }) => {
                        self.recover_protect_failure(page_start, page_end);
                        return Err(());
                    }
                    Err(_) => {
                        self.recover_protect_failure(0, 0);
                        return Err(());
                    }
                }
            }
        }
        Ok(())
    }

    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    fn invalidate_all(&mut self) {
        let count = self.ea_to_id.len() as u64;
        // Retired blocks keep their code in the buffer until it is reset, even once no block
        // is live (a replacement retires its old block before it asks for space).
        if count != 0 || !self.records.is_empty() {
            self.stats.invalidations += count;
            self.forget_blocks();
        }
        self.hot.fill((u32::MAX, 0));
        self.uncompilable_slots.clear();
    }

    /// Recover from a failed RW->RX (or partial RW) `mprotect` transition on a page that may
    /// hold already-published blocks. Retires every cached block, bumps the version epoch, and
    /// unmaps all chunks so no non-executable page can ever be jumped to or left mapped RW.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    fn recover_protect_failure(&mut self, _page_start: usize, _page_end: usize) {
        self.stats.protect_failures += 1;
        let count = self.ea_to_id.len() as u64;
        self.stats.invalidations += count;
        self.ea_to_id.clear();
        self.records.clear();
        self.pages.clear();
        self.retired.clear();
        self.incoming_links.clear();
        self.fast_cache.fill(EMPTY_FAST_SLOT);
        self.native.iter_mut().for_each(NativeTable::clear);
        self.buffer.discard_all();
        self.buffer_gen += 1;
        self.code_epoch += 1;
        self.min_phys = u32::MAX;
        self.max_phys = 0;
        self.min_ea = u32::MAX;
        self.max_ea = 0;
        self.ea_filter = [0; 8];
        self.bindable_live = 0;
        self.hot.fill((u32::MAX, 0));
        self.uncompilable_slots.clear();
    }

    /// Retires the blocks overlapping the physical range `[start, end)` and, when the bind-probe
    /// epoch moved on, every block that relied on a cached bind-probe miss.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    fn invalidate_range(&mut self, start: u32, end: u32, probe_epoch: u64) {
        let retire_bindable = probe_epoch != self.probe_epoch && self.bindable_live != 0;
        self.probe_epoch = probe_epoch;
        if start < end {
            for slot in self.uncompilable_slots.drain(..) {
                let entry = &mut self.hot[slot as usize];
                if entry.1 == UNCOMPILABLE {
                    *entry = (u32::MAX, 0);
                }
            }
        }
        if self.ea_to_id.is_empty()
            || (!retire_bindable && (end <= self.min_phys || start >= self.max_phys))
        {
            return;
        }
        let overlaps = |rec: &BlockRecord| {
            rec.phys_ranges
                .iter()
                .any(|&(lo, hi)| lo < end && start < hi)
        };
        if retire_bindable {
            self.retire(true, |rec| rec.bindable || overlaps(rec));
        } else {
            self.retire_in(start, end, false, overlaps);
        }
    }

    /// Retire the bindable blocks that cover one of the physical `points`.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    fn retire_bindable_at(&mut self, points: &[u32]) {
        for &point in points {
            if self.bindable_live == 0 {
                return;
            }
            self.retire_in(point, point.saturating_add(1), true, |rec| {
                rec.bindable
                    && rec
                        .phys_ranges
                        .iter()
                        .any(|&(lo, hi)| lo <= point && point < hi)
            });
        }
    }

    /// Retire the blocks with code in the pages of the physical range `[start, end)` for which
    /// `should_retire` holds, leaving every other block and lookup as it is.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    fn retire_in(
        &mut self,
        start: u32,
        end: u32,
        count_bindable: bool,
        should_retire: impl Fn(&BlockRecord) -> bool,
    ) {
        let (first, last) = (start >> 12, end.saturating_sub(1) >> 12);
        if (last - first) as usize > self.pages.len() {
            self.retire(count_bindable, should_retire);
            return;
        }
        let mut retired = Vec::new();
        for page in first..=last {
            let Some(ids) = self.pages.get_mut(&page) else {
                continue;
            };
            let records = &self.records;
            ids.retain(|&id| {
                let rec = &records[id as usize];
                if rec.alive && should_retire(rec) {
                    retired.push(id as usize);
                }
                rec.alive
            });
        }
        for id in retired {
            // A block in two pages is listed twice.
            if !self.records[id].alive {
                continue;
            }
            self.stats.invalidations += 1;
            if count_bindable {
                self.stats.bindable_retired += u64::from(self.records[id].bindable);
            }
            if self.remove_block(id).is_err() {
                return;
            }
        }
        if self.ea_to_id.is_empty() && !self.records.is_empty() {
            self.forget_blocks();
        }
    }

    /// Take one live block out of every lookup and unlink the branches into it. Lookups that
    /// remember its id check that it is alive, and ids are reused only by `forget_blocks`.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    fn remove_block(&mut self, id: usize) -> Result<(), ()> {
        let rec = &mut self.records[id];
        let ea = rec.ea;
        rec.alive = false;
        self.bindable_live -= u64::from(rec.bindable);
        self.ea_to_id.remove(&ea);
        self.retired.insert(ea, id as u32);
        let fast = &mut self.fast_cache[((ea >> 2) as usize) & FAST_CACHE_MASK];
        if fast.0 == ea {
            *fast = EMPTY_FAST_SLOT;
        }
        for table in &mut self.native {
            let native = &mut table.entries[((ea >> 2) as usize) & helpers::NATIVE_DISPATCH_MASK];
            if native.ea == ea {
                *native = helpers::NativeDispatchEntry::EMPTY;
            }
        }
        self.unlink_incoming_for(ea)
    }

    /// Bring retired block `id` back under the current keys, with none of its old links.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    fn revive_block(&mut self, id: usize, keys: (u32, u64, u64), bindable: bool) -> Result<(), ()> {
        for at in 0..self.records[id].exits.len() {
            let rec = &self.records[id];
            let exit = &rec.exits[at];
            if exit.linked_target_ea.is_none() {
                continue;
            }
            let slot = rec.entry_addr + exit.desc.slot_offset;
            let bytes = exit.desc.unlinked_bytes.clone();
            if let Err(error) = self.buffer.patch_bytes(slot, &bytes) {
                let (start, end) = match error {
                    buffer::BufferError::ProtectFailed {
                        page_start,
                        page_end,
                    } => (page_start, page_end),
                    _ => (0, 0),
                };
                self.recover_protect_failure(start, end);
                return Err(());
            }
            let rec = &mut self.records[id];
            rec.exits[at].linked_target_ea = None;
            rec.unlinked_exits += 1;
        }
        let epoch = self.code_epoch;
        let rec = &mut self.records[id];
        (rec.msr_key, rec.ibat_gen, rec.code_gen) = keys;
        rec.code_epoch = epoch;
        rec.succ_cache = [None; 2];
        rec.bindable = bindable;
        rec.alive = true;
        self.bindable_live += u64::from(bindable);
        self.stats.blocks_reused += 1;
        let ea = rec.ea;
        self.retired.remove(&ea);
        self.publish(id);
        Ok(())
    }

    /// Enter live block `id` in every lookup.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    fn publish(&mut self, id: usize) {
        let rec = &self.records[id];
        let ea = rec.ea;
        self.ea_to_id.insert(ea, id);
        self.fast_cache[((ea >> 2) as usize) & FAST_CACHE_MASK] = (ea, id);
        let keys = (rec.msr_key, rec.ibat_gen, rec.code_gen, self.code_epoch);
        self.native[native_mode(rec.msr_key)].put(keys, ea, rec);
        for &(lo, hi) in &rec.phys_ranges {
            for page in lo >> 12..=(hi - 1) >> 12 {
                let ids = self.pages.entry(page).or_default();
                if !ids.contains(&(id as u32)) {
                    ids.push(id as u32);
                }
            }
        }
        self.min_phys = self.min_phys.min(rec.phys_start);
        self.max_phys = self.max_phys.max(rec.phys_end);
        self.min_ea = self.min_ea.min(ea);
        self.max_ea = self.max_ea.max(ea);
        let (word, bit) = ea_filter_pos(ea);
        self.ea_filter[word] |= bit;
    }

    /// Start over with no blocks and an empty code buffer.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    fn forget_blocks(&mut self) {
        self.ea_to_id.clear();
        self.records.clear();
        self.pages.clear();
        self.retired.clear();
        self.incoming_links.clear();
        self.fast_cache.fill(EMPTY_FAST_SLOT);
        self.native.iter_mut().for_each(NativeTable::clear);
        self.buffer.reset();
        self.buffer_gen += 1;
        self.code_epoch += 1;
        self.min_phys = u32::MAX;
        self.max_phys = 0;
        self.min_ea = u32::MAX;
        self.max_ea = 0;
        self.ea_filter = [0; 8];
        self.bindable_live = 0;
    }

    /// Retire every block for which `should_retire` holds; `bindable_retired` counts the
    /// bindable ones if `count_bindable`.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    fn retire(
        &mut self,
        count_bindable: bool,
        mut should_retire: impl FnMut(&BlockRecord) -> bool,
    ) {
        let mut bindable_removed = 0;
        let mut removed_eas = Vec::new();
        let mut min_phys = u32::MAX;
        let mut max_phys = 0u32;
        let mut min_ea = u32::MAX;
        let mut max_ea = 0u32;
        let mut ea_filter = [0u64; 8];

        self.ea_to_id.retain(|&ea, &mut id| {
            let rec = &mut self.records[id];
            if should_retire(rec) {
                rec.alive = false;
                self.retired.insert(ea, id as u32);
                bindable_removed += u64::from(rec.bindable);
                removed_eas.push(ea);
                false
            } else {
                min_phys = min_phys.min(rec.phys_start);
                max_phys = max_phys.max(rec.phys_end);
                min_ea = min_ea.min(ea);
                max_ea = max_ea.max(ea);
                let (word, bit) = ea_filter_pos(ea);
                ea_filter[word] |= bit;
                true
            }
        });

        self.bindable_live -= bindable_removed;
        if count_bindable {
            self.stats.bindable_retired += bindable_removed;
        }
        if !removed_eas.is_empty() {
            self.stats.invalidations += removed_eas.len() as u64;
            self.code_epoch += 1;
            self.min_phys = min_phys;
            self.max_phys = max_phys;
            self.min_ea = min_ea;
            self.max_ea = max_ea;
            self.ea_filter = ea_filter;
            self.fast_cache.fill(EMPTY_FAST_SLOT);
            self.native.iter_mut().for_each(NativeTable::clear);

            if self.ea_to_id.is_empty() {
                self.records.clear();
                self.pages.clear();
                self.retired.clear();
                self.incoming_links.clear();
                self.buffer.reset();
                self.buffer_gen += 1;
            } else {
                // Unlink every surviving block that had a patched branch into a removed block.
                for removed_ea in removed_eas {
                    if self.unlink_incoming_for(removed_ea).is_err() {
                        return;
                    }
                }
                // Re-stamp surviving records with the new epoch so versioned lookups succeed
                // while all older-epoch successor-cache entries are rejected automatically.
                let epoch = self.code_epoch;
                for &id in self.ea_to_id.values() {
                    self.records[id].code_epoch = epoch;
                }
            }
        }
    }

    #[cfg(not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos"))))]
    fn invalidate_all(&mut self) {}

    #[cfg(not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos"))))]
    fn invalidate_range(&mut self, _start: u32, _end: u32, _probe_epoch: u64) {}

    #[cfg(not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos"))))]
    fn retire_bindable_at(&mut self, _points: &[u32]) {}
}

impl crate::Machine {
    /// Invalidate all JIT-compiled blocks (called on `HID0[ICFI]`, `install`, `restore_state`).
    #[inline]
    pub(crate) fn jit_invalidate_all(&mut self) {
        if let Some(jit) = self.jit.as_deref_mut() {
            jit.invalidate_all();
        }
    }

    /// Invalidate JIT-compiled blocks overlapping the physical range `[start, end)`, and those
    /// that relied on bind-probe misses if `Code` cleared its misses since they compiled.
    #[inline]
    pub(crate) fn jit_invalidate_range(&mut self, start: u32, end: u32) {
        let probe_epoch = self.code.probe_epoch();
        if let Some(jit) = self.jit.as_deref_mut() {
            jit.invalidate_range(start, end, probe_epoch);
        }
    }

    /// Retire the JIT blocks that rely on a bind-probe miss at one of the physical `points`,
    /// which `Code` has just forgotten: the next probe there could bind a section.
    #[inline]
    pub(crate) fn jit_retire_bindable_at(&mut self, points: &[u32]) {
        if let Some(jit) = self.jit.as_deref_mut() {
            jit.retire_bindable_at(points);
        }
    }

    /// Record an instruction executed in the reference evaluator while JIT is enabled.
    #[inline]
    pub(crate) fn jit_note_eval_op(&mut self, op: &ppc::Op) {
        if let Some(jit) = self.jit.as_deref_mut() {
            if jit.count_ops {
                jit.stats.eval_ops[EvalOpKind::classify(op) as usize] += 1;
            }
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            {
                jit.runs_on = helpers::is_supported(op) && !matches!(op, ppc::Op::Branch(_));
            }
        }
    }

    #[cfg(all(
        test,
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "macos")
    ))]
    pub(crate) fn set_jit_threshold(&mut self, threshold: u16) {
        if let Some(jit) = self.jit.as_deref_mut() {
            jit.threshold = threshold.max(1);
        }
    }

    #[cfg(all(
        test,
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "macos")
    ))]
    pub(crate) fn set_jit_perf_map_path(&mut self, path: PathBuf) {
        if let Some(jit) = self.jit.as_deref_mut() {
            jit.perf_map = PerfMap::open(path);
        }
    }

    #[cfg(all(
        test,
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "macos")
    ))]
    pub(crate) fn jit_fail_next_rx_mprotect(&mut self) {
        if let Some(jit) = self.jit.as_deref_mut() {
            jit.buffer.fail_next_rx_mprotect();
        }
    }

    /// Tests: make the code buffer full once it holds what it holds now.
    #[cfg(all(
        test,
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "macos")
    ))]
    pub(crate) fn jit_fill_code_buffer(&mut self) {
        if let Some(jit) = self.jit.as_deref_mut() {
            let used = jit.buffer.used();
            jit.buffer.set_limit(used);
        }
    }

    #[cfg(all(
        test,
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "macos")
    ))]
    pub(crate) fn jit_code_epoch(&self) -> u64 {
        self.jit.as_deref().map_or(0, |jit| jit.code_epoch)
    }

    #[cfg(all(
        test,
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "macos")
    ))]
    pub(crate) fn enable_test_dsp_dirty(&mut self) {
        self.dsp_dirty = Some(Box::new(crate::hw::quantum::Dirty::new([
            self.mem1.len(),
            self.mem2.len(),
            crate::hw::AUX_SIZE,
        ])));
        self.refresh_region_pointers();
    }

    #[cfg(all(
        test,
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "macos")
    ))]
    pub(crate) fn test_dsp_dirty_mem1_words(&self) -> &[u64] {
        self.dsp_dirty
            .as_deref()
            .expect("dsp_dirty must be enabled")
            .mem1_words()
    }

    #[cfg(not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos"))))]
    #[inline]
    pub(crate) fn run_jit(&mut self, _deadline: u64) -> bool {
        false
    }

    #[cfg(not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos"))))]
    #[inline]
    pub(crate) fn jit_note_undiscovered(&mut self, _pc: u32) {}

    /// Execute JIT-compiled basic blocks starting at `self.cpu.pc` until `deadline`,
    /// a service/stop condition, a mid-block abort, or an uncompiled address.
    /// Returns `true` if `run_slice` should re-check its loop condition and start over at
    /// `self.cpu.pc` (blocks retired instructions, or the deadline was reached, stopped, yielded,
    /// or backpressure); `false` only when nothing ran, so the evaluator runs `self.cpu.pc`.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn run_jit(&mut self, deadline: u64) -> bool {
        let Some(mut next) = self.jit_enter() else {
            return false;
        };
        if !self.dbat_valid {
            self.sync_dbat_table();
        }
        if self.limits_dirty {
            self.refresh_execution_limits(deadline);
        }

        let cost = u64::from(self.config.cycles_per_instruction);
        let mem1_ptr = self.mem1.as_mut_ptr();
        let watched1_ptr = self.watched1.as_ptr().cast::<u64>();
        let dsp_dirty_ptr = self.jit_dsp_dirty();
        let mut dsp_dirty = !dsp_dirty_ptr.is_null();
        let mut built_calls = 0u64;
        let mut stores_before = 0u64;
        let mut total_executed = 0u64;
        let mut total_fallbacks = 0u64;
        let mut trampoline_calls = 0u64;
        let mut rust_succ_hits = 0u64;
        let mut total_succ_cache_hits = 0u64;
        let mut total_succ_misses = 0u64;
        let mut admit_deadline = 0u64;
        let mut admit_hardware = 0u64;
        let mut admit_interval = 0u64;

        let mut ctx = helpers::ChainCtx {
            machine: std::ptr::from_mut(self),
            mem1: mem1_ptr,
            watched1: watched1_ptr,
            dsp_dirty_mem1: dsp_dirty_ptr,
            dispatch_table: next.table,
            admit_insns: 0,
            back_insns: 0,
            executed: 0,
            scalar_loads: 0,
            scalar_stores: 0,
            indirect_hits: 0,
            mtmsr_inline: 0,
            pinned_loop_iters: 0,
            retire_buckets: [0; 6],
            mem_mask: 0,
            mtmsr_quiet: 0,
            interval: 0,
            last_pc: 0,
            exit_block_ea: 0,
            aborted: 0,
            abort_completed: 0,
        };

        loop {
            let block_len = next.len;
            let cycles = if cost == 1 {
                u64::from(block_len)
            } else {
                u64::from(block_len) * cost
            };
            let Some(end) = self.time.checked_add(cycles) else {
                admit_deadline += 1;
                break;
            };
            if end > deadline {
                admit_deadline += 1;
                break;
            }
            if end - cost >= self.hardware_due {
                admit_hardware += 1;
                break;
            }
            if u32::from(self.interval) + u32::from(block_len) > 2048 {
                admit_interval += 1;
                break;
            }
            let (deadline_insns, hw_insns, back_insns) = if cost == 1 {
                let d = deadline - self.time;
                let h = self.hardware_due - self.time;
                let b = if dsp_dirty || self.back_limit <= self.time {
                    0
                } else {
                    self.back_limit - 1 - self.time
                };
                (d, h, b)
            } else {
                let d = (deadline - self.time) / cost;
                let h = (self.hardware_due - 1 - self.time) / cost + 1;
                let b = if dsp_dirty || self.back_limit <= self.time {
                    0
                } else {
                    (self.back_limit - 1 - self.time) / cost
                };
                (d, h, b)
            };
            let admit_insns = deadline_insns
                .min(hw_insns)
                .min(u64::from(u32::MAX) - MAX_BLOCK_INSNS as u64);

            ctx.admit_insns = admit_insns;
            ctx.back_insns = back_insns;
            ctx.executed = 0;
            ctx.mem_mask = u32::from(self.fast_mem_mask);
            ctx.mtmsr_quiet = u32::from(!self.resets && self.events.is_empty());
            ctx.interval = u32::from(self.interval);
            ctx.aborted = 0;
            ctx.abort_completed = 0;

            // SAFETY: `next.trampoline` and `next.entry` (plus any patched native link or indirect
            // dispatch targets) point to valid RX aarch64 code in `self.jit`'s buffers for this
            // `Machine` layout. No borrow into `self.jit` is held across the call, `self` is
            // exclusively borrowed, and `mem1`/`watched1`/the dispatch table never move during the
            // call.
            unsafe {
                (next.trampoline)(&mut ctx, next.entry as *const u8);
            }
            trampoline_calls += 1;
            self.interval = ctx.interval as u16;

            if ctx.executed != 0 {
                let c = if cost == 1 {
                    ctx.executed
                } else {
                    ctx.executed * cost
                };
                self.time += c;
                self.pending_clock_cycles += c;
                self.translated += ctx.executed;
                self.handler_entry = None;
                total_executed += ctx.executed;
            }
            if ctx.aborted != 0 {
                let completed = ctx.abort_completed;
                let left = ctx.aborted == helpers::LEFT;
                if completed != 0
                    && let Some(jit) = self.jit.as_deref()
                    && let Some(&abort_id) = jit.ea_to_id.get(&ctx.exit_block_ea)
                {
                    let rec = &jit.records[abort_id];
                    let prefix_mask = u64::MAX >> (64 - completed);
                    ctx.scalar_loads += u64::from((rec.load_mask & prefix_mask).count_ones());
                    ctx.scalar_stores += u64::from((rec.store_mask & prefix_mask).count_ones());
                }
                self.limits_dirty = true;
                let after = if left {
                    self.finish_jit_port_store(ctx.last_pc, cost);
                    self.cpu.pc
                } else {
                    total_fallbacks += 1;
                    self.cpu.pc.wrapping_add(4)
                };
                if let Some(jit) = self.jit.as_deref_mut() {
                    jit.continues = after;
                }
                break;
            }

            let backward = self.cpu.pc <= ctx.last_pc;
            let need_service = if self.time >= self.hardware_due || self.interval >= 2048 {
                true
            } else if backward {
                if self.time < self.back_limit && !dsp_dirty {
                    self.interval = 0;
                    false
                } else {
                    true
                }
            } else {
                false
            };
            if need_service {
                let old_msr = self.cpu.msr;
                let old_vis = self.visibility;
                let old_pc = self.cpu.pc;
                self.service();
                if self.cpu.msr != old_msr {
                    let changed = old_msr ^ self.cpu.msr;
                    if !self.dbat_valid || changed & ppc::MSR_PR != 0 {
                        self.sync_dbat_table();
                    } else if changed & ppc::MSR_DR != 0 {
                        self.update_fast_mem_mask();
                    }
                    if !self.ibat_valid || changed & ppc::MSR_PR != 0 {
                        self.sync_ibat_table();
                    } else if changed & ppc::MSR_IR != 0 {
                        self.refresh_entry_check();
                    }
                    self.limits_dirty = true;
                }
                self.refresh_execution_limits(deadline);
                // An exception taken here, even one that leaves the MSR as it was (a reset in
                // real mode), enters its handler through the dispatcher.
                if self.stop.is_some()
                    || self.yielded
                    || self.render_backpressure
                    || self.cpu.pc != old_pc
                    || self
                        .last_exception
                        .is_some_and(|event| event.time == self.time)
                    || self.cpu.msr != old_msr
                    || self.visibility != old_vis
                    || !self.ibat_valid
                    || !self.dbat_valid
                {
                    break;
                }
            }
            if self.time >= deadline {
                break;
            }
            let next_pc = self.cpu.pc;
            if next_pc & 3 != 0 {
                total_succ_misses += 1;
                break;
            }
            // Built code is run from here, in place of a return to the dispatcher that would do
            // the same. It never calls JIT code itself, so the host stack stays as deep as it is.
            // The clock may stay behind, as it does between two regions of built code.
            if let Some((run, index)) = self.jit_built_entry(next_pc) {
                if ctx.mtmsr_inline != 0 {
                    self.limits_dirty = true;
                }
                built_calls += 1;
                let Some(entry) = self.jit_run_built(run, index, deadline) else {
                    break;
                };
                next = entry;
                if !self.dbat_valid {
                    self.sync_dbat_table();
                }
                if self.limits_dirty {
                    self.refresh_execution_limits(deadline);
                }
                ctx.dispatch_table = next.table;
                ctx.dsp_dirty_mem1 = self.jit_dsp_dirty();
                // Stores are counted apart while a DSP job tracks them.
                if dsp_dirty == ctx.dsp_dirty_mem1.is_null() {
                    if dsp_dirty && let Some(jit) = self.jit.as_deref_mut() {
                        jit.total_dsp_dirty_stores += ctx.scalar_stores - stores_before;
                    }
                    stores_before = ctx.scalar_stores;
                    dsp_dirty = !dsp_dirty;
                }
                continue;
            }
            let next_msr = self.cpu.msr & (ppc::MSR_IR | ppc::MSR_PR);
            let next_ibat = self.ibat_generation;
            let next_code = self.code.generation();
            let lookup = self.jit.as_deref_mut().map(|jit| {
                jit.lookup_successor(ctx.exit_block_ea, next_pc, next_msr, next_ibat, next_code)
            });
            match lookup {
                Some(Ok(Some((next_id, _)))) if !self.jit_entry_mapped(next_id, next_pc) => {
                    total_succ_misses += 1;
                    break;
                }
                Some(Ok(Some((next_id, from_cache)))) => {
                    rust_succ_hits += 1;
                    if from_cache {
                        total_succ_cache_hits += 1;
                    }
                    let Some(rec) = self.jit.as_deref().map(|jit| &jit.records[next_id]) else {
                        break;
                    };
                    (next.len, next.entry) = (rec.len, rec.entry_addr);
                }
                Some(Ok(None)) => {
                    total_succ_misses += 1;
                    break;
                }
                Some(Err(())) | None => {
                    // Cache was retired after a link-patch W^X failure.
                    break;
                }
            }
        }

        if total_executed != 0 || total_fallbacks != 0 {
            self.sync_clock();
        }
        if ctx.mtmsr_inline != 0 {
            self.limits_dirty = true;
        }
        if let Some(jit) = self.jit.as_deref_mut() {
            let total_invocations: u64 = ctx.retire_buckets.iter().sum();
            let total_native_link_hits = total_invocations.saturating_sub(trampoline_calls);
            let total_succ_hits = total_native_link_hits + rust_succ_hits;
            jit.stats.run_jit_entries += 1;
            jit.stats.built_calls += built_calls;
            jit.stats.block_invocations += total_invocations;
            jit.stats.successor_hits += total_succ_hits;
            jit.stats.successor_cache_hits += total_succ_cache_hits;
            jit.stats.native_link_hits += total_native_link_hits;
            jit.stats.native_indirect_hits += ctx.indirect_hits;
            jit.stats.pinned_loop_iters += ctx.pinned_loop_iters;
            jit.stats.op_mtmsr_inline += ctx.mtmsr_inline;
            jit.stats.op_mtmsr_ok += ctx.mtmsr_inline;
            jit.stats.successor_misses += total_succ_misses;
            jit.stats.instructions_executed += total_executed;
            jit.stats.fallbacks += total_fallbacks;
            if admit_deadline + admit_hardware != 0 {
                jit.split_at = deadline.min(self.hardware_due);
            }
            jit.stats.admit_fail_deadline += admit_deadline;
            jit.stats.admit_fail_hardware += admit_hardware;
            jit.stats.admit_fail_interval += admit_interval;
            for (dst, src) in jit
                .stats
                .retire_len_buckets
                .iter_mut()
                .zip(ctx.retire_buckets)
            {
                *dst += src;
            }
            jit.total_scalar_loads += ctx.scalar_loads;
            jit.total_scalar_stores += ctx.scalar_stores;
            if dsp_dirty {
                jit.total_dsp_dirty_stores += ctx.scalar_stores - stores_before;
            }
        }
        // Any retired instruction moved the program counter on: the dispatcher starts over there.
        total_executed != 0
            || self.time >= deadline
            || self.stop.is_some()
            || self.yielded
            || self.render_backpressure
    }

    /// The block to run at the program counter under the current mapping. `None` when there is
    /// none, or its page is not mapped as it was.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[inline]
    fn jit_enter(&mut self) -> Option<JitEntry> {
        let pc = self.cpu.pc;
        // Cheap negative filter: reject unaligned PCs or EAs outside the compiled range/line
        // bitmap before touching `ibat_valid`, `code.generation()`, `fast_cache`, or `ea_to_id`.
        {
            let jit = self.jit.as_deref_mut()?;
            if pc & 3 != 0 || !jit.may_contain_ea(pc) {
                jit.stats.outer_probe_misses += 1;
                jit.stats.outer_probe_filtered += 1;
                return None;
            }
        }
        if !self.ibat_valid {
            self.sync_ibat_table();
        }
        let msr_key = self.cpu.msr & (ppc::MSR_IR | ppc::MSR_PR);
        let ibat_gen = self.ibat_generation;
        let code_gen = self.code.generation();
        if msr_key & ppc::MSR_IR != 0 {
            self.tlb.sync_code_pages((ibat_gen, msr_key & ppc::MSR_PR));
        }
        let (id, entry) = self.jit.as_deref_mut().and_then(|jit| {
            let Some(trampoline) = jit.trampoline else {
                jit.stats.outer_probe_misses += 1;
                return None;
            };
            match jit.lookup_id(pc, msr_key, ibat_gen, code_gen) {
                Some(id) => {
                    jit.sync_native_dispatch(msr_key, ibat_gen, code_gen);
                    let rec = &jit.records[id];
                    Some((
                        id,
                        JitEntry {
                            len: rec.len,
                            entry: rec.entry_addr,
                            trampoline,
                            table: jit.native[native_mode(msr_key)].entries.as_ptr(),
                        },
                    ))
                }
                None => {
                    jit.stats.outer_probe_misses += 1;
                    None
                }
            }
        })?;
        if !self.jit_entry_mapped(id, pc) {
            if let Some(jit) = self.jit.as_deref_mut() {
                jit.stats.outer_probe_misses += 1;
            }
            return None;
        }
        Some(entry)
    }

    /// Where stores of JIT code note the pages they change while a DSP job runs, else null.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[inline]
    fn jit_dsp_dirty(&mut self) -> *mut u64 {
        self.dsp_dirty
            .as_deref_mut()
            .map_or(std::ptr::null_mut(), |dirty| dirty.mem1_words_mut_ptr())
    }

    /// `jit_enter` after built code, for the usual case: the mapping, the MSR, the bound sections
    /// and the blocks are those the dispatch table was filled under, and the table has the block.
    /// As for an indirect branch of JIT code, the entry checks the page of paged code, and leaves
    /// the chain before the block if that is not known to be mapped.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[inline]
    fn jit_reenter(&mut self) -> Option<JitEntry> {
        let pc = self.cpu.pc;
        if !self.ibat_valid {
            return None;
        }
        let msr_key = self.cpu.msr & (ppc::MSR_IR | ppc::MSR_PR);
        if msr_key & ppc::MSR_IR != 0 {
            self.tlb
                .sync_code_pages((self.ibat_generation, msr_key & ppc::MSR_PR));
        }
        let jit = self.jit.as_deref_mut()?;
        let native = &jit.native[native_mode(msr_key)];
        // No block starts at the unaligned address that marks an empty slot.
        let slot = &native.entries[((pc >> 2) as usize) & helpers::NATIVE_DISPATCH_MASK];
        let key = (
            msr_key,
            self.ibat_generation,
            self.code.generation(),
            jit.code_epoch,
        );
        if slot.ea != pc || native.key != key {
            return None;
        }
        jit.stats.built_returns += 1;
        Some(JitEntry {
            len: slot.len as u16,
            entry: slot.entry,
            trampoline: jit.trampoline?,
            table: native.entries.as_ptr(),
        })
    }

    /// The built code bound at `pc` that `run_slice` would run there. Paged code is left to it.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[inline]
    fn jit_built_entry(&mut self, pc: u32) -> Option<(crate::code::Entry, u32)> {
        if !self.ibat_valid {
            return None;
        }
        let key = (
            self.cpu.msr & (ppc::MSR_IR | ppc::MSR_PR),
            self.ibat_generation,
            self.code.generation(),
        );
        if let Some(built) = self.jit.as_deref().map(|jit| &jit.built) {
            let (ea, run, index) = built.entries[((pc >> 2) as usize) & BUILT_CACHE_MASK];
            if ea == pc && built.key == key {
                return run.map(|run| (run, index));
            }
        }
        self.jit_find_built(pc, key)
    }

    /// `jit_built_entry` past its cache.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[inline(never)]
    fn jit_find_built(
        &mut self,
        pc: u32,
        key: (u32, u64, u64),
    ) -> Option<(crate::code::Entry, u32)> {
        let found = self.code.bound_entry(self.instruction_address_fast(pc)?);
        if let Some((run, index)) = found
            && let Some(jit) = self.jit.as_deref_mut()
        {
            if jit.built.key != key {
                jit.built.clear();
                jit.built.key = key;
            }
            jit.built.entries[((pc >> 2) as usize) & BUILT_CACHE_MASK] = (pc, Some(run), index);
        }
        found
    }

    /// [`Self::jit_reenter`] while waits are looked for: also skips the one it finds. `None` when
    /// no JIT code was found, otherwise what to go on with.
    #[cfg(all(
        feature = "play-v2",
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "macos")
    ))]
    #[inline(never)]
    fn jit_reenter_looking(&mut self, deadline: u64) -> Option<Option<JitEntry>> {
        let entry = self.jit_reenter()?;
        Some(if self.note_step_arrival(deadline) {
            self.jit_enter()
        } else {
            Some(entry)
        })
    }

    /// Run built code at the program counter, and what it leads to while that is built code as
    /// well, as the loop of `run_slice` does. Returns the block to go on with, or `None` when
    /// that loop would end or has to decide.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[inline]
    fn jit_run_built(
        &mut self,
        run: crate::code::Entry,
        index: u32,
        deadline: u64,
    ) -> Option<JitEntry> {
        let mut next = (run, index);
        loop {
            if let Some(jit) = self.jit.as_deref_mut() {
                jit.waits_at = self.cpu.lr & !3;
            }
            self.run_entry(next.0, next.1, self.cpu.pc, deadline);
            if let Some(jit) = self.jit.as_deref_mut() {
                jit.waits_at = u32::MAX;
            }
            if self.time >= deadline
                || self.stop.is_some()
                || self.yielded
                || self.render_backpressure
                || self.jit.is_none()
            {
                return None;
            }
            // No block starts where code is bound, so the order of the two does not matter.
            // Looking for a wait has a path of its own: a call beside the usual one would make
            // it save the entry on every return.
            #[cfg(feature = "play-v2")]
            if self.looks_for_steps() {
                if let Some(entry) = self.jit_reenter_looking(deadline) {
                    return entry;
                }
            } else if let Some(entry) = self.jit_reenter() {
                return Some(entry);
            }
            #[cfg(not(feature = "play-v2"))]
            if let Some(entry) = self.jit_reenter() {
                return Some(entry);
            }
            match self.jit_built_entry(self.cpu.pc) {
                Some(entry) => next = entry,
                // Anything may have changed meanwhile: enter as if for the first time.
                None => {
                    #[cfg(feature = "play-v2")]
                    self.note_step_arrival(deadline);
                    return self.jit_enter();
                }
            }
        }
    }

    /// Whether JIT code called built code that now returns there. The driver of direct functions
    /// then need not look for built code at `pc`: `jit_run_built` looks for both kinds.
    #[cfg(feature = "play-layout")]
    #[inline]
    pub(crate) fn jit_waits_at(&self, pc: u32) -> bool {
        #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
        return self.jit.as_deref().is_some_and(|jit| jit.waits_at == pc);
        #[cfg(not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos"))))]
        {
            let _ = pc;
            false
        }
    }

    /// Whether block `id`, found for `pc`, may run: always for a BAT block (its record's
    /// generations cover the mapping); for a paged block only while the instruction TLB maps
    /// `pc` to the physical address it was compiled from. The access path fills the TLB and sets
    /// R first, as the fetch would (01 §4); a fault leaves it to the interpreter to raise.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[inline]
    fn jit_entry_mapped(&mut self, id: usize, pc: u32) -> bool {
        let Some(rec) = self.jit.as_deref().and_then(|jit| jit.records.get(id)) else {
            return false;
        };
        if !rec.paged {
            return true;
        }
        let entry_phys = rec.entry_phys;
        self.tlb
            .sync_code_pages((self.ibat_generation, self.cpu.msr & ppc::MSR_PR));
        let (slot, value) = crate::page_table::code_page(pc, entry_phys);
        if self.tlb.code_pages[slot / 4] == value {
            return true;
        }
        if self.page_translate_settled(pc, true, false).is_err() {
            self.page_touch(pc, true, false);
        }
        let mapped = matches!(
            self.page_translate_settled(pc, true, false),
            Ok((phys, _)) if phys == entry_phys
        );
        if mapped {
            self.tlb.code_pages[slot / 4] = value;
        }
        mapped
    }

    /// The physical address of an instruction that the page table maps, from the TLB entry the
    /// fetch just filled.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    fn jit_page_address(&self, ea: u32) -> Option<u32> {
        if self.cpu.msr & ppc::MSR_IR == 0 || !self.page_table_active() {
            return None;
        }
        self.page_translate_settled(ea, true, false)
            .ok()
            .map(|(phys, _)| phys)
    }

    /// Record an undiscovered instruction execution and compile its basic block once it
    /// reaches the hotness threshold.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn jit_note_undiscovered(&mut self, pc: u32) {
        if pc & 3 != 0 || !self.ibat_valid {
            return;
        }
        let msr_key = self.cpu.msr & (ppc::MSR_IR | ppc::MSR_PR);
        let ibat_gen = self.ibat_generation;
        let code_gen = self.code.generation();
        let found = {
            let Some(jit) = self.jit.as_deref_mut() else {
                return;
            };
            let interior = jit.interior == pc;
            let starts = pc == jit.continues;
            if self.time >= jit.split_at {
                jit.split_at = u64::MAX;
                jit.continues = self.cpu.pc;
            }
            jit.interior = if jit.runs_on {
                pc.wrapping_add(4)
            } else {
                u32::MAX
            };
            if interior && !starts {
                return;
            }
            jit.stats.hot_notes += 1;
            // Skip if already compiled for the current mapping/generation.
            jit.lookup_id(pc, msr_key, ibat_gen, code_gen)
        };
        if found.is_some_and(|id| self.jit_entry_mapped(id, pc)) {
            return;
        }
        // A block retired here, or left behind when the mapping or the bound sections changed.
        if self.jit.as_deref().is_some_and(|jit| {
            jit.retired.contains_key(&pc) || (found.is_none() && jit.ea_to_id.contains_key(&pc))
        }) && self.jit_compile_at(pc, msr_key, ibat_gen, code_gen, Compile::Reuse)
        {
            return;
        }
        let how = {
            let Some(jit) = self.jit.as_deref_mut() else {
                return;
            };
            let slot = jit.hot_claim(pc);
            let entry = &mut jit.hot[slot];
            if entry.1 == UNCOMPILABLE {
                jit.stats.uncompilable_hits += 1;
                return;
            }
            entry.1 += 1;
            if entry.1 >= jit.threshold {
                entry.1 = 0;
                Compile::Full
            } else if entry.1 == REWARM_THRESHOLD && jit.compiled_at.contains(&pc) {
                Compile::Early
            } else {
                return;
            }
        };
        if self.jit_compile_at(pc, msr_key, ibat_gen, code_gen, how)
            && let Some(jit) = self.jit.as_deref_mut()
        {
            let slot = jit.hot_claim(pc);
            jit.hot[slot].1 = 0;
        }
    }

    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[cold]
    #[inline(never)]
    fn jit_compile_at(
        &mut self,
        pc: u32,
        msr_key: u32,
        ibat_gen: u64,
        code_gen: u64,
        how: Compile,
    ) -> bool {
        enum StopReason {
            Branch,
            MaxLen,
            PageCross,
            BoundAot,
            Bindable,
            Unfetched,
            Unsupported,
        }

        let started = Instant::now();
        let fast_start = self.instruction_address_fast(pc);
        let paged = fast_start.is_none();
        let Some(phys_start) = fast_start.or_else(|| self.jit_page_address(pc)) else {
            return false;
        };
        // A paged block stays inside one 4 KiB page (01 §4); a BAT block inside 128 KiB.
        let span = if paged { 0x1000 } else { 0x20000 };
        // Bring the bindable-block bookkeeping up to the current bind-probe epoch first.
        self.jit_invalidate_range(0, 0);

        // Gather supported ops into a basic block or linear superblock from lines already visible
        // in `self.instructions`. Never speculatively insert unfetched lines into `self.instructions`.
        // Only strictly forward edges (`target > cur_ea`, or fallthrough `cur_ea + 4`) are
        // followed inside a superblock so no backward-edge service point is ever crossed mid-block.
        let mut insns = Vec::with_capacity(16);
        let mut words = Vec::with_capacity(16);
        let mut phys_ranges: Vec<(u32, u32)> = Vec::with_capacity(4);
        let mut phys_min = u32::MAX;
        let mut phys_max = 0u32;
        let mut load_mask = 0u64;
        let mut store_mask = 0u64;
        let mut stop_reason;
        let mut bindable = false;
        // A missed entry candidate in a line's last slot, decided by the word after it.
        let mut pending_bindable: Option<(u32, u32, u32)> = None;
        let mut side_exits_seen = 0usize;
        let mut cur_ea = pc;
        let mut cur_phys = phys_start;

        // Bound code always runs compiled and the JIT only takes what is left: a block never
        // covers an address inside a bound section, nor one where `compiled` could still bind
        // a section. It may cover entry candidates whose probe missed (`bindable`); those blocks
        // retire when `Code` clears its misses, and every block retires when the bindings change
        // (`code_gen`). So a JIT block found at the program counter shadows nothing the
        // dispatcher's bound-entry and bind lookups would run.
        loop {
            let limit = if side_exits_seen > 0 {
                MAX_SUPERBLOCK_INSNS
            } else {
                MAX_BLOCK_INSNS
            };
            if insns.len() >= limit {
                stop_reason = StopReason::MaxLen;
                break;
            }
            if self.code.in_bound(cur_phys) {
                stop_reason = StopReason::BoundAot;
                break;
            }
            let line = cur_phys & !31;
            let slot = ((cur_phys & 31) >> 2) as usize;
            // `next` is the following word when it is in the same line: an `icbi` that could
            // change it also retires this block, so the bind probe may rule entries out by it.
            let (op, word, next) = {
                let lc_idx = ((line >> 5) as usize) & crate::LINE_CACHE_MASK;
                if let Some(cached) = &self.line_cache[lc_idx]
                    && cached.line == line
                {
                    (
                        cached.ops[slot].clone(),
                        cached.words[slot],
                        cached.words.get(slot + 1).copied(),
                    )
                } else if let Some(raw) = self.instructions.get(&line) {
                    let word_at = |slot: usize| {
                        raw.get(slot * 4..slot * 4 + 4)
                            .and_then(<[u8]>::first_chunk::<4>)
                            .map(|bytes| u32::from_be_bytes(*bytes))
                    };
                    let Some(word) = word_at(slot) else {
                        stop_reason = StopReason::Unfetched;
                        break;
                    };
                    (ppc::lower(word), word, word_at(slot + 1))
                } else {
                    stop_reason = StopReason::Unfetched;
                    break;
                }
            };
            match self.code.bind_probe(cur_phys, cur_ea, word, next) {
                crate::code::BindProbe::Never => {}
                // The last word of a line: the next word can rule its entries out only once
                // the block takes that word too (so an `icbi` of its line retires the block).
                crate::code::BindProbe::Missed if next.is_none() => {
                    if pending_bindable.replace((cur_phys, cur_ea, word)).is_some() {
                        bindable = true;
                    }
                }
                crate::code::BindProbe::Missed => bindable = true,
                crate::code::BindProbe::Open => {
                    stop_reason = StopReason::Bindable;
                    break;
                }
            }
            if !helpers::is_supported(&op) {
                stop_reason = StopReason::Unsupported;
                break;
            }
            let idx = insns.len();
            if let ppc::Op::Memory(transfer) = op
                && matches!(
                    transfer.kind,
                    ppc::TransferKind::Unsigned(1 | 2 | 4)
                        | ppc::TransferKind::SignedHalf
                        | ppc::TransferKind::Reverse(2 | 4)
                )
            {
                if transfer.store {
                    store_mask |= 1u64 << idx;
                } else {
                    load_mask |= 1u64 << idx;
                }
            }
            let insn_phys_end = cur_phys.saturating_add(4);
            phys_min = phys_min.min(cur_phys);
            phys_max = phys_max.max(insn_phys_end);
            if let Some(last_range) = phys_ranges.last_mut()
                && last_range.1 == cur_phys
            {
                last_range.1 = insn_phys_end;
            } else {
                phys_ranges.push((cur_phys, insn_phys_end));
            }
            words.push(word);
            insns.push(helpers::CompiledInsn {
                pc: cur_ea,
                op: op.clone(),
            });
            if let Some((prev_phys, prev_ea, prev_word)) = pending_bindable
                && prev_phys != cur_phys
            {
                pending_bindable = None;
                if prev_phys.wrapping_add(4) != cur_phys
                    || self
                        .code
                        .bind_probe(prev_phys, prev_ea, prev_word, Some(word))
                        != crate::code::BindProbe::Never
                {
                    bindable = true;
                }
            }

            if let ppc::Op::Branch(b) = op {
                let check_ctr = b.options & 4 == 0;
                let check_cr = b.options & 16 == 0;
                let static_target = match b.target {
                    ppc::Target::Relative(delta) => Some(cur_ea.wrapping_add_signed(delta)),
                    ppc::Target::Absolute(address) => Some(address),
                    ppc::Target::Link | ppc::Target::Count => None,
                };
                if !check_ctr && !check_cr {
                    // Unconditional direct forward branch: follow directly into the target.
                    if let Some(target_ea) = static_target
                        && target_ea > cur_ea
                        && target_ea & 3 == 0
                        && let Some(target_phys) = if paged {
                            ((target_ea ^ cur_ea) < 0x1000)
                                .then_some((cur_phys & !0xfff) | (target_ea & 0xfff))
                        } else {
                            self.instruction_address_fast(target_ea)
                        }
                    {
                        cur_ea = target_ea;
                        cur_phys = target_phys;
                        continue;
                    }
                    stop_reason = StopReason::Branch;
                    break;
                }
                // Conditional branch: stop at backward loop back-edges; otherwise follow the
                // forward fallthrough (`cur_ea + 4`) up to `MAX_SIDE_EXITS` / `MAX_SUPERBLOCK_INSNS`.
                if static_target.is_some_and(|t| t <= cur_ea)
                    || side_exits_seen >= MAX_SIDE_EXITS
                    || insns.len() >= MAX_SUPERBLOCK_INSNS
                {
                    stop_reason = StopReason::Branch;
                    break;
                }
                let Some(next_ea) = cur_ea.checked_add(4) else {
                    stop_reason = StopReason::Branch;
                    break;
                };
                if (next_ea ^ cur_ea) >= span {
                    stop_reason = StopReason::Branch;
                    break;
                }
                side_exits_seen += 1;
                cur_ea = next_ea;
                cur_phys = cur_phys.wrapping_add(4);
            } else {
                let Some(next_ea) = cur_ea.checked_add(4) else {
                    stop_reason = StopReason::PageCross;
                    break;
                };
                if (next_ea ^ cur_ea) >= span {
                    stop_reason = StopReason::PageCross;
                    break;
                }
                cur_ea = next_ea;
                cur_phys = cur_phys.wrapping_add(4);
            }
        }

        if insns
            .last()
            .is_some_and(|insn| matches!(insn.op, ppc::Op::Branch(_)))
        {
            stop_reason = StopReason::Branch;
        }
        if pending_bindable.is_some() {
            bindable = true;
        }

        // The same instructions at the same place as the last block here: its code still holds.
        let retired = self.jit.as_deref().and_then(|jit| {
            let id = match jit.retired.get(&pc) {
                Some(&id) => id as usize,
                None => *jit.ea_to_id.get(&pc)?,
            };
            Some((id, &jit.records[id]))
        });
        if let Some((id, rec)) = retired {
            if *rec.words == *words
                && rec.phys_ranges == phys_ranges
                && rec.entry_phys == phys_start
                && rec.paged == paged
            {
                let keys = (msr_key, ibat_gen, code_gen);
                if let Some(jit) = self.jit.as_deref_mut() {
                    if let Some(&old_id) = jit.ea_to_id.get(&pc)
                        && jit.remove_block(old_id).is_err()
                    {
                        return true;
                    }
                    let _ = jit.revive_block(id, keys, bindable);
                    jit.stats.compile_time_ns += started.elapsed().as_nanos() as u64;
                }
                return true;
            }
            // A stop the next passes can lift (a bind probe still open, a line not fetched yet)
            // says nothing about the rest of the block.
            let partial = matches!(stop_reason, StopReason::Bindable | StopReason::Unfetched)
                && rec.words.starts_with(&words);
            if !partial && let Some(jit) = self.jit.as_deref_mut() {
                jit.retired.remove(&pc);
                let old = jit.ea_to_id.get(&pc).copied().filter(|&id| {
                    let rec = &jit.records[id];
                    (rec.msr_key, rec.ibat_gen, rec.code_gen) != (msr_key, ibat_gen, code_gen)
                });
                if let Some(old) = old {
                    if jit.remove_block(old).is_err() {
                        return true;
                    }
                    jit.retired.remove(&pc);
                }
            }
        }
        let cut_short = matches!(stop_reason, StopReason::Bindable | StopReason::Unfetched);
        if how == Compile::Reuse || how == Compile::Early && cut_short {
            return false;
        }

        if insns.is_empty() {
            let elapsed = started.elapsed().as_nanos() as u64;
            if let Some(jit) = self.jit.as_deref_mut() {
                let slot = jit.hot_claim(pc);
                // Every unbind reaches `invalidate_range` or `invalidate_all`, which forget
                // these marks, so a start inside a bound section is retried once it unbinds.
                if matches!(stop_reason, StopReason::BoundAot | StopReason::Bindable) {
                    jit.stats.compile_skip_bound += 1;
                } else {
                    jit.stats.uncompilable_starts += 1;
                    jit.stats.fallbacks += 1;
                }
                // An open bind probe at the start resolves on the next dispatch: retry then.
                if !matches!(stop_reason, StopReason::Bindable) {
                    jit.hot[slot] = (pc, UNCOMPILABLE);
                    jit.uncompilable_slots.push(slot as u32);
                }
                jit.stats.compile_time_ns += elapsed;
            }
            return false;
        }

        let lay = region_abi::layout();
        let helper_ptrs = helpers::Helpers::current();
        // Only a title that sets up a page table pays for looking pages up inline; the write of
        // SDR1 that starts one drops the blocks compiled before it.
        let page_lookup = self.page_table_active();
        let code_page = paged.then(|| crate::page_table::code_page(pc, phys_start));
        let gqrs = std::array::from_fn(|gqr| self.cpu.spr[912 + gqr]);
        let Some(jit) = self.jit.as_deref_mut() else {
            return false;
        };
        if jit.ensure_trampoline().is_none() {
            return false;
        }
        let compiled = backend::compile_block(
            &insns,
            &lay,
            &helper_ptrs,
            &jit.elsewhere,
            page_lookup,
            code_page,
            &gqrs,
        );
        let entry_offset = compiled.entry_offset;
        let len = insns.len() as u16;

        // If replacing an earlier compilation at this EA (e.g. under a different MSR/BAT/code
        // generation), retire and unlink incoming edges to the old record first.
        if let Some(&old_id) = jit.ea_to_id.get(&pc)
            && jit.remove_block(old_id).is_err()
        {
            return false;
        }

        let ptr = match jit.buffer.emit(&compiled.bytes) {
            Ok(ptr) => ptr,
            Err(buffer::BufferError::Full) => {
                jit.invalidate_all();
                match jit.buffer.emit(&compiled.bytes) {
                    Ok(ptr) => ptr,
                    Err(buffer::BufferError::ProtectFailed {
                        page_start,
                        page_end,
                    }) => {
                        jit.recover_protect_failure(page_start, page_end);
                        return false;
                    }
                    Err(_) => return false,
                }
            }
            Err(buffer::BufferError::ProtectFailed {
                page_start,
                page_end,
            }) => {
                jit.recover_protect_failure(page_start, page_end);
                return false;
            }
            Err(buffer::BufferError::OsError) => return false,
        };
        if let Some(perf_map) = jit.perf_map.as_mut() {
            let buf_gen = jit.buffer_gen;
            perf_map.record(
                ptr.addr(),
                compiled.bytes.len(),
                &format!("jit_block_{pc:08x}_n{len}_g{buf_gen}"),
            );
        }
        let code_bytes = compiled.bytes.len() as u64;
        let fused_branches = u64::from(compiled.fused_branches);
        let dead_cr_elided = u64::from(compiled.dead_cr_elided);
        let side_exits = u64::from(compiled.side_exits);
        let superblock = u64::from(compiled.superblock);
        let pinned_loop = u64::from(compiled.pinned_loop);
        let exits: Vec<BlockExit> = compiled
            .exits
            .into_iter()
            .map(|desc| BlockExit {
                desc,
                linked_target_ea: None,
            })
            .collect();
        let unlinked_exits = exits.len() as u16;
        let id = jit.records.len();
        jit.records.push(BlockRecord {
            ea: pc,
            words: words.into(),
            phys_start: phys_min,
            phys_end: phys_max,
            phys_ranges,
            len,
            unlinked_exits,
            load_mask,
            store_mask,
            msr_key,
            ibat_gen,
            code_gen,
            code_epoch: jit.code_epoch,
            entry_addr: ptr.addr() + entry_offset,
            checked_addr: ptr.addr(),
            exits,
            succ_cache: [None; 2],
            alive: true,
            bindable,
            paged,
            entry_phys: phys_start,
        });
        jit.bindable_live += u64::from(bindable);
        jit.stats.bindable_blocks += u64::from(bindable);
        jit.compiled_at.insert(pc);
        jit.publish(id);
        // Straight-line code goes on where a block stopped short, and is as hot as its start.
        if matches!(
            stop_reason,
            StopReason::MaxLen | StopReason::PageCross | StopReason::Unfetched
        ) {
            jit.continues = cur_ea;
            let slot = jit.hot_claim(cur_ea);
            if jit.hot[slot].1 != UNCOMPILABLE {
                jit.hot[slot].1 = jit.threshold - 1;
            }
        }
        // Clear fallthrough warmup counts for straight-line interior PCs before the first branch so
        // the tail of the warmup pass does not compile redundant suffix blocks, while leaving
        // branch targets / post-branch interiors free to warm up if entered independently.
        for pair in insns.windows(2) {
            if matches!(pair[0].op, ppc::Op::Branch(_)) {
                break;
            }
            let interior_ea = pair[1].pc;
            if let Some(slot) = jit.hot_slot(interior_ea)
                && jit.hot[slot].1 != UNCOMPILABLE
            {
                jit.hot[slot] = (u32::MAX, 0);
            }
        }
        jit.stats.blocks_compiled += 1;
        jit.stats.instructions_compiled += u64::from(len);
        jit.stats.code_bytes_compiled += code_bytes;
        jit.stats.fused_branches += fused_branches;
        jit.stats.dead_cr_elided += dead_cr_elided;
        jit.stats.superblocks_compiled += superblock;
        jit.stats.side_exits_compiled += side_exits;
        jit.stats.pinned_loops_compiled += pinned_loop;
        match stop_reason {
            StopReason::Branch => jit.stats.compile_stop_branch += 1,
            StopReason::MaxLen => jit.stats.compile_stop_max_len += 1,
            StopReason::PageCross => jit.stats.compile_stop_page_cross += 1,
            StopReason::BoundAot => jit.stats.compile_stop_bound_aot += 1,
            StopReason::Bindable => jit.stats.compile_stop_bindable += 1,
            StopReason::Unfetched => jit.stats.compile_stop_unfetched += 1,
            StopReason::Unsupported => jit.stats.compile_stop_unsupported += 1,
        }
        jit.stats.compile_time_ns += started.elapsed().as_nanos() as u64;
        true
    }
}
