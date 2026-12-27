//! Shared PowerPC-facing JIT helpers, ABI contract, and op-eligibility rules.
//!
//! Architecture backends (such as `jit/a64`) lower PowerPC `Op`s against the `Machine` layout
//! (`region_abi::Layout`) and call these `extern "C"` helpers on slow memory paths.

use crate::memory::RegionStore;
use crate::{Machine, ppc};
use ppc::{Cache, Float, FloatOp, HID2_PSE, MSR_FP, MSR_PR, Op, Precision, Special, TransferKind};

/// Size (log2) of the direct-mapped native indirect-branch dispatch table.
pub(crate) const NATIVE_DISPATCH_BITS: u32 = 12;
pub(crate) const NATIVE_DISPATCH_SIZE: usize = 1 << NATIVE_DISPATCH_BITS;
pub(crate) const NATIVE_DISPATCH_MASK: usize = NATIVE_DISPATCH_SIZE - 1;

/// One 16-byte entry in the direct-mapped native indirect-branch dispatch table.
///
/// Keyed by `(ea >> 2) & NATIVE_DISPATCH_MASK` and only populated for the active
/// `(msr_key, ibat_gen, code_gen, code_epoch)` tuple, so JIT indirect branches (`blr`/`bctr`)
/// can jump directly to compiled targets after checking admission and service bounds.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct NativeDispatchEntry {
    pub(crate) ea: u32,
    pub(crate) len: u32,
    pub(crate) entry: usize,
}

impl NativeDispatchEntry {
    pub(crate) const EMPTY: Self = Self {
        ea: u32::MAX,
        len: 0,
        entry: 0,
    };
}

const _: () = {
    assert!(std::mem::size_of::<NativeDispatchEntry>() == 16);
    assert!(std::mem::offset_of!(NativeDispatchEntry, ea) == 0);
    assert!(std::mem::offset_of!(NativeDispatchEntry, len) == 4);
    assert!(std::mem::offset_of!(NativeDispatchEntry, entry) == 8);
};

/// Shared per-chain execution context passed from `run_jit` into the JIT entry trampoline.
///
/// The trampoline loads the hot loop state into callee-saved host registers once per `run_jit`
/// invocation, calls the first block, and stores back the updated `executed` and `interval`
/// counters when the chain exits.
#[repr(C)]
pub(crate) struct ChainCtx {
    pub(crate) machine: *mut Machine,
    pub(crate) mem1: *mut u8,
    pub(crate) watched1: *const u64,
    pub(crate) dsp_dirty_mem1: *mut u64,
    pub(crate) dispatch_table: *const NativeDispatchEntry,
    pub(crate) admit_insns: u64,
    pub(crate) back_insns: u64,
    pub(crate) executed: u64,
    pub(crate) scalar_loads: u64,
    pub(crate) scalar_stores: u64,
    pub(crate) indirect_hits: u64,
    pub(crate) mtmsr_inline: u64,
    pub(crate) pinned_loop_iters: u64,
    pub(crate) retire_buckets: [u64; 6],
    pub(crate) mem_mask: u32,
    pub(crate) mtmsr_quiet: u32,
    pub(crate) interval: u32,
    pub(crate) last_pc: u32,
    pub(crate) exit_block_ea: u32,
    /// Why the chain ended inside a block, if it did: `ABORTED` or `LEFT`.
    pub(crate) aborted: u32,
    /// Instructions of that block that ran.
    pub(crate) abort_completed: u32,
}

/// The evaluator runs the instruction at `pc`.
pub(crate) const ABORTED: u32 = 1;
/// The instruction before `pc` was a port store that changed the hardware's schedule
/// (`RegionStore::FifoExit`).
pub(crate) const LEFT: u32 = 2;

/// Entry trampoline signature: sets up pinned host registers from `ctx`, calls `entry`, and
/// writes back final `executed` and `interval` into `ctx`.
pub(crate) type TrampolineFn = unsafe extern "C" fn(ctx: *mut ChainCtx, entry: *const u8);

/// Architecture-independent descriptor of a patchable direct block-exit link slot.
#[derive(Clone)]
pub(crate) struct LinkSlotDesc {
    /// Guest effective address of the direct successor block.
    pub(crate) target_ea: u32,
    /// Whether this edge is a backward branch (`target_ea <= last_pc`).
    pub(crate) backward: bool,
    /// Byte offset of the patchable link slot from the block's entry.
    pub(crate) slot_offset: usize,
    /// Exact original unlinked machine-code bytes of the slot (restored on unlink).
    pub(crate) unlinked_bytes: Vec<u8>,
}

/// One guest instruction inside a compiled basic block or linear superblock.
#[derive(Clone, Debug)]
pub(crate) struct CompiledInsn {
    pub(crate) pc: u32,
    pub(crate) op: Op,
}

/// Compiled native block code and its patchable direct exits.
pub(crate) struct CompiledCode {
    pub(crate) bytes: Vec<u8>,
    /// Where the block itself starts: after the check of its page, for paged code.
    pub(crate) entry_offset: usize,
    pub(crate) exits: Vec<LinkSlotDesc>,
    pub(crate) fused_branches: u32,
    pub(crate) dead_cr_elided: u32,
    pub(crate) side_exits: u32,
    pub(crate) superblock: bool,
    pub(crate) pinned_loop: bool,
}

/// Runtime helper entry points passed into a backend when compiling a block.
#[derive(Clone, Copy)]
pub(crate) struct Helpers {
    pub(crate) load_slow: usize,
    pub(crate) store_slow: usize,
    pub(crate) store_hook: usize,
    pub(crate) multiple: usize,
    pub(crate) float_transfer: usize,
    pub(crate) psq_transfer: usize,
    pub(crate) float_op: usize,
    pub(crate) cache_op: usize,
    pub(crate) read_tb: usize,
    pub(crate) mtmsr: usize,
}

impl Helpers {
    pub(crate) fn current() -> Self {
        Self {
            load_slow: jit_load_slow as *const () as usize,
            store_slow: jit_store_slow as *const () as usize,
            store_hook: jit_store_hook as *const () as usize,
            multiple: jit_multiple as *const () as usize,
            float_transfer: jit_float_transfer as *const () as usize,
            psq_transfer: jit_psq_transfer as *const () as usize,
            float_op: jit_float_op as *const () as usize,
            cache_op: jit_cache_op as *const () as usize,
            read_tb: jit_read_tb as *const () as usize,
            mtmsr: jit_mtmsr as *const () as usize,
        }
    }
}

/// Whether `op` is part of the template-JIT instruction subset.
pub(crate) fn is_supported(op: &Op) -> bool {
    match op {
        Op::Noop { supervisor: false }
        | Op::InstructionSync
        | Op::Assign(_)
        | Op::Compare { .. }
        | Op::Rotate { .. }
        | Op::CrBit { .. }
        | Op::CrField { .. }
        | Op::Branch(_)
        | Op::Float(_) => true,
        Op::Cache { kind, .. } => !matches!(kind, Cache::InvalidateInstruction),
        Op::Special { special, write, .. } => match special {
            Special::Spr(1 | 8 | 9 | 18 | 19 | 26 | 27 | 272..=275 | 912..=919)
            | Special::Cr
            | Special::CrMask(_)
            | Special::XerToCr(_) => true,
            // `mtmsr` applies inline for no-ops / quiet EE clears, or via `jit_mtmsr` otherwise.
            Special::Msr => true,
            Special::Spr(268 | 269) => !write,
            _ => false,
        },
        Op::Memory(transfer) => matches!(
            transfer.kind,
            TransferKind::Unsigned(1 | 2 | 4)
                | TransferKind::SignedHalf
                | TransferKind::Reverse(2 | 4)
                | TransferKind::Multiple
                | TransferKind::Float(4 | 8)
                | TransferKind::FloatInteger
                | TransferKind::Quantized { .. }
        ),
        _ => false,
    }
}

/// Losslessly pack a `ppc::Float` instruction descriptor into a `u64` argument for `jit_float_op`.
pub(crate) fn pack_float(f: Float) -> u64 {
    let (tag, p0, p1): (u64, u8, u8) = match f.op {
        FloatOp::Add => (0, 0, 0),
        FloatOp::Sub => (1, 0, 0),
        FloatOp::Mul => (2, 0, 0),
        FloatOp::Div => (3, 0, 0),
        FloatOp::Madd => (4, 0, 0),
        FloatOp::Msub => (5, 0, 0),
        FloatOp::Nmadd => (6, 0, 0),
        FloatOp::Nmsub => (7, 0, 0),
        FloatOp::Reciprocal => (8, 0, 0),
        FloatOp::ReciprocalSqrt => (9, 0, 0),
        FloatOp::Abs => (10, 0, 0),
        FloatOp::Neg => (11, 0, 0),
        FloatOp::Nabs => (12, 0, 0),
        FloatOp::Move => (13, 0, 0),
        FloatOp::Select => (14, 0, 0),
        FloatOp::Round => (15, 0, 0),
        FloatOp::Convert(z) => (16, u8::from(z), 0),
        FloatOp::Compare { ordered, lane } => (17, u8::from(ordered), lane),
        FloatOp::Merge(a, b) => (18, a, b),
        FloatOp::Sum(lane) => (19, lane, 0),
        FloatOp::MulScalar(lane) => (20, lane, 0),
        FloatOp::MaddScalar(lane) => (21, lane, 0),
        FloatOp::ReadStatus => (22, 0, 0),
        FloatOp::WriteStatus(mask) => (23, mask, 0),
        FloatOp::SetStatusBit(val) => (24, u8::from(val), 0),
        FloatOp::MoveStatusField => (25, 0, 0),
        FloatOp::StatusImmediate => (26, 0, 0),
    };
    let prec: u64 = match f.precision {
        Precision::Double => 0,
        Precision::Single => 1,
        Precision::Pair => 2,
    };
    tag | (prec << 6)
        | (u64::from(p0) << 8)
        | (u64::from(p1) << 16)
        | (u64::from(f.dst) << 24)
        | (u64::from(f.a) << 32)
        | (u64::from(f.b) << 40)
        | (u64::from(f.c) << 48)
        | (u64::from(f.record) << 56)
}

fn unpack_float(bits: u64) -> Float {
    let tag = bits & 0x3f;
    let prec = (bits >> 6) & 3;
    let p0 = ((bits >> 8) & 0xff) as u8;
    let p1 = ((bits >> 16) & 0xff) as u8;
    let dst = ((bits >> 24) & 0xff) as u8;
    let a = ((bits >> 32) & 0xff) as u8;
    let b = ((bits >> 40) & 0xff) as u8;
    let c = ((bits >> 48) & 0xff) as u8;
    let record = ((bits >> 56) & 1) != 0;
    let op = match tag {
        0 => FloatOp::Add,
        1 => FloatOp::Sub,
        2 => FloatOp::Mul,
        3 => FloatOp::Div,
        4 => FloatOp::Madd,
        5 => FloatOp::Msub,
        6 => FloatOp::Nmadd,
        7 => FloatOp::Nmsub,
        8 => FloatOp::Reciprocal,
        9 => FloatOp::ReciprocalSqrt,
        10 => FloatOp::Abs,
        11 => FloatOp::Neg,
        12 => FloatOp::Nabs,
        13 => FloatOp::Move,
        14 => FloatOp::Select,
        15 => FloatOp::Round,
        16 => FloatOp::Convert(p0 != 0),
        17 => FloatOp::Compare {
            ordered: p0 != 0,
            lane: p1,
        },
        18 => FloatOp::Merge(p0, p1),
        19 => FloatOp::Sum(p0),
        20 => FloatOp::MulScalar(p0),
        21 => FloatOp::MaddScalar(p0),
        22 => FloatOp::ReadStatus,
        23 => FloatOp::WriteStatus(p0),
        24 => FloatOp::SetStatusBit(p0 != 0),
        25 => FloatOp::MoveStatusField,
        _ => FloatOp::StatusImmediate,
    };
    let precision = match prec {
        1 => Precision::Single,
        2 => Precision::Pair,
        _ => Precision::Double,
    };
    Float {
        op,
        precision,
        dst,
        a,
        b,
        c,
        record,
    }
}

/// In tests, overwrite the vector registers a call may: compiled code must not count on them.
/// As the constants of the float operations, these values would let any result pass.
#[inline(always)]
fn overwrite_vectors() {
    #[cfg(all(test, target_arch = "aarch64"))]
    // SAFETY: only writes registers the calling convention leaves to the callee.
    unsafe {
        core::arch::asm!(
            "movi v16.16b, #0",
            "movi v17.16b, #0x5a",
            "movi v18.16b, #0x5a",
            out("v16") _, out("v17") _, out("v18") _,
            options(nomem, nostack, preserves_flags)
        );
    }
}

/// Slow-path scalar load helper called from JIT code.
/// Returns the loaded big-endian value (`0..=u32::MAX`) on success, or `u64::MAX` to abort
/// back to the reference evaluator (MMIO, faults, discontiguous translations).
extern "C" fn jit_load_slow(machine: &mut Machine, address: u32, width: u32) -> u64 {
    overwrite_vectors();
    let loaded = match width {
        1 => machine.jit_ram_load::<1>(address),
        2 => machine.jit_ram_load::<2>(address),
        4 => machine.jit_ram_load::<4>(address),
        _ => None,
    };
    machine.arm_locked_cache(address);
    if let Some(jit) = machine.jit.as_deref_mut() {
        if loaded.is_some() {
            jit.stats.mem_load_slow_ok += 1;
        } else {
            jit.stats.mem_load_abort += 1;
        }
    }
    loaded.unwrap_or(u64::MAX)
}

/// The start cycle of the instruction after `before` others of this chain, whose cycles
/// `Machine::time` does not hold yet.
fn start_cycle(machine: &Machine, before: u64) -> u64 {
    machine.time + before * u64::from(machine.config.cycles_per_instruction)
}

/// What a store helper returns: `0` aborts the block before the store, `1` goes on after it, and
/// `2` ends the chain after it, because the port changed something the chain was admitted under.
fn store_result(result: RegionStore) -> u32 {
    match result {
        RegionStore::Fallback => 0,
        RegionStore::Continue => 1,
        RegionStore::FifoExit => 2,
    }
}

/// Slow-path scalar store helper called from JIT code.
/// Returns `1` on success in RAM or the graphics port, `2` when the chain must also end after it,
/// `0` to abort back to the evaluator. `before` counts the chain's instructions before this one.
extern "C" fn jit_store_slow(
    machine: &mut Machine,
    address: u32,
    value: u32,
    width_and_flags: u32,
    before: u64,
) -> u32 {
    overwrite_vectors();
    let width = width_and_flags & 0xff;
    let reverse = (width_and_flags >> 8) != 0;
    let value = if reverse {
        if width == 2 {
            u64::from((value as u16).swap_bytes())
        } else {
            u64::from(value.swap_bytes())
        }
    } else {
        u64::from(value)
    };
    let time = start_cycle(machine, before);
    let result = match width {
        1 => machine.jit_store::<1>(address, value, time),
        2 => machine.jit_store::<2>(address, value, time),
        4 => machine.jit_store::<4>(address, value, time),
        _ => RegionStore::Fallback,
    };
    let ok = result != RegionStore::Fallback;
    machine.arm_locked_cache(address);
    let dsp_active = machine.dsp_dirty.is_some();
    if let Some(jit) = machine.jit.as_deref_mut() {
        if ok {
            jit.stats.mem_store_slow_ok += 1;
            if dsp_active {
                jit.dsp_dirty_store_slow_ok += 1;
            }
        } else {
            jit.stats.mem_store_abort += 1;
        }
    }
    store_result(result)
}

/// Watched-block post-store hook for inline MEM1 stores in JIT code.
extern "C" fn jit_store_hook(machine: &mut Machine, offset: u32, width: u32) {
    overwrite_vectors();
    if let Some(jit) = machine.jit.as_deref_mut() {
        jit.stats.mem_store_watched += 1;
    }
    machine.region_store_hooks(offset as usize, width, false);
}

/// Load/store multiple (`lmw`/`stmw`) helper called from JIT code.
/// Returns `1` on success, `0` to abort back to the evaluator.
extern "C" fn jit_multiple(machine: &mut Machine, address: u32, start: u32, store: u32) -> u32 {
    overwrite_vectors();
    let ok = if store != 0 {
        machine.compiled_ram_store_multiple(address, start as usize)
    } else {
        machine.compiled_ram_load_multiple(address, start as usize)
    };
    if let Some(jit) = machine.jit.as_deref_mut() {
        if ok {
            jit.stats.mem_multiple_ok += 1;
        } else {
            jit.stats.mem_multiple_abort += 1;
        }
    }
    u32::from(ok)
}

/// Floating-point scalar load/store (`lfs`/`lfd`/`stfs`/`stfd`) helper called from JIT code.
/// Returns `1` on success, `2` when the chain must also end after it (`jit_store_slow`), `0` to
/// abort back to the evaluator (FP unavailable, alignment, MMIO, fault).
extern "C" fn jit_float_transfer(
    machine: &mut Machine,
    address: u32,
    reg: u32,
    width_and_flags: u32,
    before: u64,
) -> u32 {
    overwrite_vectors();
    if machine.cpu.msr & MSR_FP == 0 || !address.is_multiple_of(4) {
        if let Some(jit) = machine.jit.as_deref_mut() {
            jit.stats.mem_float_abort += 1;
        }
        return 0;
    }
    let width = width_and_flags & 0xff;
    let store = (width_and_flags >> 8) & 1 != 0;
    let float_int = (width_and_flags >> 16) & 1 != 0;
    let reg = reg as usize;
    let mut result = RegionStore::Continue;
    let ok = if float_int || store {
        let time = start_cycle(machine, before);
        let bits = machine.cpu.fpr[reg][0];
        result = if float_int {
            machine.jit_store::<4>(address, bits, time)
        } else if width == 4 {
            machine.jit_store::<4>(address, u64::from(ppc::narrow_single(bits)), time)
        } else {
            machine.jit_store::<8>(address, bits, time)
        };
        result != RegionStore::Fallback
    } else if width == 4 {
        if let Some(raw) = machine.jit_ram_load::<4>(address) {
            let wide = ppc::widen_single(raw as u32);
            machine.cpu.fpr[reg][0] = wide;
            if machine.cpu.spr[920] & HID2_PSE != 0 {
                machine.cpu.fpr[reg][1] = wide;
            }
            true
        } else {
            false
        }
    } else if let Some(raw) = machine.jit_ram_load::<8>(address) {
        machine.cpu.fpr[reg][0] = raw;
        true
    } else {
        false
    };
    machine.arm_locked_cache(address);
    if let Some(jit) = machine.jit.as_deref_mut() {
        if ok {
            jit.stats.mem_float_ok += 1;
        } else {
            jit.stats.mem_float_abort += 1;
        }
    }
    if ok { store_result(result) } else { 0 }
}

/// Quantized paired-single RAM load/store (`psq_l`/`psq_st`) helper called from JIT code.
/// Returns `1` on success in RAM or the graphics port, `2` when the chain must also end after it,
/// `0` to abort back to the evaluator (other MMIO, fault, disabled FP/PSE).
extern "C" fn jit_psq_transfer(
    machine: &mut Machine,
    address: u32,
    reg: u32,
    flags: u32,
    before: u64,
) -> u32 {
    overwrite_vectors();
    let gqr = (flags & 7) as u8;
    let single = (flags & 8) != 0;
    let store = (flags & 16) != 0;
    let reg = reg as usize;
    let result = if store {
        if machine.cpu.msr & MSR_FP != 0 && machine.cpu.spr[920] & HID2_PSE != 0 {
            let time = start_cycle(machine, before);
            machine.jit_psq_store(address, reg, gqr, single, time)
        } else {
            RegionStore::Fallback
        }
    } else if machine.compiled_psq_load(address, reg, gqr, single) {
        RegionStore::Continue
    } else {
        RegionStore::Fallback
    };
    let ok = result != RegionStore::Fallback;
    machine.arm_locked_cache(address);
    if let Some(jit) = machine.jit.as_deref_mut() {
        if ok {
            jit.stats.op_psq_ok += 1;
        } else {
            jit.stats.op_psq_abort += 1;
        }
    }
    store_result(result)
}

/// Semantics-preserving exact evaluator helper for `Op::Float` (scalar FP, paired-single, FPSCR).
/// Returns `1` on success, `0` to abort cleanly with architectural CPU state unmodified.
/// `mtmsr` at the end of a block, as translated code does it (`Machine::fast_mtmsr_ee`): only
/// when the write changes nothing but `MSR[EE]` and no interrupt, event or decrementer underflow
/// is due, so it needs no service; the block then exits to the next instruction. Otherwise the
/// block aborts before the `mtmsr` and the evaluator runs it with its full finishing step.
///
/// `executed_total` counts the chain's instructions including this `mtmsr`. Returns `0` when
/// refused, else `(back_insns + 1) << 1 | changed`: the new limit for unserviced backward links,
/// which the write may have lowered to the decrementer's next underflow, and whether the MSR
/// changed, which restarts the service interval as the evaluator's service would.
extern "C" fn jit_mtmsr(machine: &mut Machine, executed_total: u64, value: u32) -> u64 {
    let executed_total = u32::try_from(executed_total).unwrap_or(u32::MAX);
    let old_msr = machine.cpu.msr;
    if !machine.fast_mtmsr_ee(executed_total, value & ppc::MSR_MASK) {
        if let Some(jit) = machine.jit.as_deref_mut() {
            jit.stats.op_mtmsr_refused += 1;
        }
        return 0;
    }
    if let Some(jit) = machine.jit.as_deref_mut() {
        jit.stats.op_mtmsr_ok += 1;
    }
    // The same limit `run_jit` computes for a chain; the chain has not advanced `time` yet.
    let cost = u64::from(machine.config.cycles_per_instruction);
    let back_insns = if machine.dsp_dirty.is_some() || machine.back_limit <= machine.time {
        0
    } else if cost == 1 {
        machine.back_limit - 1 - machine.time
    } else {
        (machine.back_limit - 1 - machine.time) / cost
    };
    pack_mtmsr(back_insns, machine.cpu.msr != old_msr)
}

/// `jit_mtmsr`'s result for an accepted write, with the limit kept below where the packing
/// would overflow (no run reaches it; it only bounds the encoding).
pub(super) fn pack_mtmsr(back_insns: u64, changed: bool) -> u64 {
    ((back_insns.min((u64::MAX >> 1) - 1) + 1) << 1) | u64::from(changed)
}

extern "C" fn jit_float_op(machine: &mut Machine, packed: u64) -> u32 {
    overwrite_vectors();
    let ins = unpack_float(packed);
    if machine.cpu.msr & MSR_FP == 0 {
        if let Some(jit) = machine.jit.as_deref_mut() {
            jit.stats.op_float_abort += 1;
        }
        return 0;
    }
    if ins.precision == Precision::Pair && !machine.cpu.paired_instructions_enabled() {
        if let Some(jit) = machine.jit.as_deref_mut() {
            jit.stats.op_float_abort += 1;
        }
        return 0;
    }
    // Snapshot state that an enabled FP exception could partially update before returning `Err`.
    let old_fpscr = machine.cpu.fpscr;
    let old_cr = machine.cpu.cr;
    let dst_idx = usize::from(ins.dst & 31);
    let old_fpr_dst = machine.cpu.fpr[dst_idx];
    let ok = match ppc::float::evaluate(&mut machine.cpu, ins) {
        Ok(()) => {
            if cfg!(feature = "fast-float") {
                machine.float_counts.not_translated += 1;
            }
            true
        }
        Err(_) => {
            machine.cpu.fpscr = old_fpscr;
            machine.cpu.cr = old_cr;
            machine.cpu.fpr[dst_idx] = old_fpr_dst;
            false
        }
    };
    if let Some(jit) = machine.jit.as_deref_mut() {
        if ok {
            jit.stats.op_float_ok += 1;
        } else {
            jit.stats.op_float_abort += 1;
        }
    }
    u32::from(ok)
}

/// Data-cache helper (`dcbf`/`dcbst`/`dcbi`/`dcbz`/`dcbz_l`) called from JIT code.
/// Returns `1` on success, `0` to abort cleanly back to the evaluator on fault/privilege error.
extern "C" fn jit_cache_op(machine: &mut Machine, address: u32, kind: u32) -> u32 {
    overwrite_vectors();
    let ok = match kind {
        0 => ppc::check_cache_translation(machine, address, false).is_ok(),
        1 => ppc::check_cache_translation(machine, address, true).is_ok(),
        2 => {
            machine.cpu.msr & MSR_PR == 0
                && ppc::check_cache_translation(machine, address, true).is_ok()
        }
        3 => ppc::zero_cache_line(machine, address, false).is_ok(),
        4 => ppc::zero_cache_line(machine, address, true).is_ok(),
        _ => false,
    };
    if let Some(jit) = machine.jit.as_deref_mut() {
        if ok {
            jit.stats.op_cache_ok += 1;
        } else {
            jit.stats.op_cache_abort += 1;
        }
    }
    u32::from(ok)
}

/// Exact guest time-base read (`mftb`/`mftbu`) accounting for uncommitted chain instructions.
extern "C" fn jit_read_tb(machine: &mut Machine, executed: u64, upper: u32) -> u32 {
    if let Some(jit) = machine.jit.as_deref_mut() {
        jit.stats.op_tb_reads += 1;
    }
    let tb = machine.region_time_base(executed as u32);
    if upper != 0 {
        (tb >> 32) as u32
    } else {
        tb as u32
    }
}
