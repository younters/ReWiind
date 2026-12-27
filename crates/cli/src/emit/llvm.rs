//! Print translated regions as LLVM IR text, one module per shard (spec 01 section 5).
//!
//! The decisions come from `analysis` (which registers live in locals, which flag results
//! are dead, which blocks are open-coded, which loops may be skipped); this module only
//! prints. Guest registers are allocas that LLVM promotes, blocks are basic blocks, and every
//! exit is a branch to one shared block per kind. Machine state is addressed at the offsets
//! of `region_abi::Layout`; everything else is a call to a `pprt_*` function of the runtime.
//! The IR names no target, so the same module compiles for every target clang knows.

use super::{
    Links,
    analysis::{self, DIRTY_CR, DIRTY_CTR, DIRTY_LR, DIRTY_XER, RegionLocals},
};
use crate::lift::{CompiledRegion, Instruction, PLAY_REGION_BLOCK_BITS, RegionBlock, region_bits};
use alchemii_ppc::{
    Address, Alu, Assign, Branch, Cache, Float, FloatOp, HID2_PSE, MSR_DR, MSR_EE, MSR_FP,
    MSR_MASK, MSR_PR, MSR_RI, Op, Precision, Special, Target, Transfer, TransferKind, Value,
    recipe::{self, Bin, Emit, Reg, Un},
};
use alchemii_runtime::region_abi::{COMPACT_FLOAT, IDLE_POLLS, Layout};
use std::fmt::{self, Write as _};
use std::sync::atomic::{AtomicU64, Ordering};

/// What turns an offset from 0x8000_0000 into one from 0x9000_0000, where MEM2 begins. For every
/// address there it is the difference, and any other gives an offset past the end of MEM2 as
/// the difference would. Machines have a one-bit constant at hand, but not the base.
const MEM2_FROM_MEM1: u32 = 0x1000_0000;
/// Machine state through `%m`, guest RAM, and the two branch weights.
const TBAA_MACHINE: &str = "!tbaa !3";
const TBAA_GUEST: &str = "!tbaa !4";
const UNLIKELY: &str = "!prof !5";
const LIKELY: &str = "!prof !6";

/// The RAM bank a direct access hit: one known when the code is emitted, or chosen at run
/// time by an `i1` that is true in MEM2 (`ram_paths` with merged banks).
#[derive(Clone, Debug)]
enum Bank {
    Fixed(bool),
    Dynamic(String),
}

impl Bank {
    /// Whether the bank is MEM2, for code that only ever sees a bank known at emission
    /// (non-Play paths and overhead-counter builds, which keep one path per bank).
    fn fixed_mem2(&self) -> bool {
        match self {
            Bank::Fixed(mem2) => *mem2,
            Bank::Dynamic(_) => {
                unreachable!("merged banks are Play-only")
            }
        }
    }
}

const PRELUDE: &str = r#"declare i32 @pprt_verify_region_entry(ptr, i32, i32, i32, i32) #1
declare void @pprt_boundary_step(ptr, i64) #1
declare i32 @pprt_try_library_entry(ptr, i64) #0
declare i32 @pprt_region_abort(ptr, i64, i32, i32, i32, i32, i32) #1
declare i32 @pprt_region_exit_branch(ptr, i64, i32, i32, i32, i32, i32, i64) #0
declare void @pprt_region_device_tail(ptr, i64, i32, i32, i32, i32) #1
declare void @pprt_region_service_return(ptr, i64) #1
declare i32 @pprt_region_service_loop(ptr, i64, i32, i32, i32) #1
declare i64 @pprt_call_direct(ptr, i64, i32, i32, i32, i32, i32, i64) #0
declare i64 @pprt_call_direct_forward(ptr, i64, i32, i32, i32, i32, i32, i64) #0
declare i64 @pprt_call_direct_backward(ptr, i64, i32, i32, i32, i32, i32, i64) #0
declare i64 @pprt_call_local(ptr, i64, i32, i32, i32, i32, i64, i32, i32, ptr) #0
declare i32 @pprt_dispatch_next_id(ptr, i32) #0
declare i32 @pprt_can_link(ptr, i32, i32) #0
declare i32 @pprt_slow_instruction(ptr, i64, i32) #0
declare void @pprt_refresh_limits(ptr, i64) #0
declare i32 @pprt_load_slow(ptr, i32, i32, i64, ptr) #0
declare i32 @pprt_store_slow(ptr, i32, i64, i64, i32, i32) #0
declare void @pprt_store_hooks(ptr, i32, i32, i32) #0
declare i32 @pprt_load_multiple(ptr, i32, i32) #0
declare i32 @pprt_store_multiple(ptr, i32, i32) #0
declare i32 @pprt_psq_load(ptr, i32, i32, i32, i32) #0
declare i32 @pprt_psq_store(ptr, i32, i32, i32, i32, i64, i32) #0
declare i64 @pprt_time_base(ptr, i32) #0
declare i32 @pprt_mtmsr_ee(ptr, i32, i32) #0
declare void @pprt_skip_idle(ptr, i64, i32) #0
declare i32 @pprt_skip_idle_leaf(ptr, i64, i32, i32, i32) #1
declare void @pprt_skip_ram_poll(ptr, i64, i32, i32, i32) #0
declare void @pprt_skip_fast_idle(ptr, i64, i32, ptr, ptr, i32) #1
declare i32 @pprt_region_abort_idle(ptr, i64, i32, i32, i32, i32, i32, ptr, ptr, ptr, i32) #1
declare void @pprt_float_compare(ptr, i32, i32, i32, i32, i32) #0
declare void @pprt_float_convert(ptr, i32, i32, i32) #0
declare void @pprt_float_status(ptr, i32) #0
declare i32 @pprt_float_generic(ptr, i32) #0
declare i16 @llvm.bswap.i16(i16)
declare i32 @llvm.bswap.i32(i32)
declare i64 @llvm.bswap.i64(i64)
declare i64 @llvm.umin.i64(i64, i64)
declare i32 @llvm.umax.i32(i32, i32)
declare i32 @llvm.smax.i32(i32, i32)
declare i32 @llvm.smin.i32(i32, i32)
declare i32 @llvm.fptosi.sat.i32.f64(double)
declare i32 @llvm.fshl.i32(i32, i32, i32)
declare i32 @llvm.ctlz.i32(i32, i1)
declare i32 @llvm.cttz.i32(i32, i1)

; Single-precision load and store conversions (spec 01 section 3), bit for bit.
define internal i64 @widen_single(i32 %bits) #2 {
  %e = and i32 %bits, 2139095040
  %special = icmp eq i32 %e, 2139095040
  %sign = lshr i32 %bits, 31
  %sign64 = zext i32 %sign to i64
  %s = shl i64 %sign64, 63
  %frac = and i32 %bits, 8388607
  %frac64 = zext i32 %frac to i64
  %f = shl i64 %frac64, 29
  %a = or i64 %s, 9218868437227405312
  %alt = or i64 %a, %f
  %flt = bitcast i32 %bits to float
  %dbl = fpext float %flt to double
  %norm = bitcast double %dbl to i64
  %r = select i1 %special, i64 %alt, i64 %norm
  ret i64 %r
}

define internal i32 @narrow_single(i64 %bits) #2 {
  %e64 = lshr i64 %bits, 52
  %exp = and i64 %e64, 2047
  %hi64 = lshr i64 %bits, 32
  %hi = trunc i64 %hi64 to i32
  %sign = and i32 %hi, -2147483648
  %d = sub i64 %exp, 874
  %den = icmp ule i64 %d, 22
  %sig0 = and i64 %bits, 4503599627370495
  %sig = or i64 %sig0, 4503599627370496
  %sh0 = sub i64 926, %exp
  %sh = and i64 %sh0, 63
  %dv64 = lshr i64 %sig, %sh
  %dv = trunc i64 %dv64 to i32
  %denr = or i32 %sign, %dv
  %b1 = and i32 %hi, 1073741824
  %lo64 = lshr i64 %bits, 29
  %lo = trunc i64 %lo64 to i32
  %b2 = and i32 %lo, 1073741823
  %n0 = or i32 %sign, %b1
  %norm = or i32 %n0, %b2
  %r = select i1 %den, i32 %denr, i32 %norm
  ret i32 %r
}

; Quantized float stores round to single and preserve the sign and NaN payload.
define internal i32 @quantized_single(i64 %bits) #2 {
  %magnitude = and i64 %bits, 9223372036854775807
  %nan = icmp ugt i64 %magnitude, 9218868437227405312
  %hi64 = lshr i64 %bits, 32
  %hi = trunc i64 %hi64 to i32
  %sign = and i32 %hi, -2147483648
  %lo64 = lshr i64 %bits, 29
  %lo = trunc i64 %lo64 to i32
  %frac = and i32 %lo, 8388607
  %payload = call i32 @llvm.umax.i32(i32 %frac, i32 1)
  %special = or i32 %sign, 2139095040
  %alt = or i32 %special, %payload
  %dbl = bitcast i64 %bits to double
  %flt = fptrunc double %dbl to float
  %norm = bitcast float %flt to i32
  %r = select i1 %nan, i32 %alt, i32 %norm
  ret i32 %r
}

; Integer lanes saturate toward the limit selected by the sign of a NaN.
define internal i32 @quantized_integer(i64 %bits, double %factor, i32 %min, i32 %max) #2 {
  %value = bitcast i64 %bits to double
  %scaled = fmul double %value, %factor
  %integer = call i32 @llvm.fptosi.sat.i32.f64(double %scaled)
  %above_min = call i32 @llvm.smax.i32(i32 %integer, i32 %min)
  %clamped = call i32 @llvm.smin.i32(i32 %above_min, i32 %max)
  %magnitude = and i64 %bits, 9223372036854775807
  %nan = icmp ugt i64 %magnitude, 9218868437227405312
  %negative = icmp slt i64 %bits, 0
  %limit = select i1 %negative, i32 %min, i32 %max
  %result = select i1 %nan, i32 %limit, i32 %clamped
  ret i32 %result
}
"#;

const EPILOGUE: &str = r#"attributes #0 = { nounwind }
attributes #1 = { cold nounwind }
attributes #2 = { alwaysinline nounwind }
!0 = !{!"alchemii"}
!1 = !{!"machine", !0, i64 0}
!2 = !{!"guest", !0, i64 0}
!3 = !{!1, !1, i64 0}
!4 = !{!2, !2, i64 0}
!5 = !{!"branch_weights", i32 1, i32 4095}
!6 = !{!"branch_weights", i32 4095, i32 1}
"#;

macro_rules! val {
    ($f:expr, $($arg:tt)*) => { $f.value(format_args!($($arg)*)) };
}

macro_rules! ins {
    ($f:expr, $($arg:tt)*) => { $f.line(format_args!($($arg)*)) };
}

mod compact;
mod integer;
mod paired;
mod play;
mod play_direct;
mod psq;

use play_direct::Precise;

pub(crate) use play::PlayConfig;

/// The form a Play v2 direct region is emitted in (spec 05c §2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tier {
    /// The form Play v2 emits without tiers.
    Full,
    /// A smaller form with the same behaviour (`compact`).
    Compact,
}

/// The tier of region `index`; regions outside `tiers` (an empty slice) are full.
fn tier_of(tiers: &[Tier], index: usize) -> Tier {
    tiers.get(index).copied().unwrap_or(Tier::Full)
}

/// The shared helpers of compact direct functions, as one module.
pub(super) fn compact_helpers(lay: &Layout, cost: u64, wii: bool, play: PlayConfig) -> String {
    compact::helpers(lay, cost, wii, play)
}

/// Play v2 full write-back sites emitted since the last call, as `(in place, shared)`: the
/// build reports them to show which form the hot paths took.
pub(super) fn take_play_writeback_sites() -> (u64, u64) {
    play::take_writeback_sites()
}

/// Play v2 memory-group spans whose watched-page flags one two-byte load reads, since the
/// last call.
pub(super) fn take_play_page_pair_sites() -> u64 {
    play::take_page_pair_sites()
}

/// Play v2 paired `psq_st` sites that round both lanes of a wide register at once, since the
/// last call.
pub(super) fn take_play_quantized_pair_sites() -> u64 {
    play::take_quantized_pair_sites()
}

/// Play v2 `rfi` blocks that continue at their target through the table, since the last call.
pub(super) fn take_play_rfi_sites() -> u64 {
    play_direct::take_rfi_sites()
}

/// Play v2 `isync` blocks that continue at the next instruction through the table, since the
/// last call.
pub(super) fn take_play_isync_sites() -> u64 {
    play_direct::take_isync_sites()
}

/// Play v2 inlined leaves since the last call: `[direct calls and tail transfers to them,
/// copies emitted into other shards]`.
pub(super) fn take_play_inline_stats() -> [u64; 2] {
    play_direct::take_inline_stats()
}

/// Precise register tracking statistics since the last call: `[functions, fallbacks,
/// machine reads, stores left out]` (see `play_direct::Precise`).
pub(super) fn take_play_precise_stats() -> [u64; 4] {
    play_direct::take_precise_stats()
}

/// Stores that check two watched blocks at once, for the build report.
static PAIR_SITES: AtomicU64 = AtomicU64::new(0);

pub(super) fn take_play_pair_sites() -> u64 {
    PAIR_SITES.swap(0, Ordering::Relaxed)
}

fn c32(value: u32) -> i32 {
    value as i32
}

/// The block being emitted: its offset in the region, its length, and its start time.
struct Cx {
    index: usize,
    off: u32,
    total: usize,
    time: String,
}

struct Func<'a> {
    text: String,
    next: u32,
    open: bool,
    lay: &'a Layout,
    locals: &'a RegionLocals,
    cost: u64,
    wii: bool,
    fast_float: bool,
    play: Option<PlayConfig>,
    direct_play: bool,
    /// A Play v2 direct function of the compact tier (`compact`).
    compact: bool,
    summaries: &'a [super::summary::FuncSummary],
    fpr_plan: play::FprPlan,
    has_device: bool,
    /// The function's number, for its constants, and its shard.
    id: usize,
    shard: usize,
    /// Spec 05 section 9: the loads of each block that is a fast-mode polling period, by
    /// instruction index and width.
    polls: Vec<Option<Vec<(usize, u8)>>>,
    /// The block being printed.
    block: usize,
    /// For a polling period with one load, whether it completed on the inline RAM path.
    idle_ram: Option<String>,
    /// Certify every load of the current leaf or its caller's post-call block.
    idle_ram_checks: bool,
    /// Before this cycle, the leaf and caller have run without service.
    idle_leaf_until: Option<String>,
    /// Play v2 direct functions: which register locals may differ from the machine.
    precise: Precise,
    /// Locals written since their machine copy was last stored, as `DIRTY_*` bits. Guest
    /// registers are written through to the machine at the end of each run of infallible
    /// instructions, so every exit and helper sees them without a store of every local.
    pending: u64,
    /// Store each local write to the machine at once (the branch at the end of a block).
    through: bool,
    /// Play v2 direct functions: the byte-copy or fill loop (spec 05b §2.1, §2.2) each block
    /// ends, if any.
    copy_loops: Vec<Option<play_direct::CopyLoopSite>>,
}

impl Func<'_> {
    fn value(&mut self, rhs: fmt::Arguments<'_>) -> String {
        let name = format!("%v{}", self.next);
        self.next += 1;
        writeln!(self.text, "  {name} = {rhs}").expect("writing to a string cannot fail");
        name
    }

    fn line(&mut self, text: fmt::Arguments<'_>) {
        writeln!(self.text, "  {text}").expect("writing to a string cannot fail");
    }

    fn label(&mut self, stem: &str) -> String {
        let name = format!("{stem}{}", self.next);
        self.next += 1;
        name
    }

    fn at(&mut self, label: &str) {
        if self.open {
            self.precise_edge(label);
            ins!(self, "br label %{label}");
        }
        writeln!(self.text, "{label}:").expect("writing to a string cannot fail");
        self.open = true;
    }

    fn br(&mut self, label: &str) {
        self.precise_edge(label);
        ins!(self, "br label %{label}");
        self.open = false;
    }

    fn br_if(&mut self, condition: &str, yes: &str, no: &str, weights: &str) {
        self.precise_edge(yes);
        self.precise_edge(no);
        let weights = if weights.is_empty() {
            String::new()
        } else {
            format!(", {weights}")
        };
        ins!(
            self,
            "br i1 {condition}, label %{yes}, label %{no}{weights}"
        );
        self.open = false;
    }

    fn ret(&mut self, value: &str) {
        ins!(self, "ret i32 {value}");
        self.open = false;
    }

    fn nonzero(&mut self, value: &str) -> String {
        val!(self, "icmp ne i32 {value}, 0")
    }

    fn mptr(&mut self, offset: u32) -> String {
        val!(self, "getelementptr inbounds i8, ptr %m, i64 {offset}")
    }

    fn mload(&mut self, ty: &str, offset: u32) -> String {
        let pointer = self.mptr(offset);
        val!(self, "load {ty}, ptr {pointer}, {TBAA_MACHINE}")
    }

    /// A buffer address the runtime publishes as a 64-bit integer (`region_abi::Pointers`).
    fn mbuffer(&mut self, offset: u32) -> String {
        let address = self.mload("i64", offset);
        val!(self, "inttoptr i64 {address} to ptr")
    }

    fn mstore(&mut self, ty: &str, value: &str, offset: u32) {
        let pointer = self.mptr(offset);
        ins!(self, "store {ty} {value}, ptr {pointer}, {TBAA_MACHINE}");
    }

    fn get(&mut self, ty: &str, name: &str) -> String {
        val!(self, "load {ty}, ptr %{name}")
    }

    fn set(&mut self, ty: &str, name: &str, value: &str) {
        ins!(self, "store {ty} {value}, ptr %{name}");
    }

    fn slot(&self, reg: Reg) -> (bool, String, u32) {
        let locals = self.locals;
        match reg {
            Reg::Gpr(r) => (
                locals.gpr_used & (1 << r) != 0,
                format!("r{r}"),
                self.lay.gpr + 4 * u32::from(r),
            ),
            Reg::Cr => (locals.cr_used, "cr".into(), self.lay.cr),
            Reg::Lr => (locals.lr_used, "lr".into(), self.lay.lr),
            Reg::Ctr => (locals.ctr_used, "ctr".into(), self.lay.ctr),
            Reg::Xer => (locals.xer_used, "xer".into(), self.lay.xer),
        }
    }

    fn read(&mut self, reg: Reg) -> String {
        let (local, name, offset) = self.slot(reg);
        if local && !self.precise_reads_machine(reg.bit()) {
            self.get("i32", &name)
        } else {
            self.mload("i32", offset)
        }
    }

    fn write(&mut self, reg: Reg, value: &str) {
        let (local, name, offset) = self.slot(reg);
        if local {
            self.set("i32", &name, value);
            self.precise.dirty |= reg.bit();
            if self.play.is_some() {
                return;
            }
            if !self.through {
                self.pending |= reg.bit();
                return;
            }
        }
        self.mstore("i32", value, offset);
    }

    /// Store the pending locals on this path. The main line keeps them pending.
    fn store_pending(&mut self) {
        let pending = self.pending;
        self.flush(pending);
    }

    /// Store the pending locals on the main line of a block.
    fn commit(&mut self) {
        self.store_pending();
        self.pending = 0;
    }

    fn registers(&self) -> impl Iterator<Item = (Reg, u64, bool, bool)> + use<> {
        let locals = self.locals;
        (0..32u8)
            .map(|r| {
                (
                    Reg::Gpr(r),
                    1u64 << r,
                    locals.gpr_used & (1 << r) != 0,
                    locals.gpr_written & (1 << r) != 0,
                )
            })
            .chain([
                (Reg::Cr, DIRTY_CR, locals.cr_used, locals.cr_written),
                (Reg::Lr, DIRTY_LR, locals.lr_used, locals.lr_written),
                (Reg::Ctr, DIRTY_CTR, locals.ctr_used, locals.ctr_written),
                (Reg::Xer, DIRTY_XER, locals.xer_used, locals.xer_written),
            ])
            .collect::<Vec<_>>()
            .into_iter()
    }

    /// Store the written locals that `dirty` names (in a precise Play v2 function, only those
    /// that may differ from the machine here).
    fn flush(&mut self, dirty: u64) {
        let dirty = self.precise_mask(dirty);
        for (reg, bit, _, written) in self.registers() {
            if written && dirty & bit != 0 {
                let (_, name, offset) = self.slot(reg);
                let value = self.get("i32", &name);
                self.mstore("i32", &value, offset);
            }
        }
    }

    fn reload(&mut self) {
        for (reg, _, used, _) in self.registers() {
            if used {
                let (_, name, offset) = self.slot(reg);
                let value = self.mload("i32", offset);
                self.set("i32", &name, &value);
            }
        }
        if self.play.is_some() {
            self.play_reload_state();
        }
    }

    /// Take the clock and limits from the machine after something that may have moved them.
    fn resume(&mut self, registers: bool, clear_interval: bool) {
        if registers {
            self.reload();
        }
        let time = self.mload("i64", self.lay.time);
        let interval = if clear_interval {
            None
        } else {
            let interval = self.mload("i16", self.lay.interval);
            Some(val!(self, "zext i16 {interval} to i64"))
        };
        self.start_clock(&time, interval.as_deref());
        self.load_limits();
    }

    /// The region clock. Besides `time`, the emitted code keeps `time0`, the time when the
    /// instruction count of `sync_region` was last zero, and `reset`, the time when the
    /// instruction interval since the last service point was last zero. Both are derived
    /// from them where something reads them, so a block only adds to `time` and compares it
    /// with `limit`, the earlier of the fast and back limits.
    fn start_clock(&mut self, time: &str, interval: Option<&str>) {
        self.set("i64", "time", time);
        self.set("i64", "time0", time);
        let reset = match interval {
            Some(interval) => {
                let cost = self.cost;
                let cycles = val!(self, "mul i64 {interval}, {cost}");
                val!(self, "sub i64 {time}, {cycles}")
            }
            None => time.to_owned(),
        };
        self.set("i64", "reset", &reset);
    }

    /// Recompute `limit` after `fast_limit` or `back_limit` changed.
    fn update_limit(&mut self) {
        let fast = self.get("i64", "fast_limit");
        let back = self.get("i64", "back_limit");
        let limit = val!(self, "call i64 @llvm.umin.i64(i64 {fast}, i64 {back})");
        self.set("i64", "limit", &limit);
    }

    /// Instructions from `since` to `time`, modulo 2^32.
    fn count(&mut self, since: &str, time: &str) -> String {
        let since = self.get("i64", since);
        let cycles = val!(self, "sub i64 {time}, {since}");
        let count = if self.cost == 1 {
            cycles
        } else {
            let cost = self.cost;
            val!(self, "udiv i64 {cycles}, {cost}")
        };
        val!(self, "trunc i64 {count} to i32")
    }

    /// Instructions executed since `time0`, at region time `time`.
    fn executed_at(&mut self, time: &str) -> String {
        self.count("time0", time)
    }

    /// The interval since the last service point at region time `time`: the instructions
    /// since `reset`, which wraps at 2048 as the interval does.
    fn interval_at(&mut self, time: &str) -> String {
        let count = self.count("reset", time);
        val!(self, "and i32 {count}, 2047")
    }

    /// `executed_at` and `interval_at` for the current `time`.
    fn clock(&mut self) -> (String, String) {
        let time = self.get("i64", "time");
        (self.executed_at(&time), self.interval_at(&time))
    }

    fn load_limits(&mut self) {
        let fast = self.mload("i64", self.lay.fast_limit);
        self.set("i64", "fast_limit", &fast);
        let back = self.mload("i64", self.lay.back_limit);
        self.set("i64", "back_limit", &back);
        self.update_limit();
        if self.locals.has_memory {
            let mask = self.mload("i8", self.lay.fast_mem_mask);
            let mask = val!(self, "zext i8 {mask} to i32");
            let mask = val!(self, "and i32 {mask}, {}", !self.lay.fifo_mapped as i32);
            self.set("i32", "mem_mask", &mask);
        }
    }

    /// `Machine::sync_region`, inline.
    fn sync_region(&mut self, executed: &str, interval: &str) {
        let narrow = val!(self, "trunc i32 {interval} to i16");
        self.mstore("i16", &narrow, self.lay.interval);
        let any = self.nonzero(executed);
        let (advance, done) = (self.label("adv"), self.label("synced"));
        self.br_if(&any, &advance, &done, "");
        self.at(&advance);
        let count = val!(self, "zext i32 {executed} to i64");
        let cost = self.cost;
        let cycles = val!(self, "mul i64 {count}, {cost}");
        for (offset, amount) in [
            (self.lay.time, &cycles),
            (self.lay.pending_clock_cycles, &cycles),
            (self.lay.translated, &count),
        ] {
            let old = self.mload("i64", offset);
            let new = val!(self, "add i64 {old}, {amount}");
            self.mstore("i64", &new, offset);
        }
        self.at(&done);
    }

    fn pc(&mut self, offset: u32) -> String {
        val!(self, "add i32 %base_pc, {}", c32(offset))
    }

    fn abort(&mut self, cx: &Cx, completed: usize, device: bool) {
        if self.compact {
            self.compact_abort(cx, completed, u32::from(device));
            return;
        }
        let pc = self.pc(cx.off);
        self.set("i32", "abort_pc", &pc);
        let info = ((cx.total as u32) << 16) | completed as u32;
        self.set("i32", "abort_info", &info.to_string());
        if device {
            self.set("i32", "device_exit", "1");
        }
        if self.play.is_none() {
            self.store_pending();
        }
        self.precise_abort();
        self.br("abort");
    }

    fn abort_if(&mut self, condition: &str, cx: &Cx, completed: usize) {
        let (leave, stay) = (self.label("leave"), self.label("stay"));
        self.br_if(condition, &leave, &stay, UNLIKELY);
        self.at(&leave);
        self.abort(cx, completed, false);
        self.at(&stay);
    }

    fn exit(&mut self, branch_pc: &str, target: &str, link: u32) {
        self.set("i32", "exit_branch_pc", branch_pc);
        self.set("i32", "exit_target", target);
        self.set("i32", "exit_link", &link.to_string());
        if self.play.is_none() {
            self.store_pending();
        }
        self.br("exit");
    }

    fn fpr(&mut self, register: u8, lane: u32) -> String {
        self.mload("i64", self.lay.fpr + 16 * u32::from(register) + 8 * lane)
    }

    fn set_fpr(&mut self, register: u8, lane: u32, value: &str) {
        self.mstore(
            "i64",
            value,
            self.lay.fpr + 16 * u32::from(register) + 8 * lane,
        );
    }

    fn address(&mut self, address: Address) -> String {
        let offset = recipe::operand(self, address.offset);
        match address.base {
            Some(base) => {
                let base = self.read(Reg::Gpr(base));
                val!(self, "add i32 {base}, {offset}")
            }
            None => val!(self, "add i32 {offset}, 0"),
        }
    }

    fn update(&mut self, op: Transfer, address: &str) {
        if let Some(base) = op.address.base.filter(|_| op.update) {
            self.write(Reg::Gpr(base), address);
        }
    }

    fn access_time(&mut self, cx: &Cx, offset: usize) -> String {
        if self.direct_play {
            return self.play_direct_access_time(cx, offset);
        }
        val!(self, "add i64 {}, {}", cx.time, offset as u64 * self.cost)
    }

    /// How far the folded address is past the start of its bank, at most the bank's size if it is
    /// in the bank and more if it is not.
    fn bank_offset(&mut self, folded: &str, base: u32) -> String {
        let first = val!(self, "sub i32 {folded}, {}", c32(0x8000_0000));
        if base == 0x8000_0000 {
            return first;
        }
        debug_assert_eq!(base, 0x9000_0000);
        val!(self, "xor i32 {first}, {MEM2_FROM_MEM1}")
    }

    /// Branch to `hit` with the RAM pointer and offset when the access is inside directly
    /// mapped memory, and to `miss` otherwise. Returns one `(label, pointer, offset, mem2)`
    /// per bank tried.
    fn ram_paths(
        &mut self,
        address: &str,
        width: u8,
        store: bool,
        miss: &str,
    ) -> Vec<(String, String, String, Bank)> {
        if self.wii && self.play.is_some() {
            return vec![self.ram_path_merged(address, width, store, miss)];
        }
        self.ram_paths_fixed(address, width, store, miss)
            .into_iter()
            .map(|(hit, pointer, offset, mem2)| (hit, pointer, offset, Bank::Fixed(mem2)))
            .collect()
    }

    /// `ram_paths` with one path per bank, for callers that need the bank at emission.
    fn ram_paths_fixed(
        &mut self,
        address: &str,
        width: u8,
        store: bool,
        miss: &str,
    ) -> Vec<(String, String, String, bool)> {
        let mask = self.get("i32", "mem_mask");
        let folded = val!(self, "and i32 {address}, {}", c32(0xbfff_ffff));
        let banks: &[(u32, u32, u32, u32, &str, bool)] = &[
            (
                0x8000_0000,
                0x0180_0000,
                2,
                self.lay.checked_read1,
                "%mem1",
                false,
            ),
            (
                0x9000_0000,
                self.lay.mem2_fast_len,
                8,
                self.lay.checked_read2,
                "%mem2",
                true,
            ),
        ];
        let banks = if self.wii { banks } else { &banks[..1] };
        let mut paths = Vec::new();
        for (index, &(base, size, store_bit, read_bit, pointer, mem2)) in banks.iter().enumerate() {
            let bit = if store { store_bit } else { read_bit };
            let offset = self.bank_offset(&folded, base);
            let enabled = val!(self, "and i32 {mask}, {bit}");
            let enabled = self.nonzero(&enabled);
            let inside = val!(self, "icmp ule i32 {offset}, {}", size - u32::from(width));
            let direct = val!(self, "and i1 {enabled}, {inside}");
            let hit = self.label("ram");
            let next = if index + 1 == banks.len() {
                miss.to_owned()
            } else {
                self.label("bank")
            };
            // A Play v2 store that misses RAM is usually a gather-port store, which then
            // appends in place. Weighting the miss as cold made LLVM spill and reload the
            // live registers around that hot path, so leave the bank test unweighted there.
            let weight = if index == 0 && !(store && self.direct_play) {
                LIKELY
            } else {
                ""
            };
            if store || self.play.is_some() {
                self.br_if(&direct, &hit, &next, weight);
            } else {
                // A load that may touch a pending EFB copy resolves it out of line.
                let lines = self.label("lines");
                self.br_if(&direct, &lines, &next, weight);
                self.at(&lines);
                let mut pending = self.pending_copy(&offset, &Bank::Fixed(mem2));
                if width > 1 {
                    // The map covers the first byte's line. A load into the next line goes
                    // out of line; aligned accesses never do.
                    let mask = (1u32 << self.lay.copy_line_shift) - 1;
                    let within = val!(self, "and i32 {offset}, {mask}");
                    let crosses = val!(
                        self,
                        "icmp ugt i32 {within}, {}",
                        mask + 1 - u32::from(width)
                    );
                    pending = val!(self, "or i1 {pending}, {crosses}");
                }
                self.br_if(&pending, miss, &hit, UNLIKELY);
            }
            paths.push((hit, pointer.to_owned(), offset, mem2));
            if index + 1 != banks.len() {
                self.at(&next);
            }
        }
        paths
    }

    /// `ram_paths` for a Play Wii access with both banks on one path. MEM1 is tested first
    /// and MEM2 after it, as in `ram_paths_fixed`, but both hits join one copy of the access
    /// through phis of the bank pointer, offset and MEM2 flag. A single load or store is then
    /// emitted once instead of once per bank, and a MEM1 hit costs no more than before.
    fn ram_path_merged(
        &mut self,
        address: &str,
        width: u8,
        store: bool,
        miss: &str,
    ) -> (String, String, String, Bank) {
        let mask = self.get("i32", "mem_mask");
        let folded = val!(self, "and i32 {address}, {}", c32(0xbfff_ffff));
        // Labels get a numeric suffix, so these names must not be another label plus digits
        // (`bank1` + `716` is `bank` + `1716`).
        let (from1, test2, from2) = (
            self.label("pbank_one"),
            self.label("pbank_test_two"),
            self.label("pbank_two"),
        );
        let join = self.label(if store { "pbank_join" } else { "lines" });
        let mut offsets = Vec::new();
        for (index, (base, size, store_bit, read_bit)) in [
            (0x8000_0000u32, 0x0180_0000u32, 2, self.lay.checked_read1),
            (
                0x9000_0000,
                self.lay.mem2_fast_len,
                8,
                self.lay.checked_read2,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let bit = if store { store_bit } else { read_bit };
            let offset = self.bank_offset(&folded, base);
            let enabled = val!(self, "and i32 {mask}, {bit}");
            let enabled = self.nonzero(&enabled);
            let inside = val!(self, "icmp ule i32 {offset}, {}", size - u32::from(width));
            let direct = val!(self, "and i1 {enabled}, {inside}");
            offsets.push(offset);
            if index == 0 {
                // As in `ram_paths_fixed`: a Play v2 store that misses RAM is usually a
                // gather-port store, so the MEM1 test is unweighted for those.
                let weight = if store && self.direct_play {
                    ""
                } else {
                    LIKELY
                };
                self.br_if(&direct, &from1, &test2, weight);
                self.at(&from1);
                self.br(&join);
                self.at(&test2);
            } else {
                self.br_if(&direct, &from2, miss, "");
                self.at(&from2);
                self.br(&join);
            }
        }
        self.at(&join);
        let offset = val!(
            self,
            "phi i32 [ {}, %{from1} ], [ {}, %{from2} ]",
            offsets[0],
            offsets[1]
        );
        let pointer = val!(self, "phi ptr [ %mem1, %{from1} ], [ %mem2, %{from2} ]");
        let in_mem2 = val!(self, "phi i1 [ false, %{from1} ], [ true, %{from2} ]");
        let bank = Bank::Dynamic(in_mem2);
        // Callers start the access at the returned label, so it is a new block.
        let hit = self.label("ram");
        self.br(&hit);
        (hit, pointer, offset, bank)
    }

    /// `index` into a map that covers MEM1's `mem1_len` entries and then MEM2's.
    fn bank_index(&mut self, index: String, bank: &Bank, mem1_len: u32) -> String {
        match bank {
            Bank::Fixed(false) => index,
            Bank::Fixed(true) => val!(self, "add i32 {index}, {mem1_len}"),
            Bank::Dynamic(in_mem2) => {
                let skip = val!(self, "select i1 {in_mem2}, i32 {mem1_len}, i32 0");
                val!(self, "add i32 {index}, {skip}")
            }
        }
    }

    fn pending_copy(&mut self, offset: &str, bank: &Bank) -> String {
        let map = if self.play.is_some() {
            "%copy_lines".to_owned()
        } else {
            self.mbuffer(self.lay.copy_lines)
        };
        let line = val!(self, "lshr i32 {offset}, {}", self.lay.copy_line_shift);
        let line = self.bank_index(line, bank, self.lay.mem1_copy_lines);
        let line = val!(self, "zext i32 {line} to i64");
        let line = val!(self, "getelementptr inbounds i8, ptr {map}, i64 {line}");
        let pending = val!(self, "load i8, ptr {line}, {TBAA_MACHINE}");
        val!(self, "icmp ne i8 {pending}, 0")
    }

    fn guest_pointer(&mut self, base: &str, offset: &str) -> String {
        let index = val!(self, "zext i32 {offset} to i64");
        val!(self, "getelementptr inbounds i8, ptr {base}, i64 {index}")
    }

    fn swap(&mut self, width: u8, value: &str) -> String {
        if width == 1 {
            value.to_owned()
        } else {
            let bits = u32::from(width) * 8;

            val!(self, "call i{bits} @llvm.bswap.i{bits}(i{bits} {value})")
        }
    }

    fn loaded(&mut self, op: Transfer, data: &str) {
        let register = op.register;
        match op.kind {
            TransferKind::Float(4) => {
                let bits = val!(self, "trunc i64 {data} to i32");
                let conv = self.conv("widen_single");
                let value = val!(self, "call i64 @{conv}(i32 {bits})");
                self.set_fpr(register, 0, &value);
                let hid2 = self.mload("i32", self.lay.spr + 4 * 920);
                let paired = val!(self, "and i32 {hid2}, {}", c32(HID2_PSE));
                let paired = self.nonzero(&paired);
                let (both, done) = (self.label("ps1"), self.label("loaded"));
                self.br_if(&paired, &both, &done, "");
                self.at(&both);
                self.set_fpr(register, 1, &value);
                self.at(&done);
            }
            TransferKind::Float(_) => self.set_fpr(register, 0, data),
            kind => {
                let value = match kind {
                    TransferKind::SignedHalf => {
                        let half = val!(self, "trunc i64 {data} to i16");
                        val!(self, "sext i16 {half} to i32")
                    }
                    TransferKind::Reverse(2) => {
                        let half = val!(self, "trunc i64 {data} to i16");
                        let half = self.swap(2, &half);
                        val!(self, "zext i16 {half} to i32")
                    }
                    TransferKind::Reverse(_) => {
                        let word = val!(self, "trunc i64 {data} to i32");
                        self.swap(4, &word)
                    }
                    _ => val!(self, "trunc i64 {data} to i32"),
                };
                self.write(Reg::Gpr(register), &value);
            }
        }
    }

    fn note_poll_address(&mut self, offset: usize, address: &str) {
        let poll = self.polls[self.block]
            .as_ref()
            .and_then(|loads| loads.iter().position(|&(site, _)| site == offset));
        if let Some(index) = poll {
            let slot = val!(
                self,
                "getelementptr inbounds [{IDLE_POLLS} x i32], ptr %idle_eas, i64 0, i64 {index}"
            );
            ins!(self, "store i32 {address}, ptr {slot}");
        }
    }

    fn load(&mut self, cx: &Cx, op: Transfer, offset: usize, width: u8) {
        let address = self.address(op.address);
        self.note_poll_address(offset, &address);
        self.float_alignment(cx, op, offset, &address);
        let (slow, join) = (self.label("slow"), self.label("join"));
        let paths = self.ram_paths(&address, width, false, &slow);
        let mut direct = self.idle_ram_checks.then(Vec::new);
        let bits = u32::from(width) * 8;
        let mut incoming = Vec::new();
        for (hit, base, ram_offset, _) in paths {
            self.at(&hit);
            let pointer = self.guest_pointer(&base, &ram_offset);
            let raw = val!(self, "load i{bits}, ptr {pointer}, align 1, {TBAA_GUEST}");
            let raw = self.swap(width, &raw);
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
        self.store_pending();
        let time = self.access_time(cx, offset);
        let status = val!(
            self,
            "call i32 @pprt_load_slow(ptr %m, i32 {address}, i32 {width}, i64 {time}, ptr %scratch)"
        );
        let data = self.get("i64", "scratch");
        let (leave, missed, done) = (self.label("device"), self.label("miss"), self.label("got"));
        ins!(
            self,
            "switch i32 {status}, label %{missed} [ i32 0, label %{done} i32 1, label %{leave} ]"
        );
        self.open = false;
        self.at(&missed);
        self.abort(cx, offset, false);
        self.at(&leave);
        self.loaded(op, &data);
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
        self.loaded(op, &data);
        self.update(op, &address);
    }

    fn note_direct_read(&mut self, hit: String) {
        self.idle_ram = Some(match self.idle_ram.take() {
            Some(prior) => val!(self, "and i1 {prior}, {hit}"),
            None => hit,
        });
    }

    fn load_word_pair(
        &mut self,
        cx: &Cx,
        first: Transfer,
        second: Transfer,
        offset: usize,
        ascending: bool,
    ) {
        let low = if ascending { first } else { second };
        let low_ea = self.address(low.address);
        let (scalar, scalar_done, join) = (
            self.label("word_pair_scalar"),
            self.label("word_pair_scalar_done"),
            self.label("word_pair_join"),
        );
        let paths = self.ram_paths(&low_ea, 8, false, &scalar);
        let mut ready = Vec::new();
        for (hit, base, ram_offset, _) in paths {
            self.at(&hit);
            let ptr = self.guest_pointer(&base, &ram_offset);
            let [lower, upper] = {
                let raw = val!(self, "load i64, ptr {ptr}, align 1, {TBAA_GUEST}");
                let data = self.swap(8, &raw);
                let lower = val!(self, "lshr i64 {data}, 32");
                [lower, data]
            };
            let (a, b) = if ascending {
                (&lower, &upper)
            } else {
                (&upper, &lower)
            };
            self.loaded(first, a);
            self.loaded(second, b);
            self.commit();
            if self.polls[self.block].is_some() {
                let high_ea = val!(self, "add i32 {low_ea}, 4");
                let (a, b) = if ascending {
                    (&low_ea, &high_ea)
                } else {
                    (&high_ea, &low_ea)
                };
                self.note_poll_address(offset, a);
                self.note_poll_address(offset + 1, b);
            }
            ready.push(format!("[ true, %{hit} ]"));
            self.br(&join);
        }
        // Neither word has been published here. Re-evaluate each access in guest
        // order so MMIO, copy resolution, and second-instruction faults keep
        // the original timing and see the first load's register write.
        self.at(&scalar);
        let prior = self.idle_ram.take();
        self.load(cx, first, offset, 4);
        self.commit();
        self.load(cx, second, offset + 1, 4);
        self.commit();
        self.at(&scalar_done);
        self.br(&join);
        self.at(&join);
        if let Some(scalar_direct) = self.idle_ram.take() {
            ready.push(format!("[ {scalar_direct}, %{scalar_done} ]"));
            let direct = val!(self, "phi i1 {}", ready.join(", "));
            self.idle_ram = prior;
            self.note_direct_read(direct);
        }
    }

    fn float_alignment(&mut self, cx: &Cx, op: Transfer, offset: usize, address: &str) {
        if matches!(op.kind, TransferKind::Float(_) | TransferKind::FloatInteger) {
            let low = val!(self, "and i32 {address}, 3");
            let unaligned = self.nonzero(&low);
            self.abort_if(&unaligned, cx, offset);
        }
    }

    /// The `RegionStore` result of an out-of-line store.
    fn store_result(&mut self, cx: &Cx, op: Transfer, offset: usize, address: &str, result: &str) {
        let (retry, leave, done) = (
            self.label("retry"),
            self.label("fifo"),
            self.label("stored"),
        );
        ins!(
            self,
            "switch i32 {result}, label %{leave} [ i32 0, label %{done} i32 1, label %{retry} ]"
        );
        self.open = false;
        self.at(&retry);
        self.abort(cx, offset, false);
        self.at(&leave);
        self.update(op, address);
        self.abort(cx, offset + 1, true);
        self.at(&done);
    }

    // The DSP worker's dirty pages and the renderer's watched blocks.
    fn store_needs_hooks(&mut self, ram_offset: &str, width: u8, bank: &Bank) -> String {
        let mut hooks = if self.play.is_some() {
            self.get("i1", "play_dsp_dirty")
        } else {
            let dirty = self.mload("i64", self.lay.dsp_dirty);
            val!(self, "icmp ne i64 {dirty}, 0")
        };
        let watched = match bank {
            _ if self.play.is_none() => self.mbuffer(if bank.fixed_mem2() {
                self.lay.watched2
            } else {
                self.lay.watched1
            }),
            Bank::Fixed(mem2) => if *mem2 { "%watched2" } else { "%watched1" }.to_owned(),
            Bank::Dynamic(in_mem2) => {
                val!(self, "select i1 {in_mem2}, ptr %watched2, ptr %watched1")
            }
        };
        if self.play.is_some() && width > 1 && width < 32 {
            // Play v2: the store's block and the next one, from one unaligned two-byte load
            // of the bitset (which ends with a zero word). A store of up to 8 bytes touches at
            // most those two blocks, so no block-crossing test is needed; a store next to a
            // watched block takes the hooks, which test the exact blocks.
            PAIR_SITES.fetch_add(1, Ordering::Relaxed);
            let byte = val!(self, "lshr i32 {ram_offset}, 8");
            let byte = val!(self, "zext i32 {byte} to i64");
            let pair = val!(self, "getelementptr inbounds i8, ptr {watched}, i64 {byte}");
            let pair = val!(self, "load i16, ptr {pair}, align 1, {TBAA_MACHINE}");
            let shift = val!(self, "lshr i32 {ram_offset}, 5");
            let shift = val!(self, "and i32 {shift}, 7");
            let shift = val!(self, "trunc i32 {shift} to i16");
            let bits = val!(self, "lshr i16 {pair}, {shift}");
            let bits = val!(self, "and i16 {bits}, 3");
            let bits = val!(self, "icmp ne i16 {bits}, 0");
            return val!(self, "or i1 {hooks}, {bits}");
        }
        let block = val!(self, "lshr i32 {ram_offset}, 5");
        let word = val!(self, "lshr i32 {block}, 6");
        let word = val!(self, "zext i32 {word} to i64");
        let word = val!(self, "shl i64 {word}, 3");
        let word = val!(self, "getelementptr inbounds i8, ptr {watched}, i64 {word}");
        let word = val!(self, "load i64, ptr {word}, {TBAA_MACHINE}");
        let bit = val!(self, "and i32 {block}, 63");
        let bit = val!(self, "zext i32 {bit} to i64");
        let bit = val!(self, "lshr i64 {word}, {bit}");
        let bit = val!(self, "trunc i64 {bit} to i1");
        hooks = val!(self, "or i1 {hooks}, {bit}");
        if width > 1 {
            let within = val!(self, "and i32 {ram_offset}, 31");
            let crosses = val!(self, "icmp ugt i32 {within}, {}", 32 - u32::from(width));
            hooks = val!(self, "or i1 {hooks}, {crosses}");
        }
        hooks
    }

    fn finish_ram_store(&mut self, ram_offset: &str, width: u8, bank: &Bank, done: &str) {
        let hooks = self.store_needs_hooks(ram_offset, width, bank);
        let hook = self.label("hook");
        self.br_if(&hooks, &hook, done, UNLIKELY);
        self.at(&hook);
        self.store_pending();
        let mem2 = match bank {
            Bank::Fixed(mem2) => u32::from(*mem2).to_string(),
            Bank::Dynamic(in_mem2) => val!(self, "zext i1 {in_mem2} to i32"),
        };
        ins!(
            self,
            "call void @pprt_store_hooks(ptr %m, i32 {ram_offset}, i32 {width}, i32 {mem2})"
        );
        self.br(done);
    }

    fn store(&mut self, cx: &Cx, op: Transfer, offset: usize, width: u8) {
        let address = self.address(op.address);
        self.float_alignment(cx, op, offset, &address);
        let register = op.register;
        let data = match op.kind {
            TransferKind::Float(4) => {
                let bits = self.fpr(register, 0);
                let conv = self.conv("narrow_single");
                let single = val!(self, "call i32 @{conv}(i64 {bits})");
                val!(self, "zext i32 {single} to i64")
            }
            TransferKind::Float(_) | TransferKind::FloatInteger => self.fpr(register, 0),
            TransferKind::Reverse(reversed) => {
                let value = self.read(Reg::Gpr(register));
                if reversed == 2 {
                    let half = val!(self, "trunc i32 {value} to i16");
                    let half = self.swap(2, &half);
                    val!(self, "zext i16 {half} to i64")
                } else {
                    let word = self.swap(4, &value);
                    val!(self, "zext i32 {word} to i64")
                }
            }
            _ => {
                let value = self.read(Reg::Gpr(register));
                val!(self, "zext i32 {value} to i64")
            }
        };
        let (slow, done) = (self.label("slow"), self.label("done"));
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
            let raw = self.swap(width, &narrow);
            ins!(
                self,
                "store i{bits} {raw}, ptr {pointer}, align 1, {TBAA_GUEST}"
            );
            self.finish_ram_store(&ram_offset, width, &mem2, &done);
        }
        self.at(&slow);
        self.store_pending();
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

    fn quantization_factor(&mut self, control: &str, store: bool) -> String {
        let scale = val!(self, "shl i32 {control}, 18");
        let scale = val!(self, "ashr i32 {scale}, 26");
        let exponent = if store {
            val!(self, "add i32 1023, {scale}")
        } else {
            val!(self, "sub i32 1023, {scale}")
        };
        let exponent = val!(self, "zext i32 {exponent} to i64");
        let bits = val!(self, "shl i64 {exponent}, 52");
        val!(self, "bitcast i64 {bits} to double")
    }

    // Keep the two guest words in lane order through byte swapping and widening.
    // Callers establish coverage of all eight bytes and supply the alignment they proved.
    fn load_single_pair(&mut self, pointer: &str, alignment: u8) -> String {
        let be = val!(
            self,
            "load <2 x i32>, ptr {pointer}, align {alignment}, {TBAA_GUEST}"
        );
        val!(self, "call <2 x i32> @llvm.bswap.v2i32(<2 x i32> {be})")
    }

    fn set_single_pair(&mut self, register: u8, bits: &str) {
        let conv = self.conv("widen_pair");
        let wide = val!(self, "call <2 x i64> @{conv}(<2 x i32> {bits})");
        let dst = self.mptr(self.lay.fpr + 16 * u32::from(register));
        ins!(
            self,
            "store <2 x i64> {wide}, ptr {dst}, align 8, {TBAA_MACHINE}"
        );
    }

    fn quantized_load_ram(
        &mut self,
        op: Transfer,
        address: &str,
        lane_width: u8,
        single: bool,
        integer: Option<(&str, &str)>,
        (slow, done): (&str, &str),
    ) {
        let width = if single { lane_width } else { 2 * lane_width };
        let lane_bits = lane_width * 8;
        let bits = width * 8;
        for (hit, base, ram_offset, _) in self.ram_paths(address, width, false, slow) {
            self.at(&hit);
            let pointer = self.guest_pointer(&base, &ram_offset);
            if self.fast_float && !single && integer.is_none() {
                let pair = self.load_single_pair(&pointer, 1);
                self.set_single_pair(op.register, &pair);
                self.br(done);
                continue;
            }
            let raw = val!(self, "load i{bits}, ptr {pointer}, align 1, {TBAA_GUEST}");
            let raw = self.swap(width, &raw);
            for lane in 0..if single { 1 } else { 2 } {
                let value = if single {
                    raw.clone()
                } else {
                    let word = if lane == 0 {
                        val!(self, "lshr i{bits} {raw}, {lane_bits}")
                    } else {
                        raw.clone()
                    };
                    val!(self, "trunc i{bits} {word} to i{lane_bits}")
                };
                let value = if let Some((control, kind)) = integer {
                    let signed = val!(self, "and i32 {kind}, 2");
                    let signed = self.nonzero(&signed);
                    let signed_value = val!(self, "sext i{lane_bits} {value} to i32");
                    let unsigned_value = val!(self, "zext i{lane_bits} {value} to i32");
                    let value = val!(
                        self,
                        "select i1 {signed}, i32 {signed_value}, i32 {unsigned_value}"
                    );
                    let value = val!(self, "sitofp i32 {value} to double");
                    let factor = self.quantization_factor(control, false);
                    let value = val!(self, "fmul double {value}, {factor}");
                    val!(self, "bitcast double {value} to i64")
                } else {
                    let conv = self.conv("widen_single");
                    val!(self, "call i64 @{conv}(i32 {value})")
                };
                self.set_fpr(op.register, lane, &value);
            }
            if single {
                self.set_fpr(op.register, 1, "4607182418800017408"); // 1.0
            }
            self.br(done);
        }
    }

    fn quantized_store_ram(
        &mut self,
        op: Transfer,
        address: &str,
        lane_width: u8,
        single: bool,
        integer: Option<(&str, &str)>,
        (slow, done): (&str, &str),
    ) {
        let width = if single { lane_width } else { 2 * lane_width };
        let lane_bits = lane_width * 8;
        let bits = width * 8;
        // The lane-order test below needs the bank when the code is emitted.
        for (hit, base, ram_offset, mem2) in self.ram_paths_fixed(address, width, true, slow) {
            self.at(&hit);
            let lane_hooks = mem2 || integer.is_some();
            if lane_hooks {
                // Keep watched and DSP-tracked integer stores on the path that stamps
                // their writes in lane order, as with float stores in MEM2.
                let quiet = self.label("quiet");
                let hooks = self.store_needs_hooks(&ram_offset, width, &Bank::Fixed(mem2));
                self.br_if(&hooks, slow, &quiet, UNLIKELY);
                self.at(&quiet);
            }
            let quantization = integer.map(|(control, kind)| {
                let factor = self.quantization_factor(control, true);
                let signed = val!(self, "and i32 {kind}, 2");
                let signed = self.nonzero(&signed);
                let midpoint = 1i32 << (lane_bits - 1);
                let min = val!(self, "select i1 {signed}, i32 {}, i32 0", -midpoint);
                let max = val!(
                    self,
                    "select i1 {signed}, i32 {}, i32 {}",
                    midpoint - 1,
                    midpoint * 2 - 1
                );
                (factor, min, max)
            });
            let lane = |f: &mut Self, lane| {
                let value = f.fpr(op.register, lane);
                if let Some((factor, min, max)) = &quantization {
                    val!(
                        f,
                        "call i32 @quantized_integer(i64 {value}, double {factor}, i32 {min}, i32 {max})"
                    )
                } else {
                    let conv = f.conv("quantized_single");
                    val!(f, "call i32 @{conv}(i64 {value})")
                }
            };
            let narrow = |f: &mut Self, value| {
                if lane_bits == 32 {
                    value
                } else {
                    val!(f, "trunc i32 {value} to i{lane_bits}")
                }
            };
            let first = lane(self, 0);
            let first = narrow(self, first);
            let data = if single {
                first
            } else {
                let second = lane(self, 1);
                let second = narrow(self, second);
                let first = val!(self, "zext i{lane_bits} {first} to i{bits}");
                let first = val!(self, "shl i{bits} {first}, {lane_bits}");
                let second = val!(self, "zext i{lane_bits} {second} to i{bits}");
                val!(self, "or i{bits} {first}, {second}")
            };
            let raw = self.swap(width, &data);
            let pointer = self.guest_pointer(&base, &ram_offset);
            let alignment = if integer.is_some() { 1 } else { 4 };
            ins!(
                self,
                "store i{bits} {raw}, ptr {pointer}, align {alignment}, {TBAA_GUEST}"
            );
            if lane_hooks {
                self.br(done);
            } else {
                self.finish_ram_store(&ram_offset, width, &Bank::Fixed(false), done);
            }
        }
    }

    fn quantized(&mut self, cx: &Cx, op: Transfer, offset: usize) {
        let TransferKind::Quantized { gqr, single } = op.kind else {
            unreachable!();
        };
        let address = self.address(op.address);
        let read = |f: &mut Self| f.mload("i32", f.lay.spr + 4 * (912 + u32::from(gqr)));
        let control = read(self);
        let control = if op.store {
            control
        } else {
            val!(self, "lshr i32 {control}, 16")
        };
        let kind = val!(self, "and i32 {control}, 7");
        let float = val!(self, "icmp eq i32 {kind}, 0");
        let (slow, done) = (self.label("psq_slow"), self.label("psq_done"));
        let float_path = self.label("psq_float");
        {
            let integer_path = self.label("psq_integer");
            self.br_if(&float, &float_path, &integer_path, "");
            self.at(&integer_path);
            let valid = val!(self, "icmp uge i32 {kind}, 4");
            let widths = self.label("psq_width");
            self.br_if(&valid, &widths, &slow, LIKELY);
            self.at(&widths);
            let half = val!(self, "and i32 {kind}, 1");
            let half = self.nonzero(&half);
            let (bytes, halves) = (self.label("psq_bytes"), self.label("psq_halves"));
            self.br_if(&half, &halves, &bytes, "");
            for (path, width) in [(bytes, 1), (halves, 2)] {
                self.at(&path);
                let integer = Some((control.as_str(), kind.as_str()));
                if op.store {
                    self.quantized_store_ram(op, &address, width, single, integer, (&slow, &done));
                } else {
                    self.quantized_load_ram(op, &address, width, single, integer, (&slow, &done));
                }
            }
        }
        self.at(&float_path);
        let low = val!(self, "and i32 {address}, 3");
        let aligned = val!(self, "icmp eq i32 {low}, 0");
        let ram = self.label("psq_aligned");
        self.br_if(&aligned, &ram, &slow, LIKELY);
        self.at(&ram);
        if op.store {
            self.quantized_store_ram(op, &address, 4, single, None, (&slow, &done));
        } else {
            self.quantized_load_ram(op, &address, 4, single, None, (&slow, &done));
        }
        self.at(&slow);
        self.store_pending();
        let register = op.register;
        let single = u32::from(single);
        if op.store {
            let time = self.access_time(cx, offset);
            let pc = self.pc(cx.off + 4 * offset as u32);
            let result = val!(
                self,
                "call i32 @pprt_psq_store(ptr %m, i32 {address}, i32 {register}, i32 {gqr}, i32 {single}, i64 {time}, i32 {pc})"
            );
            self.store_result(cx, op, offset, &address, &result);
        } else {
            let loaded = val!(
                self,
                "call i32 @pprt_psq_load(ptr %m, i32 {address}, i32 {register}, i32 {gqr}, i32 {single})"
            );
            let failed = val!(self, "icmp eq i32 {loaded}, 0");
            self.abort_if(&failed, cx, offset);
        }
        self.br(&done);
        self.at(&done);
        self.update(op, &address);
    }

    fn memory(&mut self, cx: &Cx, op: Transfer, offset: usize) {
        let register = u32::from(op.register);
        match op.kind {
            TransferKind::Multiple => {
                self.commit();
                let address = self.address(op.address);
                let (name, mask) = if op.store {
                    ("store", 0)
                } else {
                    ("load", u32::MAX << register)
                };
                let done = val!(
                    self,
                    "call i32 @pprt_{name}_multiple(ptr %m, i32 {address}, i32 {register})"
                );
                let failed = val!(self, "icmp eq i32 {done}, 0");
                self.abort_if(&failed, cx, offset);
                for r in 0..32u8 {
                    if mask & self.locals.gpr_used & (1 << r) != 0 {
                        let value = self.mload("i32", self.lay.gpr + 4 * u32::from(r));
                        self.set("i32", &format!("r{r}"), &value);
                    }
                }
            }
            TransferKind::Quantized { .. } => self.quantized(cx, op, offset),
            kind => {
                let width =
                    analysis::scalar_width(kind).expect("only scalar memory ops in fast batch");
                if op.store {
                    self.store(cx, op, offset, width);
                } else {
                    self.load(cx, op, offset, width);
                }
            }
        }
    }

    /// Bring `machine.cpu.cr` and the CR local together around a helper that uses CR.
    fn cr_out(&mut self) {
        self.store_pending();
    }

    fn cr_in(&mut self) {
        if self.locals.cr_used {
            let cr = self.mload("i32", self.lay.cr);
            self.set("i32", "cr", &cr);
        }
    }

    /// Moves between registers that touch no status, emitted as bit operations.
    fn float_bits(&mut self, op: Float) -> bool {
        let pair = op.precision == Precision::Pair;
        let lanes: &[u32] = if pair { &[0, 1] } else { &[0] };
        const SIGN: u64 = 1 << 63;
        let values: Vec<String> = match op.op {
            FloatOp::Move => lanes.iter().map(|&lane| self.fpr(op.b, lane)).collect(),
            FloatOp::Neg | FloatOp::Abs | FloatOp::Nabs => lanes
                .iter()
                .map(|&lane| {
                    let value = self.fpr(op.b, lane);
                    match op.op {
                        FloatOp::Neg => val!(self, "xor i64 {value}, {}", SIGN as i64),
                        FloatOp::Abs => val!(self, "and i64 {value}, {}", !SIGN as i64),
                        _ => val!(self, "or i64 {value}, {}", SIGN as i64),
                    }
                })
                .collect(),
            FloatOp::Merge(first, second) if pair => {
                vec![
                    self.fpr(op.a, u32::from(first)),
                    self.fpr(op.b, u32::from(second)),
                ]
            }
            FloatOp::Select => lanes
                .iter()
                .map(|&lane| {
                    let test = self.fpr(op.a, lane);
                    let test = val!(self, "bitcast i64 {test} to double");
                    let positive = val!(self, "fcmp oge double {test}, 0.0");
                    let (yes, no) = (self.fpr(op.c, lane), self.fpr(op.b, lane));
                    val!(self, "select i1 {positive}, i64 {yes}, i64 {no}")
                })
                .collect(),
            FloatOp::ReadStatus => {
                let status = self.mload("i32", self.lay.fpscr);
                let status = val!(self, "zext i32 {status} to i64");
                vec![val!(
                    self,
                    "or i64 {status}, {}",
                    0xfff8_0000_0000_0000u64 as i64
                )]
            }
            _ => return false,
        };
        for (lane, value) in values.iter().enumerate() {
            self.set_fpr(op.dst, lane as u32, value);
        }
        if op.record {
            let status = self.mload("i32", self.lay.fpscr);
            let bits = val!(self, "lshr i32 {status}, 28");
            recipe::cr_field(self, 1, bits);
        }
        true
    }

    fn float(&mut self, cx: &Cx, op: Float, word: u32, offset: usize, dead_flags: bool) {
        if !self.fast_float {
            self.exact_float(cx, op, word, offset, dead_flags);
            return;
        }
        let status = self.mload("i32", self.lay.fpscr);
        let fast = !op.record
            && matches!(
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
            );
        let done = self.label("fp_join");
        if fast {
            let controls = val!(self, "and i32 {status}, 251");
            let nearest = val!(self, "icmp eq i32 {controls}, 0");
            let (native, exact) = (self.label("fp_native"), self.label("fp_exact"));
            self.br_if(&nearest, &native, &exact, LIKELY);
            self.at(&native);
            self.native_float(op, &exact, false);
            self.add_fast_float_count(&status, 1);
            self.br(&done);
            self.at(&exact);
            let at = alchemii_runtime::region_abi::inline_float_fallback_offset();
            self.add_float_stat(at, 1);
        }
        // A following arithmetic instruction can now leave flags untouched.
        self.store_pending();
        let counted = self.exact_float(cx, op, word, offset, false);
        if !counted {
            let reason = if op.record {
                "256".into()
            } else {
                val!(self, "and i32 {status}, 255")
            };
            ins!(
                self,
                "call void @pprt_count_exact_float(ptr %m, i32 {reason})"
            );
        }
        if fast {
            self.at(&done);
        }
    }

    fn add_float_stat(&mut self, at: u32, increment: usize) {
        let count = self.mload("i64", at);
        let next = val!(self, "add i64 {count}, {increment}");
        self.mstore("i64", &next, at);
    }

    fn add_fast_float_count(&mut self, status: &str, increment: usize) {
        let at = alchemii_runtime::region_abi::fast_float_count_offset();
        let base = self.mptr(at);
        let ni = val!(self, "and i32 {status}, 4");
        let ni = val!(self, "lshr i32 {ni}, 2");
        let at = val!(self, "getelementptr i64, ptr {base}, i32 {ni}");
        let count = val!(self, "load i64, ptr {at}, align 8");
        let next = val!(self, "add i64 {count}, {increment}");
        ins!(self, "store i64 {next}, ptr {at}, align 8");
    }

    fn native_float(&mut self, op: Float, exact: &str, play_locals: bool) {
        use FloatOp::*;
        let vector = op.precision == Precision::Pair && !matches!(op.op, Sum(_));
        let (wide_ty, single_ty, fma, zero) = if vector {
            ("<2 x double>", "<2 x float>", "v2f64", "zeroinitializer")
        } else {
            ("double", "float", "f64", "0.0")
        };
        let mut operand = |reg, lane: Option<u32>| {
            let Some(lane) = lane.or((!vector).then_some(0u32)) else {
                if play_locals {
                    return self.play_read_v2f64(reg);
                }
                let at = self.mptr(self.lay.fpr + 16 * u32::from(reg));
                return val!(self, "load <2 x double>, ptr {at}, align 8, {TBAA_MACHINE}");
            };
            let value = if play_locals {
                self.play_read_f64(reg, lane)
            } else {
                let bits = self.fpr(reg, lane);
                val!(self, "bitcast i64 {bits} to double")
            };
            if vector {
                let first = val!(
                    self,
                    "insertelement <2 x double> poison, double {value}, i32 0"
                );
                val!(
                    self,
                    "shufflevector <2 x double> {first}, <2 x double> poison, <2 x i32> zeroinitializer"
                )
            } else {
                value
            }
        };
        let mut addends = None;
        let wide = match op.op {
            Round => operand(op.b, None),
            Add | Sub | Div | Sum(_) => {
                let a = operand(op.a, None);
                let b_lane = matches!(op.op, Sum(_)).then_some(1);
                let b = operand(op.b, b_lane);
                let instruction = match op.op {
                    Sub => "fsub",
                    Div => "fdiv",
                    _ => "fadd",
                };
                let result = val!(self, "{instruction} {wide_ty} {a}, {b}");
                if op.op != Div {
                    addends = Some((a, b, op.op == Sub));
                }
                result
            }
            Mul | MulScalar(_) | Madd | Msub | Nmadd | Nmsub | MaddScalar(_) => {
                let a = operand(op.a, None);
                let c_lane = match op.op {
                    MulScalar(i) | MaddScalar(i) => Some(u32::from(i)),
                    _ => None,
                };
                let c = operand(op.c, c_lane);
                if matches!(op.op, Mul | MulScalar(_)) {
                    val!(self, "fmul {wide_ty} {a}, {c}")
                } else {
                    let b = operand(op.b, None);
                    let b = if matches!(op.op, Msub | Nmsub) {
                        val!(self, "fneg {wide_ty} {b}")
                    } else {
                        b
                    };
                    let result = {
                        val!(
                            self,
                            "call {wide_ty} @llvm.fma.{fma}({wide_ty} {a}, {wide_ty} {c}, {wide_ty} {b})"
                        )
                    };
                    if matches!(op.op, Nmadd | Nmsub) {
                        val!(self, "fneg {wide_ty} {result}")
                    } else {
                        result
                    }
                }
            }
            _ => unreachable!(),
        };
        // A host negated FMA can negate the inputs instead of the rounded
        // result, changing the sign at exact cancellation.
        if matches!(op.op, Nmadd | Nmsub) {
            let zero = val!(self, "fcmp oeq {wide_ty} {wide}, {zero}");
            let zero = self.any_float_lane(&zero, vector);
            let nonzero = self.label("fp_nonzero");
            self.br_if(&zero, exact, &nonzero, UNLIKELY);
            self.at(&nonzero);
        }
        let result = if op.precision == Precision::Double {
            wide
        } else {
            if op.op != Round {
                self.guard_single_rounding(&wide, exact, vector, addends.as_ref());
            }
            let single = val!(self, "fptrunc {wide_ty} {wide} to {single_ty}");
            if play_locals {
                if vector {
                    self.play_write_v2f32(op.dst, &single);
                } else {
                    self.play_write_f32_splat(op.dst, &single);
                }
                return;
            }
            val!(self, "fpext {single_ty} {single} to {wide_ty}")
        };
        if vector {
            let at = self.mptr(self.lay.fpr + 16 * u32::from(op.dst));
            ins!(
                self,
                "store <2 x double> {result}, ptr {at}, align 8, {TBAA_MACHINE}"
            );
            return;
        }
        let result = val!(self, "bitcast double {result} to i64");
        let lane = match op.op {
            Sum(i) => {
                let other = 1 - u32::from(i);
                let copied = self.fpr(op.c, other);
                self.set_fpr(op.dst, other, &copied);
                u32::from(i)
            }
            _ => 0,
        };
        self.set_fpr(op.dst, lane, &result);
        if op.precision == Precision::Single {
            let hid2 = self.mload("i32", self.lay.spr + 4 * 920);
            let pse = val!(self, "and i32 {hid2}, {}", c32(HID2_PSE));
            let pse = self.nonzero(&pse);
            let old = self.fpr(op.dst, 1);
            let second = val!(self, "select i1 {pse}, i64 {result}, i64 {old}");
            self.set_fpr(op.dst, 1, &second);
        }
    }

    fn any_float_lane(&mut self, condition: &str, vector: bool) -> String {
        if vector {
            val!(
                self,
                "call i1 @llvm.vector.reduce.or.v2i1(<2 x i1> {condition})"
            )
        } else {
            condition.to_owned()
        }
    }

    /// Binary64 rounding can change the single result only at a binary32 midpoint.
    fn guard_single_rounding(
        &mut self,
        wide: &str,
        exact: &str,
        vector: bool,
        addends: Option<&(String, String, bool)>,
    ) -> String {
        const WIDE_BIAS: u64 = 1023;
        const WIDE_FRACTION_BITS: u64 = 52;
        const HALF: u64 = 1 << (WIDE_FRACTION_BITS - 24);
        const HALF_MIN_EXPONENT: u64 = WIDE_BIAS - 150;
        // Magnitudes are represented with the sign shifted out.
        const HALF_MIN: u64 = HALF_MIN_EXPONENT << (WIDE_FRACTION_BITS + 1);
        const MIN_NORMAL: u64 = (WIDE_BIAS - 126) << (WIDE_FRACTION_BITS + 1);
        let (wide_ty, int_ty, bool_ty) = if vector {
            ("<2 x double>", "<2 x i64>", "<2 x i1>")
        } else {
            ("double", "i64", "i1")
        };
        let c = |n: u64| {
            if vector {
                format!("<i64 {n}, i64 {n}>")
            } else {
                n.to_string()
            }
        };

        let bits = val!(self, "bitcast {wide_ty} {wide} to {int_ty}");
        let tail = val!(self, "and {int_ty} {bits}, {}", c(2 * HALF - 1));
        let midpoint = val!(self, "icmp eq {int_ty} {tail}, {}", c(HALF));
        let magnitude = val!(self, "shl {int_ty} {bits}, {}", c(1));
        let range = val!(self, "sub {int_ty} {magnitude}, {}", c(HALF_MIN));
        let subnormal = {
            val!(
                self,
                "icmp ult {int_ty} {range}, {}",
                c(MIN_NORMAL - HALF_MIN)
            )
        };
        let ambiguous = val!(self, "or {bool_ty} {midpoint}, {subnormal}");
        let ambiguous = self.any_float_lane(&ambiguous, vector);
        let (check, round) = (self.label("fp_midpoint"), self.label("fp_round"));
        self.br_if(&ambiguous, &check, &round, UNLIKELY);

        self.at(&check);
        // Subnormal midpoints are odd multiples of 2^-150. Locate the
        // corresponding significand bit, including the implicit leading bit.
        let exponent = val!(self, "lshr {int_ty} {magnitude}, {}", c(53));
        let shift = val!(
            self,
            "sub {int_ty} {}, {exponent}",
            c(HALF_MIN_EXPONENT + WIDE_FRACTION_BITS)
        );
        // A vector can contain a non-subnormal lane, whose shift is unused.
        let shift = val!(self, "and {int_ty} {shift}, {}", c(63));
        let half = val!(self, "shl {int_ty} {}, {shift}", c(1));
        let spacing = val!(self, "shl {int_ty} {half}, {}", c(1));
        let mask = val!(self, "sub {int_ty} {spacing}, {}", c(1));
        let significand = val!(self, "or {int_ty} {bits}, {}", c(1 << WIDE_FRACTION_BITS));
        let tail = val!(self, "and {int_ty} {significand}, {mask}");
        let sub_midpoint = val!(self, "icmp eq {int_ty} {tail}, {half}");
        let midpoint = val!(
            self,
            "select {bool_ty} {subnormal}, {bool_ty} {sub_midpoint}, {bool_ty} {midpoint}"
        );
        let midpoint = if let Some((left, right, subtract)) = addends {
            // FastTwoSum: with the larger magnitude first, subtracting it from the
            // rounded sum recovers the smaller addend exactly iff the sum was exact.
            // Only inexact binary64 midpoints require the reference single rounding.
            let suffix = if vector { "v2f64" } else { "f64" };
            let left_abs = val!(self, "call {wide_ty} @llvm.fabs.{suffix}({wide_ty} {left})");
            let right_abs = val!(
                self,
                "call {wide_ty} @llvm.fabs.{suffix}({wide_ty} {right})"
            );
            let left_larger = val!(self, "fcmp oge {wide_ty} {left_abs}, {right_abs}");
            let right = if *subtract {
                val!(self, "fneg {wide_ty} {right}")
            } else {
                right.clone()
            };
            let larger = val!(
                self,
                "select {bool_ty} {left_larger}, {wide_ty} {left}, {wide_ty} {right}"
            );
            let smaller = val!(
                self,
                "select {bool_ty} {left_larger}, {wide_ty} {right}, {wide_ty} {left}"
            );
            let recovered = val!(self, "fsub {wide_ty} {wide}, {larger}");
            let inexact = val!(self, "fcmp une {wide_ty} {recovered}, {smaller}");
            val!(self, "and {bool_ty} {midpoint}, {inexact}")
        } else {
            midpoint
        };
        let midpoint = self.any_float_lane(&midpoint, vector);
        self.br_if(&midpoint, exact, &round, "");
        self.at(&round);
        round
    }

    /// Emit exact execution and return whether the helper counts the fallback itself.
    fn exact_float(
        &mut self,
        cx: &Cx,
        op: Float,
        word: u32,
        offset: usize,
        dead_flags: bool,
    ) -> bool {
        if self.float_bits(op) {
            return false;
        }
        let touches_cr =
            op.record || matches!(op.op, FloatOp::Compare { .. } | FloatOp::MoveStatusField);
        let (dst, a, b) = (op.dst, op.a, op.b);
        // An enabled exception that these helpers cannot raise leaves to the boundary path.
        let guard = |f: &mut Self, enables: u32| {
            let status = f.mload("i32", f.lay.fpscr);
            let enabled = val!(f, "and i32 {status}, {enables}");
            let enabled = f.nonzero(&enabled);
            let msr = f.mload("i32", f.lay.msr);
            let precise = val!(f, "and i32 {msr}, {}", 0x0900);
            let precise = f.nonzero(&precise);
            let trap = val!(f, "and i1 {enabled}, {precise}");
            f.abort_if(&trap, cx, offset);
        };
        match op.op {
            FloatOp::Compare { ordered, lane } => {
                guard(self, 0x80);
                self.cr_out();
                let flags = u32::from(ordered) | (u32::from(op.record) << 1);
                ins!(
                    self,
                    "call void @pprt_float_compare(ptr %m, i32 {}, i32 {a}, i32 {b}, i32 {lane}, i32 {flags})",
                    dst >> 2
                );
                self.cr_in();
                return false;
            }
            FloatOp::Convert(zero) => {
                guard(self, 0x88);
                let mode = u32::from(zero) | (u32::from(op.record) << 1);
                if touches_cr {
                    self.cr_out();
                }
                ins!(
                    self,
                    "call void @pprt_float_convert(ptr %m, i32 {dst}, i32 {b}, i32 {mode})"
                );
                if touches_cr {
                    self.cr_in();
                }
                return false;
            }
            FloatOp::WriteStatus(_)
            | FloatOp::SetStatusBit(_)
            | FloatOp::MoveStatusField
            | FloatOp::StatusImmediate => {
                if touches_cr {
                    self.cr_out();
                }
                ins!(
                    self,
                    "call void @pprt_float_status(ptr %m, i32 {})",
                    c32(word)
                );
                if touches_cr {
                    self.cr_in();
                }
                return false;
            }
            _ => {}
        }
        let compact = compact_float(op, dead_flags);
        let counted = self.fast_float && self.play.is_none() && compact.is_some();
        let done = if let Some((name, arguments)) = compact {
            let (name, state) = if counted {
                (format!("pprt_f_counted_{name}"), "%m".into())
            } else {
                (format!("pprt_f_{name}"), self.mptr(self.lay.cpu))
            };
            let arguments: String = arguments.iter().map(|r| format!(", i32 {r}")).collect();
            val!(self, "call i32 @{name}(ptr {state}, i32 {dst}{arguments})")
        } else {
            if touches_cr {
                self.cr_out();
            }
            val!(
                self,
                "call i32 @pprt_float_generic(ptr %m, i32 {})",
                c32(word)
            )
        };
        let failed = val!(self, "icmp eq i32 {done}, 0");
        self.abort_if(&failed, cx, offset);
        if touches_cr {
            self.cr_in();
        }
        counted
    }

    fn plain_special(&mut self, op: &Op) {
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
                let msr = self.mload("i32", self.lay.msr);
                self.write(Reg::Gpr(reg), &msr);
            }
            (Special::Spr(spr), false) => {
                let value = self.mload("i32", self.lay.spr + 4 * u32::from(spr));
                self.write(Reg::Gpr(reg), &value);
            }
            (Special::Spr(spr), true) => {
                let mask = analysis::plain_spr_write_mask(spr).expect("a plain register");
                let mut value = self.read(Reg::Gpr(reg));
                if mask != u32::MAX {
                    value = val!(self, "and i32 {value}, {}", c32(mask));
                }
                self.mstore("i32", &value, self.lay.spr + 4 * u32::from(spr));
            }
            _ => unreachable!("checked by is_plain_special"),
        }
    }

    fn body(&mut self, cx: &Cx, ops: &[Instruction]) {
        let mut offset = 0;
        if self.fast_float && !self.idle_ram_checks && self.polls[self.block].is_none() {
            while let Some((prefix, plan)) = paired::Plan::find(&ops[offset..]) {
                let start = offset + prefix;
                let end = start + plan.len();
                self.body_range(cx, ops, offset..start);
                self.commit();
                let (fallback, done) = (self.label("paired_fallback"), self.label("paired_done"));
                plan.emit(self, &fallback);
                self.add_float_stat(
                    alchemii_runtime::region_abi::paired_batch_count_offset(true),
                    1,
                );
                self.commit();
                self.br(&done);
                self.at(&fallback);
                self.add_float_stat(
                    alchemii_runtime::region_abi::paired_batch_count_offset(false),
                    1,
                );
                self.body_range(cx, ops, start..end);
                self.commit();
                self.br(&done);
                self.at(&done);
                offset = end;
            }
        }
        self.body_range(cx, ops, offset..ops.len());
    }

    fn body_range(&mut self, cx: &Cx, ops: &[Instruction], range: std::ops::Range<usize>) {
        let mut fp_checked = false;
        let mut pse_checked = false;
        // A block executes no guest code outside itself. A continuing memory
        // helper cannot write CPU SPRs. Explicit SPR operations end these facts.
        let kills = analysis::fp_flag_kills(ops);
        let mut available = |f: &mut Self, offset: usize, fp: bool, pse: bool| {
            if fp && !fp_checked {
                let msr = f.mload("i32", f.lay.msr);
                let enabled = val!(f, "and i32 {msr}, {}", c32(MSR_FP));
                let off = val!(f, "icmp eq i32 {enabled}, 0");
                f.abort_if(&off, cx, offset);
                fp_checked = true;
            }
            if pse && !pse_checked {
                let hid2 = f.mload("i32", f.lay.spr + 4 * 920);
                let enabled = val!(f, "and i32 {hid2}, {}", c32(HID2_PSE));
                let off = val!(f, "icmp eq i32 {enabled}, 0");
                f.abort_if(&off, cx, offset);
                pse_checked = true;
            }
            pse_checked
        };
        let mut offset = range.start;
        while offset < range.end {
            let ins = &ops[offset];
            match ins.op {
                Op::Memory(op) => {
                    if !self.fast_float {
                        self.commit();
                    }
                    if offset + 1 < range.end
                        && let Op::Memory(second) = ops[offset + 1].op
                        && let Some(ascending) = analysis::word_load_pair(op, second)
                    {
                        self.commit();
                        self.load_word_pair(cx, op, second, offset, ascending);
                        offset += 2;
                        continue;
                    }
                    let quantized = matches!(op.kind, TransferKind::Quantized { .. });
                    let float = quantized
                        || matches!(op.kind, TransferKind::Float(_) | TransferKind::FloatInteger);
                    available(self, offset, float, quantized);
                    self.memory(cx, op, offset);
                    offset += 1;
                }
                Op::Special {
                    reg,
                    special: Special::Spr(spr @ (268 | 269)),
                    write: false,
                } => {
                    self.commit();
                    let executed = self.executed_at(&cx.time);
                    let executed = val!(self, "add i32 {executed}, {offset}");
                    let base = val!(self, "call i64 @pprt_time_base(ptr %m, i32 {executed})");
                    let base = val!(self, "lshr i64 {base}, {}", if spr == 269 { 32 } else { 0 });
                    let value = val!(self, "trunc i64 {base} to i32");
                    self.write(Reg::Gpr(reg), &value);
                    offset += 1;
                }
                Op::Float(op) => {
                    if !self.fast_float {
                        self.commit();
                    }
                    let pse = available(self, offset, true, op.precision == Precision::Pair);
                    let dead = kills[offset].is_some_and(|needs_pse| pse || !needs_pse);
                    self.float(cx, op, ins.word, offset, dead);
                    offset += 1;
                }
                _ if analysis::is_plain_special(&ins.op) => {
                    self.commit();
                    let msr = self.mload("i32", self.lay.msr);
                    let user = val!(self, "and i32 {msr}, {}", c32(MSR_PR));
                    let user = self.nonzero(&user);
                    self.abort_if(&user, cx, offset);
                    self.plain_special(&ins.op);
                    offset += 1;
                }
                _ => {
                    let count = ops[offset..range.end]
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
                    for op in analysis::segment_ops(&ops[offset..offset + count]) {
                        recipe::emit(self, &op);
                    }
                    offset += count;
                }
            }
        }
    }

    /// Whether a conditional branch is taken, after its CTR update. `None` is always.
    fn branch_condition(&mut self, branch: Branch) -> Option<String> {
        let mut take = None;
        if branch.options & 4 == 0 {
            let ctr = self.read(Reg::Ctr);
            let ctr = val!(self, "sub i32 {ctr}, 1");
            self.write(Reg::Ctr, &ctr);
            let predicate = if branch.options & 2 == 0 { "ne" } else { "eq" };
            take = Some(val!(self, "icmp {predicate} i32 {ctr}, 0"));
        }
        if branch.options & 16 == 0 {
            let bit = 1u32 << (31 - branch.condition);
            let expected = if branch.options & 8 == 0 { 0 } else { bit };
            let cr = self.read(Reg::Cr);
            let masked = val!(self, "and i32 {cr}, {}", c32(bit));
            let matches = val!(self, "icmp eq i32 {masked}, {}", c32(expected));
            take = Some(match take {
                Some(counted) => val!(self, "and i1 {counted}, {matches}"),
                None => matches,
            });
        }
        take
    }

    /// Advance the region clock past this block.
    fn finish(&mut self, next_time: &str) {
        self.set("i64", "time", next_time);
    }

    /// Leave by the fallthrough edge when the next block is not in this region.
    fn fall_out(&mut self, cx: &Cx, block: &RegionBlock, link: Links) {
        if block.fallthrough_target.is_none() {
            let last = self.pc(cx.off + (cx.total as u32 - 1) * 4);
            let next = self.pc(cx.off + cx.total as u32 * 4);
            self.exit(&last, &next, link.fallthrough.unwrap_or(0));
        }
    }

    /// Keep the cache instruction's original service point. Inside that window a
    /// successful probe has no effects, and a direct zero touches exactly one RAM line.
    fn cache_block(
        &mut self,
        cx: &Cx,
        block: &RegionBlock,
        link: Links,
        kind: Cache,
        address: Address,
    ) {
        let (check, slow, done) = (
            self.label("cache_check"),
            self.label("cache_slow"),
            self.label("cache_done"),
        );
        let time = self.get("i64", "time");
        let cost = self.cost;
        let next_time = val!(self, "add i64 {time}, {cost}");
        let limit = self.get("i64", "limit");
        let early = val!(self, "icmp ult i64 {next_time}, {limit}");
        let interval = self.interval_at(&time);
        let short = val!(self, "icmp ult i32 {interval}, 2047");
        let ready = val!(self, "and i1 {early}, {short}");
        self.br_if(&ready, &check, &slow, LIKELY);
        self.at(&check);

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
            let store = self.label("cache_store");
            self.br_if(&safe, &store, &slow, LIKELY);
            self.at(&store);
            let line = val!(self, "and i32 {address}, -32");
            let paths = self.ram_paths(&line, 32, true, &slow);
            for (hit, base, offset, mem2) in paths {
                self.at(&hit);
                let pending = self.pending_copy(&offset, &mem2);
                let write = self.label("cache_write");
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
        self.finish(&next_time);
        self.fall_out(cx, block, link);
        if let Some(next) = block.fallthrough_target {
            self.br(&format!("b{next}"));
        }
        self.at(&slow);
        self.slow_block(cx, block);
    }

    fn slow_block(&mut self, cx: &Cx, block: &RegionBlock) {
        let ins = &block.insns[0];
        if self.play.is_some() {
            self.play_flush_all();
        } else {
            self.store_pending();
        }
        let (executed, interval) = self.clock();
        self.sync_region(&executed, &interval);
        let pc = self.pc(cx.off);
        self.mstore("i32", &pc, self.lay.pc);
        let deadline = self.deadline();
        let done = val!(
            self,
            "call i32 @pprt_slow_instruction(ptr %m, i64 {deadline}, i32 {})",
            c32(ins.word)
        );
        if crate::lift::is_control_exit(&ins.op) {
            self.ret("0");
            return;
        }
        let stopped = val!(self, "icmp eq i32 {done}, 0");
        let (leave, stay) = (self.label("stopped"), self.label("resumed"));
        self.br_if(&stopped, &leave, &stay, UNLIKELY);
        self.at(&leave);
        self.ret("0");
        self.at(&stay);
        if block.fallthrough_target.is_some() {
            let deadline = self.deadline();
            ins!(
                self,
                "call void @pprt_refresh_limits(ptr %m, i64 {deadline})"
            );
            self.resume(true, false);
        } else {
            let pc = self.mload("i32", self.lay.pc);
            let next = val!(self, "call i32 @pprt_dispatch_next_id(ptr %m, i32 {pc})");
            self.ret(&next);
        }
    }

    fn inline_integer_call(&mut self, leaf: &[Instruction], next_block: u8, next_time: &str) {
        let check = self.mload("i8", self.lay.entry_check_needed);
        let mapped = val!(self, "icmp eq i8 {check}, 0");
        let shallow = val!(self, "icmp ult i32 %depth, 64");
        let eligible = val!(self, "and i1 {mapped}, {shallow}");
        let end = val!(
            self,
            "add i64 {next_time}, {}",
            (leaf.len() as u64 + 1) * self.cost
        );
        let limit = self.get("i64", "limit");
        let early = val!(self, "icmp ult i64 {end}, {limit}");
        let eligible = val!(self, "and i1 {eligible}, {early}");
        let (inline, fallback) = (self.label("leaf_inline"), self.label("leaf_call"));
        self.br_if(&eligible, &inline, &fallback, LIKELY);
        self.at(&inline);
        debug_assert!(self.through);
        for op in analysis::segment_ops(leaf) {
            recipe::emit(self, &op);
        }
        // A forward call returns backward and resets the service interval.
        self.finish(&end);
        self.set("i64", "reset", &end);
        self.br(&format!("b{next_block}"));
        self.at(&fallback);
    }

    #[allow(clippy::too_many_arguments)]
    fn call(
        &mut self,
        cx: &Cx,
        block: &RegionBlock,
        branch: Branch,
        link: Links,
        target: &str,
        next_time: &str,
        leaf: Option<&[Instruction]>,
    ) {
        if let (Some(leaf), Some(next_block)) = (leaf, block.fallthrough_target) {
            self.inline_integer_call(leaf, next_block, next_time);
        }
        let last = self.pc(cx.off + (cx.total as u32 - 1) * 4);
        let expected = self.pc(cx.off + cx.total as u32 * 4);
        let taken = link.branch.unwrap_or(0);
        let idle_call = link.idle_call.then(|| {
            let check = self.mload("i8", self.lay.entry_check_needed);
            let direct = val!(self, "icmp eq i8 {check}, 0");
            (direct, self.get("i64", "back_limit"))
        });
        if self.play.is_some() {
            self.play_flush_all();
        } else {
            self.store_pending();
        }
        let executed = self.executed_at(next_time);
        let next_interval = self.interval_at(next_time);
        let depth = val!(self, "shl i32 %depth, 16");
        let depth = val!(self, "or i32 {depth}, {next_interval}");
        let arguments =
            format!("ptr %m, i64 %deadline, i32 {executed}, i32 {depth}, i32 {last}, i32 {target}");
        let result = match branch.target {
            Target::Relative(delta) if link.same_shard => val!(
                self,
                "call i64 @pprt_call_local({arguments}, i64 %guard, i32 {taken}, i32 {}, ptr {})",
                u32::from(delta > 0),
                symbol(
                    self.shard,
                    (taken >> region_bits(self.play.is_some())) as usize
                )
            ),
            Target::Relative(delta) if taken >= (1 << region_bits(self.play.is_some())) => {
                let direction = if delta > 0 { "forward" } else { "backward" };
                val!(
                    self,
                    "call i64 @pprt_call_direct_{direction}({arguments}, i32 {taken}, i64 %guard)"
                )
            }
            _ => val!(
                self,
                "call i64 @pprt_call_direct({arguments}, i32 {taken}, i64 %guard)"
            ),
        };
        let returned = val!(self, "icmp eq i64 {result}, -1");
        let (back, away) = (self.label("returned"), self.label("left"));
        self.br_if(&returned, &back, &away, LIKELY);
        self.at(&away);
        let next = val!(self, "trunc i64 {result} to i32");
        self.ret(&next);
        self.at(&back);
        let fall = link.fallthrough.unwrap_or(0);
        if let Some(next) = block.fallthrough_target {
            if let Some((direct, limit)) = idle_call {
                let start = self.mload("i64", self.lay.idle_leaf_start);
                let matched = val!(self, "icmp eq i64 {start}, {next_time}");
                let certified = val!(self, "and i1 {direct}, {matched}");
                let until = val!(self, "select i1 {certified}, i64 {limit}, i64 0");
                self.set("i64", &format!("idle_leaf_until{next}"), &until);
            }
            self.resume(true, false);
            self.br(&format!("b{next}"));
        } else if fall >= (1 << region_bits(self.play.is_some())) {
            let linked = val!(
                self,
                "call i32 @pprt_can_link(ptr %m, i32 {last}, i32 {expected})"
            );
            let linked = self.nonzero(&linked);
            let (direct, lookup) = (self.label("linked"), self.label("lookup"));
            self.br_if(&linked, &direct, &lookup, LIKELY);
            self.at(&direct);
            self.ret(&fall.to_string());
            self.at(&lookup);
            let next = val!(
                self,
                "call i32 @pprt_dispatch_next_id(ptr %m, i32 {expected})"
            );
            self.ret(&next);
        } else {
            let next = val!(
                self,
                "call i32 @pprt_dispatch_next_id(ptr %m, i32 {expected})"
            );
            self.ret(&next);
        }
    }

    fn skip_idle(&mut self, idle: &analysis::Idle, instructions: usize) {
        if self.play.is_some() {
            self.play_flush_all();
        }
        match *idle {
            analysis::Idle::Spin => self.skip_stable_period(instructions),
            analysis::Idle::Poll { load, size } => {
                let address = self.address(load.address);
                let loaded = self.read(Reg::Gpr(load.register));
                let deadline = self.deadline();
                ins!(
                    self,
                    "call void @pprt_skip_ram_poll(ptr %m, i64 {deadline}, i32 {address}, i32 {loaded}, i32 {size})"
                );
            }
        }
    }

    fn skip_stable_period(&mut self, instructions: usize) {
        let deadline = self.deadline();
        ins!(
            self,
            "call void @pprt_skip_idle(ptr %m, i64 {deadline}, i32 {instructions})"
        );
    }

    fn skip_leaf_period(&mut self, instructions: u8, target_off: u32, next_time: &str) {
        let until = self.idle_leaf_until.clone().expect("leaf return proof");
        let end = val!(
            self,
            "add i64 {next_time}, {}",
            u64::from(instructions) * self.cost
        );
        let mut room = val!(self, "icmp ult i64 {end}, {until}");
        if let Some(direct) = self.idle_ram.clone() {
            room = val!(self, "and i1 {room}, {direct}");
        }
        let (skip, reload, done) = (
            self.label("leaf_idle"),
            self.label("leaf_reload"),
            self.label("leaf_done"),
        );
        self.br_if(&room, &skip, &done, "");
        self.at(&skip);
        if self.play.is_some() {
            self.play_flush_all();
        }
        let executed = self.executed_at(next_time);
        let target = self.pc(target_off);
        let skipped = val!(
            self,
            "call i32 @pprt_skip_idle_leaf(ptr %m, i64 {until}, i32 {executed}, i32 {instructions}, i32 {target})"
        );
        let skipped = self.nonzero(&skipped);
        self.br_if(&skipped, &reload, &done, "");
        self.at(&reload);
        let time = self.mload("i64", self.lay.time);
        self.start_clock(&time, None);
        self.br(&done);
        self.at(&done);
    }

    fn skip_polling_period(&mut self, cx: &Cx, count: usize, next_time: &str) {
        let Some(direct) = self.idle_ram.clone() else {
            self.skip_fast_idle(cx, count);
            return;
        };
        let (exact, other, next) = (
            self.label("ram_idle"),
            self.label("other_idle"),
            self.label("skip_done"),
        );
        self.br_if(&direct, &exact, &other, "");
        self.at(&exact);
        let period = cx.total as u64 * self.cost;
        let end = val!(self, "add i64 {next_time}, {period}");
        let limit = self.get("i64", "back_limit");
        let room = val!(self, "icmp ult i64 {end}, {limit}");
        let advance = self.label("ram_idle_advance");
        self.br_if(&room, &advance, &next, LIKELY);
        self.at(&advance);
        if self.play.is_some() {
            self.play_flush_all();
        }
        // The back edge is before every possible service point. The completed
        // iteration used only ordinary RAM and its register outputs are stable.
        let executed = self.executed_at(next_time);
        self.sync_region(&executed, "0");
        let pc = self.pc(cx.off);
        self.mstore("i32", &pc, self.lay.pc);
        self.skip_stable_period(cx.total);
        self.reload_clock();
        self.br(&next);
        self.at(&other);
        self.skip_fast_idle(cx, count);
        self.br(&next);
        self.at(&next);
    }

    /// Spec 05 section 9: in fast mode, let the machine skip whole iterations of a polling
    /// period whose loads stay stable.
    fn skip_fast_idle(&mut self, cx: &Cx, count: usize) {
        let enabled = self.mload("i8", self.lay.fast_idle);
        let enabled = val!(self, "icmp ne i8 {enabled}, 0");
        let (skip, next) = (self.label("fast_idle"), self.label("looped"));
        self.br_if(&enabled, &skip, &next, UNLIKELY);
        self.at(&skip);
        if self.play.is_some() {
            self.play_flush_all();
        }
        let time = self.get("i64", "time");
        let executed = self.executed_at(&time);
        self.sync_region(&executed, "0");
        let pc = self.pc(cx.off);
        self.mstore("i32", &pc, self.lay.pc);
        let (total, id, index) = (cx.total, self.id, cx.index);
        let deadline = self.deadline();
        ins!(
            self,
            "call void @pprt_skip_fast_idle(ptr %m, i64 {deadline}, i32 {total}, ptr %idle_eas, ptr @f{id}.idle{index}.widths, i32 {count})"
        );
        self.reload_clock();
        self.at(&next);
    }

    /// Take the clock and limits from the machine after an idle skip, with the interval zero.
    fn reload_clock(&mut self) {
        let time = self.mload("i64", self.lay.time);
        self.start_clock(&time, None);
        for (name, offset) in [
            ("fast_limit", self.lay.fast_limit),
            ("back_limit", self.lay.back_limit),
        ] {
            let limit = self.mload("i64", offset);
            self.set("i64", name, &limit);
        }
        self.update_limit();
    }

    /// The taken side of a branch that does not link.
    #[allow(clippy::too_many_arguments)]
    fn taken(
        &mut self,
        cx: &Cx,
        block: &RegionBlock,
        branch: Branch,
        link: Links,
        target: Option<&str>,
        next_time: &str,
    ) {
        let last_off = cx.off + (cx.total as u32 - 1) * 4;
        if let Some(internal) = block.branch_target.map(usize::from) {
            if internal > cx.index {
                self.finish(next_time);
                self.br(&format!("b{internal}"));
                return;
            }
            let Target::Relative(delta) = branch.target else {
                unreachable!("internal backward branch must be relative");
            };
            self.set("i64", "time", next_time);
            let back_limit = self.get("i64", "back_limit");
            let early = val!(self, "icmp ult i64 {next_time}, {back_limit}");
            let (again, service) = (self.label("again"), self.label("service"));
            self.br_if(&early, &again, &service, LIKELY);
            let idle = if internal == cx.index {
                analysis::idle_shape(&block.insns)
            } else {
                None
            };
            self.at(&again);
            if let Some(idle) = &idle {
                // Spec 05 section 5: commit the iteration, then let the machine advance
                // guest time over the iterations that cannot differ from it.
                let executed = self.executed_at(next_time);
                self.sync_region(&executed, "0");
                let target = self.pc(last_off.wrapping_add_signed(delta));
                self.mstore("i32", &target, self.lay.pc);
                self.skip_idle(idle, cx.total);
                self.reload_clock();
            } else {
                self.set("i64", "reset", next_time);
                if let Some(count) = self.polls[cx.index].as_ref().map(Vec::len) {
                    self.skip_polling_period(cx, count, next_time);
                }
                if link.idle_period != 0 {
                    self.skip_leaf_period(
                        link.idle_period,
                        last_off.wrapping_add_signed(delta),
                        next_time,
                    );
                }
            }
            self.br(&format!("b{internal}"));
            self.at(&service);
            if self.play.is_some() {
                self.play_flush_all();
            } else {
                self.store_pending();
            }
            let last = self.pc(last_off);
            let target = self.pc(last_off.wrapping_add_signed(delta));
            let executed = self.executed_at(next_time);
            let deadline = self.deadline();
            let resumed = val!(
                self,
                "call i32 @pprt_region_service_loop(ptr %m, i64 {deadline}, i32 {executed}, i32 {last}, i32 {target})"
            );
            let resumed = self.nonzero(&resumed);
            let (stay, leave) = (self.label("resumed"), self.label("stopped"));
            self.br_if(&resumed, &stay, &leave, "");
            self.at(&stay);
            if let Some(idle) = &idle {
                self.skip_idle(idle, cx.total);
            }
            self.resume(false, true);
            self.br(&format!("b{internal}"));
            self.at(&leave);
            self.ret("0");
            return;
        }
        let last = self.pc(last_off);
        let target = target.expect("a branch out of the region computes its target");
        self.finish(next_time);
        if matches!(branch.target, Target::Link) {
            self.set("i32", "exit_branch_pc", &last);
            self.set("i32", "exit_target", target);
            self.set("i32", "exit_link", "0");
            if self.play.is_none() {
                self.store_pending();
            }
            let nested = val!(self, "icmp ne i32 %depth, 0");
            self.br_if(&nested, "returned", "exit", "");
        } else {
            self.exit(&last, target, link.branch.unwrap_or(0));
        }
    }

    fn word_copy_chunk(&mut self, cx: &Cx, copy: analysis::WordCopyLoop, time: &str) {
        const COUNT: u32 = 8;
        const BYTES: u32 = COUNT * 4;
        let source = self.read(Reg::Gpr(copy.source));
        let destination = self.read(Reg::Gpr(copy.destination));
        let count = self.read(Reg::Ctr);
        let chunk_end = val!(self, "add i64 {time}, {}", u64::from(COUNT) * 3 * self.cost);
        let limit = self.get("i64", "limit");
        let early = val!(self, "icmp ult i64 {chunk_end}, {limit}");
        let repeat = val!(self, "icmp ugt i32 {count}, {COUNT}");
        let enough_time = val!(self, "and i1 {early}, {repeat}");

        let mask = self.get("i32", "mem_mask");
        // Read bit 0 certifies there are no pending copies. Bit 1 certifies stores,
        // including the absence of an active reservation.
        let bits = val!(self, "and i32 {mask}, 3");
        let mapped = val!(self, "icmp eq i32 {bits}, 3");
        let ready = val!(self, "and i1 {mapped}, {enough_time}");
        let lowest = if copy.stride > 0 {
            copy.stride
        } else {
            copy.stride * COUNT as i32
        };
        let mut offset = |address| {
            let low = val!(self, "add i32 {address}, {lowest}");
            let folded = val!(self, "and i32 {low}, {}", c32(0xbfff_ffff));
            val!(self, "sub i32 {folded}, {}", c32(0x8000_0000))
        };
        let src = offset(&source);
        let dst = offset(&destination);
        let addresses = val!(self, "or i32 {src}, {dst}");
        let misalignment = val!(self, "and i32 {addresses}, 3");
        let aligned = val!(self, "icmp eq i32 {misalignment}, 0");
        let src_inside = val!(self, "icmp ule i32 {src}, {}", 0x0180_0000 - BYTES);
        let dst_inside = val!(self, "icmp ule i32 {dst}, {}", 0x0180_0000 - BYTES);
        let inside = val!(self, "and i1 {src_inside}, {dst_inside}");
        let ram = val!(self, "and i1 {inside}, {aligned}");
        let eligible = val!(self, "and i1 {ram}, {ready}");
        let (watch, fast, fallback) = (
            self.label("copy_watch"),
            self.label("copy_chunk"),
            self.label("copy_iteration"),
        );
        self.br_if(&eligible, &watch, &fallback, "");
        self.at(&watch);
        let last = val!(self, "add i32 {dst}, {}", BYTES - 1);
        let watched = paired::watched(self, &dst, &last);
        let dsp = self.mload("i64", self.lay.dsp_dirty);
        let dirty = val!(self, "icmp ne i64 {dsp}, 0");
        let slow = val!(self, "or i1 {watched}, {dirty}");
        self.br_if(&slow, &fallback, &fast, UNLIKELY);
        self.at(&fast);

        let src = self.guest_pointer("%mem1", &src);
        let dst = self.guest_pointer("%mem1", &dst);
        let mut word = String::new();
        for n in 0..COUNT {
            let lane = if copy.stride > 0 { n } else { COUNT - 1 - n };
            let load = val!(self, "getelementptr inbounds i32, ptr {src}, i32 {lane}");
            let store = val!(self, "getelementptr inbounds i32, ptr {dst}, i32 {lane}");
            // Pass the bytes through in guest order. Overlapping ranges are legal.
            word = val!(self, "load i32, ptr {load}, align 4, {TBAA_GUEST}");
            ins!(self, "store i32 {word}, ptr {store}, align 4, {TBAA_GUEST}");
        }
        let count = val!(self, "sub i32 {count}, {COUNT}");
        let advance = copy.stride * COUNT as i32;
        let source = val!(self, "add i32 {source}, {advance}");
        let destination = val!(self, "add i32 {destination}, {advance}");
        let word = self.swap(4, &word);
        self.through = true;
        self.write(Reg::Gpr(copy.source), &source);
        self.write(Reg::Gpr(copy.destination), &destination);
        self.write(Reg::Gpr(copy.data), &word);
        self.write(Reg::Ctr, &count);
        self.through = false;
        self.finish(&chunk_end);
        self.set("i64", "reset", &chunk_end);
        self.br(&format!("b{}", cx.index));
        self.at(&fallback);
    }

    fn fast_block(
        &mut self,
        cx: &mut Cx,
        block: &RegionBlock,
        link: Links,
        leaf: Option<&[Instruction]>,
    ) {
        self.idle_ram = None;
        self.idle_ram_checks =
            link.idle_leaf || link.idle_period != 0 || self.polls[cx.index].is_some();
        self.idle_leaf_until = None;
        let total = cx.total;
        let time = self.get("i64", "time");
        if self.fast_float
            && let Some(copy) = analysis::word_copy_loop(block, cx.index)
        {
            self.word_copy_chunk(cx, copy, &time);
        }
        let next_time = val!(self, "add i64 {time}, {}", total as u64 * self.cost);
        cx.time = time;
        // Stop when late, or when a service point is due and the block takes the interval
        // to 2048. One comparison with the earlier limit decides whether either can hold.
        let limit = self.get("i64", "limit");
        let over = val!(self, "icmp uge i64 {next_time}, {limit}");
        let (check, go) = (self.label("check"), self.label("go"));
        self.br_if(&over, &check, &go, UNLIKELY);
        self.at(&check);
        let fast_limit = self.get("i64", "fast_limit");
        let late = val!(self, "icmp uge i64 {next_time}, {fast_limit}");
        let back_limit = self.get("i64", "back_limit");
        let due = val!(self, "icmp uge i64 {next_time}, {back_limit}");
        let interval = self.interval_at(&cx.time);
        let raw_interval = val!(self, "add i32 {interval}, {total}");
        let long = val!(self, "icmp uge i32 {raw_interval}, 2048");
        let service = val!(self, "and i1 {long}, {due}");
        let stop = val!(self, "or i1 {late}, {service}");
        self.abort_if(&stop, cx, 0);
        self.at(&go);
        if link.idle_period != 0 {
            let name = format!("idle_leaf_until{}", cx.index);
            self.idle_leaf_until = Some(self.get("i64", &name));
            self.set("i64", &name, "0");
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
        if self.play.is_some() {
            self.play_body(cx, &block.insns[..body_len]);
        } else {
            self.body(cx, &block.insns[..body_len]);
            self.commit();
            self.through = true;
        }

        let next_off = cx.off + total as u32 * 4;
        let last_off = next_off - 4;
        if let Some(branch) = tail_branch {
            if branch.link && matches!(branch.target, Target::Relative(4)) {
                let lr = self.pc(next_off);
                self.write(Reg::Lr, &lr);
                self.finish(&next_time);
                self.fall_out(cx, block, link);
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
                let (taken, skip) = (self.label("taken"), self.label("skip"));
                self.br_if(&condition, &taken, &skip, "");
                self.at(&taken);
                skip
            });
            if branch.link {
                let target = target.as_deref().expect("calls compute their target");
                self.call(cx, block, branch, link, target, &next_time, leaf);
            } else {
                if link.idle_leaf {
                    let start = if let Some(direct) = self.idle_ram.clone() {
                        val!(self, "select i1 {direct}, i64 {}, i64 -1", cx.time)
                    } else {
                        cx.time.clone()
                    };
                    self.mstore("i64", &start, self.lay.idle_leaf_start);
                }
                self.taken(cx, block, branch, link, target.as_deref(), &next_time);
            }
            if let Some(skip) = skip {
                self.at(&skip);
                self.finish(&next_time);
                self.fall_out(cx, block, link);
            }
        } else if let Some(reg) = tail_mtmsr {
            let value = self.read(Reg::Gpr(reg));
            let msr = val!(self, "and i32 {value}, {}", c32(MSR_MASK));
            let old = self.mload("i32", self.lay.msr);
            let changed = val!(self, "icmp ne i32 {msr}, {old}");
            let executed = self.executed_at(&next_time);
            let done = val!(
                self,
                "call i32 @pprt_mtmsr_ee(ptr %m, i32 {executed}, i32 {msr})"
            );
            let refused = val!(self, "icmp eq i32 {done}, 0");
            self.abort_if(&refused, cx, body_len);
            self.finish(&next_time);
            let reset = self.get("i64", "reset");
            let reset = val!(self, "select i1 {changed}, i64 {next_time}, i64 {reset}");
            self.set("i64", "reset", &reset);
            let new_limit = self.mload("i64", self.lay.back_limit);
            let old_limit = self.get("i64", "back_limit");
            let limit = val!(
                self,
                "select i1 {changed}, i64 {new_limit}, i64 {old_limit}"
            );
            self.set("i64", "back_limit", &limit);
            self.update_limit();
            if self.play.is_some() {
                self.play_refresh_fp_ok();
            }
            self.fall_out(cx, block, link);
        } else {
            self.finish(&next_time);
            self.fall_out(cx, block, link);
        }
    }
}

/// The compact arithmetic entry for an instruction and the registers it takes after `dst`.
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
    let precision = match precision {
        Double => "f64",
        Single => "f32",
        Pair => "ps",
    };
    let name = format!("{stem}_{precision}{}", if dead { "_dead" } else { "" });
    debug_assert!(
        COMPACT_FLOAT
            .iter()
            .any(|&(entry, arity)| entry == name && arity == operands.len()),
        "{name} is not a runtime entry"
    );
    Some((name, operands))
}

/// Resolve a guest link-register or count-register call using the active runtime
/// binding. Entry zero has the direct ABI's base PC; other entries use dispatch.
///
/// Also `alchemii_play_resume`, which maps a dispatch id that `pprt_play_rfi` or the driver
/// returned to the direct function of its region and that function's base PC, for any of
/// its blocks: `{ null, 0 }` when the region has no direct function. A region with a block
/// that takes library options is entered at its first block alone, and only if that is not
/// such a block: dispatch offers those to the runtime's routine first. `alchemii_play_call`,
/// for looked-up calls and transfers, enters such a first block too, as linked ones do.
///
/// Also the driver every direct function's trampoline calls (`play_direct::play_drive`).
pub(super) fn play_indirect_table(
    compiled: &[&CompiledRegion],
    summaries: &[super::summary::FuncSummary],
    links: &[Vec<Links>],
    lay: &Layout,
    play: PlayConfig,
) -> String {
    let mut module = String::from("declare i32 @pprt_dispatch_next_id(ptr, i32)\n");
    let mut entries = vec!["ptr null".to_owned()];
    for (i, summary) in summaries.iter().enumerate() {
        // Also a library entry, as in `alchemii_play_call`.
        if summary.direct_callable {
            let symbol = play_direct::play_symbol(i + 1);
            writeln!(module, "declare i32 {symbol}(ptr, i32, i32, i32, i32, i32)")
                .expect("writing to a String cannot fail");
            entries.push(format!("ptr {symbol}"));
        } else {
            entries.push("ptr null".to_owned());
        }
    }
    let count = entries.len();
    let entries = entries.join(", ");
    writeln!(
        module,
        "@targets = private constant [{count} x ptr] [{entries}]
define hidden ptr @alchemii_play_indirect(ptr %m, i32 %target) nounwind {{
start:
  %id = call i32 @pprt_dispatch_next_id(ptr %m, i32 %target)
  %region = lshr i32 %id, {bits}
  %block = and i32 %id, {mask}
  %first = icmp eq i32 %block, 0
  %known = icmp ult i32 %region, {count}
  %eligible = and i1 %first, %known
  br i1 %eligible, label %lookup, label %miss
lookup:
  %slot = getelementptr inbounds [{count} x ptr], ptr @targets, i32 0, i32 %region
  %function = load ptr, ptr %slot
  ret ptr %function
miss:
  ret ptr null
}}",
        bits = PLAY_REGION_BLOCK_BITS,
        mask = (1 << PLAY_REGION_BLOCK_BITS) - 1
    )
    .expect("writing to a String cannot fail");
    module.push_str(&play_resume_table(compiled, summaries, links));
    module.push_str(&play_direct::play_drive(lay, play));
    module
}

/// `alchemii_play_resume`, `alchemii_play_call` and their tables, for `play_indirect_table`.
fn play_resume_table(
    compiled: &[&CompiledRegion],
    summaries: &[super::summary::FuncSummary],
    links: &[Vec<Links>],
) -> String {
    let mut module = String::new();
    let mut functions = vec!["ptr null".to_owned()];
    let mut offsets = vec!["ptr null".to_owned()];
    let mut lengths = vec!["i32 0".to_owned()];
    let mut call_lengths = lengths.clone();
    for (i, summary) in summaries.iter().enumerate() {
        let region = compiled[i];
        if summary.direct_callable {
            let enterable = if super::summary::enters_blocks(&links[i]) {
                region.blocks.len()
            } else {
                1
            };
            let blocks: Vec<_> = region.blocks[..enterable]
                .iter()
                .map(|block| format!("i32 {}", block.offset))
                .collect();
            writeln!(
                module,
                "@resume.offsets{i} = private unnamed_addr constant [{} x i32] [{}]",
                blocks.len(),
                blocks.join(", ")
            )
            .expect("writing to a String cannot fail");
            functions.push(format!("ptr {}", play_direct::play_symbol(i + 1)));
            offsets.push(format!("ptr @resume.offsets{i}"));
            call_lengths.push(format!("i32 {}", blocks.len()));
            let library = links[i][0].library_options != 0;
            lengths.push(format!("i32 {}", if library { 0 } else { blocks.len() }));
        } else {
            functions.push("ptr null".to_owned());
            offsets.push("ptr null".to_owned());
            lengths.push("i32 0".to_owned());
            call_lengths.push("i32 0".to_owned());
        }
    }
    let count = functions.len();
    writeln!(
        module,
        "@resume.functions = private constant [{count} x ptr] [{}]
@resume.offsets = private constant [{count} x ptr] [{}]",
        functions.join(", "),
        offsets.join(", "),
    )
    .expect("writing to a String cannot fail");
    for (name, lengths) in [("resume", lengths), ("call", call_lengths)] {
        writeln!(
            module,
            "@{name}.blocks = private constant [{count} x i32] [{}]
define hidden {{ ptr, i32 }} @alchemii_play_{name}(i32 %id, i32 %target) nounwind {{
start:
  %region = lshr i32 %id, {bits}
  %block = and i32 %id, {mask}
  %known = icmp ult i32 %region, {count}
  br i1 %known, label %in_range, label %miss
in_range:
  %length_slot = getelementptr inbounds [{count} x i32], ptr @{name}.blocks, i32 0, i32 %region
  %length = load i32, ptr %length_slot
  %inside = icmp ult i32 %block, %length
  br i1 %inside, label %lookup, label %miss
lookup:
  %function_slot = getelementptr inbounds [{count} x ptr], ptr @resume.functions, i32 0, i32 %region
  %function = load ptr, ptr %function_slot
  %offsets_slot = getelementptr inbounds [{count} x ptr], ptr @resume.offsets, i32 0, i32 %region
  %offsets = load ptr, ptr %offsets_slot
  %offset_slot = getelementptr inbounds i32, ptr %offsets, i32 %block
  %offset = load i32, ptr %offset_slot
  %base = sub i32 %target, %offset
  %with_function = insertvalue {{ ptr, i32 }} poison, ptr %function, 0
  %found = insertvalue {{ ptr, i32 }} %with_function, i32 %base, 1
  ret {{ ptr, i32 }} %found
miss:
  ret {{ ptr, i32 }} {{ ptr null, i32 0 }}
}}",
            lengths.join(", "),
            bits = PLAY_REGION_BLOCK_BITS,
            mask = (1 << PLAY_REGION_BLOCK_BITS) - 1
        )
        .expect("writing to a String cannot fail");
    }
    module
}

/// A region function's symbol. Host profiles name regions by it, in the form a Rust module
/// path would take (`alchemii_shard3::f12`).
fn symbol(shard: usize, id: usize) -> String {
    format!("@\"alchemii_shard{shard}::f{id}\"")
}

#[allow(clippy::too_many_arguments)]
fn write_region(
    out: &mut String,
    shard: usize,
    id: usize,
    region: &CompiledRegion,
    links: &[Links],
    leaves: &[Option<&[Instruction]>],
    cost: u64,
    wii: bool,
    fast_float: bool,
    play: Option<PlayConfig>,
    lay: &Layout,
) {
    let locals = RegionLocals::analyze(region);
    let fpr_plan = if play.is_some() {
        play::FprPlan::analyze(region)
    } else {
        play::FprPlan::default()
    };
    let has_device = region
        .blocks
        .iter()
        .filter(|block| block.fast)
        .any(|block| {
            block.insns.iter().any(
                |ins| matches!(ins.op, Op::Memory(op) if analysis::can_exit_for_device_access(op)),
            )
        });
    let polls: Vec<_> = region
        .blocks
        .iter()
        .enumerate()
        .map(|(index, block)| {
            if block.fast
                && block.branch_target.map(usize::from) == Some(index)
                && analysis::idle_shape(&block.insns).is_none()
            {
                analysis::fast_idle_loop(&block.insns)
            } else {
                None
            }
        })
        .collect();
    for (index, loads) in polls.iter().enumerate() {
        let Some(loads) = loads else { continue };
        for (name, values) in [
            (
                "widths",
                loads.iter().map(|&(_, width)| width).collect::<Vec<_>>(),
            ),
            ("sites", loads.iter().map(|&(site, _)| site as u8).collect()),
        ] {
            let mut bytes: Vec<_> = values.iter().map(|value| format!("i8 {value}")).collect();
            bytes.resize(IDLE_POLLS, "i8 0".into());
            writeln!(
                out,
                "@f{id}.idle{index}.{name} = private unnamed_addr constant [{IDLE_POLLS} x i8] [{}]",
                bytes.join(", ")
            )
            .expect("writing to a string cannot fail");
        }
    }
    let blocks = region.blocks.len();
    if blocks > 1 {
        let offsets: Vec<_> = region
            .blocks
            .iter()
            .map(|block| format!("i32 {}", block.offset))
            .collect();
        writeln!(
            out,
            "@f{id}.offsets = private unnamed_addr constant [{blocks} x i32] [{}]",
            offsets.join(", ")
        )
        .expect("writing to a string cannot fail");
    }
    writeln!(
        out,
        "define internal i32 {}(ptr noalias noundef nonnull %m, i32 noundef %entry, i64 noundef %deadline, i32 noundef %depth) #0 {{\nstart:",
        symbol(shard, id)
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
        fast_float,
        play,
        direct_play: false,
        compact: false,
        summaries: &[],
        fpr_plan,
        has_device,
        id,
        shard,
        polls,
        block: 0,
        idle_ram: None,
        idle_ram_checks: false,
        idle_leaf_until: None,
        pending: 0,
        through: false,
        precise: Precise::default(),
        copy_loops: Vec::new(),
    };
    if f.polls.iter().any(Option::is_some) {
        ins!(f, "%idle_eas = alloca [{IDLE_POLLS} x i32]");
    }
    for (index, link) in links.iter().enumerate() {
        if link.idle_period != 0 {
            ins!(f, "%idle_leaf_until{index} = alloca i64");
            f.set("i64", &format!("idle_leaf_until{index}"), "0");
        }
    }
    for (reg, _, used, _) in f.registers() {
        if used {
            let (_, name, _) = f.slot(reg);
            ins!(f, "%{name} = alloca i32");
        }
    }
    if f.play.is_some() {
        f.play_allocas();
    }
    for (ty, name) in [
        ("i64", "time"),
        ("i64", "time0"),
        ("i64", "reset"),
        ("i64", "limit"),
        ("i64", "fast_limit"),
        ("i64", "back_limit"),
        ("i32", "mem_mask"),
        ("i64", "scratch"),
        ("i32", "exit_branch_pc"),
        ("i32", "exit_target"),
        ("i32", "exit_link"),
        ("i32", "abort_pc"),
        ("i32", "abort_info"),
        ("i32", "device_exit"),
    ] {
        ins!(f, "%{name} = alloca {ty}");
    }
    let pc = f.mload("i32", lay.pc);
    if blocks == 1 {
        ins!(f, "%base_pc = add i32 {pc}, 0");
    } else {
        let valid = val!(f, "icmp ult i32 %entry, {blocks}");
        f.br_if(&valid, "known", "nothing", LIKELY);
        f.at("known");
        let index = val!(f, "zext i32 %entry to i64");
        let offset = val!(
            f,
            "getelementptr inbounds [{blocks} x i32], ptr @f{id}.offsets, i64 0, i64 {index}"
        );
        let offset = val!(f, "load i32, ptr {offset}");
        ins!(f, "%base_pc = sub i32 {pc}, {offset}");
    }
    let check = f.mload("i8", lay.entry_check_needed);
    let check = val!(f, "icmp ne i8 {check}, 0");
    f.br_if(&check, "verify", "enter", UNLIKELY);
    f.at("verify");
    let end = f.pc(region.span_bytes.saturating_sub(4));
    let valid = val!(
        f,
        "call i32 @pprt_verify_region_entry(ptr %m, i32 %base_pc, i32 {end}, i32 {id}, i32 %entry)"
    );
    let valid = f.nonzero(&valid);
    f.br_if(&valid, "enter", "refused", "");
    f.at("refused");
    ins!(f, "call void @pprt_boundary_step(ptr %m, i64 %deadline)");
    f.ret("0");
    f.at("enter");
    let library_blocks = |option: u8| {
        links.iter().enumerate().fold(0u64, |mask, (slot, link)| {
            mask | (u64::from(link.library_options & option != 0) << slot)
        })
    };
    // Whether `option` is on and this is one of the blocks in `mask`.
    let library_selected = |f: &mut Func, options: &str, option: u8, mask: u64| {
        let active = val!(f, "and i8 {options}, {option}");
        let active = val!(f, "icmp ne i8 {active}, 0");
        if blocks == 1 {
            active
        } else if blocks > 32 {
            let slot = val!(f, "zext i32 %entry to i64");
            let bit = val!(f, "shl i64 1, {slot}");
            let hit = val!(f, "and i64 {bit}, {mask}");
            let hit = val!(f, "icmp ne i64 {hit}, 0");
            val!(f, "and i1 {active}, {hit}")
        } else {
            let bit = val!(f, "shl i32 1, %entry");
            let hit = val!(f, "and i32 {bit}, {}", c32(mask as u32));
            let hit = f.nonzero(&hit);
            val!(f, "and i1 {active}, {hit}")
        }
    };
    let looks = library_blocks(alchemii_runtime::LIBRARY_LOOKS);
    if looks != 0 {
        // The runtime only reads the arguments, so it is asked however the block is entered.
        let options = f.mload("i8", lay.library_options);
        let selected = library_selected(&mut f, &options, alchemii_runtime::LIBRARY_LOOKS, looks);
        f.br_if(&selected, "library.look", "library.looked", UNLIKELY);
        f.at("library.look");
        let ran = val!(f, "call i32 @pprt_try_library_entry(ptr %m, i64 %deadline)");
        let ran = f.nonzero(&ran);
        f.br_if(&ran, "nothing", "library.looked", "");
        f.at("library.looked");
    }
    let library_masks = [
        alchemii_runtime::RESERVED_ENTRY,
        alchemii_runtime::LIBRARY_MEMORY,
    ]
    .map(|option| (option, library_blocks(option)));
    if library_masks.iter().any(|&(_, mask)| mask != 0) {
        // Only blocks selected by structural analysis can reach the runtime hook.
        let options = f.mload("i8", lay.library_options);
        let mut ready = "false".to_owned();
        let mut selected_options = Vec::new();
        for (option, mask) in library_masks {
            if mask == 0 {
                continue;
            }
            let selected = library_selected(&mut f, &options, option, mask);
            ready = val!(f, "or i1 {ready}, {selected}");
            selected_options.push((option, selected));
        }
        let called = val!(f, "icmp ne i32 %depth, 0");
        let check = val!(f, "and i1 {called}, {ready}");
        f.br_if(&check, "library", "body", UNLIKELY);
        f.at("library");
        let mut enough = "false".to_owned();
        for (option, selected) in selected_options {
            let register = if option == alchemii_runtime::RESERVED_ENTRY {
                4
            } else {
                5
            };
            let amount = f.mload("i32", lay.gpr + 4 * register);
            let guard = val!(
                f,
                "icmp uge i32 {amount}, {}",
                alchemii_runtime::LIBRARY_MIN_ARGUMENT
            );
            let worthwhile = val!(f, "and i1 {selected}, {guard}");
            enough = val!(f, "or i1 {enough}, {worthwhile}");
        }
        f.br_if(&enough, "library.try", "library.short", "");
        f.at("library.short");
        let count = f.mload("i64", lay.library_short_calls);
        let next = val!(f, "add i64 {count}, 1");
        f.mstore("i64", &next, lay.library_short_calls);
        f.br("body");
        f.at("library.try");
        let ran = val!(f, "call i32 @pprt_try_library_entry(ptr %m, i64 %deadline)");
        let ran = f.nonzero(&ran);
        f.br_if(&ran, "nothing", "body", "");
        f.at("body");
    }
    let time = f.mload("i64", lay.time);
    let interval = f.mload("i16", lay.interval);
    let interval = val!(f, "zext i16 {interval} to i64");
    f.start_clock(&time, Some(&interval));
    f.load_limits();
    // `Machine::call_guard`, read once at entry.
    let epoch = f.mload("i64", lay.call_epoch);
    let msr = f.mload("i32", lay.msr);
    let translated = val!(f, "lshr i32 {msr}, 5");
    let translated = val!(f, "and i32 {translated}, 1");
    let user = val!(f, "lshr i32 {msr}, 13");
    let user = val!(f, "and i32 {user}, 2");
    let mode = val!(f, "or i32 {translated}, {user}");
    let mode = val!(f, "zext i32 {mode} to i64");
    ins!(f, "%guard = or i64 {epoch}, {mode}");
    let mem1 = f.mload("i64", lay.mem1);
    ins!(f, "%mem1 = inttoptr i64 {mem1} to ptr");
    let mem2 = f.mload("i64", lay.mem2);
    ins!(f, "%mem2 = inttoptr i64 {mem2} to ptr");
    if f.play.is_some() {
        f.play_load_pointers();
    }
    f.reload();
    for name in [
        "exit_branch_pc",
        "exit_target",
        "exit_link",
        "abort_pc",
        "abort_info",
        "device_exit",
    ] {
        f.set("i32", name, "0");
    }
    if blocks == 1 {
        f.br("b0");
    } else {
        let cases: String = (0..blocks)
            .map(|block| format!(" i32 {block}, label %b{block}"))
            .collect();
        ins!(f, "switch i32 %entry, label %nothing [{cases} ]");
        f.open = false;
    }

    for (index, block) in region.blocks.iter().enumerate() {
        f.block = index;
        debug_assert_eq!(f.pending, 0, "every path into a block stores its locals");
        f.through = false;
        f.at(&format!("b{index}"));
        let mut cx = Cx {
            index,
            off: block.offset,
            total: block.insns.len(),
            time: String::new(),
        };
        if analysis::uses_block_body(block) {
            f.fast_block(&mut cx, block, links[index], leaves[index]);
        } else if let Some((kind, address)) = analysis::inline_cache(block) {
            f.cache_block(&cx, block, links[index], kind, address);
        } else {
            f.slow_block(&cx, block);
        }
        if f.open {
            match block.fallthrough_target {
                Some(next) => f.br(&format!("b{next}")),
                None => f.br("nothing"),
            }
        }
    }

    f.at("abort");
    if f.play.is_some() {
        f.play_flush_all();
    }
    let (executed, interval) = f.clock();
    let abort_pc = f.get("i32", "abort_pc");
    let abort_info = f.get("i32", "abort_info");
    if f.has_device {
        let device = f.get("i32", "device_exit");
        let device = f.nonzero(&device);
        f.br_if(&device, "device", "retry", "");
        f.at("device");
        let done = val!(f, "and i32 {abort_info}, 65535");
        let before = val!(f, "sub i32 {done}, 1");
        let bytes = val!(f, "shl i32 {before}, 2");
        let pc = val!(f, "add i32 {abort_pc}, {bytes}");
        let total = val!(f, "lshr i32 {abort_info}, 16");
        let remaining = val!(f, "sub i32 {total}, {done}");
        let executed = val!(f, "add i32 {executed}, {before}");
        let interval = val!(f, "add i32 {interval}, {before}");
        ins!(
            f,
            "call void @pprt_region_device_tail(ptr %m, i64 %deadline, i32 {executed}, i32 {interval}, i32 {pc}, i32 {remaining})"
        );
        f.ret("0");
        f.at("retry");
    }
    let idle: Vec<_> = f
        .polls
        .iter()
        .enumerate()
        .filter_map(|(index, loads)| Some((index, loads.as_ref()?.len())))
        .collect();
    if !idle.is_empty() {
        // A polling period that aborted goes through the boundary path, which may still
        // skip it (`Machine::region_abort_idle`).
        let enabled = f.mload("i8", lay.fast_idle);
        let enabled = val!(f, "icmp ne i8 {enabled}, 0");
        f.br_if(&enabled, "abort.idle", "abort.plain", UNLIKELY);
        f.at("abort.idle");
        let offset = val!(f, "sub i32 {abort_pc}, %base_pc");
        let cases: String = idle
            .iter()
            .map(|&(index, _)| {
                format!(
                    " i32 {}, label %abort.idle{index}",
                    region.blocks[index].offset
                )
            })
            .collect();
        ins!(f, "switch i32 {offset}, label %abort.plain [{cases} ]");
        f.open = false;
        for &(index, count) in &idle {
            f.at(&format!("abort.idle{index}"));
            let next = val!(
                f,
                "call i32 @pprt_region_abort_idle(ptr %m, i64 %deadline, i32 {executed}, i32 {interval}, i32 {abort_pc}, i32 {abort_info}, i32 %depth, ptr %idle_eas, ptr @f{id}.idle{index}.widths, ptr @f{id}.idle{index}.sites, i32 {count})"
            );
            f.ret(&next);
        }
        f.at("abort.plain");
    }
    let next = val!(
        f,
        "call i32 @pprt_region_abort(ptr %m, i64 %deadline, i32 {executed}, i32 {interval}, i32 {abort_pc}, i32 {abort_info}, i32 %depth)"
    );
    f.ret(&next);

    f.at("exit");
    if f.play.is_some() {
        f.play_flush_all();
    }
    let (executed, interval) = f.clock();
    let branch_pc = f.get("i32", "exit_branch_pc");
    let target = f.get("i32", "exit_target");
    let link = f.get("i32", "exit_link");
    let back_limit = f.get("i64", "back_limit");
    let next = val!(
        f,
        "call i32 @pprt_region_exit_branch(ptr %m, i64 %deadline, i32 {executed}, i32 {interval}, i32 {branch_pc}, i32 {target}, i32 {link}, i64 {back_limit})"
    );
    f.ret(&next);

    // A return inside a host call chain: the caller checks the guest PC.
    f.at("returned");
    if f.play.is_some() {
        f.play_flush_all();
    }
    let (executed, interval) = f.clock();
    let branch_pc = f.get("i32", "exit_branch_pc");
    let target = f.get("i32", "exit_target");
    f.mstore("i32", &target, lay.pc);
    let backward = val!(f, "icmp ule i32 {target}, {branch_pc}");
    f.br_if(&backward, "returned.back", "returned.forward", "");
    f.at("returned.back");
    f.sync_region(&executed, "0");
    let time = f.get("i64", "time");
    let back_limit = f.get("i64", "back_limit");
    let due = val!(f, "icmp uge i64 {time}, {back_limit}");
    f.br_if(&due, "returned.service", "nothing", UNLIKELY);
    f.at("returned.service");
    ins!(
        f,
        "call void @pprt_region_service_return(ptr %m, i64 %deadline)"
    );
    f.ret("0");
    f.at("returned.forward");
    f.sync_region(&executed, &interval);
    f.ret("0");

    f.at("nothing");
    f.ret("0");
    out.push_str(&f.text);
    out.push_str("}\n\n");
}

/// One shard: its regions, and the table of them that the generated crate reads.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn shard(
    index: usize,
    range: std::ops::Range<usize>,
    compiled: &[&CompiledRegion],
    links: &[Vec<Links>],
    summaries: &[super::summary::FuncSummary],
    cost: u64,
    wii: bool,
    fast_float: bool,
    play: Option<PlayConfig>,
    lay: &Layout,
) -> String {
    shard_with_copies(
        index,
        range,
        compiled,
        links,
        summaries,
        cost,
        wii,
        fast_float,
        play,
        lay,
        &std::collections::BTreeMap::new(),
        &[],
    )
}

/// The cross-shard callees of `range` that callers inline (`play_direct::inline_leaf`).
fn inlined_extern_callees(
    range: &std::ops::Range<usize>,
    links: &[Vec<Links>],
    summaries: &[super::summary::FuncSummary],
) -> std::collections::BTreeSet<usize> {
    let mut callees = std::collections::BTreeSet::new();
    for i in range.clone() {
        if !summaries.get(i).is_some_and(|s| s.direct_callable) {
            continue;
        }
        for link in &links[i] {
            for id in [link.branch, link.fallthrough].into_iter().flatten() {
                let callee = ((id >> PLAY_REGION_BLOCK_BITS) - 1) as usize;
                if !range.contains(&callee)
                    && summaries.get(callee).is_some_and(play_direct::inline_leaf)
                {
                    callees.insert(callee);
                }
            }
        }
    }
    callees
}

/// `available_externally` copies of the Play v2 leaves that shards inline from other shards,
/// by region index. Emitting a copy leaves the build statistics as they were: the region's
/// own shard counts it.
#[allow(clippy::too_many_arguments)]
pub(super) fn play_leaf_copies(
    ranges: &[std::ops::Range<usize>],
    compiled: &[&CompiledRegion],
    links: &[Vec<Links>],
    summaries: &[super::summary::FuncSummary],
    cost: u64,
    wii: bool,
    play: PlayConfig,
    lay: &Layout,
    tiers: &[Tier],
) -> std::collections::BTreeMap<usize, String> {
    // Compact functions are never inlined into their callers.
    let wanted: std::collections::BTreeSet<usize> = ranges
        .iter()
        .flat_map(|range| inlined_extern_callees(range, links, summaries))
        .filter(|&callee| tier_of(tiers, callee) == Tier::Full)
        .collect();
    let mut copies = std::collections::BTreeMap::new();
    for callee in wanted {
        let mut text = String::new();
        play_direct::write_direct_play_region(
            &mut text,
            0,
            callee + 1,
            compiled[callee],
            &links[callee],
            summaries,
            cost,
            wii,
            play,
            lay,
            true,
            false,
        );
        copies.insert(callee, text);
    }
    copies
}

/// `shard` with `available_externally` copies (`play_leaf_copies`) of the inlined leaves
/// this shard calls in other shards, in place of their declarations.
#[allow(clippy::too_many_arguments)]
pub(super) fn shard_with_copies(
    index: usize,
    range: std::ops::Range<usize>,
    compiled: &[&CompiledRegion],
    links: &[Vec<Links>],
    summaries: &[super::summary::FuncSummary],
    cost: u64,
    wii: bool,
    fast_float: bool,
    play: Option<PlayConfig>,
    lay: &Layout,
    copies: &std::collections::BTreeMap<usize, String>,
    tiers: &[Tier],
) -> String {
    let mut out = String::from(PRELUDE);
    let any_compact = range.clone().any(|i| tier_of(tiers, i) == Tier::Compact);
    let mut copied = String::new();
    if play.is_some() {
        out.push_str(paired::WIDEN_PAIR);
        out.push_str("declare i1 @llvm.vector.reduce.and.v2i1(<2 x i1>)\n");
        out.push_str(play::prelude());
        out.push_str(play_direct::PRELUDE);
        if any_compact {
            out.push_str(compact::DECLARATIONS);
        }
        // Declare cross-shard direct-callable Play callees referenced by this shard.
        let mut extern_callees = std::collections::BTreeSet::new();
        for i in range.clone() {
            if !summaries.get(i).is_some_and(|s| s.direct_callable) {
                continue;
            }
            for link in &links[i] {
                for id in [link.branch, link.fallthrough].into_iter().flatten() {
                    let callee = ((id >> PLAY_REGION_BLOCK_BITS) - 1) as usize;
                    if !range.contains(&callee)
                        && summaries.get(callee).is_some_and(|s| s.direct_callable)
                    {
                        extern_callees.insert(callee + 1);
                    }
                }
            }
        }
        for callee_id in extern_callees {
            if let Some(copy) = copies.get(&(callee_id - 1)) {
                play_direct::count_leaf_copy();
                copied.push_str(copy);
                continue;
            }
            writeln!(
                out,
                "declare i32 {}(ptr, i32, i32, i32, i32, i32) #0",
                play_direct::play_symbol(callee_id)
            )
            .expect("writing to a string cannot fail");
        }
    } else if fast_float {
        out.push_str(paired::DECLARATIONS);
        out.push_str(paired::WIDEN_PAIR);
        out.push_str(
            "declare double @llvm.fma.f64(double, double, double)\n\
             declare <2 x double> @llvm.fma.v2f64(<2 x double>, <2 x double>, <2 x double>)\n\
             declare double @llvm.fabs.f64(double)\n\
             declare <2 x double> @llvm.fabs.v2f64(<2 x double>)\n\
             declare i1 @llvm.vector.reduce.or.v2i1(<2 x i1>)\n\
             declare void @pprt_count_exact_float(ptr, i32)\n",
        );
    }
    for &(name, arity) in COMPACT_FLOAT {
        writeln!(
            out,
            "declare i32 @pprt_f_{name}(ptr, i32{}) #0",
            ", i32".repeat(arity)
        )
        .expect("writing to a string cannot fail");
        if fast_float && play.is_none() {
            writeln!(
                out,
                "declare i32 @pprt_f_counted_{name}(ptr, i32{}) #0",
                ", i32".repeat(arity)
            )
            .expect("writing to a string cannot fail");
        }
    }
    out.push('\n');
    let table: Vec<_> = range
        .clone()
        .map(|i| format!("ptr {}", symbol(index, i + 1)))
        .collect();
    writeln!(
        out,
        "@alchemii_shard{index}_regions = constant [{} x ptr] [{}]\n",
        table.len(),
        table.join(", ")
    )
    .expect("writing to a string cannot fail");
    for i in range {
        let tier = tier_of(tiers, i);
        if let Some(cfg) = play
            && summaries.get(i).is_some_and(|s| s.direct_callable)
        {
            play_direct::write_direct_play_region(
                &mut out,
                index,
                i + 1,
                compiled[i],
                &links[i],
                summaries,
                cost,
                wii,
                cfg,
                lay,
                false,
                tier == Tier::Compact,
            );
            continue;
        }
        let leaves: Vec<_> = compiled[i].blocks.iter().zip(&links[i]).map(|(block, link)| {
            if !fast_float || !link.same_shard || link.idle_call || block.fallthrough_target.is_none() {
                return None;
            }
            if !matches!(block.insns.last()?.op, Op::Branch(Branch { link: true, target: Target::Relative(delta), .. }) if delta > 4) {
                return None;
            }
            let target = link.branch?;
            let bits = region_bits(play.is_some());
            if target & ((1 << bits) - 1) != 0 || target < (1 << bits) {
                return None;
            }
            let callee = ((target >> bits) - 1) as usize;
            if links[callee].first()?.library_options != 0 {
                return None;
            }
            analysis::inline_integer_leaf(compiled[callee])
        }).collect();
        write_region(
            &mut out,
            index,
            i + 1,
            compiled[i],
            &links[i],
            &leaves,
            cost,
            wii,
            fast_float,
            play,
            lay,
        );
    }
    out.push_str(&copied);
    if let Some(cfg) = play
        && [false, true]
            .iter()
            .any(|&store| out.contains(&format!("@{}", psq::name(store, false))))
    {
        out.push_str(&psq::functions(lay, cfg, wii));
    }
    out.push_str(EPILOGUE);
    if play.is_some() {
        out.push_str("attributes #3 = { inlinehint nounwind }\n");
        if any_compact {
            out.push_str(compact::ATTRIBUTES);
        }
    }
    out
}

/// The declarations every Play shard starts with, and the driver's.
#[cfg(test)]
pub(super) fn play_declarations() -> String {
    let lay = alchemii_runtime::region_abi::layout();
    let play_lay = alchemii_runtime::region_abi::play_layout();
    let play = PlayConfig { play_lay };
    let shard = shard(0, 0..0, &[], &[], &[], 1, false, true, Some(play), &lay);
    let driver = play_direct::play_drive(&lay, play);
    shard + &driver + &play_indirect_table(&[], &[], &[], &lay, play)
}
