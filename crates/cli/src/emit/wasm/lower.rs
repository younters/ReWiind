//! PowerPC `CompiledRegion` lowering to structured WebAssembly bytecode (spec 05g §4).
//!
//! Emits exact `RegionFn` bodies (`(param i32 i32 i64 i32) (result i32)`) matching the
//! `region_abi::Layout` and `pprt_*` helper protocol of `emit/llvm.rs`.

#[path = "integer.rs"]
mod integer;
#[path = "loops.rs"]
mod loops;
#[path = "play.rs"]
pub(super) mod play;
#[path = "pointers.rs"]
mod pointers;
#[path = "residency.rs"]
pub(super) mod residency;
use super::{
    Function, Helpers, Imports, PlayConfig, Tier,
    object::{BlockType, FuncBody, SymIdx, ValType},
};
use crate::emit::{
    Links,
    analysis::{self, DIRTY_CR, RegionLocals},
};
use crate::lift::{CompiledRegion, Instruction, RegionBlock};
use integer::{KnownGprs, Recipe, Val};
use alchemii_ppc::{
    Address, Assign, Branch, Cache, Float, FloatOp, HID2_PSE, MSR_DR, MSR_FP, MSR_MASK, MSR_PR, Op,
    Precision, Special, Target, Transfer, TransferKind, Value,
    recipe::{self, Bin, Emit, Reg, Un},
};
use alchemii_runtime::region_abi::Layout;
use residency::SinglePlan;
use std::rc::Rc;

// RegionFn parameters: (m: i32, entry: i32, deadline: i64, depth: i32) -> i32.
const P_M: u32 = 0;
const P_ENTRY: u32 = 1;
const P_DEADLINE: u32 = 2;
const P_DEPTH: u32 = 3;

struct Cx {
    off: u32,
    total: usize,
}

/// Shared function-level Wasm local slots for a lowered region.
struct Locals {
    sp: Option<u32>,
    base_pc: u32,
    next_block: u32,
    time: u32,
    time0: u32,
    reset: u32,
    limit: u32,
    fast_limit: u32,
    back_limit: u32,
    mem_mask: u32,
    guard: u32,
    mem1: u32,
    mem2: u32,

    watched1: u32,
    watched2: u32,
    dsp_dirty: Option<u32>,
    hid2_pse: Option<u32>,
    exit_branch_pc: u32,
    exit_target: u32,
    exit_link: u32,
    abort_pc: u32,
    abort_info: u32,
    device_exit: u32,
    block_time: u32,
    next_time: u32,
    tmp_i32_a: u32,
    tmp_i32_b: u32,
    tmp_i32_c: u32,
    tmp_i32_d: u32,
    tmp_i32_e: u32,
    /// Set when a load of the current polling period left ordinary RAM.
    idle_miss: u32,
    /// `entry_check_needed` was clear before a call that may return from an idle leaf.
    idle_direct: u32,
    /// The back-edge limit before that call.
    idle_limit: u32,
    /// The leaf-return limit the current block read from its slot.
    leaf_now: u32,
    tmp_i64_a: u32,
    tmp_i64_b: u32,
    tmp_v128_a: u32,
    tmp_v128_b: u32,
    fpr_v128: [Option<u32>; 32],
    /// Region-resident `DoublePair` (`[ps0: i64, ps1: i64]`) FPR locals.
    fpr_dp: [Option<u32>; 32],
    /// The same pairs as singles in the low two lanes of an `f32x4`.
    fpr_sp: [Option<u32>; 32],
    /// Scratch for widening and narrowing, which may happen while other scratch is live.
    convert: Option<u32>,
    gpr: [Option<u32>; 32],
    cr: Option<u32>,
    lr: Option<u32>,
    ctr: Option<u32>,
    xer: Option<u32>,
}

/// The guest-register locals on the current straight-line path.
///
/// A register is *valid* when its local holds the architectural value, and *pending* when
/// `Machine` does not hold it yet. A register that is not valid is current in `Machine`, so
/// `pending` is always a subset of `valid`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RegState {
    valid: u64,
    pending: u64,
    /// FPRs whose `fpr_dp` local is current.
    wide: u32,
    /// FPRs whose `fpr_sp` local holds values arithmetic may use.
    sp: u32,
    /// Those whose `fpr_sp` local is the exact image of both lanes. A register not in `wide`
    /// or `image` is not in a local.
    image: u32,
    /// Images without a signalling NaN, which Wasm's promotion widens exactly.
    quiet: u32,
    /// FPRs whose two lanes are proven to hold singles (spec 05 §10.3).
    proven_single: u32,
}

impl RegState {
    /// The state where two paths meet. A register one path reloads from `Machine` must not
    /// be pending on the other, so callers make the paths agree on `valid` first.
    fn join(self, other: Self) -> Self {
        let joined = Self {
            valid: self.valid & other.valid,
            pending: self.pending | other.pending,
            wide: self.wide & other.wide,
            sp: self.sp & other.sp,
            image: self.image & other.image,
            quiet: self.quiet & other.quiet,
            proven_single: self.proven_single & other.proven_single,
        };
        joined.check();
        joined
    }

    /// FPRs in a local, in either form.
    fn fprs(self) -> u32 {
        self.wide | self.image
    }

    /// Drop `mask` from the FPR locals.
    fn drop_fprs(&mut self, mask: u32) {
        self.wide &= !mask;
        self.sp &= !mask;
        self.image &= !mask;
        self.quiet &= !mask;
    }

    fn check(self) {
        debug_assert_eq!(
            self.pending & !self.valid,
            0,
            "pending register without a local"
        );
        debug_assert_eq!(self.image & !self.sp | self.quiet & !self.image, 0);
    }
}

struct Lowerer<'a> {
    play: Option<PlayConfig>,
    shard: Option<&'a play::Shard<'a>>,
    compact: bool,
    play_requires_pse: bool,
    has_mem_setup: bool,

    has_watched_setup: bool,
    /// Whether FPRs live in `fpr_dp` locals (full-tier direct Play).
    fpr_resident: bool,
    /// What the guest-register locals hold on the current path.
    regs: RegState,
    /// The integer registers that every block of a full-tier region starts with in locals.
    held: RegState,
    /// The FPRs each block of a full-tier region takes as proven singles. Empty otherwise.
    entries: Vec<u32>,
    /// FPRs that the rest of the block reads as singles before it writes them.
    later_singles: u32,
    /// Straight-line compile-time known GPR constants in Play mode.
    known: KnownGprs,
    recipe: Recipe,
    /// Lazily allocated scratch f64 locals for inline Play FP compare/convert.
    tmp_f64: [Option<u32>; 2],
    /// Lazily allocated third scratch v128 local for inline Play fused ops.
    tmp_v128_c: Option<u32>,
    f: FuncBody,
    loc: Locals,
    lay: &'a Layout,
    reg_locals: &'a RegionLocals,
    imports: &'a Imports,
    helpers: &'a Helpers,
    shard_region_syms: &'a [SymIdx],
    shard_range_start: usize,
    sp_global: Option<(SymIdx, u32)>,
    cost: u64,
    wii: bool,
    region_bits: u32,
    /// When true, register writes store straight through to `Machine`.
    through: bool,
    /// The block being emitted records in `idle_miss` whether a load left ordinary RAM.
    idle_reads: bool,
    /// Per block, the local holding the limit up to which a certified idle leaf may be
    /// skipped (`Links::idle_period`).
    leaf_until: Vec<Option<u32>>,
    /// Inside the slow arm of a floating-point run, which needs no fast paths.
    cold: bool,
    /// The checked addresses of the block being emitted.
    pointers: pointers::Pointers,
    /// Emitting a leaf's body in its caller.
    inline_leaf: bool,
    /// When true, `record_abort` branches to the shared region abort exit block.
    play_abort_trampoline: bool,
    /// Structured block depths for shared exits.
    d_returned: u32,
    d_exit: u32,
    d_abort: u32,
    d_dispatch: u32,
    /// Forward Play edges branch straight to these still-open block labels.
    forward: Vec<u32>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn lower_region(
    id: usize,
    region: &CompiledRegion,
    links: &[Links],
    cost: u64,
    wii: bool,
    region_bits: u32,
    lay: &Layout,
    imports: &Imports,
    helpers: &Helpers,
    shard_region_syms: &[SymIdx],
    shard_range_start: usize,
    offsets_sym: Option<(SymIdx, i32)>,
    single_checks: Option<(SymIdx, i32)>,
    plan: Option<&SinglePlan>,
    sp_global: Option<(SymIdx, u32)>,
    shard: Option<&play::Shard<'_>>,
) -> FuncBody {
    let compact = shard.is_some_and(|p| p.play.tiers.get(id - 1) == Some(&Tier::Compact));
    let mut regs = RegionLocals::analyze(region);
    if compact {
        regs = RegionLocals {
            has_memory: regs.has_memory,
            ..RegionLocals::default()
        };
    } else if let Some(shard) = shard {
        regs.has_memory |= shard.inlined_accesses(region, links).0;
    }
    let mut l = Lowerer::new(
        if shard.is_some() { 6 } else { 4 },
        lay,
        wii,
        cost,
        imports,
        helpers,
        &regs,
        sp_global,
        shard.map(|s| s.play.config),
    );
    l.shard = shard;
    l.compact = compact;
    l.region_bits = region_bits;
    l.shard_region_syms = shard_region_syms;
    l.shard_range_start = shard_range_start;
    if links.iter().any(|k| k.idle_call || k.idle_period != 0) {
        l.loc.idle_direct = l.f.alloc_local(ValType::I32);
        l.loc.idle_limit = l.f.alloc_local(ValType::I64);
        l.loc.leaf_now = l.f.alloc_local(ValType::I64);
    }
    l.leaf_until = links
        .iter()
        .map(|k| (k.idle_period != 0).then(|| l.f.alloc_local(ValType::I64)))
        .collect();

    if shard.is_some() {
        l.play_body(region, links, offsets_sym, single_checks, plan);
    } else {
        l.emit_region_body(id, region, links, offsets_sym);
    }
    l.f.i32_const(0);

    l.f
}

impl<'a> Lowerer<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        params: u32,
        lay: &'a Layout,
        wii: bool,
        cost: u64,
        imports: &'a Imports,
        helpers: &'a Helpers,
        reg_locals: &'a RegionLocals,
        sp_global: Option<(SymIdx, u32)>,
        play: Option<PlayConfig>,
    ) -> Self {
        let mut f = FuncBody::new(params);
        let needs_sp = reg_locals.has_memory && sp_global.is_some();
        let sp = needs_sp.then(|| f.alloc_local(ValType::I32));
        // Play has no RegionFn clock or delayed exit state. Avoid reserving
        // slots for these in every direct call frame.
        let exact = |f: &mut FuncBody, ty| {
            if play.is_none() {
                f.alloc_local(ty)
            } else {
                u32::MAX
            }
        };
        let loc = Locals {
            sp,
            base_pc: if play.is_some() {
                play::BASE
            } else {
                f.alloc_local(ValType::I32)
            },
            next_block: if play.is_some() {
                P_ENTRY
            } else {
                f.alloc_local(ValType::I32)
            },
            time: exact(&mut f, ValType::I64),
            time0: exact(&mut f, ValType::I64),
            reset: exact(&mut f, ValType::I64),
            limit: exact(&mut f, ValType::I64),
            fast_limit: exact(&mut f, ValType::I64),
            back_limit: exact(&mut f, ValType::I64),
            mem_mask: f.alloc_local(ValType::I32),
            guard: exact(&mut f, ValType::I64),
            mem1: f.alloc_local(ValType::I32),
            mem2: f.alloc_local(ValType::I32),
            watched1: if play.is_some() {
                f.alloc_local(ValType::I32)
            } else {
                u32::MAX
            },
            watched2: if play.is_some() && wii {
                f.alloc_local(ValType::I32)
            } else {
                u32::MAX
            },
            dsp_dirty: None,
            hid2_pse: None,
            exit_branch_pc: exact(&mut f, ValType::I32),
            exit_target: f.alloc_local(ValType::I32),
            exit_link: exact(&mut f, ValType::I32),
            abort_pc: exact(&mut f, ValType::I32),
            abort_info: exact(&mut f, ValType::I32),
            device_exit: exact(&mut f, ValType::I32),
            block_time: exact(&mut f, ValType::I64),
            next_time: exact(&mut f, ValType::I64),
            tmp_i32_a: f.alloc_local(ValType::I32),
            tmp_i32_b: f.alloc_local(ValType::I32),
            tmp_i32_c: f.alloc_local(ValType::I32),
            tmp_i32_d: f.alloc_local(ValType::I32),
            tmp_i32_e: f.alloc_local(ValType::I32),
            idle_miss: f.alloc_local(ValType::I32),
            idle_direct: u32::MAX,
            idle_limit: u32::MAX,
            leaf_now: u32::MAX,
            tmp_i64_a: f.alloc_local(ValType::I64),
            tmp_i64_b: f.alloc_local(ValType::I64),
            tmp_v128_a: if play.is_some() {
                f.alloc_local(ValType::V128)
            } else {
                u32::MAX
            },
            tmp_v128_b: if play.is_some() {
                f.alloc_local(ValType::V128)
            } else {
                u32::MAX
            },
            fpr_v128: [None; 32],
            fpr_dp: [None; 32],
            fpr_sp: [None; 32],
            convert: None,
            gpr: std::array::from_fn(|r| {
                (reg_locals.gpr_used & (1u32 << r) != 0).then(|| f.alloc_local(ValType::I32))
            }),
            cr: reg_locals.cr_used.then(|| f.alloc_local(ValType::I32)),
            lr: reg_locals.lr_used.then(|| f.alloc_local(ValType::I32)),
            ctr: reg_locals.ctr_used.then(|| f.alloc_local(ValType::I32)),
            xer: reg_locals.xer_used.then(|| f.alloc_local(ValType::I32)),
        };

        Self {
            play,
            shard: None,
            compact: false,
            play_requires_pse: false,
            has_mem_setup: false,

            has_watched_setup: false,
            fpr_resident: false,
            regs: RegState::default(),
            held: RegState::default(),
            entries: Vec::new(),
            later_singles: 0,
            known: [None; 32],
            recipe: Recipe::NEW,
            tmp_f64: [None; 2],
            tmp_v128_c: None,
            f,
            loc,
            lay,
            reg_locals,
            imports,
            helpers,
            shard_region_syms: &[],
            shard_range_start: 0,
            sp_global: needs_sp.then(|| sp_global.expect("sp_global present")),
            cost,
            wii,
            region_bits: 0,
            through: false,
            idle_reads: false,
            leaf_until: Vec::new(),
            cold: false,
            pointers: pointers::Pointers::default(),
            inline_leaf: false,
            play_abort_trampoline: false,

            d_returned: 0,
            d_exit: 0,
            d_abort: 0,
            d_dispatch: 0,
            forward: Vec::new(),
        }
    }
}
impl Lowerer<'_> {
    fn ret_const(&mut self, val: i32) {
        self.f.i32_const(val);
        self.f.return_();
    }

    fn mload_i8(&mut self, offset: u32) {
        self.f.local_get(P_M);
        self.f.i32_load8_u(0, offset);
    }

    fn mload_i16(&mut self, offset: u32) {
        self.f.local_get(P_M);
        self.f.i32_load16_u(1, offset);
    }

    fn mload_i32(&mut self, offset: u32) {
        self.f.local_get(P_M);
        self.f.i32_load(2, offset);
    }

    fn mload_i64(&mut self, offset: u32) {
        self.f.local_get(P_M);
        self.f.i64_load(3, offset);
    }

    /// Load a 64-bit buffer pointer published in `region_abi::Pointers` as a 32-bit Wasm address.
    fn mload_ptr(&mut self, offset: u32) {
        self.mload_i32(offset);
    }

    fn mstore_i16_val(&mut self, offset: u32, emit_val: impl FnOnce(&mut Self)) {
        self.f.local_get(P_M);
        emit_val(self);
        self.f.i32_store16(1, offset);
    }

    fn mstore_i32_val(&mut self, offset: u32, emit_val: impl FnOnce(&mut Self)) {
        self.f.local_get(P_M);
        emit_val(self);
        self.f.i32_store(2, offset);
    }

    fn mstore_i64_val(&mut self, offset: u32, emit_val: impl FnOnce(&mut Self)) {
        self.f.local_get(P_M);
        emit_val(self);
        self.f.i64_store(3, offset);
    }

    fn reg_slot(&self, reg: Reg) -> (Option<u32>, u32) {
        match reg {
            Reg::Gpr(r) => (
                self.loc.gpr[usize::from(r)],
                self.lay.gpr + 4 * u32::from(r),
            ),
            Reg::Cr => (self.loc.cr, self.lay.cr),
            Reg::Lr => (self.loc.lr, self.lay.lr),
            Reg::Ctr => (self.loc.ctr, self.lay.ctr),
            Reg::Xer => (self.loc.xer, self.lay.xer),
        }
    }

    fn push_reg(&mut self, reg: Reg) {
        if self.play.is_some()
            && !self.compact
            && let Reg::Gpr(r) = reg
            && let Some(c) = self.known[usize::from(r)]
        {
            self.f.i32_const(c as i32);
            return;
        }
        let (local, offset) = self.reg_slot(reg);
        if let Some(idx) = local {
            if self.play.is_some() && self.regs.valid & reg.bit() == 0 {
                self.mload_i32(offset);
                self.f.local_tee(idx);
                self.regs.valid |= reg.bit();
                return;
            }
            self.f.local_get(idx);
        } else {
            self.mload_i32(offset);
        }
    }

    /// Pop an i32 value from the stack and write it to `reg`.
    fn store_reg_from_stack(&mut self, reg: Reg) {
        if let Reg::Gpr(r) = reg {
            self.known[usize::from(r)] = None;
        }
        let (local, offset) = self.reg_slot(reg);
        if let Some(idx) = local {
            if !self.through && (!self.inline_leaf || self.writes_reg(reg)) {
                self.f.local_set(idx);
                self.regs.pending |= reg.bit();
                self.regs.valid |= reg.bit();
                return;
            }
            // The local stays current too. A join with a path that only left the
            // write pending must not reload the old value from Machine.
            self.regs.valid |= reg.bit();
            self.f.local_tee(idx);
        }
        self.f.local_set(self.loc.tmp_i32_d);
        self.f.local_get(P_M);
        self.f.local_get(self.loc.tmp_i32_d);
        self.f.i32_store(2, offset);
    }

    /// Whether the region's own code writes `reg`, so its exits publish it.
    fn writes_reg(&self, reg: Reg) -> bool {
        let locals = self.reg_locals;
        match reg {
            Reg::Gpr(r) => locals.gpr_written & (1 << r) != 0,
            Reg::Cr => locals.cr_written,
            Reg::Lr => locals.lr_written,
            Reg::Ctr => locals.ctr_written,
            Reg::Xer => locals.xer_written,
        }
    }

    fn store_reg_mask(&mut self, mask: u64) {
        for reg in Reg::all() {
            if mask & reg.bit() != 0
                && self.writes_reg(reg)
                && let (Some(idx), offset) = self.reg_slot(reg)
            {
                self.f.local_get(P_M);
                self.f.local_get(idx);
                self.f.i32_store(2, offset);
            }
        }
    }

    /// The local holding `r` as doubles, when this path has it.
    fn fpr_local(&self, r: u8) -> Option<u32> {
        (self.regs.wide & (1u32 << r) != 0)
            .then(|| self.loc.fpr_dp[usize::from(r)].expect("wide FPR has a local"))
    }

    /// The local holding the exact singles of `r`, when this path has it.
    fn fpr_image(&self, r: u8) -> Option<u32> {
        (self.regs.image & (1u32 << r) != 0)
            .then(|| self.loc.fpr_sp[usize::from(r)].expect("FPR image has a local"))
    }

    /// Load every FPR in `mask` that this path does not hold yet, in either form. Callers do
    /// this before they open a conditional arm, so both arms agree on what the locals hold.
    fn hold_fprs(&mut self, mask: u32) {
        if self.fpr_resident {
            self.reload_fpr_mask(mask & !self.regs.fprs());
        }
    }

    /// Hold every FPR in `mask` as doubles.
    fn ensure_fprs(&mut self, mask: u32) {
        self.hold_fprs(mask);
        for r in 0..32u8 {
            if self.fpr_resident && mask & !self.regs.wide & (1u32 << r) != 0 {
                self.push_fpr_v128(r);
                let idx = self.fpr_dp_local(r);
                self.f.local_set(idx);
                self.regs.wide |= 1u32 << r;
            }
        }
    }

    /// Hold the exact singles of every FPR in `mask`, which are all proven.
    fn ensure_images(&mut self, mask: u32) {
        self.hold_fprs(mask);
        for r in 0..32u8 {
            let bit = 1u32 << r;
            if mask & !self.regs.image & bit == 0 {
                continue;
            }
            let wide = self.fpr_local(r).expect("held FPR has a form");
            let idx = self.fpr_sp_local(r);
            self.push_narrow_pair(wide);
            self.f.local_set(idx);
            self.regs.sp |= bit;
            self.regs.image |= bit;
            self.regs.quiet &= !bit;
        }
    }

    /// Hold singles that arithmetic may read for every FPR in `mask`, which are all proven.
    /// A signalling NaN may turn quiet, as it does in the operation itself.
    fn ensure_singles(&mut self, mask: u32) {
        self.hold_fprs(mask);
        for r in 0..32u8 {
            let bit = 1u32 << r;
            if mask & !self.regs.sp & bit != 0 {
                let idx = self.fpr_sp_local(r);
                self.push_fpr_v128(r);
                self.f.f32x4_demote_f64x2_zero();
                self.f.local_set(idx);
                self.regs.sp |= bit;
            }
        }
    }

    fn fpr_dp_local(&mut self, r: u8) -> u32 {
        let slot = &mut self.loc.fpr_dp[usize::from(r)];
        *slot.get_or_insert_with(|| self.f.alloc_local(ValType::V128))
    }

    fn fpr_sp_local(&mut self, r: u8) -> u32 {
        let slot = &mut self.loc.fpr_sp[usize::from(r)];
        *slot.get_or_insert_with(|| self.f.alloc_local(ValType::V128))
    }

    /// Set the local of `r` from doubles on the stack and mark it current.
    fn set_fpr_local(&mut self, r: u8) {
        let idx = self.fpr_dp_local(r);
        self.f.local_set(idx);
        self.regs.drop_fprs(1u32 << r);
        self.regs.wide |= 1u32 << r;
    }

    /// Write `r` from exact singles on the stack. `quiet` says none is a signalling NaN.
    fn store_fpr_image_from_stack(&mut self, r: u8, quiet: bool) {
        debug_assert!(self.fpr_resident && !self.through);
        let idx = self.fpr_sp_local(r);
        self.f.local_set(idx);
        let bit = 1u32 << r;
        self.regs.drop_fprs(bit);
        self.regs.sp |= bit;
        self.regs.image |= bit;
        self.regs.quiet |= if quiet { bit } else { 0 };
        self.store_fpr(r);
    }

    /// Widen the singles in the low lanes of `image`, keeping every NaN's bits, which Wasm's
    /// promotion does not. The arm for NaNs is marked cold, so that the engine spills no
    /// registers for it, and makes no calls.
    fn push_widen_pair(&mut self, image: u32) {
        self.f.local_get(image);
        self.f.local_get(image);
        self.f.f32x4_eq();
        self.f.i32x4_all_true();
        self.f.if_(BlockType::V128);
        self.f.local_get(image);
        self.f.f64x2_promote_low_f32x4();
        self.f.else_();
        self.f.cold();
        self.push_widen_exact(image);
        self.f.end();
    }

    /// [`Self::push_widen_pair`] for any values: promotion could change the bits of a NaN.
    fn push_widen_exact(&mut self, image: u32) {
        let splat = |x: u64| (u128::from(x) << 64 | u128::from(x)).to_le_bytes();
        let bits = self.convert_local();
        self.f.local_get(image);
        self.f.i64x2_extend_low_i32x4_u();
        self.f.local_tee(bits);
        self.f.i32_const(29);
        self.f.i64x2_shl();
        self.f.v128_const(splat(f64::INFINITY.to_bits()));
        self.f.v128_or();
        self.f.local_get(bits);
        self.f.i32_const(32);
        self.f.i64x2_shl();
        self.f.v128_const(splat(1 << 63));
        self.f.v128_and();
        self.f.v128_or();
        self.f.local_get(image);
        self.f.f64x2_promote_low_f32x4();
        self.f.args(&[image, image]);
        self.f.f32x4_ne();
        self.f.i64x2_extend_low_i32x4_s();
        self.f.v128_bitselect();
    }

    /// The exact images of two doubles that each hold a single, in the low lanes.
    fn push_narrow_pair(&mut self, wide: u32) {
        let splat = |x: u64| (u128::from(x) << 64 | u128::from(x)).to_le_bytes();
        let tmp = self.convert_local();
        // The low word of each 64-bit lane.
        const PACK: [u8; 16] = [0, 1, 2, 3, 8, 9, 10, 11, 0, 1, 2, 3, 8, 9, 10, 11];
        self.f.local_get(wide);
        self.f.i32_const(32);
        self.f.i64x2_shr_u();
        self.f.v128_const(splat(0xc000_0000));
        self.f.v128_and();
        self.f.local_get(wide);
        self.f.i32_const(29);
        self.f.i64x2_shr_u();
        self.f.v128_const(splat(0x3fff_ffff));
        self.f.v128_and();
        self.f.v128_or();
        self.f.local_tee(tmp);
        self.f.local_get(tmp);
        self.f.i8x16_shuffle(PACK);
        self.f.local_get(wide);
        self.f.f32x4_demote_f64x2_zero();
        self.f.args(&[wide, wide]);
        self.f.f64x2_ne();
        self.f.local_tee(tmp);
        self.f.local_get(tmp);
        self.f.i8x16_shuffle(PACK);
        self.f.v128_bitselect();
    }

    fn convert_local(&mut self) -> u32 {
        *self
            .loc
            .convert
            .get_or_insert_with(|| self.f.alloc_local(ValType::V128))
    }

    fn push_fpr_v128(&mut self, r: u8) {
        if let Some(idx) = self.fpr_local(r) {
            self.f.local_get(idx);
        } else if let Some(idx) = self.fpr_image(r) {
            if self.regs.quiet & (1u32 << r) != 0 {
                self.f.local_get(idx);
                self.f.f64x2_promote_low_f32x4();
                return;
            }
            self.push_widen_pair(idx);
        } else {
            self.f.local_get(P_M);
            self.f.v128_load(3, self.lay.fpr + 16 * u32::from(r));
        }
    }

    /// Push both lanes as doubles for arithmetic, which quiets a signalling NaN anyway.
    fn push_fpr_operand(&mut self, r: u8) {
        if self.regs.wide & (1u32 << r) == 0 && self.regs.sp & (1u32 << r) != 0 {
            let idx = self.fpr_sp_local(r);
            self.f.local_get(idx);
            self.f.f64x2_promote_low_f32x4();
        } else {
            self.push_fpr_v128(r);
        }
    }

    fn push_fpr_lane_i64(&mut self, r: u8, lane: u8) {
        if self.regs.fprs() & (1u32 << r) != 0 {
            self.push_fpr_v128(r);
            self.f.i64x2_extract_lane(lane);
        } else {
            self.mload_i64(self.lay.fpr + 16 * u32::from(r) + 8 * u32::from(lane));
        }
    }

    /// Push the first half of `r`, which holds a single, for arithmetic.
    fn push_fpr_f32(&mut self, r: u8) {
        if self.regs.sp & (1u32 << r) != 0 {
            let idx = self.fpr_sp_local(r);
            self.f.local_get(idx);
            self.f.f32x4_extract_lane(0);
        } else {
            self.push_fpr_lane_f64(r, 0);
            self.f.f32_demote_f64();
        }
    }

    /// Push one lane for arithmetic or a comparison.
    fn push_fpr_lane_f64(&mut self, r: u8, lane: u8) {
        if let Some(idx) = self.fpr_local(r) {
            self.f.local_get(idx);
            self.f.f64x2_extract_lane(lane);
        } else if let Some(idx) = self.fpr_image(r) {
            self.f.local_get(idx);
            self.f.f32x4_extract_lane(lane);
            self.f.f64_promote_f32();
        } else {
            self.mload_i64(self.lay.fpr + 16 * u32::from(r) + 8 * u32::from(lane));
            self.f.f64_reinterpret_i64();
        }
    }

    /// Push the 32 bits `stfs` stores for `r`.
    fn push_fpr_single_bits(&mut self, r: u8) {
        if let Some(idx) = self.fpr_image(r) {
            self.f.local_get(idx);
            self.f.i32x4_extract_lane(0);
        } else {
            self.push_fpr_lane_i64(r, 0);
            self.emit_narrow_single_inline();
        }
    }

    fn store_fpr_v128_from_stack(&mut self, r: u8) {
        if self.fpr_resident {
            self.set_fpr_local(r);
            self.store_fpr(r);
        } else {
            self.f.local_set(self.loc.tmp_v128_a);
            self.f.local_get(P_M);
            self.f.local_get(self.loc.tmp_v128_a);
            self.f.v128_store(3, self.lay.fpr + 16 * u32::from(r));
        }
    }

    /// Write ps0 and keep ps1. Without a local for the pair, the half goes straight to
    /// `Machine`, which is cheaper than loading the other half.
    fn store_fpr_ps0_i64_from_stack(&mut self, r: u8) {
        self.f.local_set(self.loc.tmp_i64_a);
        if self.regs.fprs() & (1u32 << r) != 0 {
            self.push_fpr_v128(r);
            self.f.local_get(self.loc.tmp_i64_a);
            self.f.i64x2_replace_lane(0);
            self.set_fpr_local(r);
        }
        self.mstore_i64_val(self.lay.fpr + 16 * u32::from(r), |s| {
            s.f.local_get(s.loc.tmp_i64_a);
        });
    }

    fn store_fpr_splat_i64_from_stack(&mut self, r: u8) {
        if self.fpr_resident {
            self.f.i64x2_splat();
            self.store_fpr_v128_from_stack(r);
        } else {
            self.f.local_set(self.loc.tmp_i64_b);
            let fpr_off = self.lay.fpr + 16 * u32::from(r);
            self.mstore_i64_val(fpr_off, |s| s.f.local_get(s.loc.tmp_i64_b));
            if self.play.is_none() {
                self.push_hid2_pse();
                self.f.if_(BlockType::Empty);
            }
            self.mstore_i64_val(fpr_off + 8, |s| s.f.local_get(s.loc.tmp_i64_b));
            if self.play.is_none() {
                self.f.end();
            }
        }
    }

    /// Write the local of `r` to `Machine`.
    fn store_fpr(&mut self, r: u8) {
        self.f.local_get(P_M);
        self.push_fpr_v128(r);
        self.f.v128_store(3, self.lay.fpr + 16 * u32::from(r));
    }

    /// Load `mask` from `Machine`, replacing whatever the locals held.
    fn reload_fpr_mask(&mut self, mask: u32) {
        for r in 0..32u8 {
            if mask & (1u32 << r) != 0 {
                self.f.local_get(P_M);
                self.f.v128_load(3, self.lay.fpr + 16 * u32::from(r));
                self.set_fpr_local(r);
            }
        }
    }

    /// A helper wrote these registers in `Machine`. The next use reloads them.
    fn forget_fprs(&mut self, mask: u32) {
        self.regs.drop_fprs(mask);
    }

    /// End a cold arm whose fast twin left `fast`. The cold arm does the extra work, so the
    /// code after the join finds everything the fast arm kept in locals.
    fn meet(&mut self, fast: RegState) {
        let lost = self.regs.pending & !fast.valid;
        self.store_reg_mask(lost);
        self.regs.pending &= !lost;
        self.load_regs(fast.valid & !self.regs.valid);
        let images = fast.image & !self.regs.image & self.regs.proven_single;
        self.ensure_images(images & self.later_singles);
        self.regs = fast.join(self.regs);
    }

    /// Load `mask` from `Machine`, replacing whatever the locals held.
    fn load_regs(&mut self, mask: u64) {
        for r in Reg::all() {
            if mask & r.bit() != 0
                && let (Some(idx), offset) = self.reg_slot(r)
            {
                self.mload_i32(offset);
                self.f.local_set(idx);
                self.regs.valid |= r.bit();
            }
        }
    }

    fn store_pending(&mut self) {
        self.store_reg_mask(self.regs.pending);
    }

    fn commit(&mut self) {
        self.store_pending();
        self.regs.pending = 0;
    }

    fn reload_registers(&mut self) {
        for r in 0..32u8 {
            if let Some(idx) = self.loc.gpr[usize::from(r)] {
                self.mload_i32(self.lay.gpr + 4 * u32::from(r));
                self.f.local_set(idx);
            }
        }
        for (local, offset) in [
            (self.loc.cr, self.lay.cr),
            (self.loc.lr, self.lay.lr),
            (self.loc.ctr, self.lay.ctr),
            (self.loc.xer, self.lay.xer),
        ] {
            if let Some(idx) = local {
                self.mload_i32(offset);
                self.f.local_set(idx);
            }
        }
    }

    fn update_limit(&mut self) {
        // limit = umin(fast_limit, back_limit)
        self.f.local_get(self.loc.fast_limit);
        self.f.local_get(self.loc.back_limit);
        self.f.local_get(self.loc.fast_limit);
        self.f.local_get(self.loc.back_limit);
        self.f.i64_lt_u();
        self.f.select();
        self.f.local_set(self.loc.limit);
    }

    fn load_limits(&mut self) {
        self.mload_i64(self.lay.fast_limit);
        self.f.local_set(self.loc.fast_limit);
        self.mload_i64(self.lay.back_limit);
        self.f.local_set(self.loc.back_limit);
        self.update_limit();
        if self.reg_locals.has_memory {
            self.mload_i8(self.lay.fast_mem_mask);
            self.f.i32_const((!self.lay.fifo_mapped) as i32);
            self.f.i32_and();
            self.f.local_set(self.loc.mem_mask);
        }
    }

    fn start_clock_from_machine(&mut self, clear_interval: bool) {
        self.mload_i64(self.lay.time);
        self.f.local_tee(self.loc.time);
        self.f.local_set(self.loc.time0);
        if clear_interval {
            self.f.local_get(self.loc.time);
            self.f.local_set(self.loc.reset);
        } else {
            self.f.local_get(self.loc.time);
            self.mload_i16(self.lay.interval);
            self.f.i64_extend_i32_u();
            if self.cost != 1 {
                self.f.i64_const(self.cost as i64);
                self.f.i64_mul();
            }
            self.f.i64_sub();
            self.f.local_set(self.loc.reset);
        }
    }

    fn reload_clock(&mut self) {
        self.start_clock_from_machine(true);
        self.mload_i64(self.lay.fast_limit);
        self.f.local_set(self.loc.fast_limit);
        self.mload_i64(self.lay.back_limit);
        self.f.local_set(self.loc.back_limit);
        self.update_limit();
    }

    fn resume(&mut self, registers: bool, clear_interval: bool) {
        if registers {
            self.reload_registers();
        }
        self.start_clock_from_machine(clear_interval);
        self.load_limits();
    }

    fn push_count(&mut self, since_local: u32, time_local: u32) {
        self.f.local_get(time_local);
        self.f.local_get(since_local);
        self.f.i64_sub();
        if self.cost != 1 {
            self.f.i64_const(self.cost as i64);
            self.f.i64_div_u();
        }
        self.f.i32_wrap_i64();
    }

    fn push_executed_at(&mut self, time_local: u32) {
        self.push_count(self.loc.time0, time_local);
    }

    fn push_interval_at(&mut self, time_local: u32) {
        self.push_count(self.loc.reset, time_local);
        self.f.i32_const(2047);
        self.f.i32_and();
    }

    /// `Machine::sync_region`, inline. `executed_local` holds the executed count,
    /// `interval_val` is pushed by closure.
    fn sync_region(&mut self, executed_local: u32, emit_interval: impl FnOnce(&mut Self)) {
        self.mstore_i16_val(self.lay.interval, emit_interval);
        self.f.local_get(executed_local);
        self.f.if_(BlockType::Empty);
        // count = zext(executed), cycles = count * cost
        self.f.local_get(executed_local);
        self.f.i64_extend_i32_u();
        self.f.local_tee(self.loc.tmp_i64_a);
        if self.cost != 1 {
            self.f.i64_const(self.cost as i64);
            self.f.i64_mul();
        }
        self.f.local_set(self.loc.tmp_i64_b);
        for (offset, amount_local) in [
            (self.lay.time, self.loc.tmp_i64_b),
            (self.lay.pending_clock_cycles, self.loc.tmp_i64_b),
            (self.lay.translated, self.loc.tmp_i64_a),
        ] {
            self.mstore_i64_val(offset, |s| {
                s.mload_i64(offset);
                s.f.local_get(amount_local);
                s.f.i64_add();
            });
        }
        self.f.end();
    }

    fn push_pc(&mut self, offset: u32) {
        self.f.local_get(self.loc.base_pc);
        if offset != 0 {
            self.f.i32_const(offset as i32);
            self.f.i32_add();
        }
    }

    fn push_access_time(&mut self, offset: usize) {
        if let Some(play) = self.play {
            self.mload_i64(play.play_lay.slice_end);
            self.f.local_get(play::CD);
            self.f.i64_extend_i32_s();
            self.f.i64_sub();
        } else {
            self.f.local_get(self.loc.block_time);
        }
        let delta = offset as u64 * self.cost;
        if delta != 0 {
            self.f.i64_const(delta as i64);
            self.f.i64_add();
        }
    }

    fn emit_abort(&mut self, cx: &Cx, completed: usize, device: bool) {
        self.f.cold();
        if self.play.is_some() {
            self.play_abort(cx, completed, u32::from(device));
            return;
        }
        self.push_pc(cx.off);
        self.f.local_set(self.loc.abort_pc);
        let info = ((cx.total as u32) << 16) | (completed as u32);
        self.f.i32_const(info as i32);
        self.f.local_set(self.loc.abort_info);
        self.f.i32_const(i32::from(device));
        self.f.local_set(self.loc.device_exit);
        self.store_pending();
        let rel = self.f.rel_depth(self.d_abort);
        self.f.br(rel);
    }

    fn emit_abort_if_top(&mut self, cx: &Cx, completed: usize) {
        self.f.if_(BlockType::Empty);
        self.emit_abort(cx, completed, false);
        self.f.end();
    }

    fn emit_exit(&mut self, branch_pc_local: u32, target_local: u32, link: u32) {
        self.f.local_get(branch_pc_local);
        self.f.local_set(self.loc.exit_branch_pc);
        self.f.local_get(target_local);
        self.f.local_set(self.loc.exit_target);
        self.f.i32_const(link as i32);
        self.f.local_set(self.loc.exit_link);
        self.store_pending();
        let rel = self.f.rel_depth(self.d_exit);
        self.f.br(rel);
    }

    /// An option bit is on the stack: whether it is set and the entry is a block in `mask`.
    fn library_block_hit(&mut self, blocks: usize, mask: u64) {
        self.f.i32_const(0);
        self.f.i32_ne();
        if blocks > 1 {
            if blocks > 32 {
                self.f.i64_const(1);
                self.f.local_get(P_ENTRY);
                self.f.i64_extend_i32_u();
                self.f.i64_shl();
                self.f.i64_const(mask as i64);
                self.f.i64_and();
                self.f.i64_const(0);
                self.f.i64_ne();
            } else {
                self.f.i32_const(1);
                self.f.local_get(P_ENTRY);
                self.f.i32_shl();
                self.f.i32_const(mask as i32);
                self.f.i32_and();
                self.f.i32_const(0);
                self.f.i32_ne();
            }
            self.f.i32_and();
        }
    }

    fn emit_region_body(
        &mut self,
        id: usize,
        region: &CompiledRegion,
        links: &[Links],
        offsets_sym: Option<(SymIdx, i32)>,
    ) {
        let blocks = region.blocks.len();
        // Compute base_pc = machine.pc - block_offsets[entry].
        if blocks == 1 {
            self.mload_i32(self.lay.pc);
            self.f.local_set(self.loc.base_pc);
        } else {
            self.f.local_get(P_ENTRY);
            self.f.i32_const(blocks as i32);
            self.f.i32_ge_u();
            self.f.if_(BlockType::Empty);
            self.f.cold();
            self.ret_const(0);
            self.f.end();

            let (sym, addend) = offsets_sym.expect("multi-block region has offsets table");
            self.mload_i32(self.lay.pc);
            self.f.i32_const_memory_addr(sym, addend);
            self.f.local_get(P_ENTRY);
            self.f.i32_const(2);
            self.f.i32_shl();
            self.f.i32_add();
            self.f.i32_load(2, 0);
            self.f.i32_sub();
            self.f.local_set(self.loc.base_pc);
        }

        // Entry verification when `entry_check_needed` is set.
        self.mload_i8(self.lay.entry_check_needed);
        self.f.if_(BlockType::Empty);
        self.f.cold();
        self.f.local_get(P_M);
        self.f.local_get(self.loc.base_pc);
        self.push_pc(region.span_bytes.saturating_sub(4));
        self.f.i32_const(id as i32);
        self.f.local_get(P_ENTRY);
        let (sym, idx) = self.imports.verify_region_entry;
        self.f.call(sym, idx);
        self.f.i32_eqz();
        self.f.if_(BlockType::Empty);
        self.f.local_get(P_M);
        self.f.local_get(P_DEADLINE);
        let (sym, idx) = self.imports.boundary_step;
        self.f.call(sym, idx);
        self.ret_const(0);
        self.f.end();
        self.f.end();

        // Library shortcut hook (spec 05b).
        let library_blocks = |option: u8| {
            links.iter().enumerate().fold(0u64, |acc, (slot, link)| {
                acc | (u64::from(link.library_options & option != 0) << slot)
            })
        };
        let looks = library_blocks(alchemii_runtime::LIBRARY_LOOKS);
        if looks != 0 {
            // The runtime only reads the arguments, so it is asked however the block is entered.
            self.mload_i8(self.lay.library_options);
            self.f.i32_const(alchemii_runtime::LIBRARY_LOOKS.into());
            self.f.i32_and();
            self.library_block_hit(blocks, looks);
            self.f.if_(BlockType::Empty);
            self.f.local_get(P_M);
            self.f.local_get(P_DEADLINE);
            let (sym, idx) = self.imports.try_library_entry;
            self.f.call(sym, idx);
            self.f.if_(BlockType::Empty);
            self.ret_const(0);
            self.f.end();
            self.f.end();
        }
        let library_masks = [
            alchemii_runtime::RESERVED_ENTRY,
            alchemii_runtime::LIBRARY_MEMORY,
        ]
        .map(|option| (option, library_blocks(option)));
        if library_masks.iter().any(|&(_, mask)| mask != 0) {
            self.f.local_get(P_DEPTH);
            self.f.if_(BlockType::Empty);
            self.mload_i8(self.lay.library_options);
            self.f.local_set(self.loc.tmp_i32_a);
            self.f.i32_const(0);
            self.f.local_set(self.loc.tmp_i32_b); // any ready
            self.f.i32_const(0);
            self.f.local_set(self.loc.tmp_i32_c); // any worthwhile
            for (option, mask) in library_masks {
                if mask == 0 {
                    continue;
                }
                self.f.local_get(self.loc.tmp_i32_a);
                self.f.i32_const(i32::from(option));
                self.f.i32_and();
                self.library_block_hit(blocks, mask);
                self.f.if_(BlockType::Empty);
                self.f.i32_const(1);
                self.f.local_set(self.loc.tmp_i32_b);
                let register = if option == alchemii_runtime::RESERVED_ENTRY {
                    4
                } else {
                    5
                };
                self.mload_i32(self.lay.gpr + 4 * register);
                self.f
                    .i32_const(alchemii_runtime::LIBRARY_MIN_ARGUMENT as i32);
                self.f.i32_ge_u();
                self.f.if_(BlockType::Empty);
                self.f.i32_const(1);
                self.f.local_set(self.loc.tmp_i32_c);
                self.f.end();
                self.f.end();
            }
            self.f.local_get(self.loc.tmp_i32_b);
            self.f.if_(BlockType::Empty);
            self.f.local_get(self.loc.tmp_i32_c);
            self.f.if_(BlockType::Empty);
            self.f.local_get(P_M);
            self.f.local_get(P_DEADLINE);
            let (sym, idx) = self.imports.try_library_entry;
            self.f.call(sym, idx);
            self.f.if_(BlockType::Empty);
            self.ret_const(0);
            self.f.end();
            self.f.else_();
            self.mstore_i64_val(self.lay.library_short_calls, |s| {
                s.mload_i64(s.lay.library_short_calls);
                s.f.i64_const(1);
                s.f.i64_add();
            });
            self.f.end();
            self.f.end();
            self.f.end();
        }

        // Initialize clock, limits, call guard, RAM pointers, and guest register locals.
        self.start_clock_from_machine(false);
        self.load_limits();

        // guard = call_epoch | ((msr >> 5) & 1) | ((msr >> 13) & 2)
        self.mload_i64(self.lay.call_epoch);
        self.mload_i32(self.lay.msr);
        self.f.local_tee(self.loc.tmp_i32_a);
        self.f.i32_const(5);
        self.f.i32_shr_u();
        self.f.i32_const(1);
        self.f.i32_and();
        self.f.local_get(self.loc.tmp_i32_a);
        self.f.i32_const(13);
        self.f.i32_shr_u();
        self.f.i32_const(2);
        self.f.i32_and();
        self.f.i32_or();
        self.f.i64_extend_i32_u();
        self.f.i64_or();
        self.f.local_set(self.loc.guard);

        self.mload_ptr(self.lay.mem1);
        self.f.local_set(self.loc.mem1);
        if self.wii {
            self.mload_ptr(self.lay.mem2);
            self.f.local_set(self.loc.mem2);
        }
        self.reload_registers();

        self.f.local_get(P_ENTRY);
        self.f.local_set(self.loc.next_block);

        // Structured outer exits: $returned, $exit, $abort, surrounding the $dispatch loop.
        self.d_returned = self.f.block(BlockType::Empty);
        self.d_exit = self.f.block(BlockType::Empty);
        self.d_abort = self.f.block(BlockType::Empty);
        self.d_dispatch = self.f.loop_(BlockType::Empty);

        if blocks == 1 {
            self.emit_block(0, &region.blocks[0], links[0]);
        } else {
            // Open an outer Empty block for out-of-range fallback plus N nested Empty blocks
            // so every `br_table` target has identical Empty arity.
            let d_invalid = self.f.block(BlockType::Empty);
            let mut case_depths = Vec::with_capacity(blocks);
            for _ in 0..blocks {
                case_depths.push(self.f.block(BlockType::Empty));
            }
            let targets: Vec<u32> = case_depths
                .iter()
                .rev()
                .map(|&d| self.f.rel_depth(d))
                .collect();
            let default_invalid = self.f.rel_depth(d_invalid);
            self.f.local_get(self.loc.next_block);
            self.f.br_table(&targets, default_invalid);

            // Close each block header (deepest first = block 0 .. N-1) and emit its body.
            for (index, block) in region.blocks.iter().enumerate() {
                self.f.end();
                self.emit_block(index, block, links[index]);
            }
            self.f.end(); // end d_invalid
        }

        // End of $dispatch loop: reaching here means the last block fell off without jumping.
        self.ret_const(0);
        self.f.end(); // end $dispatch

        // --- Shared $abort handler ---
        self.f.end(); // end $do_abort
        self.push_executed_at(self.loc.time);
        self.f.local_set(self.loc.tmp_i32_a); // executed
        self.push_interval_at(self.loc.time);
        self.f.local_set(self.loc.tmp_i32_b); // interval
        self.f.local_get(self.loc.device_exit);
        self.f.if_(BlockType::Empty);
        self.f.cold();
        // done = abort_info & 65535; before = done - 1; pc = abort_pc + (before << 2)
        // remaining = (abort_info >> 16) - done
        self.f.local_get(self.loc.abort_info);
        self.f.i32_const(65535);
        self.f.i32_and();
        self.f.local_tee(self.loc.tmp_i32_c); // done
        self.f.i32_const(1);
        self.f.i32_sub();
        self.f.local_set(self.loc.tmp_i32_d); // before
        self.f.local_get(P_M);
        self.f.local_get(P_DEADLINE);
        self.f.local_get(self.loc.tmp_i32_a);
        self.f.local_get(self.loc.tmp_i32_d);
        self.f.i32_add();
        self.f.local_get(self.loc.tmp_i32_b);
        self.f.local_get(self.loc.tmp_i32_d);
        self.f.i32_add();
        self.f.local_get(self.loc.abort_pc);
        self.f.local_get(self.loc.tmp_i32_d);
        self.f.i32_const(2);
        self.f.i32_shl();
        self.f.i32_add();
        self.f.local_get(self.loc.abort_info);
        self.f.i32_const(16);
        self.f.i32_shr_u();
        self.f.local_get(self.loc.tmp_i32_c);
        self.f.i32_sub();
        let (sym, idx) = self.imports.region_device_tail;
        self.f.call(sym, idx);
        self.ret_const(0);
        self.f.end();

        self.f.local_get(P_M);
        self.f.local_get(P_DEADLINE);
        self.f.local_get(self.loc.tmp_i32_a);
        self.f.local_get(self.loc.tmp_i32_b);
        self.f.local_get(self.loc.abort_pc);
        self.f.local_get(self.loc.abort_info);
        self.f.local_get(P_DEPTH);
        let (sym, idx) = self.imports.region_abort;
        self.f.call(sym, idx);
        self.f.return_();

        // --- Shared $exit handler ---
        self.f.end(); // end $do_exit
        self.push_executed_at(self.loc.time);
        self.f.local_set(self.loc.tmp_i32_a);
        self.push_interval_at(self.loc.time);
        self.f.local_set(self.loc.tmp_i32_b);
        self.f.local_get(P_M);
        self.f.local_get(P_DEADLINE);
        self.f.local_get(self.loc.tmp_i32_a);
        self.f.local_get(self.loc.tmp_i32_b);
        self.f.local_get(self.loc.exit_branch_pc);
        self.f.local_get(self.loc.exit_target);
        self.f.local_get(self.loc.exit_link);
        self.f.local_get(self.loc.back_limit);
        let (sym, idx) = self.imports.region_exit_branch;
        self.f.call(sym, idx);
        self.f.return_();

        // --- Shared $returned handler (nested blr) ---
        self.f.end(); // end $do_returned
        self.push_executed_at(self.loc.time);
        self.f.local_set(self.loc.tmp_i32_a); // executed
        self.push_interval_at(self.loc.time);
        self.f.local_set(self.loc.tmp_i32_b); // interval
        self.mstore_i32_val(self.lay.pc, |s| s.f.local_get(s.loc.exit_target));
        self.f.local_get(self.loc.exit_target);
        self.f.local_get(self.loc.exit_branch_pc);
        self.f.i32_le_u();
        self.f.if_(BlockType::Empty);
        // Backward return: reset interval to 0 and service if time >= back_limit.
        self.sync_region(self.loc.tmp_i32_a, |s| s.f.i32_const(0));
        self.f.local_get(self.loc.time);
        self.f.local_get(self.loc.back_limit);
        self.f.i64_ge_u();
        self.f.if_(BlockType::Empty);
        self.f.local_get(P_M);
        self.f.local_get(P_DEADLINE);
        let (sym, idx) = self.imports.region_service_return;
        self.f.call(sym, idx);
        self.f.end();
        self.ret_const(0);
        self.f.else_();
        // Forward return: keep interval.
        self.sync_region(self.loc.tmp_i32_a, |s| s.f.local_get(s.loc.tmp_i32_b));
        self.ret_const(0);
        self.f.end();
    }

    fn jump_block(&mut self, target: usize) {
        self.match_targets(&[target]);
        if let Some(&depth) = self.forward.get(target)
            && depth != 0
        {
            self.f.br(self.f.rel_depth(depth));
            return;
        }
        assert_ne!(
            self.d_dispatch, 0,
            "backward transfer without a dispatch loop"
        );
        self.f.i32_const(target as i32);
        self.f.local_set(self.loc.next_block);
        let rel = self.f.rel_depth(self.d_dispatch);
        self.f.br(rel);
    }

    fn emit_block(&mut self, index: usize, block: &RegionBlock, link: Links) {
        self.regs.pending = 0;
        self.through = false;
        self.idle_reads = stable_poll(index, block) || link.idle_leaf || link.idle_period != 0;
        if self.idle_reads {
            self.f.i32_const(0);
            self.f.local_set(self.loc.idle_miss);
        }
        let cx = Cx {
            off: block.offset,
            total: block.insns.len(),
        };
        if analysis::uses_block_body(block) {
            self.emit_fast_block(index, &cx, block, link);
        } else if let Some((kind, address)) = analysis::inline_cache(block) {
            self.emit_cache_block(&cx, block, link, kind, address);
        } else {
            self.emit_slow_block(&cx, block);
        }
    }

    fn emit_fast_block(&mut self, index: usize, cx: &Cx, block: &RegionBlock, link: Links) {
        let total = cx.total;
        // block_time = time; next_time = time + total * cost
        self.f.local_get(self.loc.time);
        self.f.local_tee(self.loc.block_time);
        self.f.i64_const((total as u64 * self.cost) as i64);
        self.f.i64_add();
        self.f.local_tee(self.loc.next_time);

        // Stop if next_time >= limit and (next_time >= fast_limit || (next_time >= back_limit && interval + total >= 2048)).
        self.f.local_get(self.loc.limit);
        self.f.i64_ge_u();
        self.f.if_(BlockType::Empty);
        self.f.local_get(self.loc.next_time);
        self.f.local_get(self.loc.fast_limit);
        self.f.i64_ge_u();
        self.f.local_get(self.loc.next_time);
        self.f.local_get(self.loc.back_limit);
        self.f.i64_ge_u();
        self.push_interval_at(self.loc.block_time);
        self.f.i32_const(total as i32);
        self.f.i32_add();
        self.f.i32_const(2048);
        self.f.i32_ge_u();
        self.f.i32_and();
        self.f.i32_or();
        self.emit_abort_if_top(cx, 0);
        self.f.end();
        if let Some(Some(slot)) = self.leaf_until.get(index).copied() {
            // Spec 05 section 5: a leaf-return proof holds for one pass of this block only.
            self.f.local_get(slot);
            self.f.local_set(self.loc.leaf_now);
            self.f.i64_const(0);
            self.f.local_set(slot);
        }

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

        self.emit_body(cx, &block.insns[..body_len]);
        self.commit();
        self.through = true;

        let next_off = cx.off + total as u32 * 4;
        let last_off = next_off - 4;
        if let Some(branch) = tail_branch {
            if branch.link && matches!(branch.target, Target::Relative(4)) {
                if self.emit_branch_condition(branch) {
                    self.f.drop_();
                }
                self.push_pc(next_off);
                self.store_reg_from_stack(Reg::Lr);
                self.f.local_get(self.loc.next_time);
                self.f.local_set(self.loc.time);
                self.emit_fall_out(cx, block, link);
                return;
            }
            let has_target = branch.link || block.branch_target.is_none();
            if has_target {
                match branch.target {
                    Target::Relative(delta) => self.push_pc(last_off.wrapping_add_signed(delta)),
                    Target::Absolute(address) => self.f.i32_const(address as i32),
                    Target::Link | Target::Count => {
                        let r = if matches!(branch.target, Target::Link) {
                            Reg::Lr
                        } else {
                            Reg::Ctr
                        };
                        self.push_reg(r);
                        self.f.i32_const(-4);
                        self.f.i32_and();
                    }
                }
                self.f.local_set(self.loc.tmp_i32_a); // branch target
            }
            if branch.link {
                self.push_pc(next_off);
                self.store_reg_from_stack(Reg::Lr);
            }
            let conditional = self.emit_branch_condition(branch);
            if conditional {
                self.f.if_(BlockType::Empty);
            }
            if branch.link {
                self.emit_call(cx, block, branch, link, self.loc.tmp_i32_a);
            } else {
                if link.idle_leaf {
                    // Tell the caller when this pass started, or -1 if a load left RAM.
                    self.mstore_i64_val(self.lay.idle_leaf_start, |s| {
                        s.f.local_get(s.loc.block_time);
                        s.f.i64_const(-1);
                        s.f.local_get(s.loc.idle_miss);
                        s.f.i32_eqz();
                        s.f.select();
                    });
                }
                self.emit_taken(index, cx, block, branch, link, self.loc.tmp_i32_a);
            }
            if conditional {
                self.f.end();
                self.f.local_get(self.loc.next_time);
                self.f.local_set(self.loc.time);
                self.emit_fall_out(cx, block, link);
            }
        } else if let Some(reg) = tail_mtmsr {
            self.push_reg(Reg::Gpr(reg));
            self.f.i32_const(MSR_MASK as i32);
            self.f.i32_and();
            self.f.local_set(self.loc.tmp_i32_a); // new msr
            self.mload_i32(self.lay.msr);
            self.f.local_get(self.loc.tmp_i32_a);
            self.f.i32_ne();
            self.f.local_set(self.loc.tmp_i32_b); // changed
            self.f.local_get(P_M);
            self.push_executed_at(self.loc.next_time);
            self.f.local_get(self.loc.tmp_i32_a);
            let (sym, idx) = self.imports.mtmsr_ee;
            self.f.call(sym, idx);
            self.f.i32_eqz();
            self.emit_abort_if_top(cx, body_len);
            self.f.local_get(self.loc.next_time);
            self.f.local_set(self.loc.time);
            self.f.local_get(self.loc.tmp_i32_b);
            self.f.if_(BlockType::Empty);
            self.f.local_get(self.loc.next_time);
            self.f.local_set(self.loc.reset);
            self.mload_i64(self.lay.back_limit);
            self.f.local_set(self.loc.back_limit);
            self.update_limit();
            self.f.end();
            self.emit_fall_out(cx, block, link);
        } else {
            self.f.local_get(self.loc.next_time);
            self.f.local_set(self.loc.time);
            self.emit_fall_out(cx, block, link);
        }
    }

    fn emit_fall_out(&mut self, cx: &Cx, block: &RegionBlock, link: Links) {
        if let Some(next) = block.fallthrough_target {
            self.jump_block(usize::from(next));
        } else {
            self.push_pc(cx.off + (cx.total as u32 - 1) * 4);
            self.f.local_set(self.loc.tmp_i32_b);
            self.push_pc(cx.off + cx.total as u32 * 4);
            self.f.local_set(self.loc.tmp_i32_c);
            self.emit_exit(
                self.loc.tmp_i32_b,
                self.loc.tmp_i32_c,
                link.fallthrough.unwrap_or(0),
            );
        }
    }

    /// Emit conditional test for `branch`, returning `true` if a condition i32 was pushed.
    fn emit_branch_condition(&mut self, branch: Branch) -> bool {
        let mut pushed = false;
        if branch.options & 4 == 0 {
            self.push_reg(Reg::Ctr);
            self.f.i32_const(1);
            self.f.i32_sub();
            self.f.local_tee(self.loc.tmp_i32_b);
            self.store_reg_from_stack(Reg::Ctr);
            self.f.local_get(self.loc.tmp_i32_b);
            if branch.options & 2 == 0 {
                self.f.i32_const(0);
                self.f.i32_ne();
            } else {
                self.f.i32_eqz();
            }
            pushed = true;
        }
        if branch.options & 16 == 0 {
            let bit = 1u32 << (31 - branch.condition);
            let expected = if branch.options & 8 == 0 { 0 } else { bit };
            self.push_reg(Reg::Cr);
            self.f.i32_const(bit as i32);
            self.f.i32_and();
            self.f.i32_const(expected as i32);
            self.f.i32_eq();
            if pushed {
                self.f.i32_and();
            }
            pushed = true;
        }
        pushed
    }

    fn emit_taken(
        &mut self,
        index: usize,
        cx: &Cx,
        block: &RegionBlock,
        branch: Branch,
        link: Links,
        target_local: u32,
    ) {
        let last_off = cx.off + (cx.total as u32 - 1) * 4;
        if let Some(internal) = block.branch_target.map(usize::from) {
            if internal > index {
                self.f.local_get(self.loc.next_time);
                self.f.local_set(self.loc.time);
                self.jump_block(internal);
                return;
            }
            let Target::Relative(delta) = branch.target else {
                unreachable!("internal backward branch must be relative");
            };
            self.f.local_get(self.loc.next_time);
            self.f.local_set(self.loc.time);
            let idle = if internal == index {
                analysis::idle_shape(&block.insns)
            } else {
                None
            };
            self.f.local_get(self.loc.next_time);
            self.f.local_get(self.loc.back_limit);
            self.f.i64_lt_u();
            self.f.if_(BlockType::Empty);
            // Early: no service needed yet.
            if let Some(idle) = &idle {
                self.push_executed_at(self.loc.next_time);
                self.f.local_set(self.loc.tmp_i32_b);
                self.sync_region(self.loc.tmp_i32_b, |s| s.f.i32_const(0));
                self.mstore_i32_val(self.lay.pc, |s| {
                    s.push_pc(last_off.wrapping_add_signed(delta));
                });
                self.emit_skip_idle(idle, cx.total);
                self.reload_clock();
            } else if internal == index && stable_poll(index, block) {
                // As native: a period whose loads all read ordinary RAM repeats unchanged
                // until the next event, so skip whole periods when one more fits before the
                // back-edge limit.
                self.f.local_get(self.loc.idle_miss);
                self.f.i32_eqz();
                self.f.local_get(self.loc.next_time);
                self.f.i64_const((cx.total as u64 * self.cost) as i64);
                self.f.i64_add();
                self.f.local_get(self.loc.back_limit);
                self.f.i64_lt_u();
                self.f.i32_and();
                self.f.if_(BlockType::Empty);
                self.push_executed_at(self.loc.next_time);
                self.f.local_set(self.loc.tmp_i32_b);
                self.sync_region(self.loc.tmp_i32_b, |s| s.f.i32_const(0));
                self.mstore_i32_val(self.lay.pc, |s| {
                    s.push_pc(last_off.wrapping_add_signed(delta));
                });
                self.emit_skip_idle(&analysis::Idle::Spin, cx.total);
                self.reload_clock();
                self.f.else_();
                self.f.local_get(self.loc.next_time);
                self.f.local_set(self.loc.reset);
                self.f.end();
            } else {
                self.f.local_get(self.loc.next_time);
                self.f.local_set(self.loc.reset);
                if link.idle_period != 0 {
                    self.emit_skip_leaf_period(
                        link.idle_period,
                        last_off.wrapping_add_signed(delta),
                    );
                }
            }
            self.jump_block(internal);
            self.f.else_();
            // Service point reached on backward edge.
            self.store_pending();
            self.f.local_get(P_M);
            self.f.local_get(P_DEADLINE);
            self.push_executed_at(self.loc.next_time);
            self.push_pc(last_off);
            self.push_pc(last_off.wrapping_add_signed(delta));
            let (sym, idx) = self.imports.region_service_loop;
            self.f.call(sym, idx);
            self.f.if_(BlockType::Empty);
            if let Some(idle) = &idle {
                self.emit_skip_idle(idle, cx.total);
            }
            self.resume(false, true);
            self.jump_block(internal);
            self.f.else_();
            self.ret_const(0);
            self.f.end();
            self.f.end();
            return;
        }

        // Branch exits the region.
        self.push_pc(last_off);
        self.f.local_set(self.loc.tmp_i32_b);
        self.f.local_get(self.loc.next_time);
        self.f.local_set(self.loc.time);
        if matches!(branch.target, Target::Link) {
            self.f.local_get(self.loc.tmp_i32_b);
            self.f.local_set(self.loc.exit_branch_pc);
            self.f.local_get(target_local);
            self.f.local_set(self.loc.exit_target);
            self.f.i32_const(0);
            self.f.local_set(self.loc.exit_link);
            self.store_pending();
            self.f.local_get(P_DEPTH);
            let rel_ret = self.f.rel_depth(self.d_returned);
            self.f.br_if(rel_ret);
            let rel_exit = self.f.rel_depth(self.d_exit);
            self.f.br(rel_exit);
        } else {
            self.emit_exit(self.loc.tmp_i32_b, target_local, link.branch.unwrap_or(0));
        }
    }

    /// As native `skip_leaf_period`: after a leaf call that read only RAM returned at the
    /// time its proof recorded, whole periods of this wait repeat until the proof's limit.
    fn emit_skip_leaf_period(&mut self, instructions: u8, target_off: u32) {
        self.f.local_get(self.loc.next_time);
        self.f
            .i64_const((u64::from(instructions) * self.cost) as i64);
        self.f.i64_add();
        self.f.local_get(self.loc.leaf_now);
        self.f.i64_lt_u();
        self.f.local_get(self.loc.idle_miss);
        self.f.i32_eqz();
        self.f.i32_and();
        self.f.if_(BlockType::Empty);
        self.f.local_get(P_M);
        self.f.local_get(self.loc.leaf_now);
        self.push_executed_at(self.loc.next_time);
        self.f.i32_const(i32::from(instructions));
        self.push_pc(target_off);
        let (sym, idx) = self.imports.skip_idle_leaf;
        self.f.call(sym, idx);
        self.f.if_(BlockType::Empty);
        self.reload_clock();
        self.f.end();
        self.f.end();
    }

    fn note_idle_miss(&mut self) {
        if self.idle_reads {
            self.f.i32_const(1);
            self.f.local_set(self.loc.idle_miss);
        }
    }

    fn emit_skip_idle(&mut self, idle: &analysis::Idle, instructions: usize) {
        match *idle {
            analysis::Idle::Spin => {
                self.f.local_get(P_M);
                if let Some(p) = self.play {
                    self.mload_i64(p.play_lay.deadline);
                } else {
                    self.f.local_get(P_DEADLINE);
                }
                self.f.i32_const(instructions as i32);
                let (sym, idx) = self.imports.skip_idle;
                self.f.call(sym, idx);
            }
            analysis::Idle::Poll { load, size } => {
                self.f.local_get(P_M);
                if let Some(p) = self.play {
                    self.mload_i64(p.play_lay.deadline);
                } else {
                    self.f.local_get(P_DEADLINE);
                }
                self.push_address(load.address);
                self.push_reg(Reg::Gpr(load.register));
                self.f.i32_const(i32::from(size));
                let (sym, idx) = self.imports.skip_ram_poll;
                self.f.call(sym, idx);
            }
        }
    }

    fn emit_call(
        &mut self,
        cx: &Cx,
        block: &RegionBlock,
        branch: Branch,
        link: Links,
        target_local: u32,
    ) {
        let last_off = cx.off + (cx.total as u32 - 1) * 4;
        let expected_off = cx.off + cx.total as u32 * 4;
        let taken = link.branch.unwrap_or(0);
        if link.idle_call {
            self.mload_i8(self.lay.entry_check_needed);
            self.f.i32_eqz();
            self.f.local_set(self.loc.idle_direct);
            self.f.local_get(self.loc.back_limit);
            self.f.local_set(self.loc.idle_limit);
        }
        self.store_pending();

        // Common args: (m, deadline, executed, (depth << 16) | interval, last_pc, target)
        self.f.local_get(P_M);
        self.f.local_get(P_DEADLINE);
        self.push_executed_at(self.loc.next_time);
        self.f.local_get(P_DEPTH);
        self.f.i32_const(16);
        self.f.i32_shl();
        self.push_interval_at(self.loc.next_time);
        self.f.i32_or();
        self.push_pc(last_off);
        self.f.local_get(target_local);

        match branch.target {
            Target::Relative(delta) if link.same_shard => {
                let callee_region = ((taken >> self.region_bits) - 1) as usize;
                let callee_sym = self.shard_region_syms[callee_region - self.shard_range_start];
                self.f.local_get(self.loc.guard);
                self.f.i32_const(taken as i32);
                self.f.i32_const(i32::from(delta > 0));
                self.f.i32_const_table_index(callee_sym);
                let (sym, idx) = self.imports.call_local;
                self.f.call(sym, idx);
            }
            Target::Relative(delta) if taken >= (1u32 << self.region_bits) => {
                self.f.i32_const(taken as i32);
                self.f.local_get(self.loc.guard);
                let (sym, idx) = if delta > 0 {
                    self.imports.call_direct_forward
                } else {
                    self.imports.call_direct_backward
                };
                self.f.call(sym, idx);
            }
            _ => {
                self.f.i32_const(taken as i32);
                self.f.local_get(self.loc.guard);
                let (sym, idx) = self.imports.call_direct;
                self.f.call(sym, idx);
            }
        }
        self.f.local_tee(self.loc.tmp_i64_a);
        self.f.i64_const(-1);
        self.f.i64_ne();
        self.f.if_(BlockType::Empty);
        self.f.cold();
        // Did not return to our continuation: forward the returned next-region id.
        self.f.local_get(self.loc.tmp_i64_a);
        self.f.i32_wrap_i64();
        self.f.return_();
        self.f.end();

        // Returned normally to our continuation.
        let fall = link.fallthrough.unwrap_or(0);
        if let Some(next) = block.fallthrough_target {
            if let (true, Some(Some(slot))) = (
                link.idle_call,
                self.leaf_until.get(usize::from(next)).copied(),
            ) {
                // The leaf certified this return when it started at our return time.
                self.f.local_get(self.loc.idle_limit);
                self.f.i64_const(0);
                self.mload_i64(self.lay.idle_leaf_start);
                self.f.local_get(self.loc.next_time);
                self.f.i64_eq();
                self.f.local_get(self.loc.idle_direct);
                self.f.i32_and();
                self.f.select();
                self.f.local_set(slot);
            }
            self.resume(true, false);
            self.jump_block(usize::from(next));
        } else if fall >= (1u32 << self.region_bits) {
            self.f.local_get(P_M);
            self.push_pc(last_off);
            self.push_pc(expected_off);
            let (sym, idx) = self.imports.can_link;
            self.f.call(sym, idx);
            self.f.if_(BlockType::Empty);
            self.ret_const(fall as i32);
            self.f.end();
            self.f.local_get(P_M);
            self.push_pc(expected_off);
            let (sym, idx) = self.imports.dispatch_next_id;
            self.f.call(sym, idx);
            self.f.return_();
        } else {
            self.f.local_get(P_M);
            self.push_pc(expected_off);
            let (sym, idx) = self.imports.dispatch_next_id;
            self.f.call(sym, idx);
            self.f.return_();
        }
    }

    fn emit_cache_block(
        &mut self,
        cx: &Cx,
        block: &RegionBlock,
        link: Links,
        kind: Cache,
        address: Address,
    ) {
        let d_slow = self.f.block(BlockType::Empty);
        // Ready check: next_time < limit && interval < 2047.
        self.f.local_get(self.loc.time);
        self.f.i64_const(self.cost as i64);
        self.f.i64_add();
        self.f.local_tee(self.loc.next_time);
        self.f.local_get(self.loc.limit);
        self.f.i64_ge_u();
        self.push_interval_at(self.loc.time);
        self.f.i32_const(2047);
        self.f.i32_ge_u();
        self.f.i32_or();
        let rel = self.f.rel_depth(d_slow);
        self.f.br_if(rel);

        self.cache_access(kind, address, d_slow);
        self.f.local_get(self.loc.next_time);
        self.f.local_set(self.loc.time);
        self.emit_fall_out(cx, block, link);
        self.f.end(); // end d_slow
        self.f.cold();

        self.emit_slow_block(cx, block);
    }

    fn cache_access(&mut self, kind: Cache, address: Address, d_slow: u32) {
        self.push_address(address);
        self.f.local_set(self.loc.tmp_i32_a); // ea
        self.mload_i32(self.lay.msr);
        self.f.local_tee(self.loc.tmp_i32_b); // msr
        self.f.i32_const(MSR_DR as i32);
        self.f.i32_and();
        self.f.i32_const(0);
        self.f.i32_ne();
        self.f.local_set(self.loc.tmp_i32_c); // mapped

        // flags = dbat_cache[ea >> 17]
        self.mload_ptr(self.lay.dbat_cache);
        self.f.local_get(self.loc.tmp_i32_a);
        self.f.i32_const(17);
        self.f.i32_shr_u();
        self.f.i32_add();
        self.f.i32_load8_u(0, 0);
        let bit = match kind {
            Cache::Probe => self.lay.cache_probe,
            Cache::InvalidateData => self.lay.cache_invalidate,
            Cache::Zero => self.lay.cache_zero,
            _ => unreachable!("checked by inline_cache"),
        };
        self.f.i32_const(bit as i32);
        self.f.i32_and();
        self.f.i32_const(0);
        self.f.i32_ne();

        if kind == Cache::InvalidateData {
            // safe = (msr & MSR_PR == 0) && (!mapped || allowed)
            self.f.local_get(self.loc.tmp_i32_c);
            self.f.i32_eqz();
            self.f.i32_or();
            self.f.local_get(self.loc.tmp_i32_b);
            self.f.i32_const(MSR_PR as i32);
            self.f.i32_and();
            self.f.i32_eqz();
            self.f.i32_and();
        } else {
            // safe = mapped && allowed
            self.f.local_get(self.loc.tmp_i32_c);
            self.f.i32_and();
        }
        self.f.i32_eqz();
        let rel = self.f.rel_depth(d_slow);
        self.f.br_if(rel);

        if kind == Cache::Zero {
            // Zero the 32-byte line in RAM if directly mapped and no pending copy covers it.
            self.f.local_get(self.loc.tmp_i32_a);
            self.f.i32_const(-32);
            self.f.i32_and();
            self.f.local_set(self.loc.tmp_i32_a); // aligned line address
            let d_done = self.f.block(BlockType::Empty);
            let banks: &[(u32, u32, u32, u32, bool)] = if self.wii {
                &[
                    (0x8000_0000, 0x0180_0000, 2, self.loc.mem1, false),
                    (0x9000_0000, self.lay.mem2_fast_len, 8, self.loc.mem2, true),
                ]
            } else {
                &[(0x8000_0000, 0x0180_0000, 2, self.loc.mem1, false)]
            };
            self.f.local_get(self.loc.tmp_i32_a);
            self.f.i32_const(0xbfff_ffffu32 as i32);
            self.f.i32_and();
            self.f.local_set(self.loc.tmp_i32_b); // folded
            for &(base, size, store_bit, mem_loc, mem2) in banks {
                self.f.local_get(self.loc.tmp_i32_b);
                self.f.i32_const(base as i32);
                self.f.i32_sub();
                self.f.local_tee(self.loc.tmp_i32_c); // ram_offset
                self.f.i32_const((size - 32) as i32);
                self.f.i32_le_u();
                self.f.local_get(self.loc.mem_mask);
                self.f.i32_const(store_bit as i32);
                self.f.i32_and();
                self.f.i32_const(0);
                self.f.i32_ne();
                self.f.i32_and();
                self.f.if_(BlockType::Empty);
                // Reject to slow path if pending copy covers this line.
                self.push_pending_copy(self.loc.tmp_i32_c, mem2);
                let rel_slow = self.f.rel_depth(d_slow);
                self.f.br_if(rel_slow);
                // Zero 32 bytes as four unaligned i64 stores.
                self.f.local_get(mem_loc);
                self.f.local_get(self.loc.tmp_i32_c);
                self.f.i32_add();
                self.f.local_set(self.loc.tmp_i32_d);
                for off in [0u32, 8, 16, 24] {
                    self.f.local_get(self.loc.tmp_i32_d);
                    self.f.i64_const(0);
                    self.f.i64_store(0, off);
                }
                self.emit_finish_ram_store(self.loc.tmp_i32_c, 32, mem2);
                let rel_done = self.f.rel_depth(d_done);
                self.f.br(rel_done);
                self.f.end();
            }
            let rel_slow = self.f.rel_depth(d_slow);
            self.f.br(rel_slow);
            self.f.end(); // end d_done
        }
    }

    fn emit_slow_block(&mut self, cx: &Cx, block: &RegionBlock) {
        let ins = &block.insns[0];
        self.store_pending();
        self.push_executed_at(self.loc.time);
        self.f.local_set(self.loc.tmp_i32_a);
        self.push_interval_at(self.loc.time);
        self.f.local_set(self.loc.tmp_i32_b);
        self.sync_region(self.loc.tmp_i32_a, |s| s.f.local_get(s.loc.tmp_i32_b));
        self.mstore_i32_val(self.lay.pc, |s| s.push_pc(cx.off));

        self.f.local_get(P_M);
        self.f.local_get(P_DEADLINE);
        self.f.i32_const(ins.word as i32);
        let (sym, idx) = self.imports.slow_instruction;
        self.f.call(sym, idx);
        if crate::lift::is_control_exit(&ins.op) {
            self.f.drop_();
            self.ret_const(0);
            return;
        }
        self.f.i32_eqz();
        self.f.if_(BlockType::Empty);
        self.ret_const(0);
        self.f.end();

        if let Some(next) = block.fallthrough_target {
            self.f.local_get(P_M);
            self.f.local_get(P_DEADLINE);
            let (sym, idx) = self.imports.refresh_limits;
            self.f.call(sym, idx);
            self.resume(true, false);
            self.jump_block(usize::from(next));
        } else {
            self.f.local_get(P_M);
            self.mload_i32(self.lay.pc);
            let (sym, idx) = self.imports.dispatch_next_id;
            self.f.call(sym, idx);
            self.f.return_();
        }
    }

    fn const_mem1_offset(&self, addr: Address, width: u8) -> Option<(u32, u32)> {
        if self.play.is_none() || self.compact {
            return None;
        }
        let value = |value| match value {
            Value::Imm(imm) => Some(imm),
            Value::Reg(r) => self.known[usize::from(r)],
            Value::Carry => None,
        };
        let base = value(addr.base.map_or(Value::Imm(0), Value::Reg))?;
        let ea = base.wrapping_add(value(addr.offset)?);
        let ram_off = (ea & 0xbfff_ffff).wrapping_sub(0x8000_0000);
        (ram_off <= 0x0180_0000 - u32::from(width)).then_some((ea, ram_off))
    }

    fn emit_body(&mut self, cx: &Cx, ops: &[Instruction]) {
        let mut fp_checked = false;
        let mut pse_checked = false;
        let kills = analysis::fp_flag_kills(ops);
        if self.play.is_some() && self.has_mem_setup && !self.compact && !self.through {
            self.pointers = pointers::plan_pointers(ops);
        }
        let mut offset = 0;
        while offset < ops.len() {
            let ins = &ops[offset];
            self.pointers.now = offset;
            if self.fpr_resident {
                self.later_singles = residency::later_singles(&ops[offset + 1..]);
            }
            match ins.op {
                Op::Memory(op) => {
                    if self.play.is_some() && !self.compact {
                        if !op.store {
                            let consumed = self.play_float_run(
                                cx,
                                ops,
                                offset,
                                &mut fp_checked,
                                &mut pse_checked,
                            );
                            if consumed > 0 {
                                offset += consumed;
                                continue;
                            }
                        }
                        let consumed =
                            self.play_pointers(cx, ops, offset, &mut fp_checked, &mut pse_checked);
                        if consumed > 0 {
                            offset += consumed;
                            continue;
                        }
                    }
                    // Direct scalar RAM hits and inline Play quantized fast paths
                    // cannot observe integer state. Cold helpers and aborts publish
                    // pending registers on demand.
                    if self.play.is_none() {
                        self.commit();
                    }
                    let quantized = matches!(op.kind, TransferKind::Quantized { .. });
                    let float = quantized
                        || matches!(op.kind, TransferKind::Float(_) | TransferKind::FloatInteger);
                    self.emit_fp_available(
                        cx,
                        offset,
                        float,
                        quantized,
                        &mut fp_checked,
                        &mut pse_checked,
                    );
                    self.emit_memory(cx, op, offset);
                    if !op.store {
                        match op.kind {
                            TransferKind::Float(4) | TransferKind::Quantized { .. } => {
                                self.regs.proven_single |= 1u32 << op.register;
                            }
                            TransferKind::Float(_) => {
                                self.regs.proven_single &= !(1u32 << op.register);
                            }
                            _ => {}
                        }
                    }
                    offset += 1;
                }
                Op::Special {
                    reg,
                    special: Special::Spr(spr @ (268 | 269)),
                    write: false,
                } => {
                    if self.play.is_none() {
                        self.commit();
                    }
                    if self.play.is_some() {
                        self.play_time_base(offset);
                    } else {
                        self.f.local_get(P_M);
                        self.push_executed_at(self.loc.block_time);
                        if offset != 0 {
                            self.f.i32_const(offset as i32);
                            self.f.i32_add();
                        }
                        let (sym, idx) = self.imports.time_base;
                        self.f.call(sym, idx);
                    }
                    if spr == 269 {
                        self.f.i64_const(32);
                        self.f.i64_shr_u();
                    }
                    self.f.i32_wrap_i64();
                    self.store_reg_from_stack(Reg::Gpr(reg));
                    offset += 1;
                }
                Op::Float(op) => {
                    if self.play.is_some() && !self.compact {
                        let consumed =
                            self.play_float_run(cx, ops, offset, &mut fp_checked, &mut pse_checked);
                        if consumed > 0 {
                            offset += consumed;
                            continue;
                        }
                    }
                    if self.play.is_none() {
                        self.commit();
                    }
                    // FPSCR operations need MSR[FP] alone. The next arithmetic
                    // or transfer must test the possibly changed controls.
                    if self.play.is_some()
                        && matches!(
                            op.op,
                            FloatOp::WriteStatus(_)
                                | FloatOp::SetStatusBit(_)
                                | FloatOp::MoveStatusField
                                | FloatOp::StatusImmediate
                                | FloatOp::ReadStatus
                        )
                    {
                        self.push_fp_disabled();
                        self.emit_abort_if_top(cx, offset);
                        fp_checked = false;
                    } else {
                        self.emit_fp_available(
                            cx,
                            offset,
                            true,
                            op.precision == Precision::Pair,
                            &mut fp_checked,
                            &mut pse_checked,
                        );
                    }
                    let dead = kills[offset].is_some_and(|needs_pse| pse_checked || !needs_pse);
                    if self.play.is_some() && !self.compact {
                        self.play_float(cx, op, ins.word, offset);
                    } else {
                        self.emit_exact_float(cx, op, ins.word, offset, dead);
                    }
                    self.regs.proven_single =
                        residency::update_proven_single(op, self.regs.proven_single);
                    offset += 1;
                }
                _ if analysis::is_plain_special(&ins.op) => {
                    if self.play.is_none() {
                        self.commit();
                    }
                    self.mload_i32(self.lay.msr);
                    self.f.i32_const(MSR_PR as i32);
                    self.f.i32_and();
                    self.emit_abort_if_top(cx, offset);
                    self.emit_plain_special(&ins.op);
                    self.play_reload_controls();
                    offset += 1;
                }
                _ => {
                    let count = ops[offset..]
                        .iter()
                        .take_while(|ins| {
                            !matches!(
                                ins.op,
                                Op::Memory(_)
                                    | Op::Float(_)
                                    | Op::Special {
                                        special: Special::Spr(268 | 269),
                                        write: false,
                                        ..
                                    }
                            ) && !analysis::is_plain_special(&ins.op)
                        })
                        .count();
                    let seg = analysis::segment_ops(&ops[offset..offset + count]);
                    self.recipe.fold = self.play.is_some() && !self.compact && !self.through;
                    for (i, op) in seg.iter().enumerate() {
                        self.recipe.overwritten = match seg.get(i + 1) {
                            Some(Op::Assign(next)) => Some(next.dst),
                            Some(&Op::Rotate {
                                dst, insert: false, ..
                            }) => Some(dst),
                            _ => None,
                        };
                        self.emit_pure(op);
                    }
                    self.recipe.fold = false;
                    offset += count;
                }
            }
        }
        self.pointers = pointers::Pointers::default();
    }

    pub(super) fn push_dsp_dirty(&mut self) {
        if let Some(loc) = self.loc.dsp_dirty {
            self.f.local_get(loc);
        } else {
            self.mload_i64(self.lay.dsp_dirty);
            self.f.i64_const(0);
            self.f.i64_ne();
        }
    }

    pub(super) fn push_hid2_pse(&mut self) {
        if let Some(loc) = self.loc.hid2_pse {
            self.f.local_get(loc);
        } else {
            self.mload_i32(self.lay.spr + 4 * 920);
            self.f.i32_const(HID2_PSE as i32);
            self.f.i32_and();
        }
    }

    fn push_fp_disabled(&mut self) {
        self.mload_i32(self.lay.msr);
        self.f.i32_const(MSR_FP as i32);
        self.f.i32_and();
        self.f.i32_eqz();
    }

    // Match the Play region's entry conditions before the first FP access.
    // A refused load goes through the runtime, which resolves pending copies.
    fn push_play_fp_disabled(&mut self) {
        self.push_fp_disabled();
        self.mload_i32(self.lay.fpscr);
        self.f.i32_const(0xfb);
        self.f.i32_and();
        self.f.i32_or();
        if self.play_requires_pse {
            self.push_hid2_pse();
            self.f.i32_eqz();
            self.f.i32_or();
        }
    }

    fn emit_fp_available(
        &mut self,
        cx: &Cx,
        offset: usize,
        fp: bool,
        pse: bool,
        fp_checked: &mut bool,
        pse_checked: &mut bool,
    ) {
        if fp && !*fp_checked {
            if self.play.is_some() {
                self.push_play_fp_disabled();
                *pse_checked = self.play_requires_pse;
            } else {
                self.push_fp_disabled();
            }
            self.emit_abort_if_top(cx, offset);
            *fp_checked = true;
        }
        if pse && !*pse_checked {
            self.push_hid2_pse();
            self.f.i32_eqz();
            self.emit_abort_if_top(cx, offset);
            *pse_checked = true;
        }
    }

    fn push_address(&mut self, address: Address) {
        match address.base {
            Some(base) => {
                self.push_reg(Reg::Gpr(base));
                self.push_operand(address.offset);
                self.f.i32_add();
            }
            None => self.push_operand(address.offset),
        }
    }

    fn emit_plain_special(&mut self, op: &Op) {
        let Op::Special {
            reg,
            special,
            write,
        } = *op
        else {
            unreachable!("checked by is_plain_special");
        };
        match (special, write) {
            (Special::Msr, false) => {
                self.mload_i32(self.lay.msr);
                self.store_reg_from_stack(Reg::Gpr(reg));
            }
            (Special::Spr(spr), false) => {
                self.mload_i32(self.lay.spr + 4 * u32::from(spr));
                self.store_reg_from_stack(Reg::Gpr(reg));
            }
            (Special::Spr(spr), true) => {
                let mask = analysis::plain_spr_write_mask(spr).expect("plain SPR write");
                self.mstore_i32_val(self.lay.spr + 4 * u32::from(spr), |s| {
                    s.push_reg(Reg::Gpr(reg));
                    if mask != u32::MAX {
                        s.f.i32_const(mask as i32);
                        s.f.i32_and();
                    }
                });
            }
            _ => unreachable!("checked by is_plain_special"),
        }
    }

    fn emit_update(&mut self, op: Transfer, addr_local: u32) {
        if let Some(base) = op.address.base.filter(|_| op.update) {
            self.f.local_get(addr_local);
            self.store_reg_from_stack(Reg::Gpr(base));
        }
    }

    fn emit_float_alignment(&mut self, cx: &Cx, op: Transfer, offset: usize, addr_local: u32) {
        if matches!(op.kind, TransferKind::Float(_) | TransferKind::FloatInteger) {
            self.f.local_get(addr_local);
            self.f.i32_const(3);
            self.f.i32_and();
            self.emit_abort_if_top(cx, offset);
        }
    }

    fn emit_bswap16_inline(&mut self) {
        self.f.local_tee(self.loc.tmp_i32_e);
        self.f.i32_const(0xff);
        self.f.i32_and();
        self.f.i32_const(8);
        self.f.i32_shl();
        self.f.local_get(self.loc.tmp_i32_e);
        self.f.i32_const(8);
        self.f.i32_shr_u();
        self.f.i32_const(0xff);
        self.f.i32_and();
        self.f.i32_or();
    }

    /// Called after an arm of a check for the bank an address is in. Games keep the stack (r1)
    /// and the small data areas (r2 and r13) in MEM1, so after its arm the rest is rare.
    pub(super) fn after_bank(&mut self, mem2: bool, base: Option<u8>) {
        if !mem2 && matches!(base, Some(1 | 2 | 13)) {
            self.f.cold();
        }
    }

    /// Masking before rotating leaves the engine two rotates by a constant, which take no
    /// extra instruction on ARM.
    fn emit_bswap32_inline(&mut self) {
        self.f.local_tee(self.loc.tmp_i32_e);
        self.f.i32_const(0x00ff_00ff);
        self.f.i32_and();
        self.f.i32_const(8);
        self.f.i32_rotr();
        self.f.local_get(self.loc.tmp_i32_e);
        self.f.i32_const(0xff00_ff00u32 as i32);
        self.f.i32_and();
        self.f.i32_const(24);
        self.f.i32_rotr();
        self.f.i32_or();
    }

    fn emit_bswap64_inline(&mut self) {
        self.f.i64x2_splat();
        self.f.v128_const([0; 16]);
        self.f
            .i8x16_shuffle([7, 6, 5, 4, 3, 2, 1, 0, 16, 16, 16, 16, 16, 16, 16, 16]);
        self.f.i64x2_extract_lane(0);
    }

    fn push_pending_copy(&mut self, ram_offset_local: u32, mem2: bool) {
        self.mload_ptr(self.lay.copy_lines);
        self.f.local_get(ram_offset_local);
        self.f.i32_const(self.lay.copy_line_shift as i32);
        self.f.i32_shr_u();
        if mem2 {
            self.f.i32_const(self.lay.mem1_copy_lines as i32);
            self.f.i32_add();
        }
        self.f.i32_add();
        self.f.i32_load8_u(0, 0);
        self.f.i32_const(0);
        self.f.i32_ne();
    }

    fn emit_finish_ram_store(&mut self, ram_offset_local: u32, width: u8, mem2: bool) {
        // Check dsp_dirty != 0
        self.push_dsp_dirty();
        // Check watched bitset
        if self.has_watched_setup {
            self.f.local_get(if mem2 {
                self.loc.watched2
            } else {
                self.loc.watched1
            });
        } else {
            let watched_off = if mem2 {
                self.lay.watched2
            } else {
                self.lay.watched1
            };
            self.mload_ptr(watched_off);
        }
        if self.play.is_some() && width <= 8 {
            // The trailing sentinel word makes the last unaligned pair safe.
            self.f.local_get(ram_offset_local);
            self.f.i32_const(8);
            self.f.i32_shr_u();
            self.f.i32_add();
            if width == 1 {
                self.f.i32_load8_u(0, 0);
            } else {
                self.f.i32_load16_u(0, 0);
            }
            self.f.local_get(ram_offset_local);
            self.f.i32_const(5);
            self.f.i32_shr_u();
            self.f.i32_const(7);
            self.f.i32_and();
            self.f.i32_shr_u();
            self.f.i32_const(if width == 1 { 1 } else { 3 });
            self.f.i32_and();
            self.f.i32_or();
        } else {
            self.f.local_get(ram_offset_local);
            self.f.i32_const(11);
            self.f.i32_shr_u();
            self.f.i32_const(3);
            self.f.i32_shl();
            self.f.i32_add();
            self.f.i64_load(3, 0);
            self.f.local_get(ram_offset_local);
            self.f.i32_const(5);
            self.f.i32_shr_u();
            self.f.i32_const(63);
            self.f.i32_and();
            self.f.i64_extend_i32_u();
            self.f.i64_shr_u();
            self.f.i32_wrap_i64();
            self.f.i32_const(1);
            self.f.i32_and();
            self.f.i32_or();
            if width > 1 {
                self.f.local_get(ram_offset_local);
                self.f.i32_const(31);
                self.f.i32_and();
                self.f.i32_const((32 - u32::from(width)) as i32);
                self.f.i32_gt_u();
                self.f.i32_or();
            }
        }
        self.f.if_(BlockType::Empty);
        self.f.cold();
        if self.play.is_none() {
            self.store_pending();
        }
        self.f.local_get(P_M);
        self.f.local_get(ram_offset_local);
        self.f.i32_const(i32::from(width));
        self.f.i32_const(i32::from(mem2));
        let (sym, idx) = self.imports.store_hooks;
        self.f.call(sym, idx);
        self.play_reload_mem_mask();
        self.f.end();
    }

    pub(super) fn emit_narrow_single_inline(&mut self) {
        self.f.local_tee(self.loc.tmp_i64_b);
        self.f.i64_const(52);
        self.f.i64_shr_u();
        self.f.i64_const(2047);
        self.f.i64_and();
        self.f.i64_const(874);
        self.f.i64_sub();
        self.f.i64_const(22);
        self.f.i64_le_u();
        self.f.if_(BlockType::I32);
        self.f.cold();
        self.f.local_get(self.loc.tmp_i64_b);
        let (sym, idx) = self.helpers.narrow_single;
        self.f.call(sym, idx);
        self.f.else_();
        self.f.local_get(self.loc.tmp_i64_b);
        self.f.i64_const(32);
        self.f.i64_shr_u();
        self.f.i32_wrap_i64();
        self.f.i32_const(0xc000_0000u32 as i32);
        self.f.i32_and();
        self.f.local_get(self.loc.tmp_i64_b);
        self.f.i64_const(29);
        self.f.i64_shr_u();
        self.f.i32_wrap_i64();
        self.f.i32_const(0x3fff_ffff);
        self.f.i32_and();
        self.f.i32_or();
        self.f.end();
    }

    fn emit_loaded(&mut self, op: Transfer, data_local: u32) {
        let reg = op.register;
        match op.kind {
            TransferKind::Float(4) => {
                self.f.local_get(data_local);
                self.f.i32_wrap_i64();
                if self.fpr_resident {
                    self.f.i32x4_splat();
                    self.store_fpr_image_from_stack(reg, false);
                    return;
                }
                let (sym, idx) = self.helpers.widen_single;
                self.f.call(sym, idx);
                self.store_fpr_splat_i64_from_stack(reg);
            }
            TransferKind::Float(_) => {
                self.f.local_get(data_local);
                self.store_fpr_ps0_i64_from_stack(reg);
            }
            kind => {
                self.f.local_get(data_local);
                self.f.i32_wrap_i64();
                match kind {
                    TransferKind::SignedHalf => self.f.i32_extend16_s(),
                    TransferKind::Reverse(2) => {
                        let (sym, idx) = self.helpers.bswap16;
                        self.f.call(sym, idx);
                    }
                    TransferKind::Reverse(_) => {
                        let (sym, idx) = self.helpers.bswap32;
                        self.f.call(sym, idx);
                    }
                    _ => {}
                }
                self.store_reg_from_stack(Reg::Gpr(reg));
            }
        }
    }

    fn emit_store_result(
        &mut self,
        cx: &Cx,
        op: Transfer,
        offset: usize,
        addr_local: u32,
        status_local: u32,
    ) {
        self.f.local_get(status_local);
        self.f.if_(BlockType::Empty);
        self.f.local_get(status_local);
        self.f.i32_const(1);
        self.f.i32_eq();
        self.f.if_(BlockType::Empty);
        self.emit_abort(cx, offset, false);
        self.f.else_();
        self.emit_update(op, addr_local);
        self.emit_abort(cx, offset + 1, true);
        self.f.end();
        self.f.end();
    }

    fn emit_load(&mut self, cx: &Cx, op: Transfer, offset: usize, width: u8) {
        if !op.update
            && width <= 4
            && !matches!(op.kind, TransferKind::Float(_) | TransferKind::FloatInteger)
            && let Some((ea, ram_off)) = self.const_mem1_offset(op.address, width)
        {
            let d_join = self.f.block(BlockType::Empty);
            let before = self.regs;
            self.f.local_get(self.loc.mem_mask);
            self.f.i32_const(self.lay.checked_read1 as i32);
            self.f.i32_and();

            self.f.if_(BlockType::Empty);
            self.f.local_get(self.loc.mem1);
            match op.kind {
                TransferKind::Unsigned(1) => self.f.i32_load8_u(0, ram_off),
                TransferKind::Unsigned(2) => {
                    self.f.i32_load16_u(0, ram_off);
                    self.emit_bswap16_inline();
                }
                TransferKind::SignedHalf => {
                    self.f.i32_load16_u(0, ram_off);
                    self.emit_bswap16_inline();
                    self.f.i32_extend16_s();
                }
                TransferKind::Reverse(2) => self.f.i32_load16_u(0, ram_off),
                TransferKind::Unsigned(4) => {
                    self.f.i32_load(0, ram_off);
                    self.emit_bswap32_inline();
                }
                TransferKind::Reverse(4) => self.f.i32_load(0, ram_off),
                _ => unreachable!("only 1/2/4-byte integer kinds"),
            }
            self.store_reg_from_stack(Reg::Gpr(op.register));
            self.f.br(self.f.rel_depth(d_join));
            self.f.end();
            let fast = self.regs;
            self.regs = before;
            self.f.cold();
            self.note_idle_miss();
            // Cold slow load path for constant MEM1 address (e.g. pending copy or MMU disabled).
            self.f.i32_const(ea as i32);
            self.f.local_set(self.loc.tmp_i32_a);
            self.f.args(&[P_M, self.loc.tmp_i32_a]);
            self.f.i32_const(i32::from(width));
            self.f.i32_const((offset as u64 * self.cost) as i32);
            self.f.local_get(play::CD);
            self.f.invoke(self.shard.expect("play shard").load_cold);
            self.f.local_set(self.loc.tmp_i64_a);
            self.f.local_set(self.loc.tmp_i32_b);
            self.f.local_get(self.loc.tmp_i32_b);
            self.f.if_(BlockType::Empty);
            self.f.local_get(self.loc.tmp_i32_b);
            self.f.i32_const(1);
            self.f.i32_eq();
            self.f.if_(BlockType::Empty);
            let saved = self.regs;
            self.emit_loaded(op, self.loc.tmp_i64_a);
            self.emit_abort(cx, offset + 1, true);
            self.regs = saved;
            self.f.else_();
            self.emit_abort(cx, offset, false);
            self.f.end();
            self.f.end();
            self.play_reload_mem_mask();
            self.emit_loaded(op, self.loc.tmp_i64_a);
            self.meet(fast);
            self.f.end();
            return;
        }
        self.push_address(op.address);
        self.f.local_set(self.loc.tmp_i32_a); // address
        self.emit_float_alignment(cx, op, offset, self.loc.tmp_i32_a);

        let d_join = self.f.block(BlockType::Empty);
        if self.play.is_some()
            && width <= 4
            && !matches!(op.kind, TransferKind::Float(_) | TransferKind::FloatInteger)
        {
            let before = self.regs;
            self.ram_load_i32(width, op, d_join);
            let fast = self.regs;
            self.regs = before;
            self.f.cold();
            self.note_idle_miss();
            // Cold slow load path via shared helper (keeps SP push/pop out of hot regions).
            self.f.args(&[P_M, self.loc.tmp_i32_a]);
            self.f.i32_const(i32::from(width));
            self.f.i32_const((offset as u64 * self.cost) as i32);
            self.f.local_get(play::CD);
            self.f.invoke(self.shard.expect("play shard").load_cold);
            self.f.local_set(self.loc.tmp_i64_a); // data
            self.f.local_set(self.loc.tmp_i32_b); // status
            self.f.local_get(self.loc.tmp_i32_b);
            self.f.if_(BlockType::Empty);
            self.f.local_get(self.loc.tmp_i32_b);
            self.f.i32_const(1);
            self.f.i32_eq();
            self.f.if_(BlockType::Empty);
            let saved = self.regs;
            self.emit_loaded(op, self.loc.tmp_i64_a);
            self.emit_update(op, self.loc.tmp_i32_a);
            self.emit_abort(cx, offset + 1, true);
            self.regs = saved;
            self.f.else_();
            self.emit_abort(cx, offset, false);
            self.f.end();
            self.f.end();
            self.play_reload_mem_mask();
            self.emit_loaded(op, self.loc.tmp_i64_a);
            self.meet(fast);
            self.f.end(); // end d_join
            self.emit_update(op, self.loc.tmp_i32_a);
            return;
        }
        self.ram_load(width, d_join);
        self.f.cold();
        self.note_idle_miss();
        if self.play.is_some() {
            self.f.args(&[P_M, self.loc.tmp_i32_a]);
            self.f.i32_const(i32::from(width));
            self.f.i32_const((offset as u64 * self.cost) as i32);
            self.f.local_get(play::CD);
            self.f.invoke(self.shard.expect("play shard").load_cold);
            self.f.local_set(self.loc.tmp_i64_a);
            self.f.local_set(self.loc.tmp_i32_b);
        } else {
            // Slow load path (push/pop 16-byte scratch slot only on cold miss).
            let (sp_sym, sp_idx) = self.sp_global.expect("memory region has sp_global");
            let sp = self.loc.sp.expect("memory region has scratch stack slot");
            self.store_pending();
            self.f.global_get(sp_sym, sp_idx);
            self.f.i32_const(16);
            self.f.i32_sub();
            self.f.local_tee(sp);
            self.f.global_set(sp_sym, sp_idx);
            self.f.local_get(P_M);
            self.f.local_get(self.loc.tmp_i32_a);
            self.f.i32_const(i32::from(width));
            self.push_access_time(offset);
            self.f.local_get(sp);
            self.f.invoke(self.imports.load_slow);
            self.f.local_set(self.loc.tmp_i32_b); // status
            self.f.local_get(sp);
            self.f.i64_load(3, 0);
            self.f.local_set(self.loc.tmp_i64_a); // data
            self.f.local_get(sp);
            self.f.i32_const(16);
            self.f.i32_add();
            self.f.global_set(sp_sym, sp_idx);
        }
        self.f.local_get(self.loc.tmp_i32_b);
        self.f.if_(BlockType::Empty);
        self.f.local_get(self.loc.tmp_i32_b);
        self.f.i32_const(1);
        self.f.i32_eq();
        self.f.if_(BlockType::Empty);
        // A completed device access writes the destination and update
        // register. A refused one must preserve their pre-access values.
        let saved = self.regs;
        self.emit_loaded(op, self.loc.tmp_i64_a);
        self.emit_update(op, self.loc.tmp_i32_a);
        self.emit_abort(cx, offset + 1, true);
        self.regs = saved;
        self.f.else_();
        self.emit_abort(cx, offset, false);
        self.f.end();
        self.f.end();
        self.play_reload_mem_mask();

        self.f.end(); // end d_join
        self.emit_loaded(op, self.loc.tmp_i64_a);
        self.emit_update(op, self.loc.tmp_i32_a);
    }

    fn emit_store(&mut self, cx: &Cx, op: Transfer, offset: usize, width: u8) {
        let reg = op.register;
        if !op.update
            && width <= 4
            && !matches!(op.kind, TransferKind::Float(_) | TransferKind::FloatInteger)
            && let Some((ea, ram_off)) = self.const_mem1_offset(op.address, width)
        {
            self.push_reg(Reg::Gpr(reg));
            self.f.local_set(self.loc.tmp_i32_d);
            let d_done = self.f.block(BlockType::Empty);
            self.f.local_get(self.loc.mem_mask);
            self.f.i32_const(2);
            self.f.i32_and();
            self.f.if_(BlockType::Empty);
            self.f.local_get(self.loc.mem1);
            self.f.local_get(self.loc.tmp_i32_d);
            match op.kind {
                TransferKind::Unsigned(1) => self.f.i32_store8(0, ram_off),
                TransferKind::Unsigned(2) => {
                    self.emit_bswap16_inline();
                    self.f.i32_store16(0, ram_off);
                }
                TransferKind::Reverse(2) => self.f.i32_store16(0, ram_off),
                TransferKind::Unsigned(4) => {
                    self.emit_bswap32_inline();
                    self.f.i32_store(0, ram_off);
                }
                TransferKind::Reverse(4) => self.f.i32_store(0, ram_off),
                _ => unreachable!("only 1/2/4-byte integer kinds"),
            }
            // Static-offset watched1 + dsp_dirty check.
            self.push_dsp_dirty();
            if self.has_watched_setup {
                self.f.local_get(self.loc.watched1);
            } else {
                self.mload_ptr(self.lay.watched1);
            }
            let crosses = ((ram_off + u32::from(width) - 1) >> 5) != (ram_off >> 5);
            let watch_mask = (if crosses { 3u32 } else { 1u32 }) << ((ram_off >> 5) & 7);
            if watch_mask > 0xff {
                self.f.i32_load16_u(0, ram_off >> 8);
            } else {
                self.f.i32_load8_u(0, ram_off >> 8);
            }
            self.f.i32_const(watch_mask as i32);
            self.f.i32_and();
            self.f.i32_or();
            self.f.if_(BlockType::Empty);
            self.f.cold();
            self.f.local_get(P_M);
            self.f.i32_const(ram_off as i32);
            self.f.i32_const(i32::from(width));
            self.f.i32_const(0);
            let (sym, idx) = self.imports.store_hooks;
            self.f.call(sym, idx);
            self.play_reload_mem_mask();
            self.f.end();
            self.f.br(self.f.rel_depth(d_done));
            self.f.end();
            self.f.cold();
            // Cold slow store path for constant MEM1 address.
            self.f.i32_const(ea as i32);
            self.f.local_set(self.loc.tmp_i32_a);
            self.f.local_get(self.loc.tmp_i32_d);
            match op.kind {
                TransferKind::Reverse(2) => self.emit_bswap16_inline(),
                TransferKind::Reverse(_) => self.emit_bswap32_inline(),
                _ => {}
            }
            self.f.i64_extend_i32_u();
            self.f.local_set(self.loc.tmp_i64_a);
            self.f.args(&[P_M, self.loc.tmp_i32_a, self.loc.tmp_i64_a]);
            self.f.i32_const((offset as u64 * self.cost) as i32);
            self.f.local_get(play::CD);
            self.f.i32_const(i32::from(width));
            self.push_pc(cx.off + 4 * offset as u32);
            self.f.invoke(self.shard.expect("play shard").store_cold);
            self.f.local_set(self.loc.tmp_i32_b);
            self.emit_store_result(cx, op, offset, self.loc.tmp_i32_a, self.loc.tmp_i32_b);
            self.play_reload_mem_and_dsp();
            self.f.end();
            return;
        }
        self.push_address(op.address);
        self.f.local_set(self.loc.tmp_i32_a); // address
        self.emit_float_alignment(cx, op, offset, self.loc.tmp_i32_a);

        // Fast 32-bit scalar integer RAM store path in Play mode: avoids i64
        // extend/wrap round-trips and avoids double-swapping byte-reversed stores.
        if self.play.is_some()
            && width <= 4
            && !matches!(op.kind, TransferKind::Float(_) | TransferKind::FloatInteger)
        {
            self.push_reg(Reg::Gpr(reg));
            self.f.local_set(self.loc.tmp_i32_d);
            let d_done = self.f.block(BlockType::Empty);
            self.ram_store_i32(width, op.kind, d_done);
            // Convert to big-endian-logical i64 in tmp_i64_a only on gather/slow miss.
            self.f.local_get(self.loc.tmp_i32_d);
            match op.kind {
                TransferKind::Reverse(2) => self.emit_bswap16_inline(),
                TransferKind::Reverse(_) => self.emit_bswap32_inline(),
                _ => {}
            }
            self.f.i64_extend_i32_u();
            self.f.local_set(self.loc.tmp_i64_a);
            self.gather_store(width, d_done);
            self.f.cold();
            self.f.args(&[P_M, self.loc.tmp_i32_a, self.loc.tmp_i64_a]);
            self.f.i32_const((offset as u64 * self.cost) as i32);
            self.f.local_get(play::CD);
            self.f.i32_const(i32::from(width));
            self.push_pc(cx.off + 4 * offset as u32);
            self.f.invoke(self.shard.expect("play shard").store_cold);
            self.f.local_set(self.loc.tmp_i32_b);
            self.emit_store_result(cx, op, offset, self.loc.tmp_i32_a, self.loc.tmp_i32_b);
            self.play_reload_mem_and_dsp();
            self.f.end(); // end d_done
            self.emit_update(op, self.loc.tmp_i32_a);
            return;
        }

        // Compute 64-bit guest value to store into tmp_i64_a.
        match op.kind {
            TransferKind::Float(4) => {
                if self.play.is_some() {
                    self.push_fpr_single_bits(reg);
                } else {
                    self.push_fpr_lane_i64(reg, 0);
                    let (sym, idx) = self.helpers.narrow_single;
                    self.f.call(sym, idx);
                }
                self.f.i64_extend_i32_u();
            }
            TransferKind::Float(_) | TransferKind::FloatInteger => {
                self.push_fpr_lane_i64(reg, 0);
            }
            TransferKind::Reverse(2) => {
                self.push_reg(Reg::Gpr(reg));
                let (sym, idx) = self.helpers.bswap16;
                self.f.call(sym, idx);
                self.f.i64_extend_i32_u();
            }
            TransferKind::Reverse(_) => {
                self.push_reg(Reg::Gpr(reg));
                let (sym, idx) = self.helpers.bswap32;
                self.f.call(sym, idx);
                self.f.i64_extend_i32_u();
            }
            _ => {
                self.push_reg(Reg::Gpr(reg));
                self.f.i64_extend_i32_u();
            }
        }
        self.f.local_set(self.loc.tmp_i64_a);

        let d_done = self.f.block(BlockType::Empty);
        self.ram_store(width, d_done);
        // Slow store path.
        self.f.cold();
        if self.play.is_some() {
            self.f.args(&[P_M, self.loc.tmp_i32_a, self.loc.tmp_i64_a]);
            self.f.i32_const((offset as u64 * self.cost) as i32);
            self.f.local_get(play::CD);
            self.f.i32_const(i32::from(width));
            self.push_pc(cx.off + 4 * offset as u32);
            self.f.invoke(self.shard.expect("play shard").store_cold);
        } else {
            self.store_pending();
            self.f.local_get(P_M);
            self.f.local_get(self.loc.tmp_i32_a);
            self.f.local_get(self.loc.tmp_i64_a);
            self.push_access_time(offset);
            self.f.i32_const(i32::from(width));
            self.push_pc(cx.off + 4 * offset as u32);
            self.f.invoke(self.imports.store_slow);
        }
        self.f.local_set(self.loc.tmp_i32_b);
        self.emit_store_result(cx, op, offset, self.loc.tmp_i32_a, self.loc.tmp_i32_b);
        self.play_reload_mem_and_dsp();

        self.f.end(); // end d_done
        self.emit_update(op, self.loc.tmp_i32_a);
    }

    /// Fast 32-bit scalar integer RAM load path for Play mode: avoids `i64`
    /// extend/wrap round-trips and writes straight to `op.register`.
    fn ram_load_i32(&mut self, width: u8, op: Transfer, d_join: u32) {
        let banks: &[(u32, u32, u32, u32)] = if self.wii {
            &[
                (
                    0x8000_0000,
                    0x0180_0000,
                    self.lay.checked_read1,
                    self.loc.mem1,
                ),
                (
                    0x9000_0000,
                    self.lay.mem2_fast_len,
                    self.lay.checked_read2,
                    self.loc.mem2,
                ),
            ]
        } else {
            &[(
                0x8000_0000,
                0x0180_0000,
                self.lay.checked_read1,
                self.loc.mem1,
            )]
        };
        self.f.local_get(self.loc.tmp_i32_a);
        self.f.i32_const(0xbfff_ffffu32 as i32);
        self.f.i32_and();
        self.f.local_set(self.loc.tmp_i32_b);

        for &(base, size, read_bit, mem_loc) in banks {
            self.f.local_get(self.loc.tmp_i32_b);
            self.f.i32_const(base as i32);
            self.f.i32_sub();
            self.f.local_tee(self.loc.tmp_i32_c);
            self.f.i32_const((size - u32::from(width)) as i32);
            self.f.i32_le_u();
            self.f.local_get(self.loc.mem_mask);
            self.f.i32_const(read_bit as i32);
            self.f.i32_and();
            self.f.i32_const(0);
            self.f.i32_ne();
            self.f.i32_and();
            self.f.if_(BlockType::Empty);

            self.f.local_get(mem_loc);
            self.f.local_get(self.loc.tmp_i32_c);
            self.f.i32_add();
            match op.kind {
                TransferKind::Unsigned(1) => self.f.i32_load8_u(0, 0),
                TransferKind::Unsigned(2) => {
                    self.f.i32_load16_u(0, 0);
                    self.emit_bswap16_inline();
                }
                TransferKind::SignedHalf => {
                    self.f.i32_load16_u(0, 0);
                    self.emit_bswap16_inline();
                    self.f.i32_extend16_s();
                }
                TransferKind::Reverse(2) => self.f.i32_load16_u(0, 0),
                TransferKind::Unsigned(4) => {
                    self.f.i32_load(0, 0);
                    self.emit_bswap32_inline();
                }
                TransferKind::Reverse(4) => self.f.i32_load(0, 0),
                _ => unreachable!("only 1/2/4-byte integer kinds"),
            }
            self.store_reg_from_stack(Reg::Gpr(op.register));
            let rel = self.f.rel_depth(d_join);
            self.f.br(rel);
            self.f.end();
            self.after_bank(base != 0x8000_0000, op.address.base);
        }
    }

    fn ram_load(&mut self, width: u8, d_join: u32) {
        // Inline RAM check for MEM1 (and MEM2 on Wii).
        let banks: &[(u32, u32, u32, u32, bool)] = if self.wii {
            &[
                (
                    0x8000_0000,
                    0x0180_0000,
                    self.lay.checked_read1,
                    self.loc.mem1,
                    false,
                ),
                (
                    0x9000_0000,
                    self.lay.mem2_fast_len,
                    self.lay.checked_read2,
                    self.loc.mem2,
                    true,
                ),
            ]
        } else {
            &[(
                0x8000_0000,
                0x0180_0000,
                self.lay.checked_read1,
                self.loc.mem1,
                false,
            )]
        };
        self.f.local_get(self.loc.tmp_i32_a);
        self.f.i32_const(0xbfff_ffffu32 as i32);
        self.f.i32_and();
        self.f.local_set(self.loc.tmp_i32_b); // folded

        for &(base, size, read_bit, mem_loc, mem2) in banks {
            self.f.local_get(self.loc.tmp_i32_b);
            self.f.i32_const(base as i32);
            self.f.i32_sub();
            self.f.local_tee(self.loc.tmp_i32_c); // ram_offset
            self.f.i32_const((size - u32::from(width)) as i32);
            self.f.i32_le_u();
            self.f.local_get(self.loc.mem_mask);
            self.f.i32_const(read_bit as i32);
            self.f.i32_and();
            self.f.i32_const(0);
            self.f.i32_ne();
            self.f.i32_and();
            self.f.if_(BlockType::Empty);

            // Only Play permits reading pending copy destinations directly.
            if self.play.is_none() {
                self.push_pending_copy(self.loc.tmp_i32_c, mem2);
                if width > 1 {
                    let line_mask = (1u32 << self.lay.copy_line_shift) - 1;
                    self.f.local_get(self.loc.tmp_i32_c);
                    self.f.i32_const(line_mask as i32);
                    self.f.i32_and();
                    self.f.i32_const((line_mask + 1 - u32::from(width)) as i32);
                    self.f.i32_gt_u();
                    self.f.i32_or();
                }
                self.f.i32_eqz();
                self.f.if_(BlockType::Empty);
            }
            // Direct RAM load + big-endian swap.
            if self.play.is_some() && !self.has_mem_setup {
                self.mload_ptr(if mem2 { self.lay.mem2 } else { self.lay.mem1 });
            } else {
                self.f.local_get(mem_loc);
            }
            self.f.local_get(self.loc.tmp_i32_c);
            self.f.i32_add();
            match width {
                1 => {
                    self.f.i32_load8_u(0, 0);
                    self.f.i64_extend_i32_u();
                }
                2 => {
                    self.f.i32_load16_u(0, 0);
                    if self.play.is_some() && !self.compact {
                        self.emit_bswap16_inline();
                    } else {
                        let (sym, idx) = self.helpers.bswap16;
                        self.f.call(sym, idx);
                    }
                    self.f.i64_extend_i32_u();
                }
                4 => {
                    self.f.i32_load(0, 0);
                    if self.play.is_some() && !self.compact {
                        self.emit_bswap32_inline();
                    } else {
                        let (sym, idx) = self.helpers.bswap32;
                        self.f.call(sym, idx);
                    }
                    self.f.i64_extend_i32_u();
                }
                _ => {
                    self.f.i64_load(0, 0);
                    if self.play.is_some() && !self.compact {
                        self.emit_bswap64_inline();
                    } else {
                        let (sym, idx) = self.helpers.bswap64;
                        self.f.call(sym, idx);
                    }
                }
            }
            self.f.local_set(self.loc.tmp_i64_a);
            let rel = self.f.rel_depth(d_join);
            self.f.br(rel);
            if self.play.is_none() {
                self.f.end();
            }
            self.f.end();
        }
    }

    fn write_be(&mut self, width: u8) {
        let inline = self.play.is_some() && !self.compact;
        match width {
            1 => {
                self.f.local_get(self.loc.tmp_i64_a);
                self.f.i32_wrap_i64();
                self.f.i32_store8(0, 0);
            }
            2 => {
                self.f.local_get(self.loc.tmp_i64_a);
                self.f.i32_wrap_i64();
                if inline {
                    self.emit_bswap16_inline();
                } else {
                    let (sym, idx) = self.helpers.bswap16;
                    self.f.call(sym, idx);
                }
                self.f.i32_store16(0, 0);
            }
            4 => {
                self.f.local_get(self.loc.tmp_i64_a);
                self.f.i32_wrap_i64();
                if inline {
                    self.emit_bswap32_inline();
                } else {
                    let (sym, idx) = self.helpers.bswap32;
                    self.f.call(sym, idx);
                }
                self.f.i32_store(0, 0);
            }
            _ => {
                self.f.local_get(self.loc.tmp_i64_a);
                if inline {
                    self.emit_bswap64_inline();
                } else {
                    let (sym, idx) = self.helpers.bswap64;
                    self.f.call(sym, idx);
                }
                self.f.i64_store(0, 0);
            }
        }
    }

    fn ram_store_i32(&mut self, width: u8, kind: TransferKind, d_done: u32) {
        let banks: &[(u32, u32, u32, u32, bool)] = if self.wii {
            &[
                (0x8000_0000, 0x0180_0000, 2, self.loc.mem1, false),
                (0x9000_0000, self.lay.mem2_fast_len, 8, self.loc.mem2, true),
            ]
        } else {
            &[(0x8000_0000, 0x0180_0000, 2, self.loc.mem1, false)]
        };
        self.f.local_get(self.loc.tmp_i32_a);
        self.f.i32_const(0xbfff_ffffu32 as i32);
        self.f.i32_and();
        self.f.local_set(self.loc.tmp_i32_b);

        for &(base, size, store_bit, mem_loc, mem2) in banks {
            self.f.local_get(self.loc.tmp_i32_b);
            self.f.i32_const(base as i32);
            self.f.i32_sub();
            self.f.local_tee(self.loc.tmp_i32_c);
            self.f.i32_const((size - u32::from(width)) as i32);
            self.f.i32_le_u();
            self.f.local_get(self.loc.mem_mask);
            self.f.i32_const(store_bit as i32);
            self.f.i32_and();
            self.f.i32_const(0);
            self.f.i32_ne();
            self.f.i32_and();
            self.f.if_(BlockType::Empty);

            self.f.local_get(mem_loc);
            self.f.local_get(self.loc.tmp_i32_c);
            self.f.i32_add();
            self.f.local_get(self.loc.tmp_i32_d);
            match kind {
                TransferKind::Unsigned(1) => self.f.i32_store8(0, 0),
                TransferKind::Unsigned(2) => {
                    self.emit_bswap16_inline();
                    self.f.i32_store16(0, 0);
                }
                TransferKind::Reverse(2) => self.f.i32_store16(0, 0),
                TransferKind::Unsigned(4) => {
                    self.emit_bswap32_inline();
                    self.f.i32_store(0, 0);
                }
                TransferKind::Reverse(4) => self.f.i32_store(0, 0),
                _ => unreachable!("only 1/2/4-byte integer kinds"),
            }
            self.emit_finish_ram_store(self.loc.tmp_i32_c, width, mem2);
            let rel = self.f.rel_depth(d_done);
            self.f.br(rel);
            self.f.end();
        }
    }

    fn ram_store(&mut self, width: u8, d_done: u32) {
        let banks: &[(u32, u32, u32, u32, bool)] = if self.wii {
            &[
                (0x8000_0000, 0x0180_0000, 2, self.loc.mem1, false),
                (0x9000_0000, self.lay.mem2_fast_len, 8, self.loc.mem2, true),
            ]
        } else {
            &[(0x8000_0000, 0x0180_0000, 2, self.loc.mem1, false)]
        };
        self.f.local_get(self.loc.tmp_i32_a);
        self.f.i32_const(0xbfff_ffffu32 as i32);
        self.f.i32_and();
        self.f.local_set(self.loc.tmp_i32_b); // folded

        for &(base, size, store_bit, mem_loc, mem2) in banks {
            self.f.local_get(self.loc.tmp_i32_b);
            self.f.i32_const(base as i32);
            self.f.i32_sub();
            self.f.local_tee(self.loc.tmp_i32_c); // ram_offset
            self.f.i32_const((size - u32::from(width)) as i32);
            self.f.i32_le_u();
            self.f.local_get(self.loc.mem_mask);
            self.f.i32_const(store_bit as i32);
            self.f.i32_and();
            self.f.i32_const(0);
            self.f.i32_ne();
            self.f.i32_and();
            self.f.if_(BlockType::Empty);

            if self.play.is_some() && !self.has_mem_setup {
                self.mload_ptr(if mem2 { self.lay.mem2 } else { self.lay.mem1 });
            } else {
                self.f.local_get(mem_loc);
            }
            self.f.local_get(self.loc.tmp_i32_c);
            self.f.i32_add();
            self.write_be(width);
            self.emit_finish_ram_store(self.loc.tmp_i32_c, width, mem2);
            let rel = self.f.rel_depth(d_done);
            self.f.br(rel);
            self.f.end();
        }

        if self.play.is_some() {
            self.gather_store(width, d_done);
        }
    }

    fn emit_memory(&mut self, cx: &Cx, op: Transfer, offset: usize) {
        let reg = u32::from(op.register);
        match op.kind {
            TransferKind::Multiple => {
                if self.play.is_none() {
                    self.commit();
                } else {
                    // A refused load leaves every register alone, so its cold exit still
                    // has the pending values to publish.
                    if op.store {
                        let mask = u64::from(u32::MAX << reg);
                        self.store_reg_mask(self.regs.pending & mask);
                    }
                }
                self.push_address(op.address);
                self.f.local_set(self.loc.tmp_i32_a);
                self.f.local_get(P_M);
                self.f.local_get(self.loc.tmp_i32_a);
                self.f.i32_const(reg as i32);
                let (sym, idx) = if op.store {
                    self.imports.store_multiple
                } else {
                    self.imports.load_multiple
                };
                self.f.call(sym, idx);
                self.f.i32_eqz();
                self.emit_abort_if_top(cx, offset);
                self.play_reload_mem_mask();
                let mask = u64::from(u32::MAX << reg);
                if op.store {
                    self.regs.pending &= !mask;
                } else {
                    // The helper wrote `Machine`. The next use reloads each register, so an
                    // epilogue that only restores them loads nothing.
                    self.known = [None; 32];
                    self.regs.valid &= !mask;
                    self.regs.pending &= !mask;
                    if self.play.is_none() {
                        // Exact code reads its locals without asking whether they are valid.
                        self.load_regs(mask);
                    }
                }
            }
            TransferKind::Quantized { gqr, single } => {
                self.push_address(op.address);
                self.f.local_set(self.loc.tmp_i32_a);
                let inline = self.play.is_some() && !self.compact && !self.cold;
                if inline && op.store {
                    self.hold_fprs(1u32 << op.register);
                }
                let before = self.regs;
                let mut fast = before;
                if inline {
                    let done = self.f.block(BlockType::Empty);
                    self.play_quantized(op, gqr, single, done);
                    fast = std::mem::replace(&mut self.regs, before);
                }
                if self.play.is_none() {
                    self.store_pending();
                }
                if op.store {
                    self.f.local_get(P_M);
                    self.f.local_get(self.loc.tmp_i32_a);
                    self.f.i32_const(reg as i32);
                    self.f.i32_const(i32::from(gqr));
                    self.f.i32_const(i32::from(single));
                    self.push_access_time(offset);
                    self.push_pc(cx.off + 4 * offset as u32);
                    let (sym, idx) = self.pair_function(true, inline);
                    self.f.call(sym, idx);
                    self.f.local_set(self.loc.tmp_i32_b);
                    self.emit_store_result(cx, op, offset, self.loc.tmp_i32_a, self.loc.tmp_i32_b);
                } else {
                    self.f.local_get(P_M);
                    self.f.local_get(self.loc.tmp_i32_a);
                    self.f.i32_const(reg as i32);
                    self.f.i32_const(i32::from(gqr));
                    self.f.i32_const(i32::from(single));
                    let (sym, idx) = self.pair_function(false, inline);
                    self.f.call(sym, idx);
                    self.f.i32_eqz();
                    self.emit_abort_if_top(cx, offset);
                    self.forget_fprs(1u32 << op.register);
                    self.regs.proven_single |= 1u32 << op.register;
                }
                self.play_reload_mem_mask();
                if inline {
                    self.meet(fast);
                    self.f.end();
                }
                self.emit_update(op, self.loc.tmp_i32_a);
            }
            _ if self.compact => self.compact_access(cx, op, offset),
            kind => {
                let width =
                    analysis::scalar_width(kind).expect("only scalar memory ops in fast block");
                if op.store {
                    self.emit_store(cx, op, offset, width);
                } else {
                    self.emit_load(cx, op, offset, width);
                }
            }
        }
    }

    /// What a paired load or store calls: the runtime where the site itself has tried the float
    /// form, else the module's shared copy of that.
    fn pair_function(&self, store: bool, tried: bool) -> Function {
        match (self.play, store) {
            (Some(_), _) if !tried => self.compact_pair(store),
            (_, true) => self.imports.psq_store,
            (_, false) => self.imports.psq_load,
        }
    }

    /// Move, change the sign of, or merge lanes that are all held as exact singles.
    fn move_images(&mut self, op: Float) -> bool {
        let pair = op.precision == Precision::Pair;
        let merge = matches!(op.op, FloatOp::Merge(_, _));
        let mut need = 1u32 << op.b;
        if merge {
            need |= 1u32 << op.a;
        } else if !pair {
            need |= 1u32 << op.dst;
        }
        if op.record || op.op == FloatOp::Select || self.regs.image & need != need {
            return false;
        }
        let source = self.fpr_image(op.b).expect("image");
        let quiet = self.regs.quiet & need == need;
        // Byte lanes of 32-bit lane `lane` of a shuffle's two operands.
        let word = |lane: u8| [4 * lane, 4 * lane + 1, 4 * lane + 2, 4 * lane + 3];
        let pick = |first: u8, second: u8| {
            let mut lanes = [0; 16];
            for (i, lane) in [first, second, first, second].into_iter().enumerate() {
                lanes[4 * i..4 * i + 4].copy_from_slice(&word(lane));
            }
            lanes
        };
        if let FloatOp::Merge(first, second) = op.op {
            let a = self.fpr_image(op.a).expect("image");
            self.f.args(&[a, source]);
            self.f.i8x16_shuffle(pick(first, 4 + second));
        } else {
            self.f.local_get(source);
            const SIGNS: [u8; 16] = [0, 0, 0, 0x80, 0, 0, 0, 0x80, 0, 0, 0, 0x80, 0, 0, 0, 0x80];
            match op.op {
                FloatOp::Neg => {
                    self.f.v128_const(SIGNS);
                    self.f.v128_xor();
                }
                FloatOp::Abs => {
                    self.f.v128_const(SIGNS.map(|b| !b));
                    self.f.v128_and();
                }
                FloatOp::Nabs => {
                    self.f.v128_const(SIGNS);
                    self.f.v128_or();
                }
                _ => {}
            }
            if !pair {
                let kept = self.fpr_image(op.dst).expect("image");
                self.f.local_get(kept);
                self.f.i8x16_shuffle(pick(0, 5));
            }
        }
        self.store_fpr_image_from_stack(op.dst, quiet);
        true
    }

    fn emit_float_bits(&mut self, op: Float) -> bool {
        let pair = op.precision == Precision::Pair;
        const SIGN: i64 = i64::MIN;

        if pair && self.play.is_none() {
            let fpr_off = |r: u8, lane: u32| self.lay.fpr + 16 * u32::from(r) + 8 * lane;
            let mut results = [0u32; 2];
            match op.op {
                FloatOp::Move => {
                    for lane in 0..2u32 {
                        let dst_loc = if lane == 0 {
                            self.loc.tmp_i64_a
                        } else {
                            self.loc.tmp_i64_b
                        };
                        self.mload_i64(fpr_off(op.b, lane));
                        self.f.local_set(dst_loc);
                        results[lane as usize] = dst_loc;
                    }
                }
                FloatOp::Neg | FloatOp::Abs | FloatOp::Nabs => {
                    for lane in 0..2u32 {
                        let dst_loc = if lane == 0 {
                            self.loc.tmp_i64_a
                        } else {
                            self.loc.tmp_i64_b
                        };
                        self.mload_i64(fpr_off(op.b, lane));
                        match op.op {
                            FloatOp::Neg => {
                                self.f.i64_const(SIGN);
                                self.f.i64_xor();
                            }
                            FloatOp::Abs => {
                                self.f.i64_const(!SIGN);
                                self.f.i64_and();
                            }
                            _ => {
                                self.f.i64_const(SIGN);
                                self.f.i64_or();
                            }
                        }
                        self.f.local_set(dst_loc);
                        results[lane as usize] = dst_loc;
                    }
                }
                FloatOp::Merge(first, second) => {
                    self.mload_i64(fpr_off(op.a, u32::from(first)));
                    self.f.local_set(self.loc.tmp_i64_a);
                    self.mload_i64(fpr_off(op.b, u32::from(second)));
                    self.f.local_set(self.loc.tmp_i64_b);
                    results = [self.loc.tmp_i64_a, self.loc.tmp_i64_b];
                }
                FloatOp::Select => {
                    for lane in 0..2u32 {
                        let dst_loc = if lane == 0 {
                            self.loc.tmp_i64_a
                        } else {
                            self.loc.tmp_i64_b
                        };
                        self.mload_i64(fpr_off(op.c, lane));
                        self.mload_i64(fpr_off(op.b, lane));
                        self.mload_i64(fpr_off(op.a, lane));
                        self.f.f64_reinterpret_i64();
                        self.f.f64_const(0.0);
                        self.f.f64_ge();
                        self.f.select();
                        self.f.local_set(dst_loc);
                        results[lane as usize] = dst_loc;
                    }
                }
                _ => return false,
            }
            for (lane, &val_loc) in results.iter().enumerate() {
                self.mstore_i64_val(fpr_off(op.dst, lane as u32), |s| s.f.local_get(val_loc));
            }
            if op.record {
                self.mload_i32(self.lay.fpscr);
                self.f.i32_const(28);
                self.f.i32_shr_u();
                self.f.local_set(self.loc.tmp_i32_a);
                recipe::cr_field(self, 1, Val::Local(self.loc.tmp_i32_a));
            }
            return true;
        }

        if matches!(
            op.op,
            FloatOp::Move
                | FloatOp::Neg
                | FloatOp::Abs
                | FloatOp::Nabs
                | FloatOp::Merge(_, _)
                | FloatOp::Select
        ) {
            if self.move_images(op) {
                return true;
            }
            self.ensure_fprs(residency::float_read_mask(op));
        }
        match op.op {
            FloatOp::Move => {
                if pair {
                    self.push_fpr_v128(op.b);
                    self.store_fpr_v128_from_stack(op.dst);
                } else {
                    self.push_fpr_lane_i64(op.b, 0);
                    self.store_fpr_ps0_i64_from_stack(op.dst);
                }
            }
            FloatOp::Neg | FloatOp::Abs | FloatOp::Nabs => {
                if pair {
                    let mask_bytes = |x: i64| {
                        let b = x.to_le_bytes();
                        [
                            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[0], b[1], b[2], b[3],
                            b[4], b[5], b[6], b[7],
                        ]
                    };
                    self.push_fpr_v128(op.b);
                    match op.op {
                        FloatOp::Neg => {
                            self.f.v128_const(mask_bytes(SIGN));
                            self.f.v128_xor();
                        }
                        FloatOp::Abs => {
                            self.f.v128_const(mask_bytes(!SIGN));
                            self.f.v128_and();
                        }
                        _ => {
                            self.f.v128_const(mask_bytes(SIGN));
                            self.f.v128_or();
                        }
                    }
                    self.store_fpr_v128_from_stack(op.dst);
                } else {
                    self.push_fpr_lane_i64(op.b, 0);
                    match op.op {
                        FloatOp::Neg => {
                            self.f.i64_const(SIGN);
                            self.f.i64_xor();
                        }
                        FloatOp::Abs => {
                            self.f.i64_const(!SIGN);
                            self.f.i64_and();
                        }
                        _ => {
                            self.f.i64_const(SIGN);
                            self.f.i64_or();
                        }
                    }
                    self.store_fpr_ps0_i64_from_stack(op.dst);
                }
            }
            FloatOp::Merge(first, second) if pair => {
                let lo = if first == 0 { 0u8 } else { 8u8 };
                let hi = if second == 0 { 16u8 } else { 24u8 };
                self.push_fpr_v128(op.a);
                self.push_fpr_v128(op.b);
                self.f.i8x16_shuffle([
                    lo,
                    lo + 1,
                    lo + 2,
                    lo + 3,
                    lo + 4,
                    lo + 5,
                    lo + 6,
                    lo + 7,
                    hi,
                    hi + 1,
                    hi + 2,
                    hi + 3,
                    hi + 4,
                    hi + 5,
                    hi + 6,
                    hi + 7,
                ]);
                self.store_fpr_v128_from_stack(op.dst);
            }
            FloatOp::Select => {
                if pair {
                    for lane in 0..2u8 {
                        let dst_loc = if lane == 0 {
                            self.loc.tmp_i64_a
                        } else {
                            self.loc.tmp_i64_b
                        };
                        self.push_fpr_lane_i64(op.c, lane);
                        self.push_fpr_lane_i64(op.b, lane);
                        self.push_fpr_lane_f64(op.a, lane);
                        self.f.f64_const(0.0);
                        self.f.f64_ge();
                        self.f.select();
                        self.f.local_set(dst_loc);
                    }
                    self.f.local_get(self.loc.tmp_i64_a);
                    self.f.i64x2_splat();
                    self.f.local_get(self.loc.tmp_i64_b);
                    self.f.i64x2_replace_lane(1);
                    self.store_fpr_v128_from_stack(op.dst);
                } else {
                    self.push_fpr_lane_i64(op.c, 0);
                    self.push_fpr_lane_i64(op.b, 0);
                    self.push_fpr_lane_f64(op.a, 0);
                    self.f.f64_const(0.0);
                    self.f.f64_ge();
                    self.f.select();
                    self.store_fpr_ps0_i64_from_stack(op.dst);
                }
            }
            FloatOp::ReadStatus => {
                self.mload_i32(self.lay.fpscr);
                self.f.i64_extend_i32_u();
                self.f.i64_const(0xfff8_0000_0000_0000u64 as i64);
                self.f.i64_or();
                self.store_fpr_ps0_i64_from_stack(op.dst);
            }
            _ => return false,
        }

        if op.record {
            self.mload_i32(self.lay.fpscr);
            self.f.i32_const(28);
            self.f.i32_shr_u();
            self.f.local_set(self.loc.tmp_i32_a);
            recipe::cr_field(self, 1, Val::Local(self.loc.tmp_i32_a));
        }
        true
    }

    fn emit_cr_in(&mut self) {
        if let Some(idx) = self.loc.cr {
            if self.play.is_some() {
                // The helper read and wrote `Machine`. The next use reloads the local.
                self.regs.valid &= !DIRTY_CR;
                self.regs.pending &= !DIRTY_CR;
                return;
            }
            self.mload_i32(self.lay.cr);
            self.f.local_set(idx);
            self.regs.valid |= DIRTY_CR;
        }
    }

    fn emit_fp_exception_guard(&mut self, cx: &Cx, offset: usize, enables: u32) {
        self.mload_i32(self.lay.fpscr);
        self.f.i32_const(enables as i32);
        self.f.i32_and();
        self.f.i32_const(0);
        self.f.i32_ne();
        self.mload_i32(self.lay.msr);
        self.f.i32_const(0x0900);
        self.f.i32_and();
        self.f.i32_const(0);
        self.f.i32_ne();
        self.f.i32_and();
        self.emit_abort_if_top(cx, offset);
    }

    fn tmp_f64_local(&mut self, slot: usize) -> u32 {
        if let Some(loc) = self.tmp_f64[slot] {
            return loc;
        }
        let loc = self.f.alloc_local(ValType::F64);
        self.tmp_f64[slot] = Some(loc);
        loc
    }

    fn tmp_v128_c_local(&mut self) -> u32 {
        if let Some(loc) = self.tmp_v128_c {
            return loc;
        }
        let loc = self.f.alloc_local(ValType::V128);
        self.tmp_v128_c = Some(loc);
        loc
    }

    fn emit_exact_float(&mut self, cx: &Cx, op: Float, word: u32, offset: usize, dead_flags: bool) {
        self.emit_exact_float_inner(cx, op, word, offset, dead_flags, false);
    }

    fn emit_exact_float_inner(
        &mut self,
        cx: &Cx,
        op: Float,
        word: u32,
        offset: usize,
        dead_flags: bool,
        apply_single_mask: bool,
    ) {
        if self.emit_float_bits(op) {
            return;
        }
        let touches_cr =
            op.record || matches!(op.op, FloatOp::Compare { .. } | FloatOp::MoveStatusField);
        match op.op {
            FloatOp::Compare { ordered, lane } => {
                if self.play.is_some() && !self.compact && !op.record {
                    let f64_a = self.tmp_f64_local(0);
                    let f64_b = self.tmp_f64_local(1);
                    let before = self.regs;
                    let done = self.f.block(BlockType::Empty);
                    self.f.block(BlockType::Empty); // fallback label 0
                    // Neither operand is a NaN. The block has checked that no exception is
                    // enabled, and the status bits may keep their old value (spec 05 §9
                    // item 5).
                    self.push_fpr_lane_f64(op.a, lane);
                    self.f.local_tee(f64_a);
                    self.f.local_get(f64_a);
                    self.f.f64_eq();
                    self.push_fpr_lane_f64(op.b, lane);
                    self.f.local_tee(f64_b);
                    self.f.local_get(f64_b);
                    self.f.f64_eq();
                    self.f.i32_and();
                    self.f.i32_eqz();
                    self.f.br_if(0);
                    // Branchless CR condition: lt -> 8, gt -> 4, eq -> 2.
                    self.f.i32_const(8);
                    self.f.i32_const(4);
                    self.f.i32_const(2);
                    self.f.args(&[f64_a, f64_b]);
                    self.f.f64_gt();
                    self.f.select();
                    self.f.args(&[f64_a, f64_b]);
                    self.f.f64_lt();
                    self.f.select();
                    self.f.local_set(self.loc.tmp_i32_b);
                    recipe::cr_field(self, op.dst >> 2, Val::Local(self.loc.tmp_i32_b));
                    self.f.br(self.f.rel_depth(done));
                    self.f.end(); // end fallback
                    self.f.cold();
                    let fast = std::mem::replace(&mut self.regs, before);
                    self.emit_fp_exception_guard(cx, offset, 0x80);
                    self.store_reg_mask(self.regs.pending & DIRTY_CR);
                    let flags = u32::from(ordered);
                    self.f.local_get(P_M);
                    self.f.i32_const(i32::from(op.dst >> 2));
                    self.f.i32_const(i32::from(op.a));
                    self.f.i32_const(i32::from(op.b));
                    self.f.i32_const(i32::from(lane));
                    self.f.i32_const(flags as i32);
                    let (sym, idx) = self.imports.float_compare;
                    self.f.call(sym, idx);
                    self.emit_cr_in();
                    self.meet(fast);
                    self.f.end(); // end done
                    return;
                }
                self.emit_fp_exception_guard(cx, offset, 0x80);
                if self.play.is_some() {
                    self.store_reg_mask(self.regs.pending & DIRTY_CR);
                } else {
                    self.store_pending();
                }
                let flags = u32::from(ordered) | (u32::from(op.record) << 1);
                self.f.local_get(P_M);
                self.f.i32_const(i32::from(op.dst >> 2));
                self.f.i32_const(i32::from(op.a));
                self.f.i32_const(i32::from(op.b));
                self.f.i32_const(i32::from(lane));
                self.f.i32_const(flags as i32);
                let (sym, idx) = self.imports.float_compare;
                self.f.call(sym, idx);
                self.emit_cr_in();
                return;
            }
            FloatOp::Convert(zero) => {
                if zero && self.play.is_some() && !self.compact && !op.record {
                    let f64_a = self.tmp_f64_local(0);
                    self.ensure_fprs(self.regs.fprs() & 1u32 << op.b);
                    let before = self.regs;
                    let done = self.f.block(BlockType::Empty);
                    self.f.block(BlockType::Empty); // fallback label 0
                    // `|val| < 2^31`, with the status bits left alone as above.
                    self.push_fpr_lane_i64(op.b, 0);
                    self.f.local_tee(self.loc.tmp_i64_a);
                    self.f.i64_const(1);
                    self.f.i64_shl();
                    self.f.i64_const(0x83c0_0000_0000_0000u64 as i64);
                    self.f.i64_ge_u();
                    self.f.br_if(0);
                    self.f.local_get(self.loc.tmp_i64_a);
                    self.f.f64_reinterpret_i64();
                    self.f.local_set(f64_a);
                    self.f.local_get(f64_a);
                    self.f.i32_trunc_f64_s();
                    self.f.i64_extend_i32_u();
                    self.f.i64_const(0xfff8_0000_0000_0000u64 as i64);
                    self.f.i64_or();
                    self.store_fpr_ps0_i64_from_stack(op.dst);
                    self.f.br(self.f.rel_depth(done));
                    self.f.end(); // end fallback
                    self.f.cold();
                    let fast = std::mem::replace(&mut self.regs, before);
                    self.emit_fp_exception_guard(cx, offset, 0x88);
                    self.f.local_get(P_M);
                    self.f.i32_const(i32::from(op.dst));
                    self.f.i32_const(i32::from(op.b));
                    self.f.i32_const(1);
                    let (sym, idx) = self.imports.float_convert;
                    self.f.call(sym, idx);
                    self.forget_fprs(1u32 << op.dst);
                    self.meet(fast);
                    self.f.end(); // end done
                    return;
                }
                self.emit_fp_exception_guard(cx, offset, 0x88);
                let mode = u32::from(zero) | (u32::from(op.record) << 1);
                if self.play.is_some() {
                    if touches_cr {
                        self.store_reg_mask(self.regs.pending & DIRTY_CR);
                    }
                } else if touches_cr {
                    self.store_pending();
                }
                self.f.local_get(P_M);
                self.f.i32_const(i32::from(op.dst));
                self.f.i32_const(i32::from(op.b));
                self.f.i32_const(mode as i32);
                let (sym, idx) = self.imports.float_convert;
                self.f.call(sym, idx);
                self.forget_fprs(1u32 << op.dst);
                if touches_cr {
                    self.emit_cr_in();
                }
                return;
            }
            FloatOp::WriteStatus(_)
            | FloatOp::SetStatusBit(_)
            | FloatOp::MoveStatusField
            | FloatOp::StatusImmediate => {
                if self.play.is_some() {
                    if touches_cr {
                        self.store_reg_mask(self.regs.pending & DIRTY_CR);
                    }
                    if matches!(op.op, FloatOp::WriteStatus(_)) {}
                } else if touches_cr {
                    self.store_pending();
                }
                self.f.local_get(P_M);
                self.f.i32_const(word as i32);
                let (sym, idx) = self.imports.float_status;
                self.f.call(sym, idx);
                if touches_cr {
                    self.emit_cr_in();
                }
                return;
            }
            _ => {}
        }

        let fpr_writes = if residency::float_writes_fpr(op) {
            1u32 << op.dst
        } else {
            0
        };

        if let Some((name, operands)) = compact_float(op, dead_flags)
            && let Some(&(sym, idx)) = self.imports.compact_float.get(name.as_str())
        {
            self.f.local_get(P_M);
            if self.lay.cpu != 0 {
                self.f.i32_const(self.lay.cpu as i32);
                self.f.i32_add();
            }
            self.f.i32_const(i32::from(op.dst));
            for r in operands {
                self.f.i32_const(i32::from(r));
            }
            self.f.call(sym, idx);
        } else {
            if touches_cr {
                if self.play.is_some() {
                    self.store_reg_mask(self.regs.pending & DIRTY_CR);
                } else {
                    self.store_pending();
                }
            }
            self.f.local_get(P_M);
            self.f.i32_const(word as i32);
            let (sym, idx) = self.imports.float_generic;
            self.f.call(sym, idx);
        }
        self.f.i32_eqz();
        self.emit_abort_if_top(cx, offset);
        if fpr_writes != 0 {
            self.forget_fprs(fpr_writes);
            if apply_single_mask && let Some(mask) = residency::single_helper_mask(op) {
                let mut bytes = [0u8; 16];
                bytes[..8].copy_from_slice(&mask[0].to_le_bytes());
                bytes[8..].copy_from_slice(&mask[1].to_le_bytes());
                self.ensure_fprs(fpr_writes);
                self.push_fpr_v128(op.dst);
                self.f.v128_const(bytes);
                self.f.v128_and();
                self.store_fpr_v128_from_stack(op.dst);
            }
        }
        if touches_cr {
            self.emit_cr_in();
        }
    }
}

/// Map a non-recording floating-point op to its compact runtime helper name and operand registers.
fn compact_float(op: Float, dead: bool) -> Option<(String, Vec<u8>)> {
    use Precision::{Double, Pair, Single};
    if op.record {
        return None;
    }
    let Float {
        a, b, c, precision, ..
    } = op;
    let (stem, operands) = match op.op {
        FloatOp::Add => ("add", vec![a, b]),
        FloatOp::Sub => ("sub", vec![a, b]),
        FloatOp::Mul => ("mul", vec![a, c]),
        FloatOp::Div => ("div", vec![a, b]),
        FloatOp::Madd => ("madd", vec![a, b, c]),
        FloatOp::Msub => ("msub", vec![a, b, c]),
        FloatOp::Nmadd => ("nmadd", vec![a, b, c]),
        FloatOp::Nmsub => ("nmsub", vec![a, b, c]),
        FloatOp::Round if precision == Single => ("round_single", vec![b]),
        FloatOp::Reciprocal if precision != Double => ("reciprocal", vec![b]),
        FloatOp::ReciprocalSqrt if precision != Single => ("rsqrte", vec![b]),
        FloatOp::Sum(0) if precision == Pair => ("sum0", vec![a, b, c]),
        FloatOp::Sum(1) if precision == Pair => ("sum1", vec![a, b, c]),
        FloatOp::MulScalar(0) if precision == Pair => ("mul_scalar0", vec![a, c]),
        FloatOp::MulScalar(1) if precision == Pair => ("mul_scalar1", vec![a, c]),
        FloatOp::MaddScalar(0) if precision == Pair => ("madd_scalar0", vec![a, b, c]),
        FloatOp::MaddScalar(1) if precision == Pair => ("madd_scalar1", vec![a, b, c]),
        _ => return None,
    };
    let prec = match precision {
        Double => "f64",
        Single => "f32",
        Pair => "ps",
    };
    Some((
        format!("{stem}_{prec}{}", if dead { "_dead" } else { "" }),
        operands,
    ))
}

fn emit_widen_single_body(f: &mut FuncBody, p_bits: u32) {
    // alt = (zext(bits >> 31) << 63) | 0x7ff0_0000_0000_0000 | (zext(bits & 0x7fffff) << 29)
    f.local_get(p_bits);
    f.i32_const(31);
    f.i32_shr_u();
    f.i64_extend_i32_u();
    f.i64_const(63);
    f.i64_shl();
    f.i64_const(0x7ff0_0000_0000_0000u64 as i64);
    f.i64_or();
    f.local_get(p_bits);
    f.i32_const(0x007f_ffff);
    f.i32_and();
    f.i64_extend_i32_u();
    f.i64_const(29);
    f.i64_shl();
    f.i64_or();
    // norm = reinterpret_i64(promote_f64(reinterpret_f32(bits)))
    f.local_get(p_bits);
    f.f32_reinterpret_i32();
    f.f64_promote_f32();
    f.i64_reinterpret_f64();
    // special = (bits & 0x7f80_0000) == 0x7f80_0000
    f.local_get(p_bits);
    f.i32_const(0x7f80_0000);
    f.i32_and();
    f.i32_const(0x7f80_0000);
    f.i32_eq();
    f.select();
}

/// Internal shard helper: exact PowerPC single-to-double widening (spec 01 §3).
pub(super) fn build_widen_single() -> FuncBody {
    let mut f = FuncBody::new(1); // param 0: bits: i32
    emit_widen_single_body(&mut f, 0);
    f
}

fn emit_narrow_single_body(f: &mut FuncBody, p_bits: u32, exp: u32, hi: u32, sign: u32) {
    // exp = (bits >> 52) & 2047
    f.local_get(p_bits);
    f.i64_const(52);
    f.i64_shr_u();
    f.i64_const(2047);
    f.i64_and();
    f.local_set(exp);

    // hi = wrap(bits >> 32), sign = hi & 0x8000_0000
    f.local_get(p_bits);
    f.i64_const(32);
    f.i64_shr_u();
    f.i32_wrap_i64();
    f.local_tee(hi);
    f.i32_const(i32::MIN);
    f.i32_and();
    f.local_set(sign);

    // denr = sign | wrap(((bits & 0x000f_ffff_ffff_ffff) | 0x0010_0000_0000_0000) >> ((926 - exp) & 63))
    f.local_get(sign);
    f.local_get(p_bits);
    f.i64_const(0x000f_ffff_ffff_ffff);
    f.i64_and();
    f.i64_const(0x0010_0000_0000_0000);
    f.i64_or();
    f.i64_const(926);
    f.local_get(exp);
    f.i64_sub();
    f.i64_const(63);
    f.i64_and();
    f.i64_shr_u();
    f.i32_wrap_i64();
    f.i32_or();

    // norm = sign | (hi & 0x4000_0000) | (wrap(bits >> 29) & 0x3fff_ffff)
    f.local_get(sign);
    f.local_get(hi);
    f.i32_const(0x4000_0000);
    f.i32_and();
    f.i32_or();
    f.local_get(p_bits);
    f.i64_const(29);
    f.i64_shr_u();
    f.i32_wrap_i64();
    f.i32_const(0x3fff_ffff);
    f.i32_and();
    f.i32_or();

    // den = (exp - 874) <=_u 22
    f.local_get(exp);
    f.i64_const(874);
    f.i64_sub();
    f.i64_const(22);
    f.i64_le_u();
    f.select();
}

/// Internal shard helper: exact PowerPC double-to-single narrowing for `stfs` (spec 01 §3).
pub(super) fn build_narrow_single() -> FuncBody {
    let mut f = FuncBody::new(1); // param 0: bits: i64
    let exp = f.alloc_local(ValType::I64);
    let hi = f.alloc_local(ValType::I32);
    let sign = f.alloc_local(ValType::I32);
    emit_narrow_single_body(&mut f, 0, exp, hi, sign);
    f
}

/// Internal shard helper: 16-bit byte swap on the low 16 bits of an i32.
pub(super) fn build_bswap16() -> FuncBody {
    let mut f = FuncBody::new(1);
    f.local_get(0);
    f.i32_const(0xff);
    f.i32_and();
    f.i32_const(8);
    f.i32_shl();
    f.local_get(0);
    f.i32_const(8);
    f.i32_shr_u();
    f.i32_const(0xff);
    f.i32_and();
    f.i32_or();
    f
}

/// Internal shard helper: 32-bit byte swap.
pub(super) fn build_bswap32() -> FuncBody {
    let mut f = FuncBody::new(1);
    f.local_get(0);
    f.i32_const(24);
    f.i32_shl();
    f.local_get(0);
    f.i32_const(0xff00);
    f.i32_and();
    f.i32_const(8);
    f.i32_shl();
    f.i32_or();
    f.local_get(0);
    f.i32_const(8);
    f.i32_shr_u();
    f.i32_const(0xff00);
    f.i32_and();
    f.i32_or();
    f.local_get(0);
    f.i32_const(24);
    f.i32_shr_u();
    f.i32_or();
    f
}

/// Internal shard helper: 64-bit byte swap using `bswap32`.
pub(super) fn build_bswap64(bswap32: (SymIdx, u32)) -> FuncBody {
    let mut f = FuncBody::new(1);
    // high = zext(bswap32(wrap(x))) << 32
    f.local_get(0);
    f.i32_wrap_i64();
    f.call(bswap32.0, bswap32.1);
    f.i64_extend_i32_u();
    f.i64_const(32);
    f.i64_shl();
    // low = zext(bswap32(wrap(x >> 32)))
    f.local_get(0);
    f.i64_const(32);
    f.i64_shr_u();
    f.i32_wrap_i64();
    f.call(bswap32.0, bswap32.1);
    f.i64_extend_i32_u();
    f.i64_or();
    f
}

/// Scalar memory helpers for the compact tier. A normal access returns zero.
/// A fault or completed device access records the same block abort as full
/// code and returns the unwind sentinel. No stack slot is needed at the site.
pub(super) struct CompactAccess<'a> {
    pub lay: &'a Layout,
    pub wii: bool,
    pub imports: &'a Imports,
    pub helpers: &'a Helpers,
    pub play: PlayConfig,
    pub load: Function,
    pub store: Function,
    pub abort: Function,
}

impl CompactAccess<'_> {
    pub(super) fn body(&self, kind: TransferKind, store: bool) -> FuncBody {
        // m, ea, cd, block_pc, block_len << 16 | completed, depth, reg, ra (-1 for no update)
        const EA: u32 = 1;
        const CD: u32 = 2;
        const PC: u32 = 3;
        const INFO: u32 = 4;
        const DEPTH: u32 = 5;
        const REG: u32 = 6;
        const RA: u32 = 7;
        let width = analysis::scalar_width(kind).expect("compact scalar transfer");
        let float = matches!(kind, TransferKind::Float(_) | TransferKind::FloatInteger);
        let regs = RegionLocals::default();
        let mut l = Lowerer::new(
            8,
            self.lay,
            self.wii,
            self.play.cost,
            self.imports,
            self.helpers,
            &regs,
            None,
            Some(self.play),
        );
        l.loc.tmp_i32_a = EA;
        let data = l.loc.tmp_i64_a;
        let status = l.f.alloc_local(ValType::I32);
        let slot = l.f.alloc_local(ValType::I32);
        let refused = l.f.block(BlockType::Empty);
        if float {
            l.f.local_get(EA);
            l.f.i32_const(3);
            l.f.i32_and();
            l.f.br_if(l.f.rel_depth(refused));
        }
        // Load only the fast-memory mask up front; `ram_load`, `ram_store`, and
        // `emit_finish_ram_store` load the matching bank's pointers lazily so a
        // MEM1 access skips MEM2/watched2 and a gather-pipe store skips all RAM pointers.
        l.mload_i8(self.lay.fast_mem_mask);
        l.f.i32_const((!self.lay.fifo_mapped) as i32);
        l.f.i32_and();
        l.f.local_set(l.loc.mem_mask);
        l.f.args(&[P_M, REG]);
        l.f.i32_const(if float { 4 } else { 2 });
        l.f.i32_shl();
        l.f.i32_add();
        l.f.local_set(slot);

        let done = l.f.block(BlockType::Empty);
        if store {
            l.f.local_get(slot);
            if float {
                l.f.i64_load(3, self.lay.fpr);
                if kind == TransferKind::Float(4) {
                    let bits = l.f.alloc_local(ValType::I64);
                    let exp = l.f.alloc_local(ValType::I64);
                    let hi = l.f.alloc_local(ValType::I32);
                    let sign = l.f.alloc_local(ValType::I32);
                    l.f.local_set(bits);
                    emit_narrow_single_body(&mut l.f, bits, exp, hi, sign);
                    l.f.i64_extend_i32_u();
                }
            } else {
                l.f.i32_load(2, self.lay.gpr);
                match kind {
                    TransferKind::Reverse(2) => l.emit_bswap16_inline(),
                    TransferKind::Reverse(4) => l.emit_bswap32_inline(),
                    TransferKind::SignedHalf => l.f.i32_extend16_s(),
                    _ => {}
                }
                l.f.i64_extend_i32_u();
            }
            l.f.local_set(data);
            l.ram_store(width, done);
        } else {
            l.ram_load(width, done);
        }

        // Compute guest time and store PC only on a RAM miss.
        if !store {
            l.f.cold();
        }
        let offset = l.f.alloc_local(ValType::I32);
        l.f.args(&[P_M, EA]);
        if store {
            l.f.local_get(data);
        } else {
            l.f.i32_const(width.into());
        }
        l.f.local_get(INFO);
        l.f.i32_const(0xffff);
        l.f.i32_and();
        l.f.local_tee(offset);
        if self.play.cost != 1 {
            l.f.i32_const(self.play.cost as i32);
            l.f.i32_mul();
        }
        l.f.local_get(CD);
        if store {
            l.f.i32_const(width.into());
            l.f.args(&[PC, offset]);
            l.f.i32_const(2);
            l.f.i32_shl();
            l.f.i32_add();
            l.f.invoke(self.store);
        } else {
            l.f.invoke(self.load);
            l.f.local_set(data);
        }
        // pprt_load_slow refuses with 2, pprt_store_slow with 1. Their
        // other nonzero status commits the access before leaving the region.
        l.f.local_tee(status);
        l.f.i32_const(if store { 1 } else { 2 });
        l.f.i32_eq();
        l.f.br_if(l.f.rel_depth(refused));
        l.f.end(); // done
        if !store {
            match kind {
                TransferKind::Float(4) => {
                    let bits = l.f.alloc_local(ValType::I32);
                    l.f.local_get(slot);
                    l.f.local_get(data);
                    l.f.i32_wrap_i64();
                    l.f.local_set(bits);
                    emit_widen_single_body(&mut l.f, bits);
                    // Compact callers check PSE before entering the helper.
                    l.f.i64x2_splat();
                    l.f.v128_store(3, self.lay.fpr);
                }
                TransferKind::Float(8) => {
                    l.f.args(&[slot, data]);
                    l.f.i64_store(3, self.lay.fpr);
                }
                _ => {
                    l.f.args(&[slot, data]);
                    l.f.i32_wrap_i64();
                    match kind {
                        TransferKind::Reverse(2) => l.emit_bswap16_inline(),
                        TransferKind::Reverse(4) => l.emit_bswap32_inline(),
                        TransferKind::SignedHalf => l.f.i32_extend16_s(),
                        _ => {}
                    }
                    l.f.i32_store(2, self.lay.gpr);
                }
            }
        }
        l.f.local_get(RA);
        l.f.i32_const(-1);
        l.f.i32_ne();
        l.f.if_(BlockType::Empty);
        l.f.args(&[P_M, RA]);
        l.f.i32_const(2);
        l.f.i32_shl();
        l.f.i32_add();
        l.f.local_get(EA);
        l.f.i32_store(2, self.lay.gpr);
        l.f.end();
        l.f.local_get(status);
        l.f.i32_eqz();
        l.f.if_(BlockType::Empty);
        l.ret_const(0);
        l.f.end();
        l.f.cold();
        l.f.args(&[P_M, CD, PC, INFO]);
        l.f.i32_const(1);
        l.f.i32_add();
        l.f.i32_const(1);
        l.f.local_get(DEPTH);
        l.f.invoke(self.abort);
        l.f.return_();
        l.f.end(); // refused
        l.f.cold();
        l.f.args(&[P_M, CD, PC, INFO]);
        l.f.i32_const(0);
        l.f.local_get(DEPTH);
        l.f.invoke(self.abort);
        l.f
    }

    /// A paired load or store of floats in RAM, and a store to the gather pipe, with the
    /// signature of the runtime's function. That gets the rest, with nothing done yet: the
    /// integer formats, other memory, and NaNs, whose bits a conversion could change.
    pub(super) fn pair(&self, store: bool) -> FuncBody {
        // m, ea, reg, gqr, single, and for a store: time, pc
        const EA: u32 = 1;
        const REG: u32 = 2;
        const GQR: u32 = 3;
        const SINGLE: u32 = 4;
        let regs = RegionLocals::default();
        let mut l = Lowerer::new(
            if store { 7 } else { 5 },
            self.lay,
            self.wii,
            self.play.cost,
            self.imports,
            self.helpers,
            &regs,
            None,
            Some(self.play),
        );
        l.loc.tmp_i32_a = EA;
        let data = l.loc.tmp_i64_a;
        let lanes = l.f.alloc_local(ValType::V128);
        let push_register = |l: &mut Lowerer| {
            l.f.args(&[P_M, REG]);
            l.f.i32_const(4);
            l.f.i32_shl();
            l.f.i32_add();
        };
        let other = l.f.block(BlockType::Empty);
        l.f.args(&[P_M, GQR]);
        l.f.i32_const(2);
        l.f.i32_shl();
        l.f.i32_add();
        l.f.i32_load(2, self.lay.spr + 4 * 912);
        l.f.i32_const(if store { 7 } else { 7 << 16 });
        l.f.i32_and();
        l.f.local_get(EA);
        l.f.i32_const(3);
        l.f.i32_and();
        l.f.i32_or();
        l.f.br_if(l.f.rel_depth(other));
        l.mload_i8(self.lay.fast_mem_mask);
        l.f.i32_const((!self.lay.fifo_mapped) as i32);
        l.f.i32_and();
        l.f.local_set(l.loc.mem_mask);
        if store {
            push_register(&mut l);
            l.f.v128_load(3, self.lay.fpr);
            l.f.local_tee(lanes);
            l.f.local_get(lanes);
            l.f.f64x2_eq();
            l.f.i64x2_all_true();
            l.f.i32_eqz();
            l.f.br_if(l.f.rel_depth(other));
            l.f.local_get(lanes);
            l.f.f32x4_demote_f64x2_zero();
            l.f.i64x2_extract_lane(0);
            l.f.local_set(data);
        }
        let done = l.f.block(BlockType::Empty);
        l.f.local_get(SINGLE);
        l.f.if_(BlockType::Empty);
        if store {
            l.f.local_get(data);
            l.f.i64_const(0xffff_ffff);
            l.f.i64_and();
            l.f.local_set(data);
            l.ram_store(4, done);
        } else {
            l.ram_load(4, done);
        }
        l.f.else_();
        if store {
            l.f.local_get(data);
            l.f.i64_const(32);
            l.f.i64_rotl();
            l.f.local_set(data);
            l.ram_store(8, done);
        } else {
            l.ram_load(8, done);
        }
        l.f.end();
        l.f.br(l.f.rel_depth(other));
        l.f.end(); // done
        if !store {
            // The first lane was in the upper half. A single load makes the second 1.
            l.f.local_get(data);
            l.f.i64_const(i64::from(1f32.to_bits()) << 32);
            l.f.i64_or();
            l.f.local_get(data);
            l.f.i64_const(32);
            l.f.i64_rotl();
            l.f.local_get(SINGLE);
            l.f.select();
            l.f.i64x2_splat();
            l.f.local_tee(lanes);
            l.f.local_get(lanes);
            l.f.f32x4_eq();
            l.f.i32x4_all_true();
            l.f.i32_eqz();
            l.f.br_if(l.f.rel_depth(other));
            push_register(&mut l);
            l.f.local_get(lanes);
            l.f.f64x2_promote_low_f32x4();
            l.f.v128_store(3, self.lay.fpr);
        }
        l.ret_const(i32::from(!store));
        l.f.end(); // other
        l.f.cold();
        l.f.args(&[P_M, EA, REG, GQR, SINGLE]);
        if store {
            l.f.args(&[5, 6]);
            l.f.invoke(self.imports.psq_store);
        } else {
            l.f.invoke(self.imports.psq_load);
        }
        l.f
    }
}

/// A fast block that branches back to itself as a polling period other than the shapes of
/// `analysis::idle_shape`: its outputs repeat while the words it loads stay the same.
fn stable_poll(index: usize, block: &RegionBlock) -> bool {
    block.fast
        && block.branch_target.map(usize::from) == Some(index)
        && analysis::idle_shape(&block.insns).is_none()
        && analysis::fast_idle_loop(&block.insns).is_some_and(|loads| !loads.is_empty())
}
