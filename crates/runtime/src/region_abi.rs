//! The interface between the runtime and translated regions, which stage 4 emits as LLVM IR
//! (spec 01 section 5).
//!
//! Two parts. `Layout` gives the byte offsets of the machine state that emitted IR reads and
//! writes directly. Those fields lead `Machine`, which is `#[repr(C)]`, and hold only
//! fixed-size integers, so the offsets do not depend on the target; the generated crate
//! still carries the offsets its IR was built with, and `check` refuses to run when they
//! differ from this build of the runtime. The `pprt_*` functions are the out-of-line calls:
//! every argument is a pointer, `u32` or `u64`, and booleans travel as `u32`, so no
//! target-specific extension rules apply.

use crate::{
    Machine, RegionFn, RegionStore,
    memory::{
        CACHE_INVALIDATE, CACHE_PROBE, CACHE_ZERO, CHECKED_READ1, CHECKED_READ2, FIFO_MAPPED,
    },
    ppc,
};
use ppc::{Cpu, Float, FloatOp, Op};
use std::mem::offset_of;

macro_rules! layout {
    ($($name:ident,)+) => {
        /// Byte offsets from the start of `Machine`, and constants the emitter needs.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct Layout { $(pub $name: u32,)+ }

        impl Layout {
            pub const NAMES: &[&str] = &[$(stringify!($name),)+];

            pub fn values(&self) -> Vec<u32> {
                vec![$(self.$name,)+]
            }
        }
    };
}

layout! {
    cpu, gpr, fpr, pc, cr, lr, ctr, xer, fpscr, msr, spr,
    time, translated, pending_clock_cycles, interval, fast_limit, back_limit,
    entry_check_needed, call_epoch, idle_leaf_start, fast_mem_mask, fast_idle, fifo_mapped,
    checked_read1, checked_read2, mem2_fast_len, copy_line_shift, mem1_copy_lines,
    mem1, mem2, dsp_dirty, watched1, watched2, copy_lines,
    dbat_cache, cache_probe, cache_invalidate, cache_zero, library_options, library_short_calls,
}

/// The buffers emitted IR addresses, as integers so the slots are eight bytes on every
/// target. `dsp_dirty` is zero while no DSP worker tracks dirty pages; the watched sets
/// point at their first word.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Pointers {
    pub mem1: u64,
    pub mem2: u64,
    pub dsp_dirty: u64,
    pub watched1: u64,
    pub watched2: u64,
    pub copy_lines: u64,
    pub dbat_cache: u64,
}

/// Origin of a nested v2 call that returned control to dispatch. Propagating an
/// already-recorded unwind through additional callers does not increment a counter.
#[cfg(feature = "play-layout")]
#[derive(Copy, Clone, Debug)]
#[repr(u32)]
pub enum PlayUnwind {
    RegionCapacity,
    ExternalBranch,
    ExternalFallthrough,
    IndirectCall,
    IneligibleCallee,
    CallGuard,
    Invalidation,
    Service,
    Depth,
    ReturnTarget,
    SlowInstruction,
    BlockAbort,
    Device,
}

/// Fixed-offset v2 state follows the fields shared with Exact and fast-float.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
#[cfg(feature = "play-layout")]
pub(crate) struct PlayState {
    pub watched_pages: u64,
    pub slice_end: u64,
    pub unwinds: [u64; PlayUnwind::Device as usize + 1],
    pub code_dirty: u32,
    pub pending_abort_kind: u32,
    pub pending_abort_pc: u32,
    pub pending_abort_info: u32,
    /// Byte offset from the machine to the graphics gather buffer while a store to the
    /// gather port that does not complete a block may append inline, else zero. The
    /// runtime sets it only after checking every condition its own port path checks, and
    /// clears it wherever one of them can change (`Machine::arm_inline_gather`).
    pub gather: u64,
    /// Byte offset from the machine to the count of bytes written to the port.
    pub gather_bytes: u64,
    /// One while no event is scheduled and no reset pending, as of the slice start or the
    /// last change the runtime saw: with it set, a `mtmsr` that only clears EE (or leaves
    /// EE and RI as they are) needs no service. Cleared when either can become true
    /// during a slice (`Machine::schedule`, a reset event), set again by the next slice.
    pub mtmsr_quiet: u32,
    /// The dispatch depth of the trampoline that entered the running direct functions: zero
    /// when `run_regions` called it, more when a region outside the direct ABI did. Stored
    /// by the driver before it calls a function (`Machine::play_rfi`).
    pub entry_depth: u32,
    /// The cycle at which the decrementer becomes due (`Machine::fast_mtmsr_ee`'s `dec_due`)
    /// while a `mtmsr` that sets EE needs no service, else zero: set only when no reset,
    /// event, external, decrementer or chipset interrupt is pending, the clock has the
    /// standard ratio, and the DSP deadline needs no clamping before it. A `mtmsr` that
    /// sets EE then goes in place when it ends before this cycle and the back limit does
    /// not reach past it (`play_inline_mtmsr`). Computed at the slice start
    /// (`Machine::play_refresh_quiet`), cleared wherever an input can change during a slice
    /// (`Machine::play_forget_quiet`).
    pub mtmsr_due: u64,
    /// The time base, and one more than `fraction / bus`, as of the last clock sync, for
    /// `mftb` in place (`play_inline_time_base`). `tb_quot` is nonzero only while the clock
    /// has the standard ratio (12 core cycles per tick) with `fraction` below one tick and
    /// both values are current. Set at the slice start, cleared (zero) wherever the clock,
    /// the time base or the fraction changes (`Machine::play_forget_time_base`).
    pub tb_ticks: u64,
    pub tb_quot: u64,
    /// The run deadline of the innermost active driver (`alchemii_play_drive`), which direct
    /// functions read here instead of taking it as an argument. Stored by the driver before
    /// it calls a function, and put back when the driver returns.
    pub deadline: u64,
    /// Nonzero once code bindings or visibility changed (`code_dirty` moved) since the
    /// innermost active driver last called a function. A direct continuation or in-place
    /// service that finds it set returns to dispatch. Set wherever `code_dirty` moves, cleared
    /// by the driver before it calls a function, and set again on its way out if it was set
    /// on its way in or `code_dirty` moved meanwhile.
    pub stale: u32,
    /// Countdown at the last taken backward branch or change to EE.
    /// A negative value carries the machine's interval into this slice.
    pub reset_cd: i32,
    /// The address of the locked cache while a paired store of integers there needs nothing
    /// but the bytes written, else zero. Set after such a store went the direct way in the
    /// runtime, cleared wherever a condition of that can change
    /// (`Machine::disarm_locked_stores`).
    pub locked_stores: u64,
    /// The view of guest memory a load reads before it tests the value (`guest_ram`): with RAM
    /// in it while `CHECKED_READ1` and 2 are set, else without. Zero on a GameCube.
    pub load_view: u64,
}

macro_rules! play_layout {
    ($($(#[$doc:meta])* $name:ident,)+) => {
        /// Byte offsets and constants for Lean Play Codegen v2.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[cfg(feature = "play-layout")]
        pub struct PlayLayout { $($(#[$doc])* pub $name: u32,)+ }

        #[cfg(feature = "play-layout")]
        impl PlayLayout {
            pub const NAMES: [&str; 19] = [$(stringify!($name),)+];

            pub fn values(&self) -> [u32; 19] {
                [$(self.$name,)+]
            }
        }
    };
}

play_layout! {
    watched_pages, slice_end, unwinds, code_dirty, mtmsr_quiet, entry_depth, mtmsr_due,
    tb_ticks, tb_quot, deadline, stale, reset_cd, watch_page_shift, mem1_watch_pages, gather,
    gather_bytes,
    /// Offset of the pending length byte inside the gather buffer.
    gather_len,
    locked_stores, load_view,
}

#[cfg(feature = "play-layout")]
pub fn play_layout() -> PlayLayout {
    let base = offset_of!(Machine, play_state);
    let at = |offset: usize| u32::try_from(offset).expect("play state offset fits 32 bits");
    PlayLayout {
        watched_pages: at(base + offset_of!(PlayState, watched_pages)),
        slice_end: at(base + offset_of!(PlayState, slice_end)),
        unwinds: at(base + offset_of!(PlayState, unwinds)),
        code_dirty: at(base + offset_of!(PlayState, code_dirty)),
        mtmsr_quiet: at(base + offset_of!(PlayState, mtmsr_quiet)),
        entry_depth: at(base + offset_of!(PlayState, entry_depth)),
        mtmsr_due: at(base + offset_of!(PlayState, mtmsr_due)),
        tb_ticks: at(base + offset_of!(PlayState, tb_ticks)),
        tb_quot: at(base + offset_of!(PlayState, tb_quot)),
        deadline: at(base + offset_of!(PlayState, deadline)),
        stale: at(base + offset_of!(PlayState, stale)),
        reset_cd: at(base + offset_of!(PlayState, reset_cd)),
        watch_page_shift: crate::gfx::output::WATCH_PAGE_SHIFT,
        mem1_watch_pages: crate::gfx::output::MEM1_WATCH_PAGES as u32,
        gather: at(base + offset_of!(PlayState, gather)),
        gather_bytes: at(base + offset_of!(PlayState, gather_bytes)),
        gather_len: crate::hw::GATHER_LEN_OFFSET,
        locked_stores: at(base + offset_of!(PlayState, locked_stores)),
        load_view: at(base + offset_of!(PlayState, load_view)),
    }
}

/// Refuse to run Play IR that was emitted against a different PlayState layout.
#[cfg(feature = "play-layout")]
pub fn check_play_layout(emitted: [u32; 19]) {
    let current = play_layout().values();
    assert_eq!(
        emitted, current,
        "translated play code was emitted for a different play layout"
    );
}

/// What Play v2 code does for a store to the gather port before it calls
/// `pprt_store_slow`, for tests: true when the store was appended in place, false when the
/// caller must take the runtime path. It reads and writes only through the `PlayLayout`
/// offsets, as the emitted IR does.
#[doc(hidden)]
#[cfg(feature = "play-layout")]
pub fn play_inline_gather_store(
    machine: &mut Machine,
    address: u32,
    value: u64,
    width: u32,
) -> bool {
    let lay = play_layout();
    let base = std::ptr::from_mut(machine).cast::<u8>();
    // SAFETY: The offsets are those of `PlayState` fields, and the nonzero ones the runtime
    // stores there point into this machine's own gather buffer and byte count.
    unsafe {
        let gather = base.add(lay.gather as usize).cast::<u64>().read_unaligned();
        if address.wrapping_sub(0xcc00_8000) > 32 - width || gather == 0 {
            return false;
        }
        let buffer = base.add(gather as usize);
        let len_at = buffer.add(lay.gather_len as usize);
        let len = *len_at;
        let end = len.wrapping_add(width as u8);
        if end >= 32 {
            return false;
        }
        let bytes = value.to_be_bytes();
        std::ptr::copy_nonoverlapping(
            bytes[8 - width as usize..].as_ptr(),
            buffer.add(usize::from(len)),
            width as usize,
        );
        *len_at = end;
        let count_offset = base
            .add(lay.gather_bytes as usize)
            .cast::<u64>()
            .read_unaligned();
        let count = base.add(count_offset as usize).cast::<u64>();
        count.write_unaligned(count.read_unaligned() + u64::from(width));
    }
    true
}

/// What Play v2 code does for a `mtmsr` ending a block before it calls `pprt_play_mtmsr_ee`,
/// for tests: true when the new MSR was written in place and the slice goes on with its
/// countdown unchanged, false when the caller must call the helper (which then has made no
/// change). It reads and writes only through the layout offsets, as the emitted IR does.
///
/// In place when the old MSR is not in user mode, the new one differs at most in EE and RI,
/// and either EE keeps its value, or it is cleared with no event or reset pending, or it is
/// set by an instruction that ends (`cd_next`, the countdown after it) before the cycle in
/// `PlayState::mtmsr_due` with the back limit not past that cycle; and the slice does not
/// already reach past the execution limit.
#[doc(hidden)]
#[cfg(feature = "play-layout")]
pub fn play_inline_mtmsr(machine: &mut Machine, msr: u32, cd_next: i32) -> bool {
    let (lay, play) = (layout(), play_layout());
    let base = std::ptr::from_mut(machine).cast::<u8>();
    // SAFETY: Every offset is that of a `Machine` or `PlayState` field of the width read.
    unsafe {
        let read = |offset: u32| base.add(offset as usize).cast::<u64>().read_unaligned();
        let old = base.add(lay.msr as usize).cast::<u32>().read_unaligned();
        let quiet = base
            .add(play.mtmsr_quiet as usize)
            .cast::<u32>()
            .read_unaligned();
        let limit = read(lay.back_limit);
        let slice_end = read(play.slice_end);
        let due = read(play.mtmsr_due);
        let now = slice_end.wrapping_sub(i64::from(cd_next) as u64);
        let changed = old ^ msr;
        let ee_ok = changed & ppc::MSR_EE == 0
            || if msr & ppc::MSR_EE == 0 {
                quiet != 0
            } else {
                now < due && limit <= due
            };
        if old & ppc::MSR_PR != 0 || changed & !(ppc::MSR_EE | ppc::MSR_RI) != 0 || !ee_ok {
            return false;
        }
        if limit.saturating_sub(1) < slice_end {
            return false;
        }
        if changed & ppc::MSR_EE != 0 {
            base.add(play.reset_cd as usize)
                .cast::<i32>()
                .write_unaligned(cd_next);
        }
        base.add(lay.msr as usize)
            .cast::<u32>()
            .write_unaligned(msr);
    }
    true
}

/// What Play v2 code does for `mftb` or `mftbu` before it calls `pprt_play_time_base`, for
/// tests: the time base when computed in place, `None` when the caller must call the helper.
/// `cd` is the countdown at the block's start and `offset_cycles` the instruction's offset
/// in it, as for the helper. It reads only through the layout offsets, as the emitted IR does.
///
/// With 12 core cycles per tick, `(fraction + cycles * bus) / (12 * bus)` equals
/// `(fraction / bus + cycles) / 12` for any `fraction`, so with `fraction / bus` cached at the
/// last clock sync the division needs no bus frequency (`PlayState::tb_quot`).
#[doc(hidden)]
#[cfg(feature = "play-layout")]
pub fn play_inline_time_base(machine: &Machine, cd: i32, offset_cycles: u32) -> Option<u64> {
    let (lay, play) = (layout(), play_layout());
    let base = std::ptr::from_ref(machine).cast::<u8>();
    // SAFETY: Every offset is that of a `Machine` or `PlayState` field of the width read.
    let read = |offset: u32| unsafe { base.add(offset as usize).cast::<u64>().read_unaligned() };
    let now = read(play.slice_end)
        .wrapping_sub(i64::from(cd) as u64)
        .wrapping_add(u64::from(offset_cycles));
    let time = read(lay.time);
    let ahead = now.saturating_sub(time);
    let cycles = read(lay.pending_clock_cycles).saturating_add(ahead);
    let quot = read(play.tb_quot);
    if quot.wrapping_sub(1) >= 12 || cycles > 0x0fff_ffff {
        return None;
    }
    Some(read(play.tb_ticks).wrapping_add((quot - 1 + cycles) / 12))
}

pub(crate) fn address<T>(pointer: *const T) -> u64 {
    pointer.addr() as u64
}

/// Offset of the two native counters in the fixed-width machine prefix.
pub fn fast_float_count_offset() -> u32 {
    (offset_of!(Machine, float_counts) + offset_of!(crate::FloatCounts, fast)) as u32
}

/// Offset of the guard miss counter in the fixed-width machine prefix.
pub fn inline_float_fallback_offset() -> u32 {
    (offset_of!(Machine, float_counts) + offset_of!(crate::FloatCounts, inline_fallback)) as u32
}

pub fn exact_float_operation_count_offset() -> u32 {
    (offset_of!(Machine, float_counts) + offset_of!(crate::FloatCounts, exact_operation)) as u32
}

pub fn paired_batch_count_offset(hit: bool) -> u32 {
    let counts = offset_of!(Machine, float_counts);
    let count = if hit {
        offset_of!(crate::FloatCounts, paired_batch_hits)
    } else {
        offset_of!(crate::FloatCounts, paired_batch_misses)
    };
    (counts + count) as u32
}

/// Validate the extra counters addressed by fast-float generated code.
pub fn check_paired_batch_counts(emitted: [u32; 2]) {
    assert_eq!(
        emitted,
        [
            paired_batch_count_offset(true),
            paired_batch_count_offset(false)
        ],
        "translated paired-single counters were emitted for a different runtime layout"
    );
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_count_exact_float(machine: &mut Machine, control: u32) {
    count_exact_float(&mut machine.float_counts, control);
}

#[inline]
fn count_exact_float(counts: &mut crate::FloatCounts, control: u32) {
    if control == 256 {
        counts.record += 1;
    } else if control & 3 != 0 {
        counts.rounding_mode += 1;
    } else if control & 0xf8 != 0 {
        counts.exception_enabled += 1;
    } else {
        counts.exact_operation += 1;
    }
}

pub fn layout() -> Layout {
    let cpu = offset_of!(Machine, cpu);
    let pointers = offset_of!(Machine, region_pointers);
    let at = |offset: usize| u32::try_from(offset).expect("machine state offset fits 32 bits");
    Layout {
        cpu: at(cpu),
        gpr: at(cpu + offset_of!(Cpu, gpr)),
        fpr: at(cpu + offset_of!(Cpu, fpr)),
        pc: at(cpu + offset_of!(Cpu, pc)),
        cr: at(cpu + offset_of!(Cpu, cr)),
        lr: at(cpu + offset_of!(Cpu, lr)),
        ctr: at(cpu + offset_of!(Cpu, ctr)),
        xer: at(cpu + offset_of!(Cpu, xer)),
        fpscr: at(cpu + offset_of!(Cpu, fpscr)),
        msr: at(cpu + offset_of!(Cpu, msr)),
        spr: at(cpu + offset_of!(Cpu, spr)),
        time: at(offset_of!(Machine, time)),
        translated: at(offset_of!(Machine, translated)),
        pending_clock_cycles: at(offset_of!(Machine, pending_clock_cycles)),
        interval: at(offset_of!(Machine, interval)),
        fast_limit: at(offset_of!(Machine, fast_limit)),
        back_limit: at(offset_of!(Machine, back_limit)),
        entry_check_needed: at(offset_of!(Machine, entry_check_needed)),
        call_epoch: at(offset_of!(Machine, call_epoch)),
        idle_leaf_start: at(offset_of!(Machine, idle_leaf_start)),
        fast_mem_mask: at(offset_of!(Machine, fast_mem_mask)),
        fast_idle: at(offset_of!(Machine, fast_idle)),
        library_options: at(offset_of!(Machine, library_options)),
        library_short_calls: at(offset_of!(Machine, library_short_calls)),
        fifo_mapped: u32::from(FIFO_MAPPED),
        checked_read1: u32::from(CHECKED_READ1),
        checked_read2: u32::from(CHECKED_READ2),
        mem2_fast_len: crate::memory::MEM2_FAST_LEN as u32,
        copy_line_shift: crate::gfx::output::COPY_LINE_SHIFT,
        mem1_copy_lines: crate::gfx::output::MEM1_COPY_LINES as u32,
        mem1: at(pointers + offset_of!(Pointers, mem1)),
        mem2: at(pointers + offset_of!(Pointers, mem2)),
        dsp_dirty: at(pointers + offset_of!(Pointers, dsp_dirty)),
        watched1: at(pointers + offset_of!(Pointers, watched1)),
        watched2: at(pointers + offset_of!(Pointers, watched2)),
        copy_lines: at(pointers + offset_of!(Pointers, copy_lines)),
        dbat_cache: at(pointers + offset_of!(Pointers, dbat_cache)),
        cache_probe: u32::from(CACHE_PROBE),
        cache_invalidate: u32::from(CACHE_INVALIDATE),
        cache_zero: u32::from(CACHE_ZERO),
    }
}

/// Refuse to run IR that was emitted against a different machine layout.
pub fn check(emitted: &[u32]) {
    let current = layout().values();
    assert!(
        emitted == current.as_slice(),
        "translated code was emitted for a different runtime layout: {emitted:?} against {current:?} ({:?})",
        Layout::NAMES
    );
}

const NONE: u64 = u64::MAX;

fn optional(value: Option<u32>) -> u64 {
    value.map_or(NONE, u64::from)
}

fn store_result(result: RegionStore) -> u32 {
    match result {
        RegionStore::Continue => 0,
        RegionStore::Fallback => 1,
        RegionStore::FifoExit => 2,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_verify_region_entry(
    machine: &mut Machine,
    base_pc: u32,
    end_pc: u32,
    region: u32,
    entry: u32,
) -> u32 {
    u32::from(machine.verify_region_entry(base_pc, end_pc, region, entry))
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_boundary_step(machine: &mut Machine, deadline: u64) {
    machine.compiled_boundary_step(deadline, 0, false);
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_region_abort(
    machine: &mut Machine,
    deadline: u64,
    executed: u32,
    interval: u32,
    block_pc: u32,
    len_done: u32,
    depth: u32,
) -> u32 {
    machine.region_abort(
        deadline,
        executed,
        interval as u16,
        block_pc,
        len_done,
        depth,
    )
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn pprt_region_exit_branch(
    machine: &mut Machine,
    deadline: u64,
    executed: u32,
    interval: u32,
    branch_pc: u32,
    target: u32,
    link: u32,
    back_limit: u64,
) -> u32 {
    machine.region_exit_branch(
        deadline,
        executed,
        interval as u16,
        branch_pc,
        target,
        link,
        back_limit,
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_region_device_tail(
    machine: &mut Machine,
    deadline: u64,
    executed_before: u32,
    interval_before: u32,
    pc: u32,
    remaining: u32,
) {
    machine.region_device_tail(
        deadline,
        executed_before,
        interval_before as u16,
        pc,
        remaining,
    );
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_region_service_return(machine: &mut Machine, deadline: u64) {
    machine.region_service_return(deadline);
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_region_service_loop(
    machine: &mut Machine,
    deadline: u64,
    executed: u32,
    branch_pc: u32,
    target: u32,
) -> u32 {
    u32::from(machine.region_service_loop(deadline, executed, branch_pc, target))
}

#[unsafe(no_mangle)]
#[cfg(feature = "play-layout")]
pub extern "C" fn pprt_play_enter_slice(machine: &mut Machine, deadline: u64) -> i32 {
    machine.play_enter_slice(deadline)
}

#[unsafe(no_mangle)]
#[cfg(feature = "play-layout")]
pub extern "C" fn pprt_play_sync_exit(machine: &mut Machine, cd: i32) {
    machine.play_sync_exit(cd);
}

#[unsafe(no_mangle)]
#[cfg(feature = "play-layout")]
pub extern "C" fn pprt_play_service(
    machine: &mut Machine,
    cd: i32,
    deadline: u64,
    branch_pc: u32,
    target: u32,
) -> i32 {
    machine.play_service(cd, deadline, branch_pc, target)
}

/// A tail transfer requested service. The high half contains no block length.
#[cfg(feature = "play-layout")]
pub const PLAY_SERVICE_EDGE: u32 = 2;

/// Service a direct Play function in place where its countdown ran out
/// (`Machine::play_block_service`): a fresh countdown to go on at `pc`, or `i32::MIN` to
/// unwind. `flags` holds `PLAY_SERVICE_*` bits and, before a block, its length in the high
/// half.
#[unsafe(no_mangle)]
#[cfg(feature = "play-layout")]
pub extern "C" fn pprt_play_block_service(
    machine: &mut Machine,
    cd: i32,
    deadline: u64,
    pc: u32,
    block_cycles: u32,
    flags: u32,
) -> i32 {
    machine.play_block_service(cd, deadline, pc, block_cycles, flags)
}

#[unsafe(no_mangle)]
#[cfg(feature = "play-layout")]
pub extern "C" fn pprt_play_abort(
    machine: &mut Machine,
    cd: i32,
    _deadline: u64,
    block_pc: u32,
    len_done: u32,
    kind: u32,
) {
    machine.play_record_abort(cd, block_pc, len_done, kind);
}

#[unsafe(no_mangle)]
#[cfg(feature = "play-layout")]
pub extern "C" fn pprt_play_after_unwind(machine: &mut Machine, deadline: u64, depth: u32) -> u32 {
    machine.play_after_unwind(deadline, depth)
}

/// After a direct Play function entered by the driver returned normally with countdown
/// `cd` to `pc` (its caller's return address): what the trampoline then did
/// (`pprt_play_sync_exit`, `pc`, `pprt_play_after_unwind`), and the slice for the next
/// function (`Machine::play_redispatch`).
#[unsafe(no_mangle)]
#[cfg(feature = "play-layout")]
pub extern "C" fn pprt_play_return(
    machine: &mut Machine,
    cd: i32,
    pc: u32,
    deadline: u64,
    depth: u32,
) -> u64 {
    machine.play_return(cd, pc, deadline, depth)
}

/// After a direct Play function entered by the driver unwound: `pprt_play_after_unwind`, and
/// the slice for the next function (`Machine::play_redispatch`).
#[unsafe(no_mangle)]
#[cfg(feature = "play-layout")]
pub extern "C" fn pprt_play_redispatch(machine: &mut Machine, deadline: u64, depth: u32) -> u64 {
    machine.play_redispatch(deadline, depth)
}

/// A direct Play function calls or transfers to a region that has no direct function
/// (`Machine::play_run_region`).
#[unsafe(no_mangle)]
#[cfg(feature = "play-layout")]
pub extern "C" fn pprt_play_run_region(
    machine: &mut Machine,
    cd: i32,
    target: u32,
    expected: u32,
    id: u32,
) -> i32 {
    machine.play_run_region(cd, target, expected, id)
}

#[unsafe(no_mangle)]
#[cfg(feature = "play-layout")]
pub extern "C" fn pprt_play_time_base(machine: &mut Machine, cd: i32, offset_cycles: u32) -> u64 {
    machine.play_time_base(cd, offset_cycles)
}

#[unsafe(no_mangle)]
#[cfg(feature = "play-layout")]
pub extern "C" fn pprt_play_mtmsr_ee(
    machine: &mut Machine,
    cd_next: i32,
    msr: u32,
    deadline: u64,
) -> i32 {
    machine.play_mtmsr_ee(cd_next, msr, deadline)
}

/// Run the `rfi` or `isync` at `pc` that ends a block of a direct Play function
/// (`Machine::play_rfi`): the target's dispatch id when the function may continue there, else
/// zero to unwind.
#[unsafe(no_mangle)]
#[cfg(feature = "play-layout")]
pub extern "C" fn pprt_play_rfi(
    machine: &mut Machine,
    cd: i32,
    deadline: u64,
    pc: u32,
    word: u32,
) -> u32 {
    machine.play_rfi(cd, deadline, pc, word)
}

/// Enter a slice for the direct function at the target of the `rfi` or `isync` `word`
/// (`Machine::play_rfi_enter`); `found` is nonzero when the target is an entry of a direct
/// Play function.
#[unsafe(no_mangle)]
#[cfg(feature = "play-layout")]
pub extern "C" fn pprt_play_rfi_enter(
    machine: &mut Machine,
    deadline: u64,
    found: u32,
    word: u32,
) -> i32 {
    machine.play_rfi_enter(deadline, found != 0, word)
}

#[unsafe(no_mangle)]
#[cfg(feature = "play-layout")]
pub extern "C" fn pprt_play_mark_dsp_mem1(machine: &mut Machine, off: u32, len: u32) {
    machine.mark_dsp_ram(off, len as usize);
}

macro_rules! direct_call {
    ($($name:ident => $method:ident;)+) => {
        $(#[unsafe(no_mangle)]
        #[allow(clippy::too_many_arguments)]
        pub extern "C" fn $name(
            machine: &mut Machine,
            deadline: u64,
            executed: u32,
            depth_interval: u32,
            branch_pc: u32,
            target: u32,
            callee: u32,
            guard: u64,
        ) -> u64 {
            optional(machine.$method(
                deadline,
                executed,
                depth_interval,
                branch_pc,
                target,
                callee,
                guard,
            ))
        })+
    };
}

direct_call! {
    pprt_call_direct => call_direct;
    pprt_call_direct_forward => call_direct_forward;
    pprt_call_direct_backward => call_direct_backward;
}

/// A call to a region of the caller's own shard, which the caller names directly.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn pprt_call_local(
    machine: &mut Machine,
    deadline: u64,
    executed: u32,
    depth_interval: u32,
    branch_pc: u32,
    target: u32,
    guard: u64,
    id: u32,
    forward: u32,
    callee: RegionFn,
) -> u64 {
    optional(machine.call_local(
        deadline,
        executed,
        depth_interval,
        branch_pc,
        target,
        guard,
        id,
        forward != 0,
        callee,
    ))
}

/// Spec 05b §2.1 and §2.2: run the counted byte-copy or fill loop from `head` to the
/// back-edge at `latch` on the host for as many iterations as the countdown `cd` allows
/// before a service point.
/// Returns the countdown left, or 0 when guest code must run the loop unchanged.
#[unsafe(no_mangle)]
pub extern "C" fn pprt_play_copy_loop(
    machine: &mut Machine,
    cd: i32,
    head: u32,
    latch: u32,
) -> i32 {
    machine.play_copy_loop(cd, head, latch)
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_try_library_entry(machine: &mut Machine, deadline: u64) -> u32 {
    u32::from(machine.try_library_entry(deadline))
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_dispatch_next_id(machine: &mut Machine, target: u32) -> u32 {
    machine.dispatch_next_id_from_code(target)
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_can_link(machine: &mut Machine, from: u32, to: u32) -> u32 {
    u32::from(machine.can_link(from, to))
}

/// An instruction the emitter does not open-code, evaluated from its word.
#[unsafe(no_mangle)]
pub extern "C" fn pprt_slow_instruction(machine: &mut Machine, deadline: u64, word: u32) -> u32 {
    let op = machine.lowered.get(word).clone();
    u32::from(machine.compiled_instruction(deadline, word, |machine| {
        machine.count_unopened_instruction(word);
        machine.evaluate_exact(&op)
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_refresh_limits(machine: &mut Machine, deadline: u64) {
    machine.refresh_limits(deadline);
}

/// Added to the width when the caller read through `PlayState::load_view`, and so has not
/// tested whether the address is in RAM.
pub const VIEW_LOAD: u32 = 256;

/// A scalar load that missed the inline RAM path. Returns 0 with the value in `out`, 1 when
/// the region must also exit after this instruction, 2 when nothing was loaded.
#[unsafe(no_mangle)]
pub extern "C" fn pprt_load_slow(
    machine: &mut Machine,
    address: u32,
    width: u32,
    time: u64,
    out: &mut u64,
) -> u32 {
    // RAM whose bytes look like no RAM at all (`guest_ram::PATTERN`). The lower half of the
    // address space, where games put memory behind page tables, is never directly mapped.
    if width & VIEW_LOAD != 0
        && address >= 0x8000_0000
        && let Some(value) = machine.view_ram_load(address, (width & !VIEW_LOAD) as usize)
    {
        *out = value;
        return 0;
    }
    let width = width & !VIEW_LOAD;
    let paged = match width {
        1 => machine.direct_page_load::<1>(address),
        2 => machine.direct_page_load::<2>(address),
        4 => machine.direct_page_load::<4>(address),
        _ => machine.direct_page_load::<8>(address),
    };
    if let Some(value) = paged {
        *out = value;
        return 0;
    }
    // A zero mask skips the inline path the caller has already tried.
    let direct = match width {
        1 => machine.fast_load::<1>(0, address),
        2 => machine.fast_load::<2>(0, address),
        4 => machine.fast_load::<4>(0, address),
        _ => machine.fast_load::<8>(0, address),
    };
    if let Some(value) = direct {
        #[cfg(feature = "play-layout")]
        if crate::hw::Chipset::is_steady(address.wrapping_sub(0xc000_0000), width as u8) {
            machine.note_device_poll(address, value as u32, time);
        }
        *out = value;
        return 0;
    }
    if width <= 4
        && let Some((value, exit)) = machine.region_mmio_load(address, width as u8, time)
    {
        *out = u64::from(value);
        return u32::from(exit);
    }
    match machine.region_paged_load(address, width as usize) {
        Some(value) => {
            *out = value;
            0
        }
        None => 2,
    }
}

/// A scalar store that missed the inline RAM path. Returns a `RegionStore` as 0, 1 or 2.
/// `pc` is the store's address, which graphics FIFO attribution uses.
#[unsafe(no_mangle)]
pub extern "C" fn pprt_store_slow(
    machine: &mut Machine,
    address: u32,
    value: u64,
    time: u64,
    width: u32,
    pc: u32,
) -> u32 {
    let paged = match width {
        1 => machine.direct_page_store::<1>(address, value),
        2 => machine.direct_page_store::<2>(address, value),
        4 => machine.direct_page_store::<4>(address, value),
        _ => machine.direct_page_store::<8>(address, value),
    };
    if paged {
        return 0;
    }
    machine.region_store_pc = pc;
    store_result(match width {
        1 => machine.fast_store::<1>(0, address, value, time),
        2 => machine.fast_store::<2>(0, address, value, time),
        4 => machine.fast_store::<4>(0, address, value, time),
        _ => machine.fast_store::<8>(0, address, value, time),
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_store_hooks(machine: &mut Machine, offset: u32, width: u32, mem2: u32) {
    machine.region_store_hooks(offset as usize, width, mem2 != 0);
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_load_multiple(machine: &mut Machine, address: u32, start: u32) -> u32 {
    u32::from(machine.compiled_ram_load_multiple(address, start as usize))
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_store_multiple(machine: &mut Machine, address: u32, start: u32) -> u32 {
    u32::from(machine.compiled_ram_store_multiple(address, start as usize))
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_psq_load(
    machine: &mut Machine,
    address: u32,
    register: u32,
    gqr: u32,
    single: u32,
) -> u32 {
    u32::from(machine.compiled_psq_load_checked(address, register as usize, gqr as u8, single != 0))
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_psq_store(
    machine: &mut Machine,
    address: u32,
    register: u32,
    gqr: u32,
    single: u32,
    time: u64,
    pc: u32,
) -> u32 {
    machine.region_store_pc = pc;
    store_result(machine.region_psq_store(address, register as usize, gqr as u8, single != 0, time))
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_time_base(machine: &mut Machine, executed: u32) -> u64 {
    machine.region_time_base(executed)
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_mtmsr_ee(machine: &mut Machine, executed: u32, msr: u32) -> u32 {
    u32::from(machine.fast_mtmsr_ee(executed, msr))
}

/// Exact idle skip (spec 05 section 5) for a period with stable register outputs
/// whose loads, if any, all used ordinary RAM.
#[unsafe(no_mangle)]
pub extern "C" fn pprt_skip_idle(machine: &mut Machine, deadline: u64, instructions: u32) {
    machine.skip_idle(deadline, instructions as u16);
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_skip_idle_leaf(
    machine: &mut Machine,
    until: u64,
    executed: u32,
    period: u32,
    head: u32,
) -> u32 {
    u32::from(machine.skip_idle_leaf(until, executed, period, head))
}

/// Exact idle skip for a three-instruction poll of RAM whose loaded value is unchanged.
#[unsafe(no_mangle)]
pub extern "C" fn pprt_skip_ram_poll(
    machine: &mut Machine,
    deadline: u64,
    address: u32,
    loaded: u32,
    size: u32,
) {
    match size {
        1 => machine.skip_ram_poll::<1>(deadline, address, loaded),
        2 => machine.skip_ram_poll::<2>(deadline, address, loaded),
        _ => machine.skip_ram_poll::<4>(deadline, address, loaded),
    }
}

/// The most loads one polling period can make: a period is at most 32 instructions.
pub const IDLE_POLLS: usize = 32;

fn polls(addresses: &[u32; IDLE_POLLS], widths: &[u8; IDLE_POLLS]) -> [(u32, u8); IDLE_POLLS] {
    std::array::from_fn(|index| (addresses[index], widths[index]))
}

/// `Machine::skip_fast_idle` after a taken back edge of a polling period whose first `count`
/// loads read `addresses` with `widths`.
#[unsafe(no_mangle)]
pub extern "C" fn pprt_skip_fast_idle(
    machine: &mut Machine,
    deadline: u64,
    instructions: u32,
    addresses: &[u32; IDLE_POLLS],
    widths: &[u8; IDLE_POLLS],
    count: u32,
) {
    let polls = polls(addresses, widths);
    machine.skip_fast_idle(deadline, instructions as u16, &polls[..count as usize]);
}

/// `Machine::region_abort_idle` for a polling period; `sites` are its load instructions.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn pprt_region_abort_idle(
    machine: &mut Machine,
    deadline: u64,
    executed: u32,
    interval: u32,
    block_pc: u32,
    len_done: u32,
    depth: u32,
    addresses: &[u32; IDLE_POLLS],
    widths: &[u8; IDLE_POLLS],
    sites: &[u8; IDLE_POLLS],
    count: u32,
) -> u32 {
    let mut polls = polls(addresses, widths);
    let count = count as usize;
    machine.region_abort_idle(
        deadline,
        executed,
        interval as u16,
        block_pc,
        len_done,
        depth,
        &mut polls[..count],
        &sites[..count],
    )
}

fn float(machine: &mut Machine, word: u32) -> Float {
    match machine.lowered.get(word) {
        Op::Float(op) => *op,
        op => unreachable!("emitted a floating-point call for {op:?}"),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_float_compare(
    machine: &mut Machine,
    field: u32,
    a: u32,
    b: u32,
    lane: u32,
    flags: u32,
) {
    ppc::float::compare_unchecked(
        &mut machine.cpu,
        field as u8,
        a as u8,
        b as u8,
        lane as u8,
        flags & 1 != 0,
        flags & 2 != 0,
    );
}

/// `mode` is 0 for fctiw, 1 for fctiwz, and 2 or 3 for their recording forms.
#[unsafe(no_mangle)]
pub extern "C" fn pprt_float_convert(machine: &mut Machine, dst: u32, b: u32, mode: u32) {
    let cpu = &mut machine.cpu;
    match mode {
        0 => ppc::float::fctiw_unchecked(cpu, dst as u8, b as u8),
        1 => ppc::float::fctiwz_unchecked(cpu, dst as u8, b as u8),
        _ => ppc::float::convert_unchecked(cpu, dst as u8, b as u8, mode & 1 != 0, true),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn pprt_float_status(machine: &mut Machine, word: u32) {
    let op = float(machine, word);
    ppc::float::update_status_unchecked(&mut machine.cpu, op);
}

/// Floating-point instructions without a compact entry. A failed instruction leaves the
/// state as it was, for the boundary path to retry.
#[unsafe(no_mangle)]
pub extern "C" fn pprt_float_generic(machine: &mut Machine, word: u32) -> u32 {
    use ppc::float::*;
    let op = float(machine, word);
    let cpu = &mut machine.cpu;
    let saved = (cpu.fpscr, cpu.fpr[usize::from(op.dst)], cpu.cr);
    let done = match op.op {
        FloatOp::Add => add_unchecked(cpu, op),
        FloatOp::Sub => sub_unchecked(cpu, op),
        FloatOp::Mul => mul_unchecked(cpu, op),
        FloatOp::Div => div_unchecked(cpu, op),
        FloatOp::Madd => madd_unchecked(cpu, op),
        FloatOp::Msub => msub_unchecked(cpu, op),
        FloatOp::Nmadd => nmadd_unchecked(cpu, op),
        FloatOp::Nmsub => nmsub_unchecked(cpu, op),
        FloatOp::Reciprocal => reciprocal_unchecked(cpu, op),
        FloatOp::ReciprocalSqrt => estimate_reciprocal_sqrt_unchecked(cpu, op),
        FloatOp::Round => round_single_unchecked(cpu, op),
        FloatOp::Sum(0) => sum0_unchecked(cpu, op),
        FloatOp::Sum(1) => sum1_unchecked(cpu, op),
        FloatOp::MulScalar(0) => mul_scalar0_unchecked(cpu, op),
        FloatOp::MulScalar(1) => mul_scalar1_unchecked(cpu, op),
        FloatOp::MaddScalar(0) => madd_scalar0_unchecked(cpu, op),
        FloatOp::MaddScalar(1) => madd_scalar1_unchecked(cpu, op),
        FloatOp::Abs => {
            abs_unchecked(cpu, op);
            true
        }
        FloatOp::Neg => {
            neg_unchecked(cpu, op);
            true
        }
        FloatOp::Nabs => {
            nabs_unchecked(cpu, op);
            true
        }
        FloatOp::Move => {
            move_register_unchecked(cpu, op);
            true
        }
        FloatOp::Select => {
            select_unchecked(cpu, op);
            true
        }
        _ => evaluate_unchecked(cpu, op),
    };
    if !done {
        cpu.fpscr = saved.0;
        cpu.fpr[usize::from(op.dst)] = saved.1;
        if op.record {
            cpu.cr = saved.2;
        }
    }
    u32::from(done)
}

macro_rules! compact_float {
    ($($name:ident = $function:ident($($argument:ident),+);)+) => {
        /// Names of the compact arithmetic entries, for the emitter's declarations.
        pub const COMPACT_FLOAT: &[(&str, usize)] = &[
            $((stringify!($function), [$(stringify!($argument)),+].len()),)+
        ];

        /// The symbol, operand count and address of each compact arithmetic entry.
        #[cfg(feature = "play-v2")]
        #[cfg(not(target_arch = "wasm32"))]
        pub(crate) fn compact_float_imports() -> Vec<(&'static str, usize, *const ())> {
            vec![$((
                stringify!($name),
                [$(stringify!($argument)),+].len(),
                $name as *const (),
            ),)+]
        }

        $(#[unsafe(no_mangle)]
        pub extern "C" fn $name(cpu: &mut Cpu, dst: u32, $($argument: u32),+) -> u32 {
            u32::from(ppc::float::region::$function(cpu, dst as u8, $($argument as u8),+))
        }

        #[cfg(feature = "fast-float")]
        const _: () = {
            #[unsafe(export_name = concat!("pprt_f_counted_", stringify!($function)))]
            extern "C" fn counted(machine: &mut Machine, dst: u32, $($argument: u32),+) -> u32 {
                let control = machine.cpu.fpscr & 255;
                let done = ppc::float::region::$function(
                    &mut machine.cpu, dst as u8, $($argument as u8),+
                );
                if done {
                    count_exact_float(&mut machine.float_counts, control);
                }
                u32::from(done)
            }
        };
        )+
    };
}

compact_float! {
    pprt_f_add_f64 = add_f64(a, b);
    pprt_f_add_f64_dead = add_f64_dead(a, b);
    pprt_f_add_f32 = add_f32(a, b);
    pprt_f_add_f32_dead = add_f32_dead(a, b);
    pprt_f_add_ps = add_ps(a, b);
    pprt_f_add_ps_dead = add_ps_dead(a, b);
    pprt_f_sub_f64 = sub_f64(a, b);
    pprt_f_sub_f64_dead = sub_f64_dead(a, b);
    pprt_f_sub_f32 = sub_f32(a, b);
    pprt_f_sub_f32_dead = sub_f32_dead(a, b);
    pprt_f_sub_ps = sub_ps(a, b);
    pprt_f_sub_ps_dead = sub_ps_dead(a, b);
    pprt_f_mul_f64 = mul_f64(a, c);
    pprt_f_mul_f64_dead = mul_f64_dead(a, c);
    pprt_f_mul_f32 = mul_f32(a, c);
    pprt_f_mul_f32_dead = mul_f32_dead(a, c);
    pprt_f_mul_ps = mul_ps(a, c);
    pprt_f_mul_ps_dead = mul_ps_dead(a, c);
    pprt_f_div_f64 = div_f64(a, b);
    pprt_f_div_f64_dead = div_f64_dead(a, b);
    pprt_f_div_f32 = div_f32(a, b);
    pprt_f_div_f32_dead = div_f32_dead(a, b);
    pprt_f_div_ps = div_ps(a, b);
    pprt_f_div_ps_dead = div_ps_dead(a, b);
    pprt_f_madd_f64 = madd_f64(a, b, c);
    pprt_f_madd_f64_dead = madd_f64_dead(a, b, c);
    pprt_f_madd_f32 = madd_f32(a, b, c);
    pprt_f_madd_f32_dead = madd_f32_dead(a, b, c);
    pprt_f_madd_ps = madd_ps(a, b, c);
    pprt_f_madd_ps_dead = madd_ps_dead(a, b, c);
    pprt_f_msub_f64 = msub_f64(a, b, c);
    pprt_f_msub_f64_dead = msub_f64_dead(a, b, c);
    pprt_f_msub_f32 = msub_f32(a, b, c);
    pprt_f_msub_f32_dead = msub_f32_dead(a, b, c);
    pprt_f_msub_ps = msub_ps(a, b, c);
    pprt_f_msub_ps_dead = msub_ps_dead(a, b, c);
    pprt_f_nmadd_f64 = nmadd_f64(a, b, c);
    pprt_f_nmadd_f64_dead = nmadd_f64_dead(a, b, c);
    pprt_f_nmadd_f32 = nmadd_f32(a, b, c);
    pprt_f_nmadd_f32_dead = nmadd_f32_dead(a, b, c);
    pprt_f_nmadd_ps = nmadd_ps(a, b, c);
    pprt_f_nmadd_ps_dead = nmadd_ps_dead(a, b, c);
    pprt_f_nmsub_f64 = nmsub_f64(a, b, c);
    pprt_f_nmsub_f64_dead = nmsub_f64_dead(a, b, c);
    pprt_f_nmsub_f32 = nmsub_f32(a, b, c);
    pprt_f_nmsub_f32_dead = nmsub_f32_dead(a, b, c);
    pprt_f_nmsub_ps = nmsub_ps(a, b, c);
    pprt_f_nmsub_ps_dead = nmsub_ps_dead(a, b, c);
    pprt_f_round_single_f32 = round_single_f32(b);
    pprt_f_round_single_f32_dead = round_single_f32_dead(b);
    pprt_f_reciprocal_f32 = reciprocal_f32(b);
    pprt_f_reciprocal_f32_dead = reciprocal_f32_dead(b);
    pprt_f_reciprocal_ps = reciprocal_ps(b);
    pprt_f_reciprocal_ps_dead = reciprocal_ps_dead(b);
    pprt_f_sum0_ps = sum0_ps(a, b, c);
    pprt_f_sum0_ps_dead = sum0_ps_dead(a, b, c);
    pprt_f_sum1_ps = sum1_ps(a, b, c);
    pprt_f_sum1_ps_dead = sum1_ps_dead(a, b, c);
    pprt_f_mul_scalar0_ps = mul_scalar0_ps(a, c);
    pprt_f_mul_scalar0_ps_dead = mul_scalar0_ps_dead(a, c);
    pprt_f_mul_scalar1_ps = mul_scalar1_ps(a, c);
    pprt_f_mul_scalar1_ps_dead = mul_scalar1_ps_dead(a, c);
    pprt_f_madd_scalar0_ps = madd_scalar0_ps(a, b, c);
    pprt_f_madd_scalar0_ps_dead = madd_scalar0_ps_dead(a, b, c);
    pprt_f_madd_scalar1_ps = madd_scalar1_ps(a, b, c);
    pprt_f_madd_scalar1_ps_dead = madd_scalar1_ps_dead(a, b, c);
    pprt_f_rsqrte_f64 = rsqrte_f64(b);
    pprt_f_rsqrte_f64_dead = rsqrte_f64_dead(b);
    pprt_f_rsqrte_ps = rsqrte_ps(b);
    pprt_f_rsqrte_ps_dead = rsqrte_ps_dead(b);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_points_at_the_fields_it_names() {
        let mut machine =
            Machine::new(crate::Config::new(crate::Profile::GameCube), crate::NullBus);
        machine.cpu.gpr[5] = 0x1234_5678;
        machine.time = 0x1122_3344_5566_7788;
        let layout = layout();
        let base = (&raw const machine).cast::<u8>();
        // SAFETY: Every offset below lies inside `machine`, at a field of the type read.
        unsafe {
            assert_eq!(
                base.add(layout.gpr as usize + 20).cast::<u32>().read(),
                0x1234_5678
            );
            assert_eq!(
                base.add(layout.time as usize).cast::<u64>().read(),
                machine.time
            );
            for (slot, pointer) in [
                (layout.mem1, machine.mem1.as_ptr()),
                (layout.watched1, machine.watched1.as_ptr().cast()),
                (layout.copy_lines, machine.copy_lines.as_ptr().cast()),
            ] {
                assert_eq!(
                    base.add(slot as usize).cast::<u64>().read(),
                    address(pointer)
                );
            }
        }
        // The fields lead the machine, ahead of everything whose layout depends on the target.
        let prefix = offset_of!(Machine, config) as u32;
        for (name, offset) in Layout::NAMES.iter().zip(layout.values()) {
            let constant = matches!(
                *name,
                "fifo_mapped"
                    | "checked_read1"
                    | "checked_read2"
                    | "mem2_fast_len"
                    | "copy_line_shift"
                    | "mem1_copy_lines"
            );
            assert!(constant || offset < prefix, "{name}");
        }
        check(&layout.values());
    }
}
