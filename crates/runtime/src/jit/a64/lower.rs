//! aarch64 lowering of PowerPC `Op` basic blocks, shared chain trampoline, and link patching.
//!
//! Hot-path callee-saved register pins (loaded once per `run_jit` chain by `emit_trampoline`,
//! preserved across all linked blocks and `extern "C"` helper calls):
//! - `x19`: `machine: *mut Machine` (also `&mut Machine.cpu`, since `offset_of!(Machine, cpu) == 0`)
//! - `x20`: `mem1: *mut u8`
//! - `x21`: `watched1: *const u64`
//! - `w22`: `mem_mask` (`fast_mem_mask`; bit 1 stays set even when `dsp_dirty` is active)
//! - `x23`: `dsp_dirty_mem1: *mut u64` (null when `dsp_dirty` is inactive; inline MEM1 store path
//!   marks 4 KiB dirty pages directly into this bitmap when non-null)
//! - `x24`: `executed: u64` (guest instructions retired so far in this chain)
//! - `w25`: `interval: u32` (`0..=2048`)
//! - `x26`: `admit_insns: u64` (max `executed + next_len` before deadline/hardware_due)
//! - `x27`: `back_insns: u64` (max `executed` for non-serviced backward edges; `0` if service needed)
//! - `x28`: `ctx: *mut ChainCtx`
//!
//! Block-local GPR forwarding keeps up to 8 hot guest GPRs in caller-saved `x8..=x15` with LRU
//! eviction, flushing dirty entries before every block exit, mid-block abort, or GPR-observing
//! helper call, and preserving live slots across cold memory helpers.

use super::enc::{
    Assembler, Cond, Label, SP, Shift, X0, X1, X2, X3, X4, X5, X6, X7, X8, X9, X10, X11, X12, X13,
    X14, X15, X16, X17, X19, X20, X21, X22, X23, X24, X25, X26, X27, X28, X29, X30, ZR, encode_b26,
    encode_bitmask32,
};
use crate::jit::helpers::{
    ABORTED, ChainCtx, CompiledCode, CompiledInsn, Helpers, LEFT, LinkSlotDesc,
    NATIVE_DISPATCH_BITS, pack_float,
};
use crate::page_table::{DIRECT_INDEX_BITS, DIRECT_SHIFT, DirectPage, Tlb};
use crate::{Machine, ppc, region_abi};
use ppc::{
    Address, Alu, Assign, Branch, Cache, Float, Op, Special, Target, Transfer, TransferKind, Value,
    XER_CA, XER_WRITE_MASK,
};
use std::mem::offset_of;

mod elsewhere;
mod float;
mod float_memory;

pub(crate) use elsewhere::Elsewhere;

const M_REG: u8 = X19;
const MEM1_REG: u8 = X20;
const WATCH_REG: u8 = X21;
const MASK_REG: u8 = X22;
const DSP_REG: u8 = X23;
const EXEC_REG: u8 = X24;
const INTV_REG: u8 = X25;
const ADMIT_REG: u8 = X26;
const BACK_REG: u8 = X27;
const CTX_REG: u8 = X28;

// Caller-saved scratch temporaries.
const T0: u8 = X0;
const T1: u8 = X1;
const T2: u8 = X2;
const T3: u8 = X3;
const T4: u8 = X4;
const T5: u8 = X5;
const T6: u8 = X6;
const T7: u8 = X7;
const T8: u8 = X17;

// 8-slot block-local guest GPR cache (disjoint from T0..=T8, X16, and X19..=X28).
const CACHE_REGS: [u8; 8] = [X8, X9, X10, X11, X12, X13, X14, X15];

/// An address no block has: it is not aligned.
const NO_BLOCK: u32 = 1;

const FORWARD_LINK_WORDS: usize = 6;
const BACKWARD_LINK_WORDS: usize = 9;

#[inline]
const fn ctx_off_machine() -> u32 {
    offset_of!(ChainCtx, machine) as u32
}
#[inline]
const fn ctx_off_mem1() -> u32 {
    offset_of!(ChainCtx, mem1) as u32
}
#[inline]
const fn ctx_off_watched1() -> u32 {
    offset_of!(ChainCtx, watched1) as u32
}
#[inline]
const fn ctx_off_dsp_dirty() -> u32 {
    offset_of!(ChainCtx, dsp_dirty_mem1) as u32
}
#[inline]
const fn ctx_off_dispatch_table() -> u32 {
    offset_of!(ChainCtx, dispatch_table) as u32
}
#[inline]
const fn ctx_off_admit_insns() -> u32 {
    offset_of!(ChainCtx, admit_insns) as u32
}
#[inline]
const fn ctx_off_back_insns() -> u32 {
    offset_of!(ChainCtx, back_insns) as u32
}
#[inline]
const fn ctx_off_executed() -> u32 {
    offset_of!(ChainCtx, executed) as u32
}
#[inline]
const fn ctx_off_scalar_loads() -> u32 {
    offset_of!(ChainCtx, scalar_loads) as u32
}
#[inline]
const fn ctx_off_scalar_stores() -> u32 {
    offset_of!(ChainCtx, scalar_stores) as u32
}
#[inline]
const fn ctx_off_indirect_hits() -> u32 {
    offset_of!(ChainCtx, indirect_hits) as u32
}
#[inline]
const fn ctx_off_mtmsr_inline() -> u32 {
    offset_of!(ChainCtx, mtmsr_inline) as u32
}
#[inline]
const fn ctx_off_pinned_loop_iters() -> u32 {
    offset_of!(ChainCtx, pinned_loop_iters) as u32
}
#[inline]
const fn ctx_off_retire_buckets() -> u32 {
    offset_of!(ChainCtx, retire_buckets) as u32
}
#[inline]
const fn ctx_off_mem_mask() -> u32 {
    offset_of!(ChainCtx, mem_mask) as u32
}
#[inline]
const fn ctx_off_mtmsr_quiet() -> u32 {
    offset_of!(ChainCtx, mtmsr_quiet) as u32
}
#[inline]
const fn ctx_off_interval() -> u32 {
    offset_of!(ChainCtx, interval) as u32
}
#[inline]
const fn ctx_off_last_pc() -> u32 {
    offset_of!(ChainCtx, last_pc) as u32
}
#[inline]
const fn ctx_off_exit_block_ea() -> u32 {
    offset_of!(ChainCtx, exit_block_ea) as u32
}
#[inline]
const fn ctx_off_aborted() -> u32 {
    offset_of!(ChainCtx, aborted) as u32
}
#[inline]
const fn ctx_off_abort_completed() -> u32 {
    offset_of!(ChainCtx, abort_completed) as u32
}

#[inline]
const fn retire_bucket(completed: u32) -> u32 {
    match completed {
        0 => 0,
        1 => 1,
        2..=3 => 2,
        4..=7 => 3,
        8..=15 => 4,
        _ => 5,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CrLiveness {
    /// Architectural CR field must be materialized immediately.
    Live,
    /// CR field is overwritten before any read, side exit, or abort: elide completely.
    Dead,
    /// CR field is overwritten on the hot path before any non-fused read/abort, and NZCV stays
    /// intact across all intervening side exits so only taken side exits materialize it.
    DeferredToSideExits,
}

/// Analyze whether CR `field` (`0..=7`) written at `insns[index]` (with NZCV signedness `signed`)
/// must be materialized immediately, can be elided completely, or can be deferred to taken
/// side exits of a superblock.
fn cr_liveness_after(insns: &[CompiledInsn], index: usize, field: u8, signed: bool) -> CrLiveness {
    let mut saw_side_exit = false;
    let mut nzcv_intact = true;
    for (j, insn) in insns.iter().enumerate().skip(index + 1) {
        let is_last = j + 1 == insns.len();
        match insn.op {
            // Full-field overwrites that do not read `field` kill the prior value on the hot path.
            Op::Compare { field: f, .. } if f == field => {
                return if saw_side_exit {
                    CrLiveness::DeferredToSideExits
                } else {
                    CrLiveness::Dead
                };
            }
            Op::Assign(a) if a.record && field == 0 => {
                return if saw_side_exit {
                    CrLiveness::DeferredToSideExits
                } else {
                    CrLiveness::Dead
                };
            }
            Op::Rotate { record: true, .. } if field == 0 => {
                return if saw_side_exit {
                    CrLiveness::DeferredToSideExits
                } else {
                    CrLiveness::Dead
                };
            }
            Op::CrField { dst, src } if dst == field && src != field => {
                return if saw_side_exit {
                    CrLiveness::DeferredToSideExits
                } else {
                    CrLiveness::Dead
                };
            }
            Op::Special {
                special: Special::CrMask(mask),
                ..
            } if mask & (0x80 >> field) != 0 => {
                return if saw_side_exit {
                    CrLiveness::DeferredToSideExits
                } else {
                    CrLiveness::Dead
                };
            }
            Op::Special {
                special: Special::XerToCr(f),
                ..
            } if f == field => {
                return if saw_side_exit {
                    CrLiveness::DeferredToSideExits
                } else {
                    CrLiveness::Dead
                };
            }
            // Any abortable or helper-calling op makes architectural CR observable.
            Op::Memory(_) | Op::Float(_) => return CrLiveness::Live,
            Op::Cache { kind, .. } if !matches!(kind, Cache::Touch) => return CrLiveness::Live,
            Op::Special {
                special:
                    Special::Msr
                    | Special::Cr
                    | Special::Spr(18 | 19 | 26 | 27 | 268 | 269 | 272..=275 | 912..=919),
                ..
            } => return CrLiveness::Live,
            // Any read or partial update of `field` requires the prior value.
            Op::CrBit { dst, a, b, .. } if dst / 4 == field || a / 4 == field || b / 4 == field => {
                return CrLiveness::Live;
            }
            Op::CrField { src, .. } if src == field => return CrLiveness::Live,
            // Branches: terminating branch exits (live); interior unconditional forward branch is
            // straight-line; interior conditional branch is a side exit that can materialize CR
            // from live NZCV if `nzcv_intact` and (if reading `field`) fusible.
            Op::Branch(b) => {
                if is_last {
                    return CrLiveness::Live;
                }
                let check_ctr = b.options & 4 == 0;
                let check_cr = b.options & 16 == 0;
                if check_ctr || check_cr {
                    if !nzcv_intact {
                        return CrLiveness::Live;
                    }
                    if check_cr
                        && (b.condition >> 2) == field
                        && nzcv_not_taken_cond(b.condition & 3, signed, (b.options & 8) != 0)
                            .is_none()
                    {
                        return CrLiveness::Live;
                    }
                    saw_side_exit = true;
                }
            }
            // Ops that clobber host NZCV or modify `XER[SO]` prevent deferring across later exits.
            Op::Compare { .. } => {
                nzcv_intact = false;
            }
            Op::Assign(a)
                if a.carry_in
                    || a.carry_out
                    || a.overflow
                    || a.record
                    || matches!(a.op, Alu::Div | Alu::DivUnsigned) =>
            {
                nzcv_intact = false;
            }
            Op::Rotate { record: true, .. } => {
                nzcv_intact = false;
            }
            Op::Special {
                special: Special::Spr(1),
                write: true,
                ..
            }
            | Op::Special {
                special: Special::XerToCr(_),
                ..
            } => {
                nzcv_intact = false;
            }
            _ => {}
        }
    }
    CrLiveness::Live
}

/// Collect all distinct guest GPRs touched (`all`) and written (`written`) across `insns`.
fn collect_block_gprs(insns: &[CompiledInsn]) -> (Vec<u8>, Vec<u8>) {
    fn note_read(all: &mut Vec<u8>, r: u8) {
        if !all.contains(&r) {
            all.push(r);
        }
    }
    fn note_write(all: &mut Vec<u8>, written: &mut Vec<u8>, r: u8) {
        if !all.contains(&r) {
            all.push(r);
        }
        if !written.contains(&r) {
            written.push(r);
        }
    }
    fn note_val(all: &mut Vec<u8>, v: Value) {
        if let Value::Reg(r) = v {
            note_read(all, r);
        }
    }

    let mut all = Vec::with_capacity(16);
    let mut written = Vec::with_capacity(16);
    for insn in insns {
        match insn.op {
            Op::Assign(a) => {
                note_val(&mut all, a.a);
                note_val(&mut all, a.b);
                note_write(&mut all, &mut written, a.dst);
            }
            Op::Compare { a, b, .. } => {
                note_val(&mut all, a);
                note_val(&mut all, b);
            }
            Op::Rotate {
                dst,
                src,
                shift,
                insert,
                ..
            } => {
                note_read(&mut all, src);
                note_val(&mut all, shift);
                if insert {
                    note_read(&mut all, dst);
                }
                note_write(&mut all, &mut written, dst);
            }
            Op::Memory(t) => {
                if let Some(base) = t.address.base {
                    note_read(&mut all, base);
                }
                note_val(&mut all, t.address.offset);
                let is_scalar = matches!(
                    t.kind,
                    TransferKind::Unsigned(1 | 2 | 4)
                        | TransferKind::SignedHalf
                        | TransferKind::Reverse(2 | 4)
                );
                if is_scalar {
                    if t.store {
                        note_read(&mut all, t.register);
                    } else {
                        note_write(&mut all, &mut written, t.register);
                    }
                }
                if t.update
                    && let Some(base) = t.address.base
                {
                    note_write(&mut all, &mut written, base);
                }
            }
            Op::Cache { address, .. } => {
                if let Some(base) = address.base {
                    note_read(&mut all, base);
                }
                note_val(&mut all, address.offset);
            }
            Op::Special {
                reg,
                special,
                write,
            } => match special {
                Special::XerToCr(_) => {}
                Special::Cr => note_write(&mut all, &mut written, reg),
                Special::CrMask(_) => note_read(&mut all, reg),
                Special::Msr | Special::Spr(_) => {
                    if write {
                        note_read(&mut all, reg);
                    } else {
                        note_write(&mut all, &mut written, reg);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    (all, written)
}

/// Static target address of a direct branch, or `None` for indirect branches (`blr`/`bctr`).
#[inline]
const fn branch_static_target(b: Branch, pc: u32) -> Option<u32> {
    match b.target {
        Target::Relative(delta) => Some(pc.wrapping_add_signed(delta)),
        Target::Absolute(address) => Some(address),
        Target::Link | Target::Count => None,
    }
}

/// Map a PowerPC CR bit (`0=LT, 1=GT, 2=EQ`), signedness, and polarity (`branch_if_one`)
/// to the aarch64 condition code for jumping to `not_taken`.
#[inline]
const fn nzcv_not_taken_cond(bit_in_field: u8, signed: bool, branch_if_one: bool) -> Option<Cond> {
    let (taken, not_taken) = match (bit_in_field, signed) {
        (0, true) => (Cond::Lt, Cond::Ge),
        (0, false) => (Cond::Cc, Cond::Cs),
        (1, true) => (Cond::Gt, Cond::Le),
        (1, false) => (Cond::Hi, Cond::Ls),
        (2, _) => (Cond::Eq, Cond::Ne),
        _ => return None,
    };
    Some(if branch_if_one { not_taken } else { taken })
}

/// Emit the shared entry trampoline matching `helpers::TrampolineFn`.
///
/// `x0 = ctx: *mut ChainCtx`, `x1 = entry: *const u8`. The routines for accesses outside MEM1
/// follow it.
pub(crate) fn emit_trampoline() -> (Vec<u8>, Elsewhere) {
    let mut a = Assembler::new();
    a.stp64_pre(X29, X30, SP, -96);
    a.stp64_off(X19, X20, SP, 16);
    a.stp64_off(X21, X22, SP, 32);
    a.stp64_off(X23, X24, SP, 48);
    a.stp64_off(X25, X26, SP, 64);
    a.stp64_off(X27, X28, SP, 80);

    a.mov64(CTX_REG, X0);
    a.mov64(X16, X1);
    a.ldr64_uoff(M_REG, CTX_REG, ctx_off_machine());
    a.ldr64_uoff(MEM1_REG, CTX_REG, ctx_off_mem1());
    a.ldr64_uoff(WATCH_REG, CTX_REG, ctx_off_watched1());
    a.ldr64_uoff(DSP_REG, CTX_REG, ctx_off_dsp_dirty());
    a.ldr64_uoff(EXEC_REG, CTX_REG, ctx_off_executed());
    a.ldr64_uoff(ADMIT_REG, CTX_REG, ctx_off_admit_insns());
    a.ldr64_uoff(BACK_REG, CTX_REG, ctx_off_back_insns());
    a.ldr32_uoff(MASK_REG, CTX_REG, ctx_off_mem_mask());
    a.ldr32_uoff(INTV_REG, CTX_REG, ctx_off_interval());

    a.blr(X16);

    a.str64_uoff(EXEC_REG, CTX_REG, ctx_off_executed());
    a.str32_uoff(INTV_REG, CTX_REG, ctx_off_interval());

    a.ldp64_off(X27, X28, SP, 80);
    a.ldp64_off(X25, X26, SP, 64);
    a.ldp64_off(X23, X24, SP, 48);
    a.ldp64_off(X21, X22, SP, 32);
    a.ldp64_off(X19, X20, SP, 16);
    a.ldp64_post(X29, X30, SP, 96);
    a.ret();
    let elsewhere = elsewhere::emit(&mut a, &region_abi::layout());
    (a.finish_bytes(), elsewhere)
}

/// Encode patched machine-code bytes for linking a direct exit slot to `target_addr` (length
/// `target_len`). Returns `None` if `target_addr` is outside PC-relative `B` range (`±128 MiB`).
pub(crate) fn encode_link_patch(
    slot: &LinkSlotDesc,
    slot_addr: usize,
    target_addr: usize,
    target_len: u16,
) -> Option<Vec<u8>> {
    let target_len_u32 = u32::from(target_len);
    debug_assert!((1..=64).contains(&target_len_u32));
    let slot_words = if slot.backward {
        BACKWARD_LINK_WORDS
    } else {
        FORWARD_LINK_WORDS
    };
    let branch_addr = slot_addr + (slot_words - 1) * 4;
    let delta_bytes = target_addr.wrapping_sub(branch_addr) as isize;
    if delta_bytes & 3 != 0 {
        return None;
    }
    let delta_words = delta_bytes >> 2;
    encode_b26(delta_words)?;

    let mut a = Assembler::new();
    if slot.backward {
        a.cmp64(EXEC_REG, BACK_REG);
        a.b_cond_rel_words(Cond::Hi, 8);
        a.add64_imm(T0, EXEC_REG, target_len_u32);
        a.cmp64(T0, ADMIT_REG);
        a.b_cond_rel_words(Cond::Hi, 5);
        a.cmp32_imm(INTV_REG, 2048);
        a.b_cond_rel_words(Cond::Cs, 3);
        a.movz32(INTV_REG, 0, 0);
        a.b_rel_words(delta_words);
    } else {
        a.add64_imm(T0, EXEC_REG, target_len_u32);
        a.cmp64(T0, ADMIT_REG);
        a.b_cond_rel_words(Cond::Hi, 4);
        a.cmp32_imm(INTV_REG, 2048 - target_len_u32);
        a.b_cond_rel_words(Cond::Hi, 2);
        a.b_rel_words(delta_words);
    }
    let bytes = a.finish_bytes();
    debug_assert_eq!(bytes.len(), slot.unlinked_bytes.len());
    Some(bytes)
}

#[derive(Clone, Copy)]
struct GprSlot {
    guest: u8,
    dirty: bool,
    last_use: u32,
}

struct GprCache {
    slots: [Option<GprSlot>; 8],
    clock: u32,
}

impl GprCache {
    fn new() -> Self {
        Self {
            slots: [None; 8],
            clock: 0,
        }
    }

    fn live_regs(&self) -> Vec<u8> {
        let mut regs = Vec::with_capacity(8);
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.is_some() {
                regs.push(CACHE_REGS[i]);
            }
        }
        regs
    }

    fn dirty_snapshot(&self) -> Vec<(u8, u8)> {
        let mut dirty = Vec::with_capacity(8);
        for (i, slot) in self.slots.iter().enumerate() {
            if let Some(s) = slot
                && s.dirty
            {
                dirty.push((s.guest, CACHE_REGS[i]));
            }
        }
        dirty
    }
}

/// Out-of-line slow stub deferred until after the hot path of the block.
enum ColdStub {
    LoadSlow {
        label: Label,
        /// Past the page lookup, straight to the helper.
        call: Label,
        /// The direct access, with the MEM1 offset in `T6`.
        direct: Label,
        /// The load alone, from `T6` bytes past the start of MEM1 in host memory.
        plain: Label,
        resume: Label,
        abort: Label,
        width: u8,
        reverse: bool,
        live_regs: Vec<u8>,
    },
    StoreSlow {
        label: Label,
        direct: Label,
        resume: Label,
        abort: Label,
        leave: Label,
        completed: u32,
        width: u8,
        reverse: bool,
        val_reg: u8,
        live_regs: Vec<u8>,
    },
    StoreHook {
        label: Label,
        resume: Label,
        width: u8,
        /// The float constants are in use, and the call loses them.
        constants: bool,
        live_regs: Vec<u8>,
    },
    DspDirty {
        label: Label,
        resume: Label,
        width: u8,
    },
    MtmsrHelper {
        label: Label,
        resume: Label,
        abort: Label,
        src_reg: u8,
        completed: u32,
        live_regs: Vec<u8>,
    },
    SideExit {
        label: Label,
        branch_pc: u32,
        completed: u32,
        prefix_loads: u32,
        prefix_stores: u32,
        target: Option<u32>,
        dirty_gprs: Vec<(u8, u8)>,
        deferred_cr: Option<(u8, bool)>,
    },
    Abort {
        label: Label,
        pc: u32,
        completed: u32,
        dirty_gprs: Vec<(u8, u8)>,
    },
    /// The chain ends after the store at `pc`, whose helper has done all but the update of
    /// `base` to the address in `T4`.
    Leave {
        label: Label,
        pc: u32,
        completed: u32,
        base: Option<u8>,
        dirty_gprs: Vec<(u8, u8)>,
    },
    FloatExact(float::FloatExact),
    FloatCall(float::FloatCall),
    FloatMemory(float_memory::FloatMemory),
}

/// Compile a basic block or linear superblock of supported PowerPC `CompiledInsn`s starting at
/// `insns[0].pc` into aarch64 machine code bytes plus patchable direct-exit descriptors.
/// Interior branches may only be unconditional direct forward branches (whose target is the next
/// instruction in `insns`) or conditional branches (whose fallthrough `pc + 4` is the next
/// instruction in `insns`).
///
/// With `page_lookup`, scalar accesses outside the BAT-mapped MEM1 look for their page in
/// `Tlb::direct` before they call a helper; the helpers handle such an access either way.
///
/// With `code_page` (see `page_table::code_page`), a check that the page table still maps the
/// block's page to the frame it was compiled from comes before the block's entry.
pub(crate) fn compile_block(
    insns: &[CompiledInsn],
    lay: &region_abi::Layout,
    helpers: &Helpers,
    elsewhere: &Elsewhere,
    page_lookup: bool,
    code_page: Option<(usize, u32)>,
    gqrs: &[u32; 8],
) -> CompiledCode {
    assert!(!insns.is_empty());
    assert_eq!(lay.cpu, 0, "Machine.cpu must sit at offset 0");

    let start_pc = insns[0].pc;
    let last_pc = insns[insns.len() - 1].pc;
    let mut scalar_loads = 0u32;
    let mut scalar_stores = 0u32;
    let mut has_multiple = false;
    let mut superblock = false;
    for (idx, insn) in insns.iter().enumerate() {
        if idx + 1 < insns.len() && matches!(insn.op, Op::Branch(_)) {
            superblock = true;
        }
        if let Op::Memory(transfer) = insn.op {
            if matches!(transfer.kind, TransferKind::Multiple) {
                has_multiple = true;
            } else if matches!(
                transfer.kind,
                TransferKind::Unsigned(1 | 2 | 4)
                    | TransferKind::SignedHalf
                    | TransferKind::Reverse(2 | 4)
            ) {
                if transfer.store {
                    scalar_stores += 1;
                } else {
                    scalar_loads += 1;
                }
            }
        }
    }

    let can_pin_self_loop = !has_multiple
        && matches!(insns[insns.len() - 1].op, Op::Branch(b) if branch_static_target(b, last_pc) == Some(start_pc));

    let mut c = Lowerer {
        a: Assembler::new(),
        lay: *lay,
        helpers: *helpers,
        elsewhere: *elsewhere,
        page_lookup,
        start_pc,
        block_len: insns.len() as u32,
        scalar_loads,
        scalar_stores,
        gpr: GprCache::new(),
        pinned_loop: None,
        nzcv_cr: None,
        deferred_cr: None,
        float_ready: false,
        float_on: false,
        pairs_on: false,
        gqrs: *gqrs,
        float_constants: false,
        fused_branches: 0,
        dead_cr_elided: 0,
        side_exits: 0,
        exits: Vec::new(),
        stubs: Vec::new(),
    };

    let code_page = code_page.map(|slot| (slot, c.a.label()));
    if let Some(((slot, value), miss)) = code_page {
        c.a.load_u64_offset(T0, M_REG, offset_of!(Machine, tlb) as u32, T1);
        c.a.ldr32_uoff(T0, T0, (offset_of!(Tlb, code_pages) + slot) as u32);
        c.a.mov_imm32(T1, value);
        c.a.cmp32(T0, T1);
        c.a.b_cond(Cond::Ne, miss);
    }
    let entry_offset = c.a.pos() * 4;

    // If this is a self-looping block/superblock touching `<= 8` GPRs with no `lmw`/`stmw`,
    // pre-load all touched GPRs once in the external entry prologue and keep them resident across
    // back-edge iterations without flushing or reloading on the loop edge.
    if can_pin_self_loop {
        let (all_gprs, written_gprs) = collect_block_gprs(insns);
        if !all_gprs.is_empty() && all_gprs.len() <= CACHE_REGS.len() {
            for (i, &guest) in all_gprs.iter().enumerate() {
                c.a.ldr32_uoff(CACHE_REGS[i], M_REG, c.gpr_off(guest));
                c.gpr.slots[i] = Some(GprSlot {
                    guest,
                    dirty: written_gprs.contains(&guest),
                    last_use: 0,
                });
            }
            let loop_body = c.a.label();
            c.a.bind(loop_body);
            c.pinned_loop = Some(loop_body);
        }
    }

    let mut ends_with_branch = false;
    let mut running_loads = 0u32;
    let mut running_stores = 0u32;
    for (index, insn) in insns.iter().enumerate() {
        let pc = insn.pc;
        let is_last = index + 1 == insns.len();
        match insn.op {
            // These may call a helper, which keeps no vector register.
            Op::Memory(Transfer {
                kind:
                    TransferKind::Float(_) | TransferKind::FloatInteger | TransferKind::Quantized { .. },
                ..
            }) => {}
            Op::Memory(_) | Op::Cache { .. } => c.float_constants = false,
            Op::Special { special, write, .. } => {
                c.float_constants = false;
                if write && !matches!(special, Special::Spr(1 | 8 | 9) | Special::CrMask(_)) {
                    c.float_ready = false;
                    c.float_on = false;
                    c.pairs_on = false;
                }
            }
            _ => {}
        }
        match insn.op {
            Op::Noop { supervisor: false } | Op::InstructionSync => {}
            Op::Assign(assign) => c.emit_assign(assign, insns, index),
            Op::Compare {
                field,
                a,
                b,
                signed,
            } => c.emit_compare(field, a, b, signed, insns, index),
            Op::Rotate {
                dst,
                src,
                shift,
                mask,
                insert,
                record,
            } => c.emit_rotate(dst, src, shift, mask, insert, record, insns, index),
            Op::CrBit { dst, a, b, table } => c.emit_cr_bit(dst, a, b, table),
            Op::CrField { dst, src } => c.emit_cr_field(dst, src),
            Op::Special {
                reg,
                special: Special::Msr,
                write: true,
            } => {
                c.emit_mtmsr(reg, pc, index as u32);
            }
            Op::Special {
                reg,
                special,
                write,
            } => c.emit_special(reg, special, write, pc, index as u32),
            Op::Memory(transfer) => {
                c.emit_memory(transfer, pc, index as u32);
                if matches!(
                    transfer.kind,
                    TransferKind::Unsigned(1 | 2 | 4)
                        | TransferKind::SignedHalf
                        | TransferKind::Reverse(2 | 4)
                ) {
                    if transfer.store {
                        running_stores += 1;
                    } else {
                        running_loads += 1;
                    }
                }
            }
            Op::Float(f) => c.emit_float_op(f, insns, index, running_loads, running_stores),
            Op::Cache { kind, address } => c.emit_cache(kind, address, pc, index as u32),
            Op::Branch(branch) => {
                if is_last {
                    c.emit_branch(branch, pc);
                    ends_with_branch = true;
                } else {
                    c.emit_interior_branch(
                        branch,
                        pc,
                        insns[index + 1].pc,
                        (index + 1) as u32,
                        running_loads,
                        running_stores,
                    );
                }
            }
            _ => unreachable!("unsupported op passed to a64::compile_block"),
        }
    }

    if !ends_with_branch {
        debug_assert!(c.deferred_cr.is_none());
        let next_pc = last_pc.wrapping_add(4);
        c.gpr_flush_all();
        c.emit_block_commit();
        c.emit_direct_exit_at(next_pc, last_pc);
    }

    c.emit_cold_stubs();
    if let Some((_, miss)) = code_page {
        c.a.bind(miss);
        c.emit_code_page_miss();
    }
    let mut exits = c.exits;
    for exit in &mut exits {
        exit.slot_offset -= entry_offset;
    }
    let fused_branches = c.fused_branches;
    let dead_cr_elided = c.dead_cr_elided;
    let side_exits = c.side_exits;
    let pinned_loop = c.pinned_loop.is_some();
    let bytes = c.a.finish_bytes();
    CompiledCode {
        bytes,
        entry_offset,
        exits,
        fused_branches,
        dead_cr_elided,
        side_exits,
        superblock,
        pinned_loop,
    }
}

struct Lowerer {
    a: Assembler,
    lay: region_abi::Layout,
    helpers: Helpers,
    elsewhere: Elsewhere,
    page_lookup: bool,
    start_pc: u32,
    block_len: u32,
    scalar_loads: u32,
    scalar_stores: u32,
    gpr: GprCache,
    /// When `Some(loop_body)`, all GPRs touched by this self-loop are pinned in `CACHE_REGS`.
    pinned_loop: Option<Label>,
    /// When `Some((field, signed))`, host NZCV currently reflects the comparison that wrote
    /// CR `field` and has not been clobbered by any subsequent instruction.
    nzcv_cr: Option<(u8, bool)>,
    /// When `Some((field, signed))`, `field` was elided on the hot path because it is overwritten
    /// later, so any taken side exit while NZCV is intact must materialize it first.
    deferred_cr: Option<(u8, bool)>,
    /// FP and paired singles are on, and FPSCR is as the inline float operations need it.
    float_ready: bool,
    /// FP is on, and paired singles are.
    float_on: bool,
    pairs_on: bool,
    /// The quantization registers when the block was compiled; its accesses check them.
    gqrs: [u32; 8],
    /// The inline float operations' constants are in their registers.
    float_constants: bool,
    fused_branches: u32,
    dead_cr_elided: u32,
    side_exits: u32,
    exits: Vec<LinkSlotDesc>,
    stubs: Vec<ColdStub>,
}

impl Lowerer {
    #[inline]
    fn gpr_off(&self, reg: u8) -> u32 {
        self.lay.gpr + u32::from(reg) * 4
    }

    fn alloc_gpr_slot(&mut self) -> usize {
        if let Some(idx) = self.gpr.slots.iter().position(Option::is_none) {
            return idx;
        }
        // Pure LRU eviction across all 8 slots: guarantees operands of the current instruction
        // (which hold the highest `last_use` timestamps) can never be evicted while live, and
        // keeps hot read-only base pointers resident.
        let mut victim_idx = 0usize;
        let mut oldest_use = u32::MAX;
        for (i, slot) in self.gpr.slots.iter().enumerate() {
            let s = slot.expect("all slots occupied");
            if s.last_use < oldest_use {
                oldest_use = s.last_use;
                victim_idx = i;
            }
        }
        let victim = self.gpr.slots[victim_idx].expect("victim occupied");
        if victim.dirty {
            self.a
                .str32_uoff(CACHE_REGS[victim_idx], M_REG, self.gpr_off(victim.guest));
        }
        victim_idx
    }

    /// Return a host register holding guest GPR `guest` (from cache or loaded into an LRU slot).
    /// Preserves NZCV flags.
    fn gpr_read(&mut self, guest: u8) -> u8 {
        self.gpr.clock = self.gpr.clock.wrapping_add(1);
        let ts = self.gpr.clock;
        for (i, slot) in self.gpr.slots.iter_mut().enumerate() {
            if let Some(s) = slot
                && s.guest == guest
            {
                s.last_use = ts;
                return CACHE_REGS[i];
            }
        }
        let idx = self.alloc_gpr_slot();
        self.a
            .ldr32_uoff(CACHE_REGS[idx], M_REG, self.gpr_off(guest));
        self.gpr.slots[idx] = Some(GprSlot {
            guest,
            dirty: false,
            last_use: ts,
        });
        CACHE_REGS[idx]
    }

    /// Allocate (or reuse) a cache slot for writing guest GPR `guest` without loading its old value.
    /// Marks the slot dirty and preserves NZCV flags.
    fn gpr_write_reg(&mut self, guest: u8) -> u8 {
        self.gpr.clock = self.gpr.clock.wrapping_add(1);
        let ts = self.gpr.clock;
        for (i, slot) in self.gpr.slots.iter_mut().enumerate() {
            if let Some(s) = slot
                && s.guest == guest
            {
                s.dirty = true;
                s.last_use = ts;
                return CACHE_REGS[i];
            }
        }
        let idx = self.alloc_gpr_slot();
        self.gpr.slots[idx] = Some(GprSlot {
            guest,
            dirty: true,
            last_use: ts,
        });
        CACHE_REGS[idx]
    }

    /// Write `src_host` into guest GPR `guest`'s cached host register, returning that host reg.
    fn gpr_store_from(&mut self, guest: u8, src_host: u8) -> u8 {
        let dst = self.gpr_write_reg(guest);
        if dst != src_host {
            self.a.mov32(dst, src_host);
        }
        dst
    }

    /// Store all dirty cached GPRs back to `Machine.cpu.gpr` (preserves NZCV flags).
    fn gpr_flush_all(&mut self) {
        let base = self.lay.gpr;
        for (slot, &reg) in self.gpr.slots.iter_mut().zip(&CACHE_REGS) {
            if let Some(slot) = slot.as_mut()
                && slot.dirty
            {
                slot.dirty = false;
                self.a
                    .str32_uoff(reg, M_REG, base + u32::from(slot.guest) * 4);
            }
        }
    }

    /// Store all dirty pinned GPRs back to `Machine.cpu.gpr` on a loop exit path without clearing
    /// their dirty flags (so sibling exit paths flush them too). Preserves NZCV flags.
    fn gpr_flush_pinned(&mut self) {
        for (slot, &reg) in self.gpr.slots.iter().zip(&CACHE_REGS) {
            if let Some(slot) = slot
                && slot.dirty
            {
                self.a
                    .str32_uoff(reg, M_REG, self.lay.gpr + u32::from(slot.guest) * 4);
            }
        }
    }

    /// Flush all dirty cached GPRs and invalidate every cache slot (before helpers that read or
    /// mutate `Machine.cpu.gpr` directly, such as `lmw`/`stmw`).
    fn gpr_flush_and_clear(&mut self) {
        self.gpr_flush_all();
        self.gpr.slots = [None; 8];
    }

    /// Resolve `value` into a host register: returns the cached GPR directly for `Value::Reg`,
    /// otherwise materializes into `scratch`. Preserves NZCV flags.
    fn resolve_value(&mut self, value: Value, scratch: u8) -> u8 {
        match value {
            Value::Reg(reg) => self.gpr_read(reg),
            Value::Imm(imm) => {
                self.a.mov_imm32(scratch, imm);
                scratch
            }
            Value::Carry => {
                self.a.ldr32_uoff(scratch, M_REG, self.lay.xer);
                self.a.ubfx32(scratch, scratch, 29, 1);
                scratch
            }
        }
    }

    /// Account for retiring `completed` instructions (`executed`, `interval`, `retire_buckets`,
    /// scalar mem counts). Preserves `T0`, `T1`, and NZCV flags (uses `T2..=T4`).
    fn emit_commit_counts(&mut self, completed: u32, scalar_loads: u32, scalar_stores: u32) {
        self.a.add64_imm(EXEC_REG, EXEC_REG, completed);
        self.a.add32_imm(INTV_REG, INTV_REG, completed);
        let bucket_off = ctx_off_retire_buckets() + retire_bucket(completed) * 8;
        self.a.ldr64_uoff(T2, CTX_REG, bucket_off);
        if scalar_loads != 0 {
            self.a.ldr64_uoff(T3, CTX_REG, ctx_off_scalar_loads());
        }
        if scalar_stores != 0 {
            self.a.ldr64_uoff(T4, CTX_REG, ctx_off_scalar_stores());
        }
        self.a.add64_imm(T2, T2, 1);
        self.a.str64_uoff(T2, CTX_REG, bucket_off);
        if scalar_loads != 0 {
            self.a.add64_imm(T3, T3, scalar_loads);
            self.a.str64_uoff(T3, CTX_REG, ctx_off_scalar_loads());
        }
        if scalar_stores != 0 {
            self.a.add64_imm(T4, T4, scalar_stores);
            self.a.str64_uoff(T4, CTX_REG, ctx_off_scalar_stores());
        }
    }

    fn emit_block_commit(&mut self) {
        self.emit_commit_counts(self.block_len, self.scalar_loads, self.scalar_stores);
    }

    /// Emit a patchable link slot for a direct static target `target_ea` leaving from `branch_pc`,
    /// followed immediately by the unlinked exit sequence that stores `cpu.pc` and returns.
    fn emit_direct_exit_at(&mut self, target_ea: u32, branch_pc: u32) {
        let backward = target_ea <= branch_pc;
        let slot_words = if backward {
            BACKWARD_LINK_WORDS
        } else {
            FORWARD_LINK_WORDS
        };
        let slot_offset = self.a.pos() * 4;

        let mut unlinked = Assembler::new();
        unlinked.b_rel_words(slot_words as isize);
        for _ in 1..slot_words {
            unlinked.nop();
        }
        let unlinked_bytes = unlinked.finish_bytes();

        self.a.b_rel_words(slot_words as isize);
        for _ in 1..slot_words {
            self.a.nop();
        }

        self.exits.push(LinkSlotDesc {
            target_ea,
            backward,
            slot_offset,
            unlinked_bytes,
        });

        self.a.mov_imm32(T0, target_ea);
        self.a.str32_uoff(T0, M_REG, self.lay.pc);
        self.a.mov_imm32(T0, branch_pc);
        self.a.str32_uoff(T0, CTX_REG, ctx_off_last_pc());
        self.a.mov_imm32(T0, self.start_pc);
        self.a.str32_uoff(T0, CTX_REG, ctx_off_exit_block_ea());
        self.a.str32_uoff(ZR, CTX_REG, ctx_off_aborted());
        self.a.ret();
    }

    /// Leave the chain at the block's start, with nothing of it run. The branch here has had its
    /// admission and service checks, so the exit counts as forward, and it comes from no block.
    fn emit_code_page_miss(&mut self) {
        self.a.mov_imm32(T0, self.start_pc);
        self.a.str32_uoff(T0, M_REG, self.lay.pc);
        self.a.str32_uoff(ZR, CTX_REG, ctx_off_last_pc());
        self.a.mov_imm32(T0, NO_BLOCK);
        self.a.str32_uoff(T0, CTX_REG, ctx_off_exit_block_ea());
        self.a.str32_uoff(ZR, CTX_REG, ctx_off_aborted());
        self.a.ret();
    }

    /// Emit an indirect exit (`blr` / `bctr`) leaving from `branch_pc`, using the 4-byte-aligned
    /// target address already in `T0`. Probes the direct-mapped native dispatch table first with
    /// exact admission and backward-edge service guards.
    fn emit_indirect_exit_at(&mut self, branch_pc: u32) {
        let miss = self.a.label();
        let backward = self.a.label();
        let go = self.a.label();

        self.a.ldr64_uoff(T1, CTX_REG, ctx_off_dispatch_table());
        self.a.ubfx32(T2, T0, 2, NATIVE_DISPATCH_BITS);
        self.a.add64_lsl(T1, T1, T2, 4);
        self.a.ldp32_off(T2, T3, T1, 0);
        self.a.cmp32(T2, T0);
        self.a.b_cond(Cond::Ne, miss);

        // Admission: `EXEC_REG + target_len <= ADMIT_REG`.
        self.a.add64(T2, EXEC_REG, T3);
        self.a.cmp64(T2, ADMIT_REG);
        self.a.b_cond(Cond::Hi, miss);

        // Backward (`target_ea <= branch_pc`) vs forward (`target_ea > branch_pc`).
        self.a.mov_imm32(T4, branch_pc);
        self.a.cmp32(T0, T4);
        self.a.b_cond(Cond::Ls, backward);

        // Forward: `INTV_REG + target_len <= 2048`.
        self.a.add32(T2, INTV_REG, T3);
        self.a.cmp32_imm(T2, 2048);
        self.a.b_cond(Cond::Hi, miss);
        self.a.b(go);

        // Backward: `EXEC_REG <= BACK_REG`, `INTV_REG < 2048`, reset `INTV_REG = 0`.
        self.a.bind(backward);
        self.a.cmp64(EXEC_REG, BACK_REG);
        self.a.b_cond(Cond::Hi, miss);
        self.a.cmp32_imm(INTV_REG, 2048);
        self.a.b_cond(Cond::Cs, miss);
        self.a.movz32(INTV_REG, 0, 0);

        self.a.bind(go);
        self.a.ldr64_uoff(X16, T1, 8);
        self.a.ldr64_uoff(T2, CTX_REG, ctx_off_indirect_hits());
        self.a.add64_imm(T2, T2, 1);
        self.a.str64_uoff(T2, CTX_REG, ctx_off_indirect_hits());
        self.a.br(X16);

        self.a.bind(miss);
        self.a.str32_uoff(T0, M_REG, self.lay.pc);
        self.a.mov_imm32(T1, branch_pc);
        self.a.str32_uoff(T1, CTX_REG, ctx_off_last_pc());
        self.a.mov_imm32(T1, self.start_pc);
        self.a.str32_uoff(T1, CTX_REG, ctx_off_exit_block_ea());
        self.a.str32_uoff(ZR, CTX_REG, ctx_off_aborted());
        self.a.ret();
    }

    fn emit_address(&mut self, dst: u8, address: Address, tmp: u8) {
        match (address.base, address.offset) {
            (None, offset) => {
                let r = self.resolve_value(offset, dst);
                if r != dst {
                    self.a.mov32(dst, r);
                }
            }
            (Some(base), Value::Imm(0)) => {
                let b = self.gpr_read(base);
                self.a.mov32(dst, b);
            }
            (Some(base), Value::Imm(imm)) if imm < 4096 => {
                let b = self.gpr_read(base);
                self.a.add32_imm(dst, b, imm);
            }
            (Some(base), Value::Imm(imm)) if imm.wrapping_neg() < 4096 => {
                let b = self.gpr_read(base);
                self.a.sub32_imm(dst, b, imm.wrapping_neg());
            }
            (Some(base), offset) => {
                let b = self.gpr_read(base);
                let o = self.resolve_value(offset, tmp);
                self.a.add32(dst, b, o);
            }
        }
    }

    /// Update CR `field` (`0..=7`) from current NZCV flags (`signed` selects lt/gt vs cc/hi).
    /// Preserves NZCV flags. Clobbers `T5`, `T6`, `T7`.
    fn emit_cr_from_flags(&mut self, field: u8, signed: bool) {
        let lt_cond = if signed { Cond::Lt } else { Cond::Cc };
        self.a.mov_imm32(T5, 8);
        self.a.mov_imm32(T6, 4);
        self.a.csel32(T5, T5, T6, lt_cond);
        self.a.mov_imm32(T6, 2);
        self.a.csel32(T5, T6, T5, Cond::Eq);
        self.a.ldr32_uoff(T6, M_REG, self.lay.xer);
        self.a.orr32_shifted(T5, T5, T6, Shift::Lsr, 31);
        self.a.ldr32_uoff(T7, M_REG, self.lay.cr);
        self.a.bfi32(T7, T5, 28 - u32::from(field) * 4, 4);
        self.a.str32_uoff(T7, M_REG, self.lay.cr);
    }

    fn emit_record_cr0(&mut self, result_reg: u8, insns: &[CompiledInsn], index: usize) {
        self.a.cmp32_imm(result_reg, 0);
        match cr_liveness_after(insns, index, 0, true) {
            CrLiveness::Live => {
                self.emit_cr_from_flags(0, true);
                self.deferred_cr = None;
            }
            CrLiveness::Dead => {
                self.dead_cr_elided += 1;
                self.deferred_cr = None;
            }
            CrLiveness::DeferredToSideExits => {
                self.dead_cr_elided += 1;
                self.deferred_cr = Some((0, true));
            }
        }
        self.nzcv_cr = Some((0, true));
    }

    fn emit_assign(&mut self, op: Assign, insns: &[CompiledInsn], index: usize) {
        // Fast immediate & register-forwarding path for common non-carry/non-overflow ALU ops.
        // Preserves host NZCV flags unless `op.record` is set.
        if !op.carry_in && !op.carry_out && !op.overflow {
            let fast_dst = match (op.op, op.a, op.b) {
                (Alu::Add, Value::Imm(0), Value::Imm(imm))
                | (Alu::Add, Value::Imm(imm), Value::Imm(0))
                | (Alu::Or, Value::Imm(0), Value::Imm(imm))
                | (Alu::Or, Value::Imm(imm), Value::Imm(0)) => {
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.mov_imm32(dst, imm);
                    Some(dst)
                }
                (Alu::Add, Value::Imm(0), Value::Reg(rb))
                | (Alu::Add, Value::Reg(rb), Value::Imm(0))
                | (Alu::Or, Value::Imm(0), Value::Reg(rb))
                | (Alu::Or, Value::Reg(rb), Value::Imm(0)) => {
                    let rb_r = self.gpr_read(rb);
                    Some(self.gpr_store_from(op.dst, rb_r))
                }
                (Alu::Or, Value::Reg(ra), Value::Reg(rb)) if ra == rb => {
                    let ra_r = self.gpr_read(ra);
                    Some(self.gpr_store_from(op.dst, ra_r))
                }
                (Alu::Add, a, Value::Imm(imm)) if imm < 4096 => {
                    let ra_r = self.resolve_value(a, T0);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.add32_imm(dst, ra_r, imm);
                    Some(dst)
                }
                (Alu::Add, a, Value::Imm(imm)) if imm.wrapping_neg() < 4096 => {
                    let ra_r = self.resolve_value(a, T0);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.sub32_imm(dst, ra_r, imm.wrapping_neg());
                    Some(dst)
                }
                (Alu::Add, Value::Imm(imm), b) if imm < 4096 => {
                    let rb_r = self.resolve_value(b, T1);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.add32_imm(dst, rb_r, imm);
                    Some(dst)
                }
                (Alu::Add, a, b) => {
                    let ra_r = self.resolve_value(a, T0);
                    let rb_r = self.resolve_value(b, T1);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.add32(dst, ra_r, rb_r);
                    Some(dst)
                }
                (Alu::Sub, Value::Imm(imm), b) if imm < 4096 => {
                    let rb_r = self.resolve_value(b, T1);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.sub32_imm(dst, rb_r, imm);
                    Some(dst)
                }
                (Alu::Sub, a, b) => {
                    let ra_r = self.resolve_value(a, T0);
                    let rb_r = self.resolve_value(b, T1);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.sub32(dst, rb_r, ra_r);
                    Some(dst)
                }
                (Alu::Mul, a, b) => {
                    let ra_r = self.resolve_value(a, T0);
                    let rb_r = self.resolve_value(b, T1);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.mul32(dst, ra_r, rb_r);
                    Some(dst)
                }
                (Alu::MulHigh, a, b) => {
                    let ra_r = self.resolve_value(a, T0);
                    let rb_r = self.resolve_value(b, T1);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.smull(dst, ra_r, rb_r);
                    self.a.lsr64_imm(dst, dst, 32);
                    Some(dst)
                }
                (Alu::MulHighUnsigned, a, b) => {
                    let ra_r = self.resolve_value(a, T0);
                    let rb_r = self.resolve_value(b, T1);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.umull(dst, ra_r, rb_r);
                    self.a.lsr64_imm(dst, dst, 32);
                    Some(dst)
                }
                (Alu::And, a, Value::Imm(imm)) if encode_bitmask32(imm).is_some() => {
                    let ra_r = self.resolve_value(a, T0);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.and32_imm(dst, ra_r, imm);
                    Some(dst)
                }
                (Alu::Or, a, Value::Imm(imm)) if encode_bitmask32(imm).is_some() => {
                    let ra_r = self.resolve_value(a, T0);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.orr32_imm(dst, ra_r, imm);
                    Some(dst)
                }
                (Alu::Xor, a, Value::Imm(imm)) if encode_bitmask32(imm).is_some() => {
                    let ra_r = self.resolve_value(a, T0);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.eor32_imm(dst, ra_r, imm);
                    Some(dst)
                }
                (Alu::And, a, b) => {
                    let ra_r = self.resolve_value(a, T0);
                    let rb_r = self.resolve_value(b, T1);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.and32(dst, ra_r, rb_r);
                    Some(dst)
                }
                (Alu::AndNot, a, b) => {
                    let ra_r = self.resolve_value(a, T0);
                    let rb_r = self.resolve_value(b, T1);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.bic32(dst, ra_r, rb_r);
                    Some(dst)
                }
                (Alu::Or, a, b) => {
                    let ra_r = self.resolve_value(a, T0);
                    let rb_r = self.resolve_value(b, T1);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.orr32(dst, ra_r, rb_r);
                    Some(dst)
                }
                (Alu::OrNot, a, b) => {
                    let ra_r = self.resolve_value(a, T0);
                    let rb_r = self.resolve_value(b, T1);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.orn32(dst, ra_r, rb_r);
                    Some(dst)
                }
                (Alu::Xor, a, b) => {
                    let ra_r = self.resolve_value(a, T0);
                    let rb_r = self.resolve_value(b, T1);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.eor32(dst, ra_r, rb_r);
                    Some(dst)
                }
                (Alu::Eqv, a, b) => {
                    let ra_r = self.resolve_value(a, T0);
                    let rb_r = self.resolve_value(b, T1);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.eon32(dst, ra_r, rb_r);
                    Some(dst)
                }
                (Alu::Nand, a, b) => {
                    let ra_r = self.resolve_value(a, T0);
                    let rb_r = self.resolve_value(b, T1);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.and32(dst, ra_r, rb_r);
                    self.a.mvn32(dst, dst);
                    Some(dst)
                }
                (Alu::Nor, a, b) => {
                    let ra_r = self.resolve_value(a, T0);
                    let rb_r = self.resolve_value(b, T1);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.orr32(dst, ra_r, rb_r);
                    self.a.mvn32(dst, dst);
                    Some(dst)
                }
                (Alu::Shl, a, Value::Imm(imm)) => {
                    let s = imm & 63;
                    let ra_r = self.resolve_value(a, T0);
                    let dst = self.gpr_write_reg(op.dst);
                    if s == 0 {
                        if dst != ra_r {
                            self.a.mov32(dst, ra_r);
                        }
                    } else if s >= 32 {
                        self.a.movz32(dst, 0, 0);
                    } else {
                        self.a.lsl32_imm(dst, ra_r, s);
                    }
                    Some(dst)
                }
                (Alu::Shr, a, Value::Imm(imm)) => {
                    let s = imm & 63;
                    let ra_r = self.resolve_value(a, T0);
                    let dst = self.gpr_write_reg(op.dst);
                    if s == 0 {
                        if dst != ra_r {
                            self.a.mov32(dst, ra_r);
                        }
                    } else if s >= 32 {
                        self.a.movz32(dst, 0, 0);
                    } else {
                        self.a.lsr32_imm(dst, ra_r, s);
                    }
                    Some(dst)
                }
                (Alu::Sar, a, Value::Imm(imm)) => {
                    let s = imm & 63;
                    let ra_r = self.resolve_value(a, T0);
                    let dst = self.gpr_write_reg(op.dst);
                    if s == 0 {
                        if dst != ra_r {
                            self.a.mov32(dst, ra_r);
                        }
                    } else if s >= 32 {
                        self.a.asr32_imm(dst, ra_r, 31);
                    } else {
                        self.a.asr32_imm(dst, ra_r, s);
                    }
                    Some(dst)
                }
                (Alu::Shl, a, b) => {
                    let ra_r = self.resolve_value(a, T0);
                    let rb_r = self.resolve_value(b, T1);
                    self.a.and32_imm(T5, rb_r, 63);
                    self.a.lslv64(T2, ra_r, T5);
                    Some(self.gpr_store_from(op.dst, T2))
                }
                (Alu::Shr, a, b) => {
                    let ra_r = self.resolve_value(a, T0);
                    let rb_r = self.resolve_value(b, T1);
                    self.a.and32_imm(T5, rb_r, 63);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.lsrv64(dst, ra_r, T5);
                    Some(dst)
                }
                (Alu::Sar, a, b) => {
                    let ra_r = self.resolve_value(a, T0);
                    let rb_r = self.resolve_value(b, T1);
                    self.a.sxtw64(T5, ra_r);
                    self.a.and32_imm(T6, rb_r, 63);
                    self.a.asrv64(T2, T5, T6);
                    Some(self.gpr_store_from(op.dst, T2))
                }
                (Alu::ExtendByte, a, _) => {
                    let ra_r = self.resolve_value(a, T0);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.sxtb32(dst, ra_r);
                    Some(dst)
                }
                (Alu::ExtendHalf, a, _) => {
                    let ra_r = self.resolve_value(a, T0);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.sxth32(dst, ra_r);
                    Some(dst)
                }
                (Alu::LeadingZeros, a, _) => {
                    let ra_r = self.resolve_value(a, T0);
                    let dst = self.gpr_write_reg(op.dst);
                    self.a.clz32(dst, ra_r);
                    Some(dst)
                }
                _ => None,
            };
            if let Some(dst) = fast_dst {
                if op.record {
                    self.emit_record_cr0(dst, insns, index);
                }
                return;
            }
        }

        // General path for carry_in / carry_out / overflow / Div / DivUnsigned.
        self.nzcv_cr = None;
        self.deferred_cr = None;
        let ra_r = self.resolve_value(op.a, T0);
        let rb_r = self.resolve_value(op.b, T1);

        // T2 = result, T3 = carry (if carry_out), T4 = overflow (if overflow).
        let mut set_carry = false;
        let mut set_overflow = false;

        match op.op {
            Alu::Add => {
                if op.carry_in {
                    self.a.ldr32_uoff(T5, M_REG, self.lay.xer);
                    self.a.ubfx32(T5, T5, 29, 1);
                    self.a.cmp32_imm(T5, 1);
                    self.a.adcs32(T2, ra_r, rb_r);
                } else if let Value::Imm(imm) = op.b
                    && imm < 4096
                {
                    self.a.adds32_imm(T2, ra_r, imm);
                } else {
                    self.a.adds32(T2, ra_r, rb_r);
                }
                if op.carry_out {
                    self.a.cset32(T3, Cond::Cs);
                    set_carry = true;
                }
                if op.overflow {
                    self.a.cset32(T4, Cond::Vs);
                    set_overflow = true;
                }
            }
            Alu::Sub => {
                // PowerPC subf computes b - a = !a + b + cin.
                if op.carry_in {
                    self.a.ldr32_uoff(T5, M_REG, self.lay.xer);
                    self.a.ubfx32(T5, T5, 29, 1);
                    self.a.cmp32_imm(T5, 1);
                    self.a.sbcs32(T2, rb_r, ra_r);
                } else if let Value::Imm(imm) = op.a
                    && imm < 4096
                {
                    self.a.subs32_imm(T2, rb_r, imm);
                } else {
                    self.a.subs32(T2, rb_r, ra_r);
                }
                if op.carry_out {
                    self.a.cset32(T3, Cond::Cs);
                    set_carry = true;
                }
                if op.overflow {
                    self.a.cset32(T4, Cond::Vs);
                    set_overflow = true;
                }
            }
            Alu::Mul => {
                if op.overflow {
                    self.a.smull(T2, ra_r, rb_r);
                    self.a.sxtw64(T5, T2);
                    self.a.cmp64(T2, T5);
                    self.a.cset32(T4, Cond::Ne);
                    set_overflow = true;
                } else {
                    self.a.mul32(T2, ra_r, rb_r);
                }
            }
            Alu::MulHigh => {
                self.a.smull(T2, ra_r, rb_r);
                self.a.lsr64_imm(T2, T2, 32);
            }
            Alu::MulHighUnsigned => {
                self.a.umull(T2, ra_r, rb_r);
                self.a.lsr64_imm(T2, T2, 32);
            }
            Alu::Div => {
                let div_ok = self.a.label();
                let div_ov = self.a.label();
                let div_done = self.a.label();
                self.a.cbz32(rb_r, div_ov);
                self.a.mov_imm32(T5, 0x8000_0000);
                self.a.cmp32(ra_r, T5);
                self.a.b_cond(Cond::Ne, div_ok);
                self.a.cmn32_imm(rb_r, 1);
                self.a.b_cond(Cond::Eq, div_ov);
                self.a.bind(div_ok);
                self.a.sdiv32(T2, ra_r, rb_r);
                if op.overflow {
                    self.a.mov_imm32(T4, 0);
                }
                self.a.b(div_done);
                self.a.bind(div_ov);
                self.a.asr32_imm(T2, ra_r, 31);
                if op.overflow {
                    self.a.mov_imm32(T4, 1);
                }
                self.a.bind(div_done);
                set_overflow = op.overflow;
            }
            Alu::DivUnsigned => {
                self.a.udiv32(T2, ra_r, rb_r);
                if op.overflow {
                    self.a.cmp32_imm(rb_r, 0);
                    self.a.cset32(T4, Cond::Eq);
                    set_overflow = true;
                }
            }
            Alu::And => self.a.and32(T2, ra_r, rb_r),
            Alu::AndNot => self.a.bic32(T2, ra_r, rb_r),
            Alu::Or => self.a.orr32(T2, ra_r, rb_r),
            Alu::OrNot => self.a.orn32(T2, ra_r, rb_r),
            Alu::Xor => self.a.eor32(T2, ra_r, rb_r),
            Alu::Eqv => self.a.eon32(T2, ra_r, rb_r),
            Alu::Nand => {
                self.a.and32(T2, ra_r, rb_r);
                self.a.mvn32(T2, T2);
            }
            Alu::Nor => {
                self.a.orr32(T2, ra_r, rb_r);
                self.a.mvn32(T2, T2);
            }
            Alu::Shl => {
                self.a.and32_imm(T5, rb_r, 63);
                self.a.lslv64(T2, ra_r, T5);
            }
            Alu::Shr => {
                self.a.and32_imm(T5, rb_r, 63);
                self.a.lsrv64(T2, ra_r, T5);
            }
            Alu::Sar => {
                self.a.sxtw64(T5, ra_r);
                self.a.and32_imm(T6, rb_r, 63);
                self.a.asrv64(T2, T5, T6);
                if op.carry_out {
                    // Carry = (sa < 0) && ((res << shift) != sa)
                    self.a.lslv64(T7, T2, T6);
                    self.a.cmp64(T7, T5);
                    self.a.cset32(T3, Cond::Ne);
                    self.a.cmp32_imm(ra_r, 0);
                    self.a.csel32(T3, T3, ZR, Cond::Lt);
                    set_carry = true;
                }
            }
            Alu::ExtendByte => self.a.sxtb32(T2, ra_r),
            Alu::ExtendHalf => self.a.sxth32(T2, ra_r),
            Alu::LeadingZeros => self.a.clz32(T2, ra_r),
        }

        if op.carry_out || op.overflow {
            self.a.ldr32_uoff(T5, M_REG, self.lay.xer);
            if op.carry_out {
                if set_carry {
                    self.a.bfi32(T5, T3, 29, 1);
                } else {
                    self.a.bfi32(T5, ZR, 29, 1);
                }
            }
            if op.overflow {
                if set_overflow {
                    self.a.bfi32(T5, T4, 30, 1);
                    self.a.orr32_shifted(T5, T5, T4, Shift::Lsl, 31);
                } else {
                    self.a.bfi32(T5, ZR, 30, 1);
                }
            }
            self.a.str32_uoff(T5, M_REG, self.lay.xer);
        }

        let dst = self.gpr_store_from(op.dst, T2);
        if op.record {
            self.emit_record_cr0(dst, insns, index);
        }
    }

    fn emit_compare(
        &mut self,
        field: u8,
        a: Value,
        b: Value,
        signed: bool,
        insns: &[CompiledInsn],
        index: usize,
    ) {
        let ra_r = self.resolve_value(a, T0);
        match b {
            Value::Imm(imm) if imm < 4096 => self.a.cmp32_imm(ra_r, imm),
            Value::Imm(imm) if imm.wrapping_neg() < 4096 => {
                self.a.cmn32_imm(ra_r, imm.wrapping_neg());
            }
            _ => {
                let rb_r = self.resolve_value(b, T1);
                self.a.cmp32(ra_r, rb_r);
            }
        }
        match cr_liveness_after(insns, index, field, signed) {
            CrLiveness::Live => {
                self.emit_cr_from_flags(field, signed);
                self.deferred_cr = None;
            }
            CrLiveness::Dead => {
                self.dead_cr_elided += 1;
                self.deferred_cr = None;
            }
            CrLiveness::DeferredToSideExits => {
                self.dead_cr_elided += 1;
                self.deferred_cr = Some((field, signed));
            }
        }
        self.nzcv_cr = Some((field, signed));
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_rotate(
        &mut self,
        dst: u8,
        src: u8,
        shift: Value,
        mask: u32,
        insert: bool,
        record: bool,
        insns: &[CompiledInsn],
        index: usize,
    ) {
        let src_r = self.gpr_read(src);
        let rotated = match shift {
            Value::Imm(s) => {
                let r = (32 - (s & 31)) & 31;
                if r != 0 {
                    self.a.ror32_imm(T0, src_r, r);
                    T0
                } else {
                    src_r
                }
            }
            Value::Reg(rb) => {
                let rb_r = self.gpr_read(rb);
                self.a.neg32(T1, rb_r);
                self.a.rorv32(T0, src_r, T1);
                T0
            }
            Value::Carry => {
                let c_r = self.resolve_value(Value::Carry, T1);
                self.a.neg32(T1, c_r);
                self.a.rorv32(T0, src_r, T1);
                T0
            }
        };

        let result_reg = if mask == 0 {
            if insert {
                self.gpr_read(dst)
            } else {
                let dst_r = self.gpr_write_reg(dst);
                self.a.movz32(dst_r, 0, 0);
                dst_r
            }
        } else if mask == u32::MAX {
            self.gpr_store_from(dst, rotated)
        } else if encode_bitmask32(mask).is_some() {
            self.a.and32_imm(T0, rotated, mask);
            if insert {
                let dst_old = self.gpr_read(dst);
                self.a.and32_imm(T2, dst_old, !mask);
                let dst_r = self.gpr_write_reg(dst);
                self.a.orr32(dst_r, T2, T0);
                dst_r
            } else {
                self.gpr_store_from(dst, T0)
            }
        } else {
            self.a.mov_imm32(T1, mask);
            self.a.and32(T0, rotated, T1);
            if insert {
                let dst_old = self.gpr_read(dst);
                self.a.bic32(T2, dst_old, T1);
                let dst_r = self.gpr_write_reg(dst);
                self.a.orr32(dst_r, T2, T0);
                dst_r
            } else {
                self.gpr_store_from(dst, T0)
            }
        };

        if record {
            self.emit_record_cr0(result_reg, insns, index);
        }
    }

    fn emit_cr_bit(&mut self, dst: u8, a: u8, b: u8, table: u8) {
        if self.nzcv_cr.is_some_and(|(f, _)| f == dst / 4) {
            self.nzcv_cr = None;
        }
        if self.deferred_cr.is_some_and(|(f, _)| f == dst / 4) {
            self.deferred_cr = None;
        }
        self.a.ldr32_uoff(T0, M_REG, self.lay.cr);
        self.a.ubfx32(T1, T0, 31 - u32::from(a), 1);
        self.a.ubfx32(T2, T0, 31 - u32::from(b), 1);
        self.a.orr32_shifted(T2, T2, T1, Shift::Lsl, 1);
        self.a.mov_imm32(T3, u32::from(table));
        self.a.lsrv32(T3, T3, T2);
        self.a.bfi32(T0, T3, 31 - u32::from(dst), 1);
        self.a.str32_uoff(T0, M_REG, self.lay.cr);
    }

    fn emit_cr_field(&mut self, dst: u8, src: u8) {
        if self.nzcv_cr.is_some_and(|(f, _)| f == dst) {
            self.nzcv_cr = None;
        }
        if self.deferred_cr.is_some_and(|(f, _)| f == dst) {
            self.deferred_cr = None;
        }
        self.a.ldr32_uoff(T0, M_REG, self.lay.cr);
        self.a.ubfx32(T1, T0, 28 - u32::from(src) * 4, 4);
        self.a.bfi32(T0, T1, 28 - u32::from(dst) * 4, 4);
        self.a.str32_uoff(T0, M_REG, self.lay.cr);
    }

    fn emit_special(&mut self, reg: u8, special: Special, write: bool, pc: u32, completed: u32) {
        match special {
            Special::Spr(8) => {
                if write {
                    let src = self.gpr_read(reg);
                    self.a.str32_uoff(src, M_REG, self.lay.lr);
                } else {
                    let dst = self.gpr_write_reg(reg);
                    self.a.ldr32_uoff(dst, M_REG, self.lay.lr);
                }
            }
            Special::Spr(9) => {
                if write {
                    let src = self.gpr_read(reg);
                    self.a.str32_uoff(src, M_REG, self.lay.ctr);
                } else {
                    let dst = self.gpr_write_reg(reg);
                    self.a.ldr32_uoff(dst, M_REG, self.lay.ctr);
                }
            }
            Special::Spr(1) => {
                if write {
                    self.deferred_cr = None;
                    let src = self.gpr_read(reg);
                    self.a.mov_imm32(T1, XER_WRITE_MASK);
                    self.a.and32(T0, src, T1);
                    self.a.str32_uoff(T0, M_REG, self.lay.xer);
                } else {
                    let dst = self.gpr_write_reg(reg);
                    self.a.ldr32_uoff(dst, M_REG, self.lay.xer);
                }
            }
            Special::Spr(spr @ (18 | 19 | 26 | 27 | 272..=275)) => {
                // DSISR, DAR, SRR0, SRR1, SPRG0..=SPRG3: supervisor-only (`MSR_PR == 0`),
                // full 32-bit storage with no side effects.
                debug_assert!(self.deferred_cr.is_none());
                self.nzcv_cr = None;
                let spr_off = self.lay.spr + u32::from(spr) * 4;
                let dirty_gprs = self.gpr.dirty_snapshot();
                let abort = self.a.label();
                self.a.ldr32_uoff(T0, M_REG, self.lay.msr);
                self.a.tbnz(T0, 14, abort);
                if write {
                    let src = self.gpr_read(reg);
                    self.a.str32_uoff(src, M_REG, spr_off);
                } else {
                    let dst = self.gpr_write_reg(reg);
                    self.a.ldr32_uoff(dst, M_REG, spr_off);
                }
                self.stubs.push(ColdStub::Abort {
                    label: abort,
                    pc,
                    completed,
                    dirty_gprs,
                });
            }
            Special::Spr(spr @ 912..=919) => {
                // GQR0..=GQR7: supervisor-only (MSR_PR == 0), write mask 0x3f07_3f07.
                debug_assert!(self.deferred_cr.is_none());
                self.nzcv_cr = None;
                let spr_off = self.lay.spr + u32::from(spr) * 4;
                if write {
                    let src = self.gpr_read(reg);
                    let dirty_gprs = self.gpr.dirty_snapshot();
                    let abort = self.a.label();
                    self.a.ldr32_uoff(T0, M_REG, self.lay.msr);
                    self.a.tbnz(T0, 14, abort);
                    self.a.mov_imm32(T1, 0x3f07_3f07);
                    self.a.and32(T0, src, T1);
                    self.a.str32_uoff(T0, M_REG, spr_off);
                    self.stubs.push(ColdStub::Abort {
                        label: abort,
                        pc,
                        completed,
                        dirty_gprs,
                    });
                } else {
                    let dirty_gprs = self.gpr.dirty_snapshot();
                    let abort = self.a.label();
                    self.a.ldr32_uoff(T0, M_REG, self.lay.msr);
                    self.a.tbnz(T0, 14, abort);
                    let dst = self.gpr_write_reg(reg);
                    self.a.ldr32_uoff(dst, M_REG, spr_off);
                    self.stubs.push(ColdStub::Abort {
                        label: abort,
                        pc,
                        completed,
                        dirty_gprs,
                    });
                }
            }
            Special::Spr(spr @ (268 | 269)) => {
                debug_assert!(!write);
                debug_assert!(self.deferred_cr.is_none());
                self.nzcv_cr = None;
                let live_regs = self.gpr.live_regs();
                self.emit_save_call_frame(&live_regs);
                self.a.mov64(X0, M_REG);
                if completed == 0 {
                    self.a.mov64(X1, EXEC_REG);
                } else {
                    self.a.add64_imm(X1, EXEC_REG, completed);
                }
                self.a.mov_imm32(X2, u32::from(spr == 269));
                self.a.mov_imm64(X16, self.helpers.read_tb as u64);
                self.a.blr(X16);
                self.a.mov32(T5, X0);
                self.emit_restore_call_frame_and_reload_mask(&live_regs);
                self.gpr_store_from(reg, T5);
            }
            Special::Msr => {
                debug_assert!(!write);
                debug_assert!(self.deferred_cr.is_none());
                self.nzcv_cr = None;
                let dirty_gprs = self.gpr.dirty_snapshot();
                let abort = self.a.label();
                self.a.ldr32_uoff(T0, M_REG, self.lay.msr);
                self.a.tbnz(T0, 14, abort);
                self.gpr_store_from(reg, T0);
                self.stubs.push(ColdStub::Abort {
                    label: abort,
                    pc,
                    completed,
                    dirty_gprs,
                });
            }
            Special::Cr => {
                let dst = self.gpr_write_reg(reg);
                self.a.ldr32_uoff(dst, M_REG, self.lay.cr);
            }
            Special::CrMask(mask) => {
                if let Some((f, _)) = self.nzcv_cr
                    && mask & (0x80 >> f) != 0
                {
                    self.nzcv_cr = None;
                }
                if let Some((f, _)) = self.deferred_cr
                    && mask & (0x80 >> f) != 0
                {
                    self.deferred_cr = None;
                }
                let mut m32 = 0u32;
                for i in 0..8u32 {
                    if mask & (0x80 >> i) != 0 {
                        m32 |= 0xf << (28 - 4 * i);
                    }
                }
                if m32 == u32::MAX {
                    let src = self.gpr_read(reg);
                    self.a.str32_uoff(src, M_REG, self.lay.cr);
                } else if m32 != 0 {
                    let src = self.gpr_read(reg);
                    self.a.ldr32_uoff(T1, M_REG, self.lay.cr);
                    self.a.mov_imm32(T2, m32);
                    self.a.bic32(T1, T1, T2);
                    self.a.and32(T0, src, T2);
                    self.a.orr32(T1, T1, T0);
                    self.a.str32_uoff(T1, M_REG, self.lay.cr);
                }
            }
            Special::XerToCr(field) => {
                if self.nzcv_cr.is_some_and(|(f, _)| f == field) {
                    self.nzcv_cr = None;
                }
                self.deferred_cr = None;
                self.a.ldr32_uoff(T0, M_REG, self.lay.xer);
                self.a.lsr32_imm(T1, T0, 28);
                self.a.ldr32_uoff(T2, M_REG, self.lay.cr);
                self.a.bfi32(T2, T1, 28 - u32::from(field) * 4, 4);
                self.a.str32_uoff(T2, M_REG, self.lay.cr);
                self.a.mov_imm32(T1, XER_CA | (1 << 30) | (1 << 31));
                self.a.bic32(T0, T0, T1);
                self.a.str32_uoff(T0, M_REG, self.lay.xer);
            }
            _ => unreachable!("unsupported Special passed to emit_special"),
        }
    }

    /// `mtmsr` at any position in a block: no-ops and quiet `MSR[EE]` clears run inline without
    /// leaving native code; enabling `MSR[EE]`, non-quiet state, privilege faults, and other MSR
    /// bit changes branch out of line to `jit_mtmsr` (which aborts before the `mtmsr` on refusal).
    fn emit_mtmsr(&mut self, reg: u8, pc: u32, completed: u32) {
        debug_assert!(self.deferred_cr.is_none());
        self.nzcv_cr = None;
        let src = self.gpr_read(reg);
        let live_regs = self.gpr.live_regs();
        let dirty_gprs = self.gpr.dirty_snapshot();
        let abort = self.a.label();
        let helper = self.a.label();
        let done_inline = self.a.label();
        let done = self.a.label();

        self.a.ldr32_uoff(T0, M_REG, self.lay.msr);
        self.a.tbnz(T0, 14, helper);
        self.a.mov_imm32(T1, ppc::MSR_MASK);
        self.a.and32(T1, src, T1);
        self.a.eor32(T2, T0, T1);
        self.a.cbz32(T2, done_inline);
        self.a.movz32(T3, ppc::MSR_EE as u16, 0);
        self.a.cmp32(T2, T3);
        self.a.b_cond(Cond::Ne, helper);
        self.a.tbnz(T1, 15, helper);
        self.a.ldr32_uoff(T3, CTX_REG, ctx_off_mtmsr_quiet());
        self.a.cbz32(T3, helper);
        self.a.str32_uoff(T1, M_REG, self.lay.msr);
        // A changed MSR restarts the service interval after this instruction (`completed + 1`),
        // so both normal block commit (`+ block_len`) and any later mid-block abort (`+ later`)
        // leave the exact post-`mtmsr` interval count.
        self.a.mov_imm32(INTV_REG, 0u32.wrapping_sub(completed + 1));

        self.a.bind(done_inline);
        self.a.ldr64_uoff(T2, CTX_REG, ctx_off_mtmsr_inline());
        self.a.add64_imm(T2, T2, 1);
        self.a.str64_uoff(T2, CTX_REG, ctx_off_mtmsr_inline());
        self.a.bind(done);

        self.stubs.push(ColdStub::MtmsrHelper {
            label: helper,
            resume: done,
            abort,
            src_reg: src,
            completed,
            live_regs,
        });
        self.stubs.push(ColdStub::Abort {
            label: abort,
            pc,
            completed,
            dirty_gprs,
        });
    }

    fn emit_cache(&mut self, kind: Cache, address: Address, pc: u32, completed: u32) {
        let code = match kind {
            Cache::Touch => return,
            Cache::Probe => 0u32,
            Cache::ProbeStore => 1,
            Cache::InvalidateData => 2,
            Cache::Zero => 3,
            Cache::ZeroLocked => 4,
            Cache::InvalidateInstruction => {
                unreachable!("icbi is not supported by emit_cache")
            }
        };
        debug_assert!(self.deferred_cr.is_none());
        self.nzcv_cr = None;
        self.emit_address(T4, address, T5);
        let live_regs = self.gpr.live_regs();
        let dirty_gprs = self.gpr.dirty_snapshot();
        let abort = self.a.label();
        self.emit_save_call_frame(&live_regs);
        self.a.mov64(X0, M_REG);
        self.a.mov32(X1, T4);
        self.a.mov_imm32(X2, code);
        self.a.mov_imm64(X16, self.helpers.cache_op as u64);
        self.a.blr(X16);
        self.a.mov32(T5, X0);
        self.emit_restore_call_frame_and_reload_mask(&live_regs);
        self.a.cbz32(T5, abort);
        self.stubs.push(ColdStub::Abort {
            label: abort,
            pc,
            completed,
            dirty_gprs,
        });
    }

    fn emit_memory(&mut self, transfer: Transfer, pc: u32, completed: u32) {
        debug_assert!(self.deferred_cr.is_none());
        self.nzcv_cr = None;
        // Effective address in T4 (preserved across slow paths so update-form transfers commit it).
        self.emit_address(T4, transfer.address, T5);

        match transfer.kind {
            TransferKind::Multiple => {
                // `lmw`/`stmw` reads or writes `cpu.gpr[start..32]` directly in Rust.
                self.gpr_flush_and_clear();
                let bad_base = !transfer.store
                    && transfer
                        .address
                        .base
                        .is_some_and(|base| base >= transfer.register);
                let abort = self.a.label();
                if bad_base {
                    self.a.b(abort);
                } else {
                    self.emit_save_call_frame(&[]);
                    self.a.mov64(X0, M_REG);
                    self.a.mov32(X1, T4);
                    self.a.mov_imm32(X2, u32::from(transfer.register));
                    self.a.mov_imm32(X3, u32::from(transfer.store));
                    self.a.mov_imm64(X16, self.helpers.multiple as u64);
                    self.a.blr(X16);
                    self.a.mov32(T5, X0);
                    self.emit_restore_call_frame_and_reload_mask(&[]);
                    self.a.cbz32(T5, abort);
                }
                self.stubs.push(ColdStub::Abort {
                    label: abort,
                    pc,
                    completed,
                    dirty_gprs: Vec::new(),
                });
                return;
            }
            TransferKind::Float(_)
            | TransferKind::FloatInteger
            | TransferKind::Quantized { .. } => {
                self.emit_float_memory(transfer, pc, completed);
                return;
            }
            _ => {}
        }

        let (width, signed_half, reverse) = match transfer.kind {
            TransferKind::Unsigned(w) => (w, false, false),
            TransferKind::SignedHalf => (2, true, false),
            TransferKind::Reverse(w) => (w, false, true),
            _ => unreachable!("unexpected TransferKind"),
        };

        if transfer.store {
            // Value to store sits in `val_reg` (cached GPR in X8..=X15, preserved across fast path).
            let val_reg = self.gpr_read(transfer.register);
            let live_regs = self.gpr.live_regs();
            let dirty_gprs = self.gpr.dirty_snapshot();
            let abort = self.a.label();
            let leave = self.a.label();
            self.stubs.push(ColdStub::Leave {
                label: leave,
                pc,
                completed,
                base: transfer.address.base.filter(|_| transfer.update),
                dirty_gprs: dirty_gprs.clone(),
            });
            self.stubs.push(ColdStub::Abort {
                label: abort,
                pc,
                completed,
                dirty_gprs,
            });

            let slow = self.a.label();
            let done = self.a.label();

            self.emit_store_offset(width, slow);
            let direct = self.a.label();
            self.a.bind(direct);

            // Write big-endian (or little-endian for Reverse) directly into mem1[off].
            match width {
                1 => self.a.strb_reg(val_reg, MEM1_REG, T6),
                2 => {
                    if reverse {
                        self.a.strh_reg(val_reg, MEM1_REG, T6);
                    } else {
                        self.a.rev16_32(T8, val_reg);
                        self.a.strh_reg(T8, MEM1_REG, T6);
                    }
                }
                4 => {
                    if reverse {
                        self.a.str32_reg(val_reg, MEM1_REG, T6);
                    } else {
                        self.a.rev32(T8, val_reg);
                        self.a.str32_reg(T8, MEM1_REG, T6);
                    }
                }
                _ => unreachable!(),
            }

            self.emit_store_marks(width, done, &live_regs);

            self.a.bind(done);
            if transfer.update {
                let base = transfer
                    .address
                    .base
                    .expect("update transfer always has a base register");
                self.gpr_store_from(base, T4);
            }

            self.stubs.push(ColdStub::StoreSlow {
                label: slow,
                direct,
                resume: done,
                abort,
                leave,
                completed,
                width,
                reverse,
                val_reg,
                live_regs,
            });
        } else {
            let live_regs = self.gpr.live_regs();
            let dirty_gprs = self.gpr.dirty_snapshot();
            let abort = self.a.label();
            self.stubs.push(ColdStub::Abort {
                label: abort,
                pc,
                completed,
                dirty_gprs,
            });

            let slow = self.a.label();
            let done = self.a.label();

            self.emit_load_offset(width, slow);
            let direct = self.a.label();
            let call = self.a.label();
            self.a.bind(direct);
            self.emit_copy_check(call);
            let plain = self.a.label();
            self.a.bind(plain);

            // Loaded value goes into T5.
            match width {
                1 => self.a.ldrb_reg(T5, MEM1_REG, T6),
                2 => {
                    self.a.ldrh_reg(T5, MEM1_REG, T6);
                    if !reverse {
                        self.a.rev16_32(T5, T5);
                    }
                }
                4 => {
                    self.a.ldr32_reg(T5, MEM1_REG, T6);
                    if !reverse {
                        self.a.rev32(T5, T5);
                    }
                }
                _ => unreachable!(),
            }

            self.a.bind(done);
            if signed_half {
                self.a.sxth32(T5, T5);
            }
            self.gpr_store_from(transfer.register, T5);
            if transfer.update {
                let base = transfer
                    .address
                    .base
                    .expect("update transfer always has a base register");
                self.gpr_store_from(base, T4);
            }

            self.stubs.push(ColdStub::LoadSlow {
                label: slow,
                call,
                direct,
                plain,
                resume: done,
                abort,
                width,
                reverse,
                live_regs,
            });
        }
    }

    /// Put the MEM1 offset of a load at `T4` into `T6`, or go to `slow`.
    fn emit_load_offset(&mut self, width: u8, slow: Label) {
        self.a
            .tbz(MASK_REG, self.lay.checked_read1.trailing_zeros(), slow);
        self.a.and32_imm(T6, T4, 0xbfff_ffff);
        self.a.eor32_imm(T6, T6, 0x8000_0000);
        self.a.movz32(T7, 0x0180, 1);
        if width == 1 {
            self.a.cmp32(T6, T7);
            self.a.b_cond(Cond::Cs, slow);
        } else {
            self.a.sub32_imm(T7, T7, u32::from(width));
            self.a.cmp32(T6, T7);
            self.a.b_cond(Cond::Hi, slow);
        }
    }

    /// Go to `call` if a pending EFB copy may cover the load at offset `T6`.
    ///
    /// MEM1 is mapped for reads (CHECKED_READ1). The plain read bit (bit 0) is also
    /// cleared while any EFB copy is pending, which in practice is nearly always; then
    /// read directly unless the copy-line map marks this line or the next one (a load of
    /// up to 8 bytes touches no other), as the evaluator's `resolve_copies` and Play v2
    /// loads do. A marked line takes the helper, which resolves the copy first.
    fn emit_copy_check(&mut self, call: Label) {
        let read = self.a.label();
        self.a.tbnz(MASK_REG, 0, read);
        self.a.load_u64_offset(T7, M_REG, self.lay.copy_lines, T8);
        self.a.lsr32_imm(T8, T6, self.lay.copy_line_shift);
        // The map ends with a zero byte, so the pair read stays inside it.
        self.a.ldrh_reg(T7, T7, T8);
        self.a.cbnz32(T7, call);
        self.a.bind(read);
    }

    /// Put the MEM1 offset of a store at `T4` into `T6`, or go to `slow`.
    fn emit_store_offset(&mut self, width: u8, slow: Label) {
        // Check MEM1 direct write bit (bit 1 of MASK_REG).
        self.a.tbz(MASK_REG, 1, slow);
        // Fold address: off = (ea & 0xbfff_ffff) ^ 0x8000_0000
        self.a.and32_imm(T6, T4, 0xbfff_ffff);
        self.a.eor32_imm(T6, T6, 0x8000_0000);
        // Bounds check: off <= 0x0180_0000 - width
        self.a.movz32(T7, 0x0180, 1);
        if width == 1 {
            self.a.cmp32(T6, T7);
            self.a.b_cond(Cond::Cs, slow);
        } else {
            self.a.sub32_imm(T7, T7, u32::from(width));
            self.a.cmp32(T6, T7);
            self.a.b_cond(Cond::Hi, slow);
        }
    }

    /// What follows a store at offset `T6`: the DSP's dirty pages, and the hook for a watched
    /// block, which returns to `resume`.
    fn emit_store_marks(&mut self, width: u8, resume: Label, live_regs: &[u8]) {
        let hook = self.a.label();
        // Mark DSP dirty 4 KiB page bitmap out of line when `DSP_REG != 0`, keeping the hot
        // store path to a single `cbnz` when `--fast=dsp` is inactive.
        let dsp_stub = self.a.label();
        let after_dsp = self.a.label();
        self.a.cbnz64(DSP_REG, dsp_stub);
        self.a.bind(after_dsp);
        self.stubs.push(ColdStub::DspDirty {
            label: dsp_stub,
            resume: after_dsp,
            width,
        });

        // Check watched1 bitmap for 32-byte block(s) touched by this store.
        self.a.lsr64_imm(T7, T6, 8);
        self.a.ldrh_reg(T7, WATCH_REG, T7);
        emit_watched_test(&mut self.a, width, hook);
        self.stubs.push(ColdStub::StoreHook {
            label: hook,
            resume,
            width,
            constants: self.float_constants,
            live_regs: live_regs.to_vec(),
        });
    }

    /// Find the MEM1 offset of an access at `T4` that the page table maps, in `T6`, or go to
    /// `miss` with nothing changed but `T6..=T8`. An access that crosses out of its page
    /// misses, as the tag of the next page differs from the one its first byte selects.
    fn emit_direct_page(&mut self, width: u8, store: bool, miss: Label) {
        let direct = offset_of!(Tlb, direct) as u32;
        let tag = if store {
            offset_of!(DirectPage, store)
        } else {
            offset_of!(DirectPage, load)
        } as u32;
        self.a
            .load_u64_offset(T7, M_REG, offset_of!(Machine, tlb) as u32, T8);
        self.a.ubfx32(T8, T4, 12, DIRECT_INDEX_BITS);
        self.a.add64_lsl(T7, T7, T8, DIRECT_SHIFT);
        self.a.ldr32_uoff(T8, T7, direct + tag);
        self.a.add32_imm(T6, T4, u32::from(width) - 1);
        self.a.lsr32_imm(T6, T6, 12);
        self.a.add32_imm(T6, T6, 1);
        self.a.cmp32(T6, T8);
        self.a.b_cond(Cond::Ne, miss);
        self.a
            .ldr32_uoff(T6, T7, direct + offset_of!(DirectPage, base) as u32);
        self.a.bfi32(T6, T4, 0, 12);
    }

    /// Lower an interior branch inside a linear superblock.
    ///
    /// - Unconditional direct forward branches continue inline at `next_insn_pc` (updating `LR` if
    ///   linking).
    /// - Conditional branches continue inline along their fallthrough (`pc + 4`) and emit an
    ///   out-of-line `ColdStub::SideExit` for the taken path.
    fn emit_interior_branch(
        &mut self,
        b: Branch,
        pc: u32,
        next_insn_pc: u32,
        completed: u32,
        prefix_loads: u32,
        prefix_stores: u32,
    ) {
        let next = pc.wrapping_add(4);
        let check_ctr = b.options & 4 == 0;
        let check_cr = b.options & 16 == 0;
        let static_target = branch_static_target(b, pc);

        if !check_ctr && !check_cr {
            debug_assert_eq!(static_target, Some(next_insn_pc));
            if b.link {
                self.a.mov_imm32(T1, next);
                self.a.str32_uoff(T1, M_REG, self.lay.lr);
            }
            return;
        }

        debug_assert_eq!(next, next_insn_pc);
        match b.target {
            Target::Link => {
                // Compute indirect target BEFORE updating LR (matches ppc::eval::branch).
                self.a.ldr32_uoff(T0, M_REG, self.lay.lr);
                self.a.and32_imm(T0, T0, !3);
            }
            Target::Count => {
                self.a.ldr32_uoff(T0, M_REG, self.lay.ctr);
                self.a.and32_imm(T0, T0, !3);
            }
            Target::Relative(_) | Target::Absolute(_) => {}
        }
        if b.link {
            self.a.mov_imm32(T1, next);
            self.a.str32_uoff(T1, M_REG, self.lay.lr);
        }

        let side_exit = self.a.label();
        if check_ctr && !check_cr {
            self.a.ldr32_uoff(T1, M_REG, self.lay.ctr);
            self.a.sub32_imm(T1, T1, 1);
            self.a.str32_uoff(T1, M_REG, self.lay.ctr);
            if b.options & 2 != 0 {
                self.a.cbz32(T1, side_exit);
            } else {
                self.a.cbnz32(T1, side_exit);
            }
        } else if !check_ctr && check_cr {
            let field = b.condition >> 2;
            let bit_in_field = b.condition & 3;
            let branch_if_one = (b.options & 8) != 0;
            if let Some((nzcv_field, signed)) = self.nzcv_cr
                && nzcv_field == field
                && let Some(cond) = nzcv_not_taken_cond(bit_in_field, signed, !branch_if_one)
            {
                self.a.b_cond(cond, side_exit);
                self.fused_branches += 1;
            } else {
                self.a.ldr32_uoff(T1, M_REG, self.lay.cr);
                let bit = 31 - u32::from(b.condition);
                if branch_if_one {
                    self.a.tbnz(T1, bit, side_exit);
                } else {
                    self.a.tbz(T1, bit, side_exit);
                }
            }
        } else {
            // Both `check_ctr` and `check_cr`.
            let fallthrough = self.a.label();
            self.a.ldr32_uoff(T1, M_REG, self.lay.ctr);
            self.a.sub32_imm(T1, T1, 1);
            self.a.str32_uoff(T1, M_REG, self.lay.ctr);
            if b.options & 2 != 0 {
                self.a.cbnz32(T1, fallthrough);
            } else {
                self.a.cbz32(T1, fallthrough);
            }
            let field = b.condition >> 2;
            let bit_in_field = b.condition & 3;
            let branch_if_one = (b.options & 8) != 0;
            if let Some((nzcv_field, signed)) = self.nzcv_cr
                && nzcv_field == field
                && let Some(cond) = nzcv_not_taken_cond(bit_in_field, signed, branch_if_one)
            {
                self.a.b_cond(cond, fallthrough);
                self.fused_branches += 1;
            } else {
                self.a.ldr32_uoff(T1, M_REG, self.lay.cr);
                let bit = 31 - u32::from(b.condition);
                if branch_if_one {
                    self.a.tbz(T1, bit, fallthrough);
                } else {
                    self.a.tbnz(T1, bit, fallthrough);
                }
            }
            self.a.b(side_exit);
            self.a.bind(fallthrough);
        }

        self.side_exits += 1;
        self.stubs.push(ColdStub::SideExit {
            label: side_exit,
            branch_pc: pc,
            completed,
            prefix_loads,
            prefix_stores,
            target: static_target,
            dirty_gprs: self.gpr.dirty_snapshot(),
            deferred_cr: self.deferred_cr,
        });
    }

    fn emit_pinned_back_edge(&mut self, loop_body: Label, pc: u32) {
        let loop_exit = self.a.label();
        self.a.cmp64(EXEC_REG, BACK_REG);
        self.a.b_cond(Cond::Hi, loop_exit);
        self.a.add64_imm(T0, EXEC_REG, self.block_len);
        self.a.cmp64(T0, ADMIT_REG);
        self.a.b_cond(Cond::Hi, loop_exit);
        self.a.cmp32_imm(INTV_REG, 2048);
        self.a.b_cond(Cond::Cs, loop_exit);
        self.a.movz32(INTV_REG, 0, 0);
        self.a.ldr64_uoff(T0, CTX_REG, ctx_off_pinned_loop_iters());
        self.a.add64_imm(T0, T0, 1);
        self.a.str64_uoff(T0, CTX_REG, ctx_off_pinned_loop_iters());
        self.a.b(loop_body);

        self.a.bind(loop_exit);
        self.gpr_flush_pinned();
        self.a.mov_imm32(T0, self.start_pc);
        self.a.str32_uoff(T0, M_REG, self.lay.pc);
        self.a.mov_imm32(T0, pc);
        self.a.str32_uoff(T0, CTX_REG, ctx_off_last_pc());
        self.a.mov_imm32(T0, self.start_pc);
        self.a.str32_uoff(T0, CTX_REG, ctx_off_exit_block_ea());
        self.a.str32_uoff(ZR, CTX_REG, ctx_off_aborted());
        self.a.ret();
    }

    fn emit_branch(&mut self, b: Branch, pc: u32) {
        debug_assert!(self.deferred_cr.is_none());
        let pinned_body = self.pinned_loop;
        if pinned_body.is_none() {
            // Flush dirty cached GPRs once before the branch split (preserves NZCV flags).
            self.gpr_flush_all();
        }

        let next = pc.wrapping_add(4);
        let static_target = match b.target {
            Target::Relative(delta) => Some(pc.wrapping_add_signed(delta)),
            Target::Absolute(address) => Some(address),
            Target::Link => {
                // Compute indirect target BEFORE updating LR or CTR (matches ppc::eval::branch).
                self.a.ldr32_uoff(T0, M_REG, self.lay.lr);
                self.a.and32_imm(T0, T0, !3);
                None
            }
            Target::Count => {
                self.a.ldr32_uoff(T0, M_REG, self.lay.ctr);
                self.a.and32_imm(T0, T0, !3);
                None
            }
        };

        if b.link {
            self.a.mov_imm32(T1, next);
            self.a.str32_uoff(T1, M_REG, self.lay.lr);
        }

        // Commit block retirement counts once before the taken/not-taken split
        // (preserves T0 and NZCV flags).
        self.emit_block_commit();

        let check_ctr = b.options & 4 == 0;
        let check_cr = b.options & 16 == 0;
        if !check_ctr && !check_cr {
            if let Some(loop_body) = pinned_body {
                debug_assert_eq!(static_target, Some(self.start_pc));
                self.emit_pinned_back_edge(loop_body, pc);
            } else if let Some(target_ea) = static_target {
                self.emit_direct_exit_at(target_ea, pc);
            } else {
                self.emit_indirect_exit_at(pc);
            }
            return;
        }

        let not_taken = self.a.label();

        if check_ctr {
            self.a.ldr32_uoff(T1, M_REG, self.lay.ctr);
            self.a.sub32_imm(T1, T1, 1);
            self.a.str32_uoff(T1, M_REG, self.lay.ctr);
            if b.options & 2 != 0 {
                self.a.cbnz32(T1, not_taken);
            } else {
                self.a.cbz32(T1, not_taken);
            }
        }

        if check_cr {
            let field = b.condition >> 2;
            let bit_in_field = b.condition & 3;
            let branch_if_one = (b.options & 8) != 0;
            if let Some((nzcv_field, signed)) = self.nzcv_cr
                && nzcv_field == field
                && let Some(cond) = nzcv_not_taken_cond(bit_in_field, signed, branch_if_one)
            {
                // Fused compare+branch on live NZCV (architectural CR was already updated above).
                self.a.b_cond(cond, not_taken);
                self.fused_branches += 1;
            } else {
                self.a.ldr32_uoff(T1, M_REG, self.lay.cr);
                let bit = 31 - u32::from(b.condition);
                if branch_if_one {
                    self.a.tbz(T1, bit, not_taken);
                } else {
                    self.a.tbnz(T1, bit, not_taken);
                }
            }
        }

        // Taken path.
        if let Some(loop_body) = pinned_body {
            debug_assert_eq!(static_target, Some(self.start_pc));
            self.emit_pinned_back_edge(loop_body, pc);
        } else if let Some(target_ea) = static_target {
            self.emit_direct_exit_at(target_ea, pc);
        } else {
            self.emit_indirect_exit_at(pc);
        }

        // Not-taken fallthrough path (always a direct static target `next`).
        self.a.bind(not_taken);
        if pinned_body.is_some() {
            self.gpr_flush_pinned();
        }
        self.emit_direct_exit_at(next, pc);
    }

    /// Save `x29`, `x30`, `T4` (`ea`), and any live cached GPR registers (`x8..=x15`) across a
    /// cold C helper call. Pinned state in `x19..=x28` is callee-saved by AAPCS64.
    fn emit_save_call_frame(&mut self, live_regs: &[u8]) {
        let pairs = live_regs.len().div_ceil(2);
        let frame = (32 + pairs * 16) as i32;
        self.a.stp64_pre(X29, X30, SP, -frame);
        self.a.stp64_off(T4, ZR, SP, 16);
        for (i, chunk) in live_regs.chunks(2).enumerate() {
            let r0 = chunk[0];
            let r1 = chunk.get(1).copied().unwrap_or(ZR);
            self.a.stp64_off(r0, r1, SP, 32 + (i as i32) * 16);
        }
    }

    /// Restore `x29`, `x30`, `T4`, live cached GPR registers, and reload `MASK_REG`.
    fn emit_restore_call_frame_and_reload_mask(&mut self, live_regs: &[u8]) {
        let pairs = live_regs.len().div_ceil(2);
        let frame = (32 + pairs * 16) as i32;
        for (i, chunk) in live_regs.chunks(2).enumerate().rev() {
            let r0 = chunk[0];
            let r1 = chunk.get(1).copied().unwrap_or(ZR);
            self.a.ldp64_off(r0, r1, SP, 32 + (i as i32) * 16);
        }
        self.a.ldp64_off(T4, ZR, SP, 16);
        self.a.ldp64_post(X29, X30, SP, frame);
        self.a
            .load_u8_offset(MASK_REG, M_REG, self.lay.fast_mem_mask, T6);
    }

    fn emit_cold_stubs(&mut self) {
        let stubs = std::mem::take(&mut self.stubs);
        let abort_count = stubs
            .iter()
            .filter(|s| matches!(s, ColdStub::Abort { .. }))
            .count();
        let shared_abort = (abort_count >= 2).then(|| self.a.label());
        let mut shared_leave = None;

        for stub in stubs {
            match stub {
                ColdStub::LoadSlow {
                    label,
                    call,
                    direct,
                    plain,
                    resume,
                    abort,
                    width,
                    reverse,
                    live_regs,
                } => {
                    self.a.bind(label);
                    if self.page_lookup {
                        let other = self.a.label();
                        self.a
                            .tbz(MASK_REG, self.lay.checked_read1.trailing_zeros(), other);
                        self.emit_direct_page(width, false, other);
                        self.a.b(direct);
                        self.a.bind(other);
                    }
                    self.emit_elsewhere(width, false, plain);
                    self.a.bind(call);
                    self.emit_save_call_frame(&live_regs);
                    self.a.mov64(X0, M_REG);
                    self.a.mov32(X1, T4);
                    self.a.mov_imm32(X2, u32::from(width));
                    self.a.mov_imm64(X16, self.helpers.load_slow as u64);
                    self.a.blr(X16);
                    self.a.mov64(T5, X0);
                    self.emit_restore_call_frame_and_reload_mask(&live_regs);
                    self.a.cmn64_imm(T5, 1);
                    self.a.b_cond(Cond::Eq, abort);
                    if reverse {
                        if width == 2 {
                            self.a.rev16_32(T5, T5);
                        } else {
                            self.a.rev32(T5, T5);
                        }
                    }
                    self.a.b(resume);
                }
                ColdStub::StoreSlow {
                    label,
                    direct,
                    resume,
                    abort,
                    leave,
                    completed,
                    width,
                    reverse,
                    val_reg,
                    live_regs,
                } => {
                    self.a.bind(label);
                    if self.page_lookup {
                        let call = self.a.label();
                        self.a.tbz(MASK_REG, 1, call);
                        self.emit_direct_page(width, true, call);
                        self.a.b(direct);
                        self.a.bind(call);
                    }
                    self.emit_memory_order(T5, val_reg, width, reverse);
                    self.emit_elsewhere(width, true, resume);
                    self.emit_save_call_frame(&live_regs);
                    self.a.mov64(X0, M_REG);
                    self.a.mov32(X1, T4);
                    self.a.mov32(X2, val_reg);
                    self.a
                        .mov_imm32(X3, u32::from(width) | (u32::from(reverse) << 8));
                    self.emit_instructions_before(X4, completed);
                    self.a.mov_imm64(X16, self.helpers.store_slow as u64);
                    self.a.blr(X16);
                    self.a.mov32(T5, X0);
                    self.emit_restore_call_frame_and_reload_mask(&live_regs);
                    self.a.cbz32(T5, abort);
                    self.a.tbnz(T5, 1, leave);
                    self.a.b(resume);
                }
                ColdStub::StoreHook {
                    label,
                    resume,
                    width,
                    constants,
                    live_regs,
                } => {
                    self.a.bind(label);
                    self.emit_save_call_frame(&live_regs);
                    self.a.mov64(X0, M_REG);
                    self.a.mov32(X1, T6);
                    self.a.mov_imm32(X2, u32::from(width));
                    self.a.mov_imm64(X16, self.helpers.store_hook as u64);
                    self.a.blr(X16);
                    self.emit_restore_call_frame_and_reload_mask(&live_regs);
                    if constants {
                        self.emit_float_constants();
                    }
                    self.a.b(resume);
                }
                ColdStub::DspDirty {
                    label,
                    resume,
                    width,
                } => {
                    self.a.bind(label);
                    // `T6` holds the MEM1 byte offset; mark its 4 KiB dirty page (and the next
                    // page if a multi-byte store straddles a 4 KiB boundary).
                    self.a.lsr32_imm(T7, T6, 12);
                    self.a.lsr64_imm(T8, T7, 6);
                    self.a.ldr64_reg_lsl3(T0, DSP_REG, T8);
                    self.a.movz64(T1, 1, 0);
                    self.a.lslv64(T1, T1, T7);
                    self.a.orr64(T0, T0, T1);
                    self.a.str64_reg_lsl3(T0, DSP_REG, T8);
                    if width > 1 {
                        self.a.add32_imm(T0, T6, u32::from(width - 1));
                        self.a.lsr32_imm(T0, T0, 12);
                        self.a.cmp32(T0, T7);
                        self.a.b_cond(Cond::Eq, resume);
                        self.a.lsr64_imm(T8, T0, 6);
                        self.a.ldr64_reg_lsl3(T1, DSP_REG, T8);
                        self.a.movz64(T2, 1, 0);
                        self.a.lslv64(T2, T2, T0);
                        self.a.orr64(T1, T1, T2);
                        self.a.str64_reg_lsl3(T1, DSP_REG, T8);
                    }
                    self.a.b(resume);
                }
                ColdStub::MtmsrHelper {
                    label,
                    resume,
                    abort,
                    src_reg,
                    completed,
                    live_regs,
                } => {
                    self.a.bind(label);
                    self.emit_save_call_frame(&live_regs);
                    self.a.mov32(X2, src_reg);
                    self.a.mov64(X0, M_REG);
                    self.a.add64_imm(X1, EXEC_REG, completed + 1);
                    self.a.mov_imm64(X16, self.helpers.mtmsr as u64);
                    self.a.blr(X16);
                    self.a.mov64(T5, X0);
                    self.emit_restore_call_frame_and_reload_mask(&live_regs);
                    self.a.cbz64(T5, abort);
                    let same = self.a.label();
                    self.a.tbz(T5, 0, same);
                    self.a.mov_imm32(INTV_REG, 0u32.wrapping_sub(completed + 1));
                    self.a.bind(same);
                    self.a.lsr64_imm(T5, T5, 1);
                    self.a.sub64_imm(BACK_REG, T5, 1);
                    self.a.b(resume);
                }
                ColdStub::SideExit {
                    label,
                    branch_pc,
                    completed,
                    prefix_loads,
                    prefix_stores,
                    target,
                    dirty_gprs,
                    deferred_cr,
                } => {
                    self.a.bind(label);
                    if let Some((field, signed)) = deferred_cr {
                        self.emit_cr_from_flags(field, signed);
                    }
                    for (guest, host) in dirty_gprs {
                        self.a.str32_uoff(host, M_REG, self.gpr_off(guest));
                    }
                    self.emit_commit_counts(completed, prefix_loads, prefix_stores);
                    if let Some(target_ea) = target {
                        self.emit_direct_exit_at(target_ea, branch_pc);
                    } else {
                        self.emit_indirect_exit_at(branch_pc);
                    }
                }
                ColdStub::Leave {
                    label,
                    pc,
                    completed,
                    base,
                    dirty_gprs,
                } => {
                    self.a.bind(label);
                    for (guest, host) in dirty_gprs {
                        self.a.str32_uoff(host, M_REG, self.gpr_off(guest));
                    }
                    if let Some(base) = base {
                        self.a.str32_uoff(T4, M_REG, self.gpr_off(base));
                    }
                    let completed = completed + 1;
                    self.a.mov_imm32(T0, pc);
                    self.a.mov_imm32(T1, completed);
                    self.a
                        .mov_imm32(T2, ctx_off_retire_buckets() + retire_bucket(completed) * 8);
                    let common = *shared_leave.get_or_insert_with(|| self.a.label());
                    self.a.b(common);
                }
                ColdStub::FloatExact(stub) => self.emit_float_exact(stub),
                ColdStub::FloatCall(stub) => self.emit_float_call_stub(stub),
                ColdStub::FloatMemory(stub) => self.emit_float_memory_stub(stub),
                ColdStub::Abort {
                    label,
                    pc,
                    completed,
                    dirty_gprs,
                } => {
                    self.a.bind(label);
                    // Flush every guest GPR modified by instructions `0..completed` before
                    // returning to the reference evaluator at the aborting `pc`.
                    for (guest, host) in dirty_gprs {
                        self.a.str32_uoff(host, M_REG, self.gpr_off(guest));
                    }
                    let bucket_off = ctx_off_retire_buckets() + retire_bucket(completed) * 8;
                    if let Some(common) = shared_abort {
                        self.a.mov_imm32(T0, pc);
                        self.a.mov_imm32(T1, completed);
                        self.a.mov_imm32(T2, bucket_off);
                        self.a.b(common);
                    } else {
                        self.a.mov_imm32(T0, pc);
                        self.a.str32_uoff(T0, M_REG, self.lay.pc);
                        if completed != 0 {
                            self.a.add64_imm(EXEC_REG, EXEC_REG, completed);
                            self.a.add32_imm(INTV_REG, INTV_REG, completed);
                        }
                        self.a.ldr64_uoff(T0, CTX_REG, bucket_off);
                        self.a.add64_imm(T0, T0, 1);
                        self.a.str64_uoff(T0, CTX_REG, bucket_off);
                        self.a.mov_imm32(T0, self.start_pc);
                        self.a.str32_uoff(T0, CTX_REG, ctx_off_exit_block_ea());
                        self.a.mov_imm32(T0, ABORTED);
                        self.a.str32_uoff(T0, CTX_REG, ctx_off_aborted());
                        self.a.mov_imm32(T0, completed);
                        self.a.str32_uoff(T0, CTX_REG, ctx_off_abort_completed());
                        self.a.ret();
                    }
                }
            }
        }

        if let Some(common) = shared_abort {
            self.a.bind(common);
            self.emit_end_inside_block(ABORTED);
        }
        if let Some(common) = shared_leave {
            self.a.bind(common);
            self.a.str32_uoff(T0, CTX_REG, ctx_off_last_pc());
            self.a.add32_imm(T0, T0, 4);
            self.emit_end_inside_block(LEFT);
        }
    }

    /// End the chain at the address in `T0` with the first `T1` instructions of the block done;
    /// `T2` is the offset of their retire bucket.
    fn emit_end_inside_block(&mut self, how: u32) {
        self.a.str32_uoff(T0, M_REG, self.lay.pc);
        self.a.add64(EXEC_REG, EXEC_REG, T1);
        self.a.add32(INTV_REG, INTV_REG, T1);
        self.a.ldr64_reg(T3, CTX_REG, T2);
        self.a.add64_imm(T3, T3, 1);
        self.a.str64_reg(T3, CTX_REG, T2);
        self.a.mov_imm32(T0, self.start_pc);
        self.a.str32_uoff(T0, CTX_REG, ctx_off_exit_block_ea());
        self.a.mov_imm32(T0, how);
        self.a.str32_uoff(T0, CTX_REG, ctx_off_aborted());
        self.a.str32_uoff(T1, CTX_REG, ctx_off_abort_completed());
        self.a.ret();
    }

    /// Put `value` into `dst` with its first byte in memory lowest, as it is if it is `raw`.
    fn emit_memory_order(&mut self, dst: u8, value: u8, width: u8, raw: bool) {
        match width {
            2 if !raw => self.a.rev16_32(dst, value),
            4 if !raw => self.a.rev32(dst, value),
            _ => self.a.mov32(dst, value),
        }
    }

    /// Put the number of instructions the chain has run before this one, the block's
    /// `completed`th, into `dst`.
    fn emit_instructions_before(&mut self, dst: u8, completed: u32) {
        if completed == 0 {
            self.a.mov64(dst, EXEC_REG);
        } else {
            self.a.add64_imm(dst, EXEC_REG, completed);
        }
    }
}

/// Go to `watched` if a 32-byte block the store at offset `T6` touches is; `T7` holds the two
/// bytes of the bitmap from the one with the first block's bit.
fn emit_watched_test(a: &mut Assembler, width: u8, watched: Label) {
    a.lsr32_imm(T8, T6, 5);
    a.and32_imm(T8, T8, 7);
    a.lsrv32(T7, T7, T8);
    if width == 1 {
        a.tbnz(T7, 0, watched);
    } else {
        a.tst32_imm(T7, 3);
        a.b_cond(Cond::Ne, watched);
    }
}

fn emit_store_bytes(a: &mut Assembler, bytes: u8, width: u8, base: u8, offset: u8) {
    match width {
        1 => a.strb_reg(bytes, base, offset),
        2 => a.strh_reg(bytes, base, offset),
        4 => a.str32_reg(bytes, base, offset),
        _ => a.str64_reg(bytes, base, offset),
    }
}
