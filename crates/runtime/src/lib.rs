#![cfg_attr(test, allow(clippy::unwrap_used))]

pub use code::{Code, Entry, FallbackCounts, Region, Relocation, RuntimeTable, UnopenedKinds};
pub use coverage::{LearnedEntry, UncoveredRegion, section_sha256};
pub use gfx::output::RenderMode;
pub use hw::{AudioBlock, Controller, ExternalSignals, Frame, HardwareConfig, Host, Switches};
pub use jit::{EvalOpKind, JitStats};
pub use memory::{Bus, BusRead, BusWrite, NullBus, RegionStore};
pub use alchemii_ppc as ppc;
pub use alchemii_render as rendering;
pub use alchemii_wii::services as wii;

/// A compiled region: `(machine, entry block, deadline, call depth) -> next dispatch id`.
/// Stage 4 defines these in LLVM IR, so they use the C calling convention (spec 01 section 5).
pub type RegionFn = extern "C" fn(&mut Machine, u32, u64, u32) -> u32;

mod browser_heap;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub use browser_heap::Allocator as BrowserAllocator;
mod code;
mod coverage;
#[cfg(feature = "desktop")]
pub mod desktop;
#[cfg(all(feature = "play-v2", not(target_arch = "wasm32")))]
pub mod game_library;
mod gfx;
pub mod guest_ram;
pub mod hw;
mod jit;
mod library;
pub use library::{
    LIBRARY_LOOKS, LIBRARY_LOOPS, LIBRARY_MEMORY, LIBRARY_MIN_ARGUMENT, MEM_LOOP_MIN_BYTES,
    MEM_LOOP_MIN_INSTRUCTIONS, MemLoop, MemLoopGate, RESERVED_ENTRY, library_entry_candidates,
    mem_loop,
};
mod memory;
mod page_table;
mod period_idle;
pub mod region_abi;
mod registers;
mod remembered;
mod report;
mod snapshot;
pub mod states;
#[cfg(all(
    feature = "play-v2",
    target_arch = "aarch64",
    any(target_os = "linux", target_os = "macos")
))]
mod step_idle;
#[cfg(all(feature = "desktop", not(target_arch = "wasm32")))]
mod waits;
pub use period_idle::PeriodIdleStats;
#[cfg(all(
    feature = "play-v2",
    target_arch = "aarch64",
    any(target_os = "linux", target_os = "macos")
))]
pub use step_idle::StepIdleStats;

use ppc::{Cpu, Error, Fault, MSR_EE, MSR_IP, MSR_ME, MSR_PR, Op};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

#[repr(C)]
#[derive(Default, Serialize)]
struct FloatCounts {
    /// Native instructions, indexed by FPSCR[NI].
    #[serde(skip)]
    fast: [u64; 2],
    rounding_mode: u64,
    exception_enabled: u64,
    record: u64,
    exact_operation: u64,
    not_translated: u64,
    // Subset of exact execution that reached an inline arithmetic guard.
    inline_fallback: u64,
    #[serde(skip_serializing_if = "is_zero")]
    paired_batch_hits: u64,
    #[serde(skip_serializing_if = "is_zero")]
    paired_batch_misses: u64,
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

/// The interface between translated code and this runtime (spec 01b section 3). Raising it makes
/// every built game need a rebuild. Raise it when a line of `game_interface.txt` must change, or
/// when what a listed function, field or dispatch id means does.
pub const INTERFACE_VERSION: u32 = 33;
/// V2 dispatch entries use six low bits to select a block. Legacy tables use five.
pub const PLAY_INTERFACE_VERSION: u32 = INTERFACE_VERSION | (1 << 31);
/// Bounds each of the generated and runtime call chains in a Wasm Play v2 build.
/// Large regions can require tens of KiB of engine stack per frame.
pub const WASM_PLAY_CALL_DEPTH: u32 = 16;
const RUNTIME_CALL_DEPTH: u32 = if cfg!(all(feature = "play-v2", target_arch = "wasm32")) {
    WASM_PLAY_CALL_DEPTH
} else {
    64
};

#[derive(Default, Clone)]
pub(crate) struct U32Hasher(u64);

impl std::hash::Hasher for U32Hasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        let x = u64::from(i).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.0 = x ^ (x >> 32);
    }
}

#[derive(Default, Clone)]
pub(crate) struct U32BuildHasher;

impl std::hash::BuildHasher for U32BuildHasher {
    type Hasher = U32Hasher;

    #[inline]
    fn build_hasher(&self) -> U32Hasher {
        U32Hasher(0)
    }
}

type LineMap<V> = HashMap<u32, V, U32BuildHasher>;

pub(crate) const LINE_CACHE_SIZE: usize = 1024;
pub(crate) const LINE_CACHE_MASK: usize = LINE_CACHE_SIZE - 1;
/// Decoded lines kept beyond the line cache, so a line that the direct-mapped cache evicted
/// is not decoded again. Entries are matched by their words, so writes need no invalidation.
const DECODED_LINES_LIMIT: usize = 1 << 16;

#[derive(Clone)]
pub(crate) struct CachedLine {
    pub(crate) line: u32,
    pub(crate) words: [u32; 8],
    pub(crate) ops: Rc<[Op; 8]>,
}

/// The line the fallback executor is stepping through: inside one bound region, under the
/// translation and code visibility in `guard`, with the slots that have translated entries.
/// Spec 05 section 3: a dispatch per operation, not per decode.
struct FallbackLine {
    ea: u32,
    guard: u64,
    entries: u8,
    words: [u32; 8],
    ops: Rc<[Op; 8]>,
}

#[cfg(feature = "play-v2")]
const UNBOUND_LINE_MASK: usize = 4095;

/// Only slots that have individually failed binding can bypass discovery outside sections.
#[cfg(feature = "play-v2")]
struct UnboundLine {
    line: FallbackLine,
    /// The physical line; under the page table, the instruction TLB must still map to it.
    physical: u32,
    paged: bool,
    /// `Machine::unbound_stamp` and the line's own version when it was kept.
    stamp: (u64, u64, u64),
    version: u32,
}

/// Counts of the invalidations of each physical instruction line, by its low bits.
const LINE_VERSIONS: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Profile {
    GameCube,
    Wii,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    pub profile: Profile,
    pub pvr: u32,
    pub core_hz: u32,
    pub bus_hz: u32,
    pub cycles_per_instruction: u32,
    pub pal: bool,
}

impl Config {
    pub const fn new(profile: Profile) -> Self {
        let (core_hz, bus_hz, pvr) = match profile {
            Profile::GameCube => (486_000_000, 162_000_000, 0x0008_3214),
            Profile::Wii => (729_000_000, 243_000_000, 0x0008_7102),
        };
        Self {
            profile,
            pvr,
            core_hz,
            bus_hz,
            cycles_per_instruction: 1,
            pal: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadRequest {
    pub offset: u64,
    pub address: u32,
    pub size: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stop {
    Budget,
    Waiting(ReadRequest),
    Halted(u32),
    Stm(wii::StmAction, u32),
    /// Start the title with this identifier (spec 07 section 2).
    Launch(u64),
    Fatal(String),
    /// The Wii Menu began to format the console, at this path; nothing was deleted (spec 03h
    /// section 6.2).
    FormatRefused(String),
    /// Start the disc the Wii Menu has in its drive; the game code it read from it (spec 03h
    /// section 5.3).
    LaunchDisc([u8; 4]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    External(bool),
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExceptionRecord {
    pub kind: Fault,
    pub time: u64,
    pub srr0: u32,
    pub srr1: u32,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct HandlerEntry {
    first: ExceptionRecord,
    vector: u32,
    faults: u16,
}

type HardwareEvent = ((u64, u64), usize);

#[derive(Clone, Copy, PartialEq, Eq)]
struct EntryKey {
    pc: u32,
    translated: bool,
    mapping: u64,
    code: u64,
}

/// Separate counters for opt-in wider idle skips (spec 05 section 9).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct FastIdleStats {
    /// Number of times a taken idle back edge elided one or more complete iterations.
    pub fast_idle_loops_skipped: u64,
    /// Number of guest instructions elided by those skips.
    pub fast_idle_instructions_skipped: u64,
}

/// Why a direct Play function left an `rfi` to dispatch instead of continuing at its target
/// (`Machine::play_rfi`), for `--stats`.
#[cfg(feature = "play-layout")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RfiUnwind {
    /// The run deadline or a stop came before the instruction ran or right after it.
    Stopped,
    /// The instruction raised an exception, or the service after it took an interrupt.
    Exception,
    /// The new MSR differs from the old one in a bit other than EE and RI.
    Msr,
    /// An execution limit is due, so dispatch services before going on: an event, the
    /// decrementer, or an interrupt that enabling EE made deliverable.
    Service,
    /// The running direct functions were entered from a region outside the direct ABI, to
    /// which dispatch returns after the instruction.
    Nested,
    /// The target has no bound translation, needs its entry checked, or is not the entry
    /// of a direct Play function.
    Target,
    /// No slice fits before the next execution limit.
    Slice,
}

/// `rfi` instructions of direct Play functions: continued at the target inside translated
/// code, and left to dispatch by reason (`RfiUnwind` order).
#[cfg(feature = "play-layout")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayRfiStats {
    pub inline: u64,
    pub unwound: [u64; RfiUnwind::Slice as usize + 1],
    /// The MSR bits outside EE and RI that `RfiUnwind::Msr` cases changed, ORed together.
    pub msr_bits: u32,
}

#[cfg(feature = "play-layout")]
impl PlayRfiStats {
    /// The `--stats` line: `play_rfi_inline=N play_rfi_unwound=M`, the unwound count by
    /// reason as `Reason=count` pairs, and the MSR bits that sent `rfi` back to dispatch.
    pub fn summary(&self) -> String {
        self.summary_for("rfi")
    }

    /// The same line for the instruction `name` (`rfi` or `isync`).
    pub fn summary_for(&self, name: &str) -> String {
        use RfiUnwind::*;
        let total: u64 = self.unwound.iter().sum();
        let reasons = [Stopped, Exception, Msr, Service, Nested, Target, Slice]
            .map(|reason| format!("{reason:?}={}", self.unwound[reason as usize]))
            .join(" ");
        format!(
            "play_{name}_inline={} play_{name}_unwound={total} play_{name}_unwound_by_reason={reasons} play_{name}_msr_bits={:#010x}",
            self.inline, self.msr_bits
        )
    }
}

/// Slots of `Machine::play_block_service_stats`: the outcome, plus `EDGE` for services at
/// tail transfers instead of blocks.
#[cfg(feature = "play-layout")]
pub struct PlayBlockService;

#[cfg(feature = "play-layout")]
impl PlayBlockService {
    /// Went on in place with the block fitting before the next event.
    pub const STAYED: usize = 0;
    /// Unwound to dispatch or the boundary path without servicing.
    pub const UNWOUND: usize = 1;
    pub const EDGE: usize = 2;
    pub const COUNT: usize = 4;

    /// The `--stats` line.
    pub fn summary(stats: &[u64; Self::COUNT]) -> String {
        let names = ["stay", "unwind"];
        let mut line = Vec::new();
        for (base, kind) in [(0, "block"), (Self::EDGE, "edge")] {
            for (slot, name) in names.iter().enumerate() {
                line.push(format!("play_{kind}_service_{name}={}", stats[base + slot]));
            }
        }
        line.join(" ")
    }
}

/// Slots of `DispatchMemo`, a power of two.
#[cfg(feature = "play-v2")]
const DISPATCH_MEMO_SLOTS: usize = 1024;
#[cfg(feature = "play-v2")]
const DISPATCH_MEMO_SHIFT: u32 = 32 - DISPATCH_MEMO_SLOTS.trailing_zeros();

/// The answers of `Machine::dispatch_next_id`, remembered by target. A lookup reads only the
/// target, `MSR[IR]` and the instruction BAT table (both covered by `Machine::call_guard`,
/// whose epoch advances whenever `sync_ibat_table` rebuilds the table, the visibility changes
/// or code is installed or restored), and the bindings (covered by `Code::generation`). So an
/// answer stays exact while both are what they were when it was remembered: when either
/// changes, `tag` moves on and every slot of an older tag misses. The state before the last
/// change keeps its tag, because an interrupt leaves the translated state and comes back to
/// it with the epoch and the bindings unchanged.
#[cfg(feature = "play-v2")]
struct DispatchMemo {
    guard: u64,
    generation: u64,
    tag: u32,
    /// The guard, generation and tag before the last change, and the newest tag given out.
    previous: (u64, u64, u32),
    newest: u32,
    /// Each slot: target, dispatch id, tag. Tag zero is never current.
    slots: [[u32; 3]; DISPATCH_MEMO_SLOTS],
    stats: DispatchStats,
}

#[cfg(feature = "play-v2")]
impl Default for DispatchMemo {
    fn default() -> Self {
        Self {
            // No guard is all ones: the epoch only reaches it after 2^62 bumps.
            guard: u64::MAX,
            generation: 0,
            tag: 0,
            previous: (u64::MAX, 0, 0),
            newest: 0,
            slots: [[0; 3]; DISPATCH_MEMO_SLOTS],
            stats: DispatchStats::default(),
        }
    }
}

/// Bound-entry lookups of `Machine::dispatch_next_id` and the boundary runs after aborts,
/// for `--stats`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DispatchStats {
    /// Lookups that reached the bound-entry table or the memo.
    pub lookups: u64,
    /// Of those, the lookups the memo answered.
    pub memo_hits: u64,
    /// Times the memo started over after the call guard or the bindings changed.
    pub memo_resets: u64,
    /// Lookups from translated code (`pprt_dispatch_next_id`: indirect calls of direct Play
    /// functions and region exits).
    pub from_code: u64,
    /// Blocks finished through the exact boundary path after an abort or a device access,
    /// and the instructions those runs executed.
    pub boundary_runs: u64,
    pub boundary_instructions: u64,
    /// `boundary_runs` by what sent the block to the boundary path, by `BoundaryOrigin`.
    pub boundary_runs_by_origin: [u64; BoundaryOrigin::COUNT],
}

/// What sent a block through the exact boundary path (`DispatchStats::boundary_runs_by_origin`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BoundaryOrigin {
    /// A Play v2 block whose cycles did not fit before the next event or the slice's end.
    Budget,
    /// A guard of a translated block failed (Play v2 block aborts).
    BlockAbort,
    /// The rest of a block after a device access.
    Device,
    /// Anything else: aborts of other translated code.
    #[default]
    Other,
}

impl BoundaryOrigin {
    pub const COUNT: usize = 4;
    const ALL: [Self; Self::COUNT] = [Self::Budget, Self::BlockAbort, Self::Device, Self::Other];

    fn name(self) -> &'static str {
        match self {
            Self::Budget => "budget",
            Self::BlockAbort => "block_abort",
            Self::Device => "device",
            Self::Other => "other",
        }
    }
}

impl DispatchStats {
    /// The `--stats` line.
    pub fn summary(&self) -> String {
        format!(
            "dispatch_lookups={} dispatch_memo_hits={} dispatch_memo_resets={} dispatch_from_code={} boundary_runs={} boundary_instructions={}",
            self.lookups,
            self.memo_hits,
            self.memo_resets,
            self.from_code,
            self.boundary_runs,
            self.boundary_instructions
        ) + &BoundaryOrigin::ALL
            .map(|origin| {
                format!(
                    " boundary_runs_{}={}",
                    origin.name(),
                    self.boundary_runs_by_origin[origin as usize]
                )
            })
            .concat()
    }
}

// Spec 01 section 5: translated code reads and writes the fields before `config` at fixed
// offsets (`region_abi::layout`). They hold only fixed-size integers so the offsets are the
// same on every target. Built games rely on them (spec 01b section 3): a new field for
// translated code goes right before `config`, never between the others.
#[repr(C)]
pub struct Machine {
    pub cpu: Cpu,
    pub time: u64,
    pub translated: u64,
    pending_clock_cycles: u64,
    pub fast_limit: u64,
    pub back_limit: u64,
    call_epoch: u64,
    /// Start cycle of the last translated leaf that returned using only direct RAM.
    idle_leaf_start: u64,
    library_short_calls: u64,
    region_pointers: region_abi::Pointers,
    interval: u16,
    pub entry_check_needed: bool,
    fast_mem_mask: u8,
    // Tests: treat EFB copies as pending without a render output.
    #[cfg(test)]
    test_pending_copies: bool,
    fast_idle: bool,
    library_options: u8,
    float_counts: FloatCounts,
    #[cfg(feature = "play-layout")]
    play_state: region_abi::PlayState,
    config: Config,
    pub fallback: u64,
    pub diagnostics: Vec<String>,
    pub last_exception: Option<ExceptionRecord>,
    handler_entry: Option<HandlerEntry>,
    report: Option<report::Observations>,
    /// The views with RAM and without (`GuestRam::views`).
    #[cfg(feature = "play-layout")]
    load_views: [u64; 2],
    mem1: guest_ram::GuestRam,
    mem2: guest_ram::GuestRam,
    dsp_dirty: Option<Box<hw::quantum::Dirty>>,
    locked: Box<[u8; 0x4000]>,
    dbat_key: memory::DbatKey,
    dbat_valid: bool,
    dbat_mem_mask: u8,
    dbat_mmio_fast: bool,
    watched1: gfx::output::Watched1,
    copy_lines: gfx::output::CopyLines,
    watched2: gfx::output::Watched2,
    #[cfg(feature = "play-layout")]
    watched_pages: gfx::output::WatchedPages,
    pub dbat_read: Box<[u32; 32768]>,
    pub dbat_write: Box<[u32; 32768]>,
    dbat_cache: Box<[u8; 32768]>,
    /// The inputs the live DBAT tables were last built from, if they were ever built.
    dbat_built: Option<memory::DbatBuild>,
    /// Earlier DBAT builds, most recently used first.
    dbat_spares: Vec<memory::DbatSpare>,
    ibat_key: memory::IbatKey,
    ibat_valid: bool,
    ibat_canonical: bool,
    /// Whether every RAM alias in the instruction BATs maps its bank contiguously from the
    /// bank's start (`uses_contiguous_instruction_aliases`), and where a MEM2 alias that
    /// stops short of the bank ends. A translated region across that end needs entry checks.
    ibat_contiguous: bool,
    ibat_mem2_cut: Option<u32>,
    ibat_boot_mem1_len: u32,
    ibat_generation: u64,
    ibat_read: Box<[u32; 32768]>,
    bus: Box<dyn Bus>,
    unclaimed: std::collections::HashSet<u32>,
    reservation: Option<u32>,
    instructions: remembered::Remembered,
    line_cache: Box<[Option<CachedLine>; LINE_CACHE_SIZE]>,
    decoded_lines: LineMap<CachedLine>,
    fallback_line: Option<FallbackLine>,
    fallback_counts: FallbackCounts,
    unopened_kinds: Box<UnopenedKinds>,
    lowered: code::LoweredOps,
    #[cfg(feature = "play-layout")]
    play_rfi: PlayRfiStats,
    /// The same for `isync`, which continues at the next instruction.
    #[cfg(feature = "play-layout")]
    play_isync: PlayRfiStats,
    /// In-place services of direct Play functions (`Machine::play_block_service`), for
    /// `--stats`, by `PlayBlockService`.
    #[cfg(feature = "play-layout")]
    play_block_service: [u64; PlayBlockService::COUNT],
    /// What sent the next boundary run through the interpreter (`BoundaryOrigin`); the run
    /// counts it and resets it.
    boundary_origin: BoundaryOrigin,
    idle_skipped: u64,
    fast_idle_stats: FastIdleStats,
    code: Code,
    original_call_table: Vec<RegionFn>,
    pub call_table: Vec<RegionFn>,
    /// Spec 05c: the code-size tier policy of a tiered Play v2 build, which its generated
    /// code sets when it installs its call table; `None` in every other build. The run
    /// report names it (`full` for an untiered Play v2 build).
    #[doc(hidden)]
    pub play_tiers: Option<&'static str>,
    // The last successful region entry check of each region (see `verify_region_entry`).
    entry_memo: Box<[Option<EntryKey>]>,
    boundary_lengths: &'static [u8],
    limits_dirty: bool,
    started: bool,
    visibility: u64,
    fraction: u128,
    tb: u64,
    decrementer_pending: bool,
    decrementer_deadline: u64,
    external: bool,
    resets: bool,
    events: BTreeMap<(u64, u64), Event>,
    next_event_id: u64,
    hardware: Option<hw::Chipset>,
    hardware_due: u64,
    hardware_events: [Option<(u64, u64)>; hw::DEADLINES],
    next_non_processor_event: Option<HardwareEvent>,
    hardware_schedule_dirty: bool,
    host: Box<dyn Host>,
    render_output: Option<Box<gfx::output::Output>>,
    ipc_services: hw::Services,
    force_fallback: bool,
    coverage: Option<Box<coverage::Coverage>>,
    stop_pc: Option<u32>,
    yielded: bool,
    render_backpressure: bool,
    stop: Option<Stop>,
    fast_state: bool,
    fast_options: bool,
    library: Option<Box<library::Library>>,
    period_idle: period_idle::PeriodIdle,
    #[cfg(all(
        feature = "play-v2",
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "macos")
    ))]
    step_idle: step_idle::StepIdle,
    play_run: Option<snapshot::PlayRun>,
    #[cfg(feature = "desktop")]
    play_display: Option<report::PlayDisplay>,
    /// Graphics FIFO attribution is on (spec 05 §10.6.4).
    gx_coverage: bool,
    /// Address of the store translated code is performing through the runtime.
    pub(crate) region_store_pc: u32,
    #[cfg(feature = "play-v2")]
    unbound_lines: Box<[Option<UnboundLine>]>,
    line_versions: Box<[u32]>,
    /// Advances when the effective addresses of instructions may map differently.
    mapping_epoch: u64,
    jit: Option<Box<jit::Jit>>,
    /// Page-table translations (01 §4).
    tlb: Box<page_table::Tlb>,
    #[cfg(feature = "play-v2")]
    dispatch_memo: Box<DispatchMemo>,
    #[cfg(not(feature = "play-v2"))]
    dispatch_stats: DispatchStats,
}

impl Machine {
    pub fn new(config: Config, bus: impl Bus + 'static) -> Self {
        let mut cpu = Cpu::default();
        cpu.spr[22] = u32::MAX;
        if config.profile == Profile::Wii {
            cpu.spr[1011] = 0x8000_0000;
        }
        let (mem1, mem2) = {
            // Guest RAM costs the browser only the pages the guest writes (spec 05d).
            let _pages = browser_heap::untouched();
            guest_ram::GuestRam::banks(config.profile == Profile::Wii)
        };
        let mut machine = Self {
            cpu,
            config,
            region_pointers: region_abi::Pointers::default(),
            #[cfg(feature = "play-layout")]
            play_state: region_abi::PlayState::default(),
            time: 0,
            translated: 0,
            fallback: 0,
            diagnostics: Vec::new(),
            last_exception: None,
            handler_entry: None,
            report: None,
            #[cfg(feature = "play-layout")]
            load_views: mem1.views().into(),
            mem1,
            mem2,
            locked: Box::new([0; 0x4000]),
            dsp_dirty: None,
            dbat_key: memory::DbatKey::default(),
            dbat_valid: false,
            dbat_mem_mask: 0,
            fast_mem_mask: 0,
            #[cfg(test)]
            test_pending_copies: false,
            dbat_mmio_fast: false,
            watched1: gfx::output::unwatched(),
            copy_lines: gfx::output::no_copy_lines(),
            watched2: gfx::output::unwatched(),
            #[cfg(feature = "play-layout")]
            watched_pages: gfx::output::no_watched_pages(),
            dbat_read: vec![u32::MAX; 32768]
                .into_boxed_slice()
                .try_into()
                .expect("fixed-width slice"),
            dbat_write: vec![u32::MAX; 32768]
                .into_boxed_slice()
                .try_into()
                .expect("fixed-width slice"),
            dbat_cache: vec![0; 32768]
                .into_boxed_slice()
                .try_into()
                .expect("fixed-width slice"),
            dbat_built: None,
            dbat_spares: Vec::new(),
            ibat_key: memory::IbatKey::default(),
            ibat_valid: false,
            ibat_canonical: false,
            ibat_contiguous: false,
            ibat_mem2_cut: None,
            ibat_boot_mem1_len: 0,
            ibat_generation: 0,
            entry_check_needed: true,
            call_epoch: 0,
            idle_leaf_start: u64::MAX,
            library_short_calls: 0,
            ibat_read: vec![u32::MAX; 32768]
                .into_boxed_slice()
                .try_into()
                .expect("fixed-width slice"),
            bus: Box::new(bus),
            unclaimed: Default::default(),
            reservation: None,
            instructions: Default::default(),
            line_cache: std::iter::repeat_with(|| None)
                .take(LINE_CACHE_SIZE)
                .collect::<Vec<_>>()
                .into_boxed_slice()
                .try_into()
                .ok()
                .expect("fixed line cache length"),
            decoded_lines: LineMap::default(),
            fallback_line: None,
            #[cfg(feature = "play-v2")]
            unbound_lines: (0..=UNBOUND_LINE_MASK).map(|_| None).collect(),
            line_versions: vec![0; LINE_VERSIONS].into(),
            mapping_epoch: 0,
            jit: None,
            tlb: Box::default(),
            #[cfg(feature = "play-v2")]
            dispatch_memo: Box::default(),
            #[cfg(not(feature = "play-v2"))]
            dispatch_stats: DispatchStats::default(),
            fallback_counts: FallbackCounts::default(),
            unopened_kinds: Box::default(),
            lowered: code::LoweredOps::default(),
            #[cfg(feature = "play-layout")]
            play_rfi: PlayRfiStats::default(),
            #[cfg(feature = "play-layout")]
            play_isync: PlayRfiStats::default(),
            #[cfg(feature = "play-layout")]
            play_block_service: [0; PlayBlockService::COUNT],
            boundary_origin: BoundaryOrigin::Other,
            idle_skipped: 0,
            fast_idle: false,
            float_counts: Default::default(),
            fast_state: false,
            fast_options: false,
            library: None,
            library_options: 0,
            period_idle: period_idle::PeriodIdle::default(),
            #[cfg(all(
                feature = "play-v2",
                target_arch = "aarch64",
                any(target_os = "linux", target_os = "macos")
            ))]
            step_idle: step_idle::StepIdle::default(),
            play_run: None,
            #[cfg(feature = "desktop")]
            play_display: None,
            gx_coverage: false,
            region_store_pc: 0,
            fast_idle_stats: FastIdleStats::default(),
            code: Code::default(),
            original_call_table: Vec::new(),
            call_table: Vec::new(),
            play_tiers: None,
            entry_memo: Box::new([]),
            boundary_lengths: &[],
            fast_limit: 0,
            back_limit: 0,
            limits_dirty: true,
            pending_clock_cycles: 0,
            started: false,
            visibility: 0,
            fraction: 0,
            tb: 0,
            decrementer_pending: false,
            decrementer_deadline: 0,
            external: false,
            resets: false,
            events: BTreeMap::new(),
            next_event_id: 0,
            interval: 0,
            hardware: None,
            hardware_due: u64::MAX,
            hardware_events: [None; hw::DEADLINES],
            next_non_processor_event: None,
            hardware_schedule_dirty: false,
            host: Box::new(hw::SilentHost),
            ipc_services: Default::default(),
            force_fallback: false,
            coverage: None,
            render_output: None,
            stop_pc: None,
            yielded: false,
            render_backpressure: false,
            stop: None,
        };
        machine.set_fast_mem_mask(0);
        machine.refresh_region_pointers();
        machine
    }

    /// Publish the buffers translated code addresses directly. Called whenever one of them is
    /// replaced; the buffers themselves never move.
    fn refresh_region_pointers(&mut self) {
        self.disarm_inline_gather();
        self.region_pointers = region_abi::Pointers {
            mem1: region_abi::address(self.mem1.as_ptr()),
            // Stores use the address loads use, so a page has one translation in the host.
            mem2: match self.mem1.views() {
                (0, _) => region_abi::address(self.mem2.as_ptr()),
                (view, _) => view + 0x9000_0000,
            },
            dsp_dirty: self
                .dsp_dirty
                .as_deref()
                .map_or(0, |dirty| region_abi::address(std::ptr::from_ref(dirty))),
            watched1: region_abi::address(self.watched1.as_ptr()),
            watched2: region_abi::address(self.watched2.as_ptr()),
            copy_lines: region_abi::address(self.copy_lines.as_ptr()),
            dbat_cache: region_abi::address(self.dbat_cache.as_ptr()),
        };
        #[cfg(feature = "play-layout")]
        {
            self.play_state.watched_pages = region_abi::address(self.watched_pages.as_ptr());
        }
    }

    pub fn attach_gamecube(
        &mut self,
        config: HardwareConfig,
        rom: Vec<u8>,
        disc_size: Option<u64>,
        host: impl Host + 'static,
    ) {
        self.dsp_dirty = None;
        self.refresh_region_pointers();
        self.hardware = Some(hw::Chipset::new(
            config,
            rom,
            disc_size,
            self.config.profile == Profile::Wii,
        ));
        self.host = Box::new(host);
        self.hardware_due = u64::MAX;
        self.hardware_events = [None; hw::DEADLINES];
        self.next_non_processor_event = None;
        self.hardware_schedule_dirty = false;
    }

    pub fn insert_memory_card(
        &mut self,
        slot: alchemii_card::Slot,
        image: Vec<u8>,
    ) -> Result<(), String> {
        self.hardware
            .as_mut()
            .ok_or("no console hardware attached")?
            .insert_card(slot, image, self.config.core_hz)?;
        self.disarm_inline_gather();
        self.hardware_schedule_dirty = true;
        Ok(())
    }

    pub fn memory_cards(&self) -> Option<&[Option<alchemii_card::Card>; 2]> {
        self.hardware.as_ref().map(|hardware| hardware.cards())
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn memory_cards_mut(&mut self) -> Option<&mut [Option<alchemii_card::Card>; 2]> {
        self.hardware.as_mut().map(|hardware| hardware.cards_mut())
    }

    #[cfg(all(feature = "desktop", not(target_arch = "wasm32")))]
    pub(crate) fn attach_fast_dsp(&mut self, fast: hw::quantum::FastDsp) -> Result<(), String> {
        self.drain_fast_dsp(true)?;
        let hardware = self
            .hardware
            .as_mut()
            .ok_or("no console hardware attached")?;
        hardware.set_fast_dsp(fast, 0);
        self.dsp_dirty = Some(Box::new(hw::quantum::Dirty::new([
            self.mem1.len(),
            self.mem2.len(),
            hw::AUX_SIZE,
        ])));
        self.refresh_region_pointers();
        self.disarm_inline_gather();
        self.hardware_schedule_dirty = true;
        Ok(())
    }

    fn drain_fast_dsp(&mut self, detach: bool) -> Result<(), String> {
        if self.dsp_dirty.is_none() {
            return Ok(());
        }
        let result = self.hardware_operation(self.time, |hw, cx| hw.advance_fast_dsp(cx, false));
        self.refresh_hardware_schedule();
        if detach {
            if let Some(hardware) = &mut self.hardware {
                hardware.take_fast_dsp();
            }
            self.dsp_dirty = None;
            self.refresh_region_pointers();
        }
        result.unwrap_or(Ok(()))
    }

    fn start_fast_dsp(&mut self) -> bool {
        if self.dsp_dirty.is_none()
            || !self
                .hardware
                .as_ref()
                .is_some_and(hw::Chipset::fast_dsp_ready)
        {
            return false;
        }
        if let Some(Err(error)) =
            self.hardware_operation(self.time, |hw, cx| hw.advance_fast_dsp(cx, true))
        {
            self.set_stop(Stop::Fatal(error));
        }
        true
    }

    /// Request high-level audio for qualified DSP uploads.
    pub fn request_audio_hle(&mut self) {
        if let Some(hardware) = &mut self.hardware {
            hardware.request_audio_hle();
        }
    }

    pub fn configure_dsp(
        &mut self,
        silent: bool,
        irom: Option<&[u16]>,
        coefficients: Option<&[u16]>,
    ) -> Result<(), String> {
        self.drain_fast_dsp(false)?;
        let hardware = self
            .hardware
            .as_mut()
            .ok_or("no console hardware attached")?;
        let configured =
            hardware.configure_dsp(silent, irom, coefficients, self.time, self.config.core_hz);
        self.disarm_inline_gather();
        self.hardware_schedule_dirty = true;
        if configured {
            Ok(())
        } else {
            Err("DSP images must contain 4096 IROM words and 2048 coefficient words".into())
        }
    }

    /// Install an owned display command sink before running a machine.
    pub fn set_render_sink(&mut self, mode: RenderMode, sink: impl rendering::Sink + 'static) {
        self.resolve_all_copies();
        let output = gfx::output::Output::new(mode, sink, self.mem1.len(), self.mem2.len());
        self.watched1 = output.ram.watched1();
        self.watched2 = output.ram.watched2();
        self.copy_lines = output.copy_line_map();
        #[cfg(feature = "play-layout")]
        {
            self.watched_pages = output.watched_pages();
        }
        self.refresh_region_pointers();
        self.render_output = Some(Box::new(output));
        self.update_fast_mem_mask();
    }

    /// Track host-only display aspects without changing the current renderer.
    pub fn detect_display_aspect(&mut self) {
        self.set_display_aspect_detection(true);
    }

    /// Without it a Wii title still has the shape of the console's own setting (spec 04c
    /// section 2.1).
    pub fn set_display_aspect_detection(&mut self, enabled: bool) {
        if !enabled && self.config.profile != Profile::Wii {
            if let Some(output) = &mut self.render_output {
                output.aspect = None;
                output.sink.window_field(rendering::WindowField::default());
            }
            return;
        }
        struct MetadataOnly;
        impl rendering::Sink for MetadataOnly {
            fn submit(&mut self, _: rendering::Command) {}
        }

        if self.render_output.is_none() {
            self.set_render_sink(RenderMode::Mirror, MetadataOnly);
            self.render_output
                .as_mut()
                .expect("render capture enabled")
                .capture_commands = false;
        }
        self.render_output
            .as_mut()
            .expect("render capture enabled")
            .aspect
            .get_or_insert_with(Box::default)
            .console_only = !enabled;
    }

    pub fn register_ipc_service(&mut self, path: String, service: impl hw::IpcService + 'static) {
        self.ipc_services.custom.insert(path, Box::new(service));
    }

    pub fn initialize_wii_services(
        &mut self,
        disc: wii::DiscInfo,
        info: &alchemii_wii::ConsoleInfo,
        settings: &alchemii_wii::ConsoleSettings,
    ) -> Result<(), String> {
        self.initialize_wii_services_with_executable(disc, info, settings, None)
    }

    fn initialize_wii_services_with_executable(
        &mut self,
        disc: wii::DiscInfo,
        info: &alchemii_wii::ConsoleInfo,
        settings: &alchemii_wii::ConsoleSettings,
        executable: Option<hw::ExtensionExecutable<'_>>,
    ) -> Result<(), String> {
        let files =
            wii::BootFiles::new(disc.title(), info, settings).map_err(|error| error.to_string())?;
        let hardware = self
            .hardware
            .as_mut()
            .filter(|_| self.config.profile == Profile::Wii)
            .ok_or("Wii services require Wii hardware")?;
        self.host.initialize_wii_storage(&files)?;
        self.ipc_services.wii = hardware.initialize_wii(disc);
        self.ipc_services.picture_defaults.widescreen = settings.widescreen;
        self.ipc_services.extension_key_block =
            hardware.boot_storage(self.host.wii_storage(), &files, executable)?;
        Ok(())
    }

    pub fn wii_storage_changes(&mut self, flush: bool) -> Vec<alchemii_wii::storage::Change> {
        self.hardware
            .as_mut()
            .map_or_else(Vec::new, |hardware| hardware.storage_changes(flush))
    }

    /// Reads without host data yet. IDs stay valid across save and restore and can be
    /// completed independently in any order.
    pub fn wii_reads(&self) -> impl Iterator<Item = (u64, &wii::DiscRead)> {
        self.hardware.iter().flat_map(hw::Chipset::wii_reads)
    }

    /// Configure the extension topology on a Wii Remote, indexed from zero.
    pub fn plug_remote_extension(
        &mut self,
        index: usize,
        kind: alchemii_wii::remote::ExtensionKind,
        motion_plus: bool,
    ) {
        let (now, hz) = (self.time, self.config.core_hz);
        if index < 4
            && let Some(hardware) = &mut self.hardware
        {
            hardware.plug_remote_extension(index, kind, motion_plus, now, hz);
        }
    }

    pub fn unknown_extension_keys(&self) -> [u64; 4] {
        self.hardware
            .as_ref()
            .map_or([0; 4], hw::Chipset::unknown_extension_keys)
    }

    pub fn complete_wii_read(&mut self, id: u64, data: Option<Vec<u8>>) -> Result<(), String> {
        match self.with_hardware(|hardware, cx| hardware.complete_wii_read(id, data, cx)) {
            Some(true) => Ok(()),
            _ => Err(format!("no pending Wii disc read {id}")),
        }
    }

    pub fn press_wii_button(&mut self, button: wii::Button) {
        self.with_hardware(|hardware, cx| hardware.wii_button(button, cx));
    }

    pub fn fifo_bytes(&self) -> u64 {
        self.hardware.as_ref().map_or(0, hw::Chipset::fifo_bytes)
    }

    /// The GX decoder's command counts.
    pub fn gx_counts(&self) -> alchemii_gx::Counts {
        self.hardware
            .as_ref()
            .map_or_else(Default::default, hw::Chipset::gx_counts)
    }

    /// `--stats`: the blocks watched for texture and copy changes, their rebuilds, and the
    /// draws whose textures were confirmed unchanged instead of captured again.
    pub fn gx_watch_statistics(&self) -> Option<gfx::output::WatchStatistics> {
        self.render_output
            .as_ref()
            .map(|output| output.watch_statistics())
    }

    /// FIFO blocks decoded, and those decoded from a linked burst's bytes in hand.
    pub fn fifo_blocks(&self) -> (u64, u64) {
        self.hardware
            .as_ref()
            .map_or((0, 0), hw::Chipset::fifo_blocks)
    }

    /// Spec 05 section 7: lets tests compare DSP steps run in batches up to the next step the
    /// CPU could see with one DSP step per service.
    #[doc(hidden)]
    pub fn set_dsp_batching(&mut self, batched: bool) {
        if let Some(hardware) = &mut self.hardware {
            hardware.set_dsp_stepwise(!batched);
        }
        self.refresh_hardware_schedule();
    }

    /// Enable wider idle-loop skipping (spec 05 section 9).
    pub fn set_fast_idle(&mut self, enabled: bool) {
        self.fast_idle = enabled;
    }

    /// Whether translated loops may use wider idle skipping.
    #[inline]
    pub fn fast_idle_enabled(&self) -> bool {
        self.fast_idle
    }

    /// Statistics for wider idle skips, separate from the exact idle count.
    pub fn fast_idle_stats(&self) -> FastIdleStats {
        self.fast_idle_stats
    }

    /// Enable or disable the opt-in native template JIT for undiscovered guest code.
    /// Has no effect on unsupported platforms (WebAssembly, non-aarch64-Linux).
    pub fn set_jit(&mut self, enabled: bool) {
        if enabled && jit::supported() {
            if self.jit.is_none() {
                self.jit = Some(Box::new(jit::Jit::new()));
            }
        } else {
            self.jit = None;
        }
    }

    /// Count the instructions the evaluator runs by kind, for `jit_stats`. Off by default: it
    /// costs time on every one of them.
    pub fn count_jit_eval_ops(&mut self, enabled: bool) {
        if let Some(jit) = &mut self.jit {
            jit.count_ops = enabled;
        }
    }

    /// Whether the opt-in native template JIT is active on this machine.
    #[inline]
    pub fn jit_enabled(&self) -> bool {
        self.jit.is_some()
    }

    /// Host execution counters for the opt-in native template JIT.
    pub fn jit_stats(&self) -> JitStats {
        self.jit
            .as_deref()
            .map_or_else(JitStats::default, jit::Jit::stats)
    }

    pub fn force_fallback(&mut self, force: bool) {
        self.force_fallback = force;
        self.fallback_line = None;
    }

    pub fn run_to_pc(&mut self, budget: u64, address: u32) -> Stop {
        self.stop_pc = Some(address);
        self.suspend_bulk();
        let result = self.run(budget);
        self.stop_pc = None;
        result
    }

    pub fn config(&self) -> Config {
        self.config
    }

    pub fn install(&mut self, table: &'static RuntimeTable) -> Result<(), String> {
        if table.version != INTERFACE_VERSION
            && !(cfg!(feature = "play-v2") && table.version == PLAY_INTERFACE_VERSION)
        {
            return Err(format!(
                "runtime interface version {} does not match generated version {}",
                INTERFACE_VERSION, table.version
            ));
        }
        // A Wii game's Play code has no other way to read RAM. Compact code, for browsers, checks
        // addresses.
        #[cfg(not(target_arch = "wasm32"))]
        if table.version == PLAY_INTERFACE_VERSION
            && self.config.profile == Profile::Wii
            && self.mem1.views().0 == 0
        {
            return Err(guest_ram::NO_ROOM.to_owned());
        }
        self.code = Code::new(table);
        if let Some(library) = &mut self.library {
            library.invalidate(None);
        }
        self.jit_invalidate_all();
        self.bump_mapping_epoch();
        self.original_call_table.clear();
        self.call_table.clear();
        self.entry_memo = Box::new([]);
        self.boundary_lengths = &[];
        self.sync_call_table();
        Ok(())
    }

    /// Installs generated functions and their batchable block lengths in dispatch order.
    pub fn init_call_table(&mut self, shards: &[&[RegionFn]], boundary_lengths: &'static [u8]) {
        if !self.call_table.is_empty() {
            return;
        }
        let total: usize = shards.iter().map(|s| s.len()).sum();
        let mut table = Vec::with_capacity(total);
        for shard in shards {
            table.extend_from_slice(shard);
        }
        self.entry_memo = vec![None; table.len() + 1].into_boxed_slice();
        self.call_table
            .resize(table.len(), code::invalidated_region_stub);
        self.original_call_table = table;
        self.boundary_lengths = boundary_lengths;
        self.sync_call_table();
    }

    fn sync_call_table(&mut self) {
        #[cfg(feature = "play-layout")]
        {
            self.play_state.code_dirty = self.play_state.code_dirty.wrapping_add(1);
            self.play_state.stale = 1;
        }
        self.code
            .sync_call_table(&self.original_call_table, &mut self.call_table);
        if self.ibat_mem2_cut.is_some() {
            self.update_ibat_canonical();
            self.update_entry_check();
        } else {
            self.refresh_entry_check();
        }
    }

    #[inline]
    pub fn run_regions(&mut self, mut id: u32, deadline: u64) {
        // Anything outside translated code may have changed what an inline append needs.
        self.disarm_inline_gather();
        let bits = self.code.region_bits();
        let entries = 1 << bits;
        if id >= entries && self.limits_dirty {
            self.refresh_execution_limits(deadline);
        }
        while id >= entries {
            let region = ((id >> bits) - 1) as usize;
            let block = id & (entries - 1);
            id = self.call_table[region](self, block, deadline, 0);
        }
        match id {
            1 => self.compiled_relocated(deadline),
            2 => {
                self.compiled_boundary_step(deadline, 0, false);
            }
            _ => {}
        }
    }

    #[inline]
    pub fn region_mapped(&self, base_pc: u32, end_pc: u32) -> bool {
        self.can_link_region(base_pc, end_pc)
    }

    #[inline]
    fn can_link_region(&self, from_pc: u32, to_pc: u32) -> bool {
        if (from_pc ^ to_pc) < 0x1000 {
            return true;
        }
        if (from_pc ^ to_pc) < 0x20000 {
            // Within one BAT block; `can_link` also answers for 4 KiB page-table pages.
            return self.can_link(from_pc, to_pc);
        }
        // The OR bounds both offsets with one comparison. The full BAT check covers
        // any addresses outside this conservative shortcut.
        let offsets = (from_pc ^ 0x8000_0000) | (to_pc ^ 0x8000_0000);
        offsets < self.ibat_boot_mem1_len || self.can_link(from_pc, to_pc)
    }

    #[inline]
    pub(crate) fn update_entry_check(&mut self) {
        // A canonical table maps the whole bank if the boot alias starts at physical zero.
        // The proof matches the cached table until sync_ibat_table rebuilds both.
        self.ibat_boot_mem1_len = if self.ibat_canonical && self.ibat_read[0x8000_0000 >> 17] == 0 {
            self.mem1.len() as u32
        } else {
            0
        };
        self.refresh_entry_check();
    }

    #[inline]
    fn refresh_entry_check(&mut self) {
        self.entry_check_needed = self.code.requires_entry_check()
            || !self.ibat_valid
            || !self.ibat_canonical
            || self.cpu.msr & ppc::MSR_IR == 0;
    }

    /// Checks the instruction mapping and code visibility for a translated region.
    ///
    /// The answer depends only on the PC, MSR[IR], the instruction BAT table and the code
    /// bindings. The call epoch advances on instruction mapping or visibility changes.
    /// The code generation advances when bindings change, and `install` clears the memo.
    #[inline(never)]
    pub fn verify_region_entry(
        &mut self,
        base_pc: u32,
        end_pc: u32,
        region_id: u32,
        entry: u32,
    ) -> bool {
        if !self.ibat_valid && self.cpu.msr & ppc::MSR_IR != 0 {
            return false;
        }
        let key = EntryKey {
            pc: self.cpu.pc,
            translated: self.cpu.msr & ppc::MSR_IR != 0,
            mapping: self.call_epoch,
            code: self.code.generation(),
        };
        if let Some(Some(memo)) = self.entry_memo.get(region_id as usize)
            && *memo == key
        {
            debug_assert!(self.check_region_entry(base_pc, end_pc, region_id, entry));
            return true;
        }
        let passed = self.check_region_entry(base_pc, end_pc, region_id, entry);
        if passed && let Some(slot) = self.entry_memo.get_mut(region_id as usize) {
            *slot = Some(key);
        }
        passed
    }

    #[inline]
    fn check_region_entry(&self, base_pc: u32, end_pc: u32, region_id: u32, entry: u32) -> bool {
        self.region_mapped(base_pc, end_pc)
            && (!self.code.has_sections() || self.verify_region_binding(region_id, entry))
    }

    #[inline]
    fn verify_region_binding(&self, region_id: u32, entry: u32) -> bool {
        let id = (region_id << self.code.region_bits()) | entry;
        id != 0 && self.bound_instruction_id(self.cpu.pc) == id
    }

    #[inline]
    fn bound_instruction_id(&self, pc: u32) -> u32 {
        let boot_offset = pc ^ 0x8000_0000;
        if boot_offset < self.ibat_boot_mem1_len && pc & 3 == 0 && self.cpu.msr & ppc::MSR_IR != 0 {
            return self.code.bound_id_fast(boot_offset);
        }
        self.instruction_address_fast(pc)
            .map_or(0, |physical| self.code.bound_id_fast(physical))
    }

    #[inline]
    pub(crate) fn sync_clock(&mut self) {
        let delta = self.pending_clock_cycles;
        if delta != 0 {
            self.pending_clock_cycles = 0;
            self.advance_clock(delta);
        }
    }

    pub fn refresh_limits(&mut self, deadline: u64) {
        // The host can write CPU registers or time between runs.
        self.decrementer_deadline = 0;
        self.play_forget_quiet();
        self.play_forget_time_base();
        self.reclamp_dsp();
        self.update_fast_mem_mask();
        self.refresh_entry_check();
        self.refresh_execution_limits(deadline);
    }

    // In active execution, changes to an MSR translation bit, BAT, reservation, or
    // hardware-backed memory view already update or invalidate the affected cache.
    fn refresh_execution_limits(&mut self, deadline: u64) {
        self.limits_dirty = false;
        self.sync_clock();
        if !self.dbat_valid {
            self.sync_dbat_table();
        }
        if !self.ibat_valid {
            self.sync_ibat_table();
        }
        if self.stop.is_some()
            || self.yielded
            || self.render_backpressure
            || self.stop_pc.is_some()
            || self.handler_entry.is_some()
        {
            self.suspend_bulk();
            return;
        }
        let mut fast = deadline.min(self.hardware_due);
        // Sampled PCs need execution to stop at each mark; a plain report must not.
        if self.report_samples() {
            fast = fast.min(self.time.div_ceil(65_536) * 65_536);
        }
        let mut back = fast;
        if self.resets {
            back = 0;
        } else {
            if let Some((&(ev_time, _), _)) = self.events.first_key_value() {
                back = back.min(ev_time);
            }
            if self.cpu.msr & MSR_EE != 0 {
                if self.external
                    || self.decrementer_pending
                    || self.hardware.as_ref().is_some_and(hw::Chipset::interrupt)
                {
                    back = 0;
                } else {
                    back = back.min(self.scheduled_decrementer_deadline());
                }
            }
        }
        self.fast_limit = fast;
        self.back_limit = back;
    }

    #[inline]
    pub fn sync_region(&mut self, executed: u32, interval: u16) {
        self.interval = interval;
        if executed != 0 {
            self.advance_region_clock(executed);
        }
    }

    #[inline]
    fn advance_region_clock(&mut self, executed: u32) {
        let cycles = u64::from(executed) * u64::from(self.config.cycles_per_instruction);
        self.time += cycles;
        self.pending_clock_cycles += cycles;
        self.translated += u64::from(executed);
    }

    #[inline]
    pub fn region_interval(&self) -> u16 {
        self.interval
    }

    #[inline]
    fn invalidate_visibility(&mut self) {
        self.visibility = self.visibility.wrapping_add(1);
        self.bump_call_epoch();
    }

    /// What every remembered unbound line depends on besides its own bytes and bind misses: the
    /// address mapping, the MSR bits that select it, the bound sections, and whether all bind
    /// misses were forgotten at once.
    #[cfg(feature = "play-v2")]
    #[inline]
    fn unbound_stamp(&self) -> (u64, u64, u64) {
        let msr = u64::from(self.cpu.msr & (ppc::MSR_IR | ppc::MSR_PR));
        (
            self.mapping_epoch << 32 | msr,
            self.code.generation(),
            self.code.probe_epoch(),
        )
    }

    #[cfg(feature = "play-v2")]
    #[inline]
    fn line_version(&self, physical: u32) -> u32 {
        self.line_versions[(physical >> 5) as usize % LINE_VERSIONS]
    }

    /// The instruction line at `physical`, or a bind miss there, no longer holds.
    #[inline]
    pub(crate) fn bump_line_version(&mut self, physical: u32) {
        let version = &mut self.line_versions[(physical >> 5) as usize % LINE_VERSIONS];
        *version = version.wrapping_add(1);
    }

    /// Whether the lookups for `pc` would still give what `entry` remembers.
    #[cfg(feature = "play-v2")]
    #[inline]
    fn unbound_line_holds(&self, entry: &UnboundLine, pc: u32) -> bool {
        entry.line.ea == pc & !31
            && entry.version == self.line_version(entry.physical)
            && entry.stamp == self.unbound_stamp()
            // The TLB entry shows that the fetch has set R in the PTE, and still would not.
            && (!entry.paged
                || matches!(self.page_translate_settled(pc, true, false),
                    Ok((physical, _)) if physical & !31 == entry.physical))
    }

    #[inline]
    fn bump_mapping_epoch(&mut self) {
        self.mapping_epoch = self.mapping_epoch.wrapping_add(1);
        self.bump_call_epoch();
    }

    #[inline]
    fn bump_call_epoch(&mut self) {
        #[cfg(feature = "play-layout")]
        {
            self.play_state.code_dirty = self.play_state.code_dirty.wrapping_add(1);
            self.play_state.stale = 1;
        }
        self.call_epoch = self.call_epoch.wrapping_add(4);
    }

    #[inline]
    pub fn call_guard(&self) -> u64 {
        self.call_epoch
            | u64::from(self.cpu.msr & ppc::MSR_IR != 0)
            | (u64::from(self.cpu.msr & ppc::MSR_PR != 0) << 1)
    }

    #[inline]
    fn suspend_bulk(&mut self) {
        self.fast_limit = 0;
        self.back_limit = 0;
    }

    fn set_stop(&mut self, stop: Stop) {
        self.stop = Some(stop);
        self.suspend_bulk();
    }

    #[inline]
    fn call_can_continue(&mut self, deadline: u64, saved_guard: u64) -> bool {
        if self.limits_dirty {
            return self.call_can_continue_dirty(deadline, saved_guard);
        }
        self.time < self.fast_limit && self.call_guard() == saved_guard
    }

    #[cold]
    #[inline(never)]
    fn call_can_continue_dirty(&mut self, deadline: u64, saved_guard: u64) -> bool {
        self.refresh_execution_limits(deadline);
        #[cfg(feature = "play-layout")]
        if self.device_poll_due() && self.time < self.fast_limit {
            self.skip_device_poll(deadline);
        }
        self.time < self.fast_limit && self.call_guard() == saved_guard
    }

    #[cold]
    #[inline(never)]
    pub fn region_service_call(&mut self, deadline: u64, target: u32) -> bool {
        let old_msr = self.cpu.msr;
        let old_vis = self.visibility;
        self.service();
        self.refresh_execution_limits(deadline);
        self.last_exception
            .is_none_or(|event| event.time != self.time)
            && self.cpu.pc == target
            && self.cpu.msr == old_msr
            && self.visibility == old_vis
            && self.time < deadline
            && !self.yielded
            && !self.render_backpressure
            && self.stop_pc != Some(target)
            && self.stop.is_none()
    }

    #[cold]
    #[inline(never)]
    pub fn region_service_return(&mut self, deadline: u64) {
        self.service();
        self.refresh_execution_limits(deadline);
    }

    /// Budget direct execution up to the next event or run deadline. A zero budget
    /// leaves execution to boundary dispatch, which observes instruction-level stops.
    #[cfg(feature = "play-layout")]
    pub(crate) fn play_enter_slice(&mut self, deadline: u64) -> i32 {
        if self.limits_dirty {
            self.refresh_execution_limits(deadline);
        }
        let limit = self.fast_limit.min(self.back_limit).min(deadline);
        if self.time >= limit
            || self.yielded
            || self.render_backpressure
            || self.stop.is_some()
            || self.stop_pc.is_some()
        {
            return 0;
        }
        self.play_start_budget(limit)
    }

    // As in the ordinary bulk emitter, the instruction that reaches the deadline
    // belongs to boundary dispatch. Running it in bulk can postpone an IRQ by
    // one instruction and change a guest time-base read after the handler.
    #[cfg(feature = "play-layout")]
    fn play_start_budget(&mut self, limit: u64) -> i32 {
        let budget = limit
            .saturating_sub(self.time.saturating_add(1))
            .min(u64::from(self.config.core_hz) / 10_000);
        self.play_start_slice(budget)
    }

    #[cfg(feature = "play-layout")]
    fn play_start_slice(&mut self, budget: u64) -> i32 {
        self.play_state.slice_end = self.time + budget;
        self.play_state.reset_cd = -1;
        self.play_refresh_quiet();
        self.play_refresh_time_base();
        budget as i32
    }

    /// `PlayState::mtmsr_quiet` and `PlayState::mtmsr_due` for the machine as it is.
    #[cfg(feature = "play-layout")]
    fn play_refresh_quiet(&mut self) {
        let quiet = !self.resets && self.events.is_empty();
        self.play_state.mtmsr_quiet = u32::from(quiet);
        self.play_state.mtmsr_due = if quiet { self.play_mtmsr_due() } else { 0 };
    }

    /// The cycle before which `fast_mtmsr_ee` would apply a `mtmsr` that sets EE without
    /// changing anything else, and leave the back limit as it is if it does not reach past
    /// the cycle; zero when it would refuse or shorten the limit for another reason. Every
    /// test of `fast_mtmsr_ee` for setting EE is here except the elapsed cycles and the
    /// back limit, which the caller compares (`region_abi::play_inline_mtmsr`). The answer
    /// changes only with what `play_forget_quiet` is called for.
    #[cfg(feature = "play-layout")]
    fn play_mtmsr_due(&self) -> u64 {
        if self.resets
            || !self.events.is_empty()
            || self.external
            || self.decrementer_pending
            || self.hardware.as_ref().is_some_and(hw::Chipset::interrupt)
        {
            return 0;
        }
        let bus = u64::from(self.config.bus_hz);
        if bus == 0 || u64::from(self.config.core_hz) != 3 * bus {
            return 0;
        }
        // `scheduled_decrementer_deadline` computed the same cycle from the same clock, if it is
        // still ahead: advancing the clock leaves it, and writing DEC forgets it.
        let due = if self.time < self.decrementer_deadline {
            debug_assert_eq!(Some(self.decrementer_deadline), self.play_decrementer_due());
            self.decrementer_deadline
        } else {
            match self.play_decrementer_due() {
                Some(due) if due > self.time => due,
                _ => return 0,
            }
        };
        let dsp_clamp_limit = due.saturating_sub(u64::from(self.config.cycles_per_instruction));
        if self.hardware_events[hw::DSP_PROCESSOR_EVENT]
            .is_some_and(|(time, _)| time > dsp_clamp_limit)
        {
            return 0;
        }
        due
    }

    /// The cycle at which DEC passes zero, for a clock of the standard ratio.
    #[cfg(feature = "play-layout")]
    fn play_decrementer_due(&self) -> Option<u64> {
        let ticks = u64::from(self.cpu.spr[22]) + 1;
        let dec_cycles = self.standard_decrementer_cycles(ticks, u64::from(self.config.bus_hz));
        // `fast_mtmsr_ee` saturates; without saturation its `dec_due` is this sum. Before it,
        // `total_pending < dec_cycles` holds for any instruction ending there: the clock
        // base `time - pending_clock_cycles` stays put until the next sync.
        self.time
            .checked_sub(self.pending_clock_cycles)?
            .checked_add(dec_cycles)
    }

    /// Stop Play v2 code from applying `mtmsr` in place until the next slice checks again:
    /// an event, a reset, an interrupt line, the clock, DEC or the DSP deadline may have
    /// changed (`PlayState::mtmsr_quiet`, `PlayState::mtmsr_due`).
    #[inline(always)]
    pub(crate) fn play_forget_quiet(&mut self) {
        #[cfg(feature = "play-layout")]
        {
            self.play_state.mtmsr_quiet = 0;
            self.play_state.mtmsr_due = 0;
        }
    }

    /// Stop Play v2 code from enabling interrupts in place until the next slice checks
    /// again (`PlayState::mtmsr_due`): hardware, the clock, DEC or the DSP deadline may have
    /// changed. A `mtmsr` that clears EE still goes in place.
    #[inline(always)]
    pub(crate) fn play_forget_mtmsr_due(&mut self) {
        #[cfg(feature = "play-layout")]
        {
            self.play_state.mtmsr_due = 0;
        }
    }

    /// `PlayState::tb_ticks` and `PlayState::tb_quot` for the clock as it is.
    #[cfg(feature = "play-layout")]
    fn play_refresh_time_base(&mut self) {
        let bus = u64::from(self.config.bus_hz);
        let standard = bus != 0 && u64::from(self.config.core_hz) == 3 * bus;
        self.play_state.tb_quot = if standard && self.fraction < u128::from(12 * bus) {
            self.play_state.tb_ticks = self.tb;
            (self.fraction as u64) / bus + 1
        } else {
            0
        };
    }

    /// Stop Play v2 code from reading the time base in place until the next slice: the
    /// clock, the time base or its fraction changed (`PlayState::tb_quot`).
    #[inline(always)]
    pub(crate) fn play_forget_time_base(&mut self) {
        #[cfg(feature = "play-layout")]
        {
            self.play_state.tb_quot = 0;
        }
    }

    /// Renew a direct Play function's exhausted budget before a native block or a
    /// tail transfer. The caller has published all registers. For a block, the high
    /// half of `flags` gives its instruction count. A tail transfer sets
    /// `PLAY_SERVICE_EDGE` and requests one cycle.
    ///
    /// Returns a fresh countdown when the function may go on at `pc` in translated code, or
    /// `i32::MIN` when it must unwind. The function can continue only if
    /// the block fits before the next event and the run's deadline (the test
    /// `play_after_unwind` makes for a budget abort), with nothing stopping execution, no
    /// entry checks and no code changed since the driver called the outermost direct
    /// function (`PlayState::stale`).
    /// Otherwise a block is left to the boundary path as a budget abort would leave it, and
    /// a call or tail transfer unwinds with the machine at its target.
    #[cold]
    #[inline(never)]
    #[cfg(feature = "play-layout")]
    pub(crate) fn play_block_service(
        &mut self,
        cd: i32,
        deadline: u64,
        pc: u32,
        block_cycles: u32,
        flags: u32,
    ) -> i32 {
        use region_abi::PLAY_SERVICE_EDGE;
        let edge = flags & PLAY_SERVICE_EDGE != 0;
        let base = if edge { PlayBlockService::EDGE } else { 0 };
        self.play_sync_exit(cd);
        self.cpu.pc = pc;
        if self.limits_dirty {
            self.refresh_execution_limits(deadline);
        }
        let limit = self.fast_limit.min(self.back_limit).min(deadline);
        let block = u64::from(block_cycles);
        let ready = block < u64::from(self.config.core_hz) / 10_000
            && self.stop.is_none()
            && !self.yielded
            && !self.render_backpressure
            && self.stop_pc.is_none()
            && !self.entry_check_needed
            && self.play_state.stale == 0;
        if ready && self.time.saturating_add(block) < limit {
            self.sync_clock();
            self.play_block_service[base + PlayBlockService::STAYED] += 1;
            return self.play_start_budget(limit);
        }
        if !edge {
            // As a budget abort of the block (`play_record_abort` kind 3) leaves it.
            self.play_state.pending_abort_kind = 4;
            self.play_state.pending_abort_pc = pc;
            self.play_state.pending_abort_info = flags & 0xffff_0000;
        }
        self.play_block_service[base + PlayBlockService::UNWOUND] += 1;
        i32::MIN
    }

    /// In-place services of direct Play functions, by `PlayBlockService`.
    #[cfg(feature = "play-layout")]
    pub fn play_block_service_stats(&self) -> [u64; PlayBlockService::COUNT] {
        self.play_block_service
    }

    /// Sync elapsed cycles from a Play countdown `%cd` back into `Machine`.
    #[cfg(feature = "play-layout")]
    pub(crate) fn play_sync_exit(&mut self, cd: i32) {
        let end_time = self.play_state.slice_end.wrapping_sub(i64::from(cd) as u64);
        let cycles = end_time.saturating_sub(self.time);
        if cycles != 0 {
            let cost = u64::from(self.config.cycles_per_instruction).max(1);
            self.time = self.time.wrapping_add(cycles);
            self.pending_clock_cycles = self.pending_clock_cycles.wrapping_add(cycles);
            self.translated = self.translated.wrapping_add(cycles / cost);
            // As in the ordinary emitter, wrap at 2048 while nothing is due.
            // A host call, guard exit or slice renewal is not a guest service.
            let reset = self.play_state.reset_cd;
            let elapsed = if reset < 0 {
                u64::from(self.interval) + cycles / cost
            } else {
                (i64::from(reset) - i64::from(cd)) as u64 / cost
            };
            self.interval = (elapsed & 2047) as u16;
        }
        self.play_state.slice_end = self.time;
    }

    /// Service a Play loop back-edge whose countdown reached `<= 0`.
    /// Returns fresh positive `%cd` to continue the loop, or `-1` to unwind to dispatch.
    #[cold]
    #[inline(never)]
    #[cfg(feature = "play-layout")]
    pub(crate) fn play_service(
        &mut self,
        cd: i32,
        deadline: u64,
        branch_pc: u32,
        target: u32,
    ) -> i32 {
        self.play_sync_exit(cd);
        if !self.region_service_loop(deadline, 0, branch_pc, target) {
            return -1;
        }
        let limit = self.fast_limit.min(self.back_limit).min(deadline);
        if self.time >= limit {
            return -1;
        }
        self.play_start_budget(limit)
    }

    /// Record an abort or slow instruction inside a direct-called Play function without
    /// running interpreter/exception code yet, so every enclosing caller on the host stack
    /// flushes its deferred registers to `Machine.cpu` before `play_after_unwind` executes.
    ///
    /// Kinds 0 and 3 resume a normal block (guard failure or budget boundary),
    /// kind 1 completes a device tail, and kind 2 steps one slow instruction.
    #[cold]
    #[inline(never)]
    #[cfg(feature = "play-layout")]
    pub(crate) fn play_record_abort(&mut self, cd: i32, block_pc: u32, info: u32, kind: u32) {
        // The countdown still describes block entry. Commit its retired prefix
        // before unwinding; the boundary helper will execute only the remaining words.
        // A completed device access is timed by region_device_tail itself.
        let before = match kind {
            0 => info & 0xffff,
            1 => (info & 0xffff).saturating_sub(1),
            _ => 0,
        };
        self.play_sync_exit(cd - (before * self.config.cycles_per_instruction) as i32);
        self.play_state.pending_abort_kind = kind + 1;
        self.play_state.pending_abort_pc = block_pc.wrapping_add(before * 4);
        self.play_state.pending_abort_info = if kind == 0 || kind == 1 {
            info - (before << 16) - before
        } else {
            info
        };
    }

    /// Finish what a direct function left for its driver when it unwound early. Returns the next
    /// dispatch id if that is known already.
    #[cfg(feature = "play-layout")]
    #[cold]
    #[inline(never)]
    fn play_pending_abort(&mut self, deadline: u64, depth: u32) -> Option<u32> {
        let pending = self.play_state.pending_abort_kind;
        self.play_state.pending_abort_kind = 0;
        let pc = self.play_state.pending_abort_pc;
        let info = self.play_state.pending_abort_info;
        match pending {
            1 => {
                self.boundary_origin = BoundaryOrigin::BlockAbort;
                self.region_abort(deadline, 0, self.interval, pc, info, depth);
            }
            4 => {
                if self.limits_dirty {
                    self.refresh_execution_limits(deadline);
                }
                let limit = self.fast_limit.min(self.back_limit).min(deadline);
                let block_cycles =
                    u64::from((info >> 16) as u16) * u64::from(self.config.cycles_per_instruction);
                let slice_cap = u64::from(self.config.core_hz) / 10_000;
                if block_cycles < slice_cap
                    && self.time.saturating_add(block_cycles) < limit
                    && self.stop.is_none()
                    && !self.yielded
                    && !self.render_backpressure
                    && self.stop_pc.is_none()
                    && !self.entry_check_needed
                {
                    self.sync_clock();
                    self.cpu.pc = pc;
                } else {
                    self.boundary_origin = BoundaryOrigin::Budget;
                    self.region_abort(deadline, 0, self.interval, pc, info, depth);
                }
            }
            2 => {
                let done = info & 0xffff;
                let before = done.saturating_sub(1);
                let dev_pc = pc.wrapping_add(before * 4);
                let remaining = (info >> 16).saturating_sub(done);
                self.region_device_tail(deadline, before, self.interval, dev_pc, remaining);
            }
            3 => {
                self.cpu.pc = pc;
                let op = self.lowered.get(info).clone();
                self.compiled_instruction(deadline, info, |machine| {
                    machine.count_unopened_instruction(info);
                    machine.evaluate_exact(&op)
                });
            }
            5 => {
                // `play_run_region` already ran the region that `run_regions` would have,
                // and this is what it answered.
                if self.limits_dirty {
                    self.refresh_execution_limits(deadline);
                }
                return Some(info);
            }
            _ => {}
        }
        None
    }

    /// Execute any deferred Play abort (now that the entire direct-call stack has unwound
    /// and flushed all architectural registers) and decide the next dispatch id.
    #[cfg(feature = "play-layout")]
    pub(crate) fn play_after_unwind(&mut self, deadline: u64, depth: u32) -> u32 {
        if self.play_state.pending_abort_kind != 0
            && let Some(id) = self.play_pending_abort(deadline, depth)
        {
            return id;
        }
        if depth != 0 {
            return 0;
        }
        if self.limits_dirty {
            self.refresh_execution_limits(deadline);
        }
        if self.time >= deadline
            || self.yielded
            || self.render_backpressure
            || self.stop.is_some()
            || self.stop_pc == Some(self.cpu.pc)
        {
            return 0;
        }
        if self.jit_waits_at(self.cpu.pc) {
            return 0;
        }
        // A due back limit stops bulk execution. The boundary evaluator
        // decides when to deliver it, including after a forward transfer.
        // Servicing here would take a decrementer before the next back
        // edge, EE transition, hardware event or 2048-instruction poll.
        self.dispatch_next_id(self.cpu.pc)
    }

    /// Run the translated region at `target`, which has no direct function, for the direct
    /// function that calls it or transfers to it, where unwinding would have dispatched it
    /// from `run_regions` (spec 05 §10.3). The function has published every register; `cd` is
    /// its countdown and `id` the region's dispatch id as linked.
    ///
    /// This makes the checks that `play_redispatch` makes after the unwind, calls the region
    /// as `run_regions` does, and then starts the slice that the next region's driver would
    /// start. Returns that slice's countdown if the region came back to `expected` and
    /// translated code may go on there. Otherwise returns `i32::MIN`: the function must
    /// unwind, and the driver goes on from the machine exactly as if the function had
    /// unwound at the call.
    #[cfg(feature = "play-layout")]
    pub(crate) fn play_run_region(&mut self, cd: i32, target: u32, expected: u32, id: u32) -> i32 {
        self.play_sync_exit(cd);
        self.cpu.pc = target;
        // Only the driver that `run_regions` entered dispatches in place.
        if self.play_state.entry_depth != 0 || self.play_state.stale != 0 {
            return i32::MIN;
        }
        let deadline = self.play_state.deadline;
        if self.play_after_unwind(deadline, 0) != id || self.entry_check_needed {
            return i32::MIN;
        }
        let bits = self.code.region_bits();
        let region = ((id >> bits) - 1) as usize;
        let next = self.call_table[region](self, id & ((1 << bits) - 1), deadline, 0);
        if next >> bits != 0
            && self.cpu.pc == expected
            && !self.entry_check_needed
            && self.play_state.stale == 0
        {
            let cd = self.play_enter_slice(deadline);
            if cd > 0 {
                return cd;
            }
        }
        self.play_state.pending_abort_kind = 5;
        self.play_state.pending_abort_info = next;
        i32::MIN
    }

    /// What a direct Play function's trampoline did after the function returned normally with
    /// countdown `cd` to `pc`, its caller's return address: charge the time
    /// (`play_sync_exit`), go on at `pc`, and decide the next dispatch id
    /// (`play_after_unwind`); then `play_redispatch`'s slice for the next function.
    #[cfg(feature = "play-layout")]
    pub(crate) fn play_return(&mut self, cd: i32, pc: u32, deadline: u64, depth: u32) -> u64 {
        self.play_sync_exit(cd);
        self.cpu.pc = pc;
        self.play_redispatch(deadline, depth)
    }

    /// `play_after_unwind`, and where `run_regions` would call the next region's trampoline
    /// with nothing in between, the slice that trampoline would start first. The driver of
    /// direct Play functions (`alchemii_play_drive`) then calls the next direct function
    /// itself instead of returning to `run_regions`.
    ///
    /// The low half is the next dispatch id, as `play_after_unwind` returns it. The high half
    /// is zero when the driver must return that id to its caller: a nested dispatch depth,
    /// no region to enter (zero, a relocated or a boundary step), or entry checks on (the
    /// trampoline would check the entry first). Otherwise it is one more than what
    /// `play_enter_slice` returned: a direct function's trampoline would start with that
    /// countdown, or step at the boundary when it is zero. The slice is started even when
    /// the region turns out to have no direct function, which the driver learns only from
    /// its table: that changes only `PlayState` fields that every slice start sets again and
    /// nothing reads outside direct functions, and `limits_dirty`, the one other input, is
    /// clear after `play_after_unwind` at depth zero.
    #[cfg(feature = "play-layout")]
    pub(crate) fn play_redispatch(&mut self, deadline: u64, depth: u32) -> u64 {
        let next = self.play_after_unwind(deadline, depth);
        if depth != 0 || next >> self.code.region_bits() == 0 || self.entry_check_needed {
            return u64::from(next);
        }
        debug_assert!(!self.limits_dirty);
        let cd = self.play_enter_slice(deadline).max(0) as u32;
        (u64::from(cd + 1) << 32) | u64::from(next)
    }

    /// Compute the monotonic time base from a Play countdown `%cd` plus intra-block offset.
    #[cfg(feature = "play-layout")]
    pub(crate) fn play_time_base(&self, cd: i32, offset_cycles: u32) -> u64 {
        let now = self
            .play_state
            .slice_end
            .wrapping_sub(i64::from(cd) as u64)
            .wrapping_add(u64::from(offset_cycles));
        let cycles = self
            .pending_clock_cycles
            .saturating_add(now.saturating_sub(self.time));
        let bus = u64::from(self.config.bus_hz);
        let divisor = 4 * u64::from(self.config.core_hz);
        let ticks = if cycles <= 0x0fff_ffff && self.fraction < u128::from(divisor) {
            (self.fraction as u64 + cycles * bus) / divisor
        } else {
            ((self.fraction + u128::from(cycles) * u128::from(bus)) / u128::from(divisor)) as u64
        };
        self.tb.wrapping_add(ticks)
    }

    /// Apply an EE/RI-only `mtmsr` inside a direct Play function.
    /// Returns the adjusted `%cd` (possibly lowered if enabling `MSR_EE` exposes a nearer
    /// decrementer deadline), or `i32::MIN` if the caller must abort to step `mtmsr` slowly.
    #[cfg(feature = "play-layout")]
    pub(crate) fn play_mtmsr_ee(&mut self, cd_next: i32, new_msr: u32, deadline: u64) -> i32 {
        let end_time = self
            .play_state
            .slice_end
            .wrapping_sub(i64::from(cd_next) as u64);
        let cycles = end_time.saturating_sub(self.time);
        let cost = u64::from(self.config.cycles_per_instruction).max(1);
        // RI is saved on exception entry. Changing it alone affects neither the
        // instruction mapping nor interrupt delivery. Check the EE transition
        // with the ordinary helper before committing both architectural bits.
        let changed_ee = (new_msr ^ self.cpu.msr) & MSR_EE != 0;
        let ee_transition = (new_msr & !ppc::MSR_RI) | (self.cpu.msr & ppc::MSR_RI);
        if !self.fast_mtmsr_ee((cycles / cost) as u32, ee_transition) {
            return self.play_mtmsr_ee_slow(cd_next, new_msr, deadline);
        }
        self.cpu.msr = new_msr;
        // What the in-place test reads depends on nothing this changed; check it again in
        // case a device access in the slice made the code call here.
        self.play_refresh_quiet();
        // As at slice entry, reserve the instruction reaching a newly exposed
        // deadline for boundary dispatch.
        let last_bulk_cycle = self.back_limit.saturating_sub(1);
        if last_bulk_cycle < self.play_state.slice_end {
            let delta = self.play_state.slice_end - last_bulk_cycle;
            self.play_state.slice_end = last_bulk_cycle;
            let shrunk = (i64::from(cd_next) - delta as i64).max(i64::from(i32::MIN) + 1);
            self.play_state.reset_cd = shrunk as i32;
            return shrunk as i32;
        }
        if changed_ee {
            self.play_state.reset_cd = cd_next;
        }
        cd_next
    }

    /// Run an `rfi` that ends a block of a direct Play function and decide whether the
    /// function may continue at its target inside translated code. The function has published
    /// every register; `cd` is the countdown at the block's start.
    ///
    /// An `isync` block goes the same way with the next instruction as its target: the
    /// evaluator only moves the PC on, so the MSR stays as it is and every check below applies
    /// as written.
    ///
    /// The instruction runs exactly as after the abort that unwinds first (`pending_abort_kind`
    /// 3): the completed prefix is charged, then `compiled_instruction` runs it through the
    /// evaluator with the same retirement, timing and service. Then this checks, in the same
    /// order, what `play_after_unwind` checks at dispatch depth zero before it dispatches the
    /// target, and what the target's trampoline checks before it enters its function.
    ///
    /// Returns the target's dispatch id when the function may continue there: control went
    /// to SRR0 without an exception or interrupt, the MSR changed at most in EE and RI, the
    /// functions were entered from `run_regions` (where `play_after_unwind` dispatches), no
    /// stop or execution limit is due, entry checks are off, and the target has a bound
    /// translation. Returns zero when the function must unwind instead; the machine is then
    /// where dispatch goes on (at the target, at the handler, or still at the `rfi` when it
    /// did not run), exactly as after today's unwind once the instruction has run.
    #[cfg(feature = "play-layout")]
    pub(crate) fn play_rfi(&mut self, cd: i32, deadline: u64, pc: u32, word: u32) -> u32 {
        self.play_sync_exit(cd);
        self.cpu.pc = pc;
        let old_msr = self.cpu.msr;
        let op = self.lowered.get(word).clone();
        let isync = matches!(op, ppc::Op::InstructionSync);
        let target = if isync {
            pc.wrapping_add(4)
        } else {
            self.cpu.spr[26] & !3
        };
        let mut ran = false;
        self.compiled_instruction(deadline, word, |machine| {
            ran = true;
            machine.evaluate_exact(&op)
        });
        let changed = (old_msr ^ self.cpu.msr) & !(MSR_EE | ppc::MSR_RI);
        let reason = if !ran {
            RfiUnwind::Stopped
        } else if self
            .last_exception
            .is_some_and(|event| event.time == self.time)
            || self.cpu.pc != target
        {
            RfiUnwind::Exception
        } else if changed != 0 {
            self.play_continue_stats(isync).msr_bits |= changed;
            RfiUnwind::Msr
        } else if self.play_state.entry_depth != 0 {
            RfiUnwind::Nested
        } else {
            if !isync {
                self.note_period_rfi(deadline, pc, target);
            }
            if self.limits_dirty {
                self.refresh_execution_limits(deadline);
            }
            if self.time >= deadline
                || self.yielded
                || self.render_backpressure
                || self.stop.is_some()
                || self.stop_pc == Some(target)
            {
                RfiUnwind::Stopped
            } else if self.time >= self.back_limit || self.time >= self.fast_limit {
                // Stop direct execution only. compiled_instruction already
                // applied the guest's service rule for this rfi or isync.
                RfiUnwind::Service
            } else if self.entry_check_needed {
                RfiUnwind::Target
            } else {
                let id = self.dispatch_next_id(target);
                if id != 0 {
                    return id;
                }
                RfiUnwind::Target
            }
        };
        if ran {
            self.count_unopened_instruction(word);
        }
        self.play_continue_stats(isync).unwound[reason as usize] += 1;
        0
    }

    #[cfg(feature = "play-layout")]
    fn play_continue_stats(&mut self, isync: bool) -> &mut PlayRfiStats {
        if isync {
            &mut self.play_isync
        } else {
            &mut self.play_rfi
        }
    }

    /// After `play_rfi` returned a dispatch id: enter a slice for the target's direct
    /// function as its trampoline would, or count why the function unwinds instead. `found`
    /// is zero when the id is not an entry of a direct Play function; `word` is the `rfi` or
    /// `isync`. Returns the countdown, or zero to unwind (nothing has changed then).
    #[cfg(feature = "play-layout")]
    pub(crate) fn play_rfi_enter(&mut self, deadline: u64, found: bool, word: u32) -> i32 {
        let isync = matches!(self.lowered.get(word), ppc::Op::InstructionSync);
        if !found {
            self.count_unopened_instruction(word);
            self.play_continue_stats(isync).unwound[RfiUnwind::Target as usize] += 1;
            return 0;
        }
        let cd = self.play_enter_slice(deadline);
        if cd <= 0 {
            self.count_unopened_instruction(word);
            self.play_continue_stats(isync).unwound[RfiUnwind::Slice as usize] += 1;
            return 0;
        }
        self.play_continue_stats(isync).inline += 1;
        cd
    }

    /// `rfi` of direct Play functions continued in translated code and left to dispatch.
    #[cfg(feature = "play-layout")]
    pub fn play_rfi_stats(&self) -> PlayRfiStats {
        self.play_rfi
    }

    /// `isync` of direct Play functions continued in translated code and left to dispatch.
    #[cfg(feature = "play-layout")]
    pub fn play_isync_stats(&self) -> PlayRfiStats {
        self.play_isync
    }

    /// A DSP deadline can require a new slice when EE is enabled. Renew
    /// it in place if the write cannot deliver an interrupt or event.
    #[cold]
    #[inline(never)]
    #[cfg(feature = "play-layout")]
    fn play_mtmsr_ee_slow(&mut self, cd_next: i32, new_msr: u32, deadline: u64) -> i32 {
        let old_msr = self.cpu.msr;
        if old_msr & ppc::MSR_PR != 0
            || (old_msr ^ new_msr) & !(MSR_EE | ppc::MSR_RI) != 0
            || self.resets
        {
            return i32::MIN;
        }
        // A pending interrupt on entry to the new MSR must see all
        // caller registers. Let the boundary evaluator perform the write.
        if !self.events.is_empty() {
            return i32::MIN;
        }
        if new_msr & MSR_EE != 0 {
            let now = self
                .play_state
                .slice_end
                .wrapping_sub(i64::from(cd_next) as u64);
            let due = self.decrementer_due();
            if self.external
                || self.decrementer_pending
                || now >= due
                || self.hardware.as_ref().is_some_and(hw::Chipset::interrupt)
            {
                return i32::MIN;
            }
        }
        self.play_sync_exit(cd_next);
        if (old_msr ^ new_msr) & MSR_EE != 0 {
            self.interval = 0;
        }
        self.cpu.msr = new_msr;
        if new_msr & MSR_EE != 0 && old_msr & MSR_EE == 0 {
            self.reclamp_dsp();
        }
        self.refresh_execution_limits(deadline);
        let limit = self.fast_limit.min(self.back_limit).min(deadline);
        self.play_start_budget(limit)
    }

    /// Execute a taken link branch whose direction depends on its effective addresses.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn call_direct(
        &mut self,
        deadline: u64,
        executed: u32,
        depth_interval: u32,
        branch_pc: u32,
        target: u32,
        callee_id: u32,
        saved_guard: u64,
    ) -> Option<u32> {
        self.cpu.pc = target;
        self.advance_region_clock(executed);
        if target > branch_pc {
            self.interval = depth_interval as u16;
        } else {
            self.interval = 0;
            if self.time >= self.back_limit && !self.region_service_call(deadline, target) {
                return Some(0);
            }
        }
        self.call_direct_target(
            deadline,
            depth_interval >> 16,
            branch_pc,
            target,
            callee_id,
            saved_guard,
        )
    }

    /// Call a region in the caller's shard directly, without the dispatch table. The emitter
    /// only supplies a local function for a relative link within the caller's bound section.
    /// Share a direct host call among sites with that target.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn call_local(
        &mut self,
        deadline: u64,
        executed: u32,
        depth_interval: u32,
        branch_pc: u32,
        target: u32,
        saved_guard: u64,
        id: u32,
        forward: bool,
        callee: RegionFn,
    ) -> Option<u32> {
        let depth = depth_interval >> 16;
        if self.entry_check_needed || depth >= RUNTIME_CALL_DEPTH {
            return self.call_direct(
                deadline,
                executed,
                depth_interval,
                branch_pc,
                target,
                id,
                saved_guard,
            );
        }
        self.cpu.pc = target;
        self.interval = if forward { depth_interval as u16 } else { 0 };
        self.advance_region_clock(executed);
        if !forward && self.time >= self.back_limit {
            return self.call_direct_backward_due(
                deadline,
                depth,
                branch_pc,
                target,
                id,
                saved_guard,
            );
        }
        let next = callee(
            self,
            id & ((1 << self.code.region_bits()) - 1),
            deadline,
            depth + 1,
        );
        self.direct_call_result(next, deadline, branch_pc, saved_guard)
    }

    /// Call a statically linked, positive-displacement target in the caller's section.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn call_direct_forward(
        &mut self,
        deadline: u64,
        executed: u32,
        depth_interval: u32,
        branch_pc: u32,
        target: u32,
        callee_id: u32,
        saved_guard: u64,
    ) -> Option<u32> {
        if self.entry_check_needed || callee_id < (1 << self.code.region_bits()) {
            // Guarded mappings can wrap the effective address or split the section.
            return self.call_direct(
                deadline,
                executed,
                depth_interval,
                branch_pc,
                target,
                callee_id,
                saved_guard,
            );
        }
        self.cpu.pc = target;
        self.interval = depth_interval as u16;
        self.advance_region_clock(executed);
        self.enter_direct_call(
            deadline,
            depth_interval >> 16,
            branch_pc,
            callee_id,
            saved_guard,
        )
    }

    /// Call a statically linked, nonpositive-displacement target in the caller's section.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn call_direct_backward(
        &mut self,
        deadline: u64,
        executed: u32,
        depth_interval: u32,
        branch_pc: u32,
        target: u32,
        callee_id: u32,
        saved_guard: u64,
    ) -> Option<u32> {
        if self.entry_check_needed || callee_id < (1 << self.code.region_bits()) {
            return self.call_direct(
                deadline,
                executed,
                depth_interval,
                branch_pc,
                target,
                callee_id,
                saved_guard,
            );
        }
        self.cpu.pc = target;
        self.interval = 0;
        self.advance_region_clock(executed);
        let depth = depth_interval >> 16;
        if self.time >= self.back_limit {
            return self.call_direct_backward_due(
                deadline,
                depth,
                branch_pc,
                target,
                callee_id,
                saved_guard,
            );
        }
        self.enter_direct_call(deadline, depth, branch_pc, callee_id, saved_guard)
    }

    #[cold]
    #[inline(never)]
    fn call_direct_backward_due(
        &mut self,
        deadline: u64,
        depth: u32,
        branch_pc: u32,
        target: u32,
        callee_id: u32,
        saved_guard: u64,
    ) -> Option<u32> {
        if !self.region_service_call(deadline, target) {
            return Some(0);
        }
        self.call_direct_target(deadline, depth, branch_pc, target, callee_id, saved_guard)
    }

    #[inline]
    fn call_direct_target(
        &mut self,
        deadline: u64,
        depth: u32,
        branch_pc: u32,
        target: u32,
        callee_id: u32,
        saved_guard: u64,
    ) -> Option<u32> {
        let id = if callee_id >= (1 << self.code.region_bits())
            && self.can_link_region(branch_pc, target)
        {
            callee_id
        } else {
            let id = self.dispatch_next_id(target);
            if id == 0 {
                self.try_library_miss(deadline);
                return Some(0);
            }
            id
        };
        self.enter_direct_call(deadline, depth, branch_pc, id, saved_guard)
    }

    #[inline]
    fn enter_direct_call(
        &mut self,
        deadline: u64,
        depth: u32,
        branch_pc: u32,
        id: u32,
        saved_guard: u64,
    ) -> Option<u32> {
        if depth >= RUNTIME_CALL_DEPTH {
            return Some(id);
        }
        let region = ((id >> self.code.region_bits()) - 1) as usize;
        let block = id & ((1 << self.code.region_bits()) - 1);
        let next = self.call_table[region](self, block, deadline, depth + 1);
        self.direct_call_result(next, deadline, branch_pc, saved_guard)
    }

    #[inline]
    fn direct_call_result(
        &mut self,
        next: u32,
        deadline: u64,
        branch_pc: u32,
        saved_guard: u64,
    ) -> Option<u32> {
        if next != 0
            || self.cpu.pc != branch_pc.wrapping_add(4)
            || !self.call_can_continue(deadline, saved_guard)
        {
            return Some(next);
        }
        None
    }

    /// Execute mtmsr at an instruction boundary. Instruction completion handles interrupts
    /// and updates translation state for the MSR bits that changed.
    pub fn compiled_mtmsr(&mut self, reg: u8) -> ppc::Result<()> {
        if self.cpu.msr & MSR_PR != 0 {
            return Err(ppc::PRIVILEGED.into());
        }
        self.cpu.msr = self.cpu.gpr[usize::from(reg)] & ppc::MSR_MASK;
        self.cpu.pc = self.cpu.pc.wrapping_add(4);
        Ok(())
    }

    #[inline]
    pub fn fast_mtmsr_ee(&mut self, executed_total: u32, new_msr: u32) -> bool {
        let old_msr = self.cpu.msr;
        if old_msr & ppc::MSR_PR != 0 || (old_msr ^ new_msr) & !MSR_EE != 0 {
            return false;
        }
        if new_msr == old_msr {
            return true;
        }
        if self.resets || !self.events.is_empty() {
            return false;
        }
        if new_msr & MSR_EE != 0 {
            if self.external
                || self.decrementer_pending
                || self.hardware.as_ref().is_some_and(hw::Chipset::interrupt)
            {
                return false;
            }
            let bus = u64::from(self.config.bus_hz);
            let core = u64::from(self.config.core_hz);
            if bus == 0 || core != 3 * bus {
                return false;
            }
            let cycles = u64::from(executed_total) * u64::from(self.config.cycles_per_instruction);
            let total_pending = self.pending_clock_cycles + cycles;
            let ticks = u64::from(self.cpu.spr[22]) + 1;
            let dec_cycles = self.standard_decrementer_cycles(ticks, bus);
            if total_pending >= dec_cycles {
                return false;
            }
            let dec_due = self
                .time
                .saturating_sub(self.pending_clock_cycles)
                .saturating_add(dec_cycles);
            let dsp_clamp_limit =
                dec_due.saturating_sub(u64::from(self.config.cycles_per_instruction));
            if self.hardware_events[hw::DSP_PROCESSOR_EVENT]
                .is_some_and(|(time, _)| time > dsp_clamp_limit)
            {
                return false;
            }
            if dec_due < self.back_limit {
                self.back_limit = dec_due;
            }
        }
        self.cpu.msr = new_msr;
        true
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn region_exit_branch(
        &mut self,
        deadline: u64,
        executed: u32,
        interval: u16,
        branch_pc: u32,
        target: u32,
        link_id: u32,
        back_limit: u64,
    ) -> u32 {
        self.cpu.pc = target;
        self.sync_region(executed, interval);
        if target <= branch_pc {
            if self.time < back_limit {
                self.interval = 0;
            } else {
                let old_msr = self.cpu.msr;
                let old_vis = self.visibility;
                self.service();
                self.refresh_execution_limits(deadline);
                if self
                    .last_exception
                    .is_some_and(|event| event.time == self.time)
                    || self.cpu.pc != target
                    || self.cpu.msr != old_msr
                    || self.visibility != old_vis
                    || self.stop.is_some()
                    || self.yielded
                    || self.render_backpressure
                {
                    return 0;
                }
            }
        }
        if self.time >= deadline || self.stop_pc == Some(target) {
            return 0;
        }
        if link_id >= (1 << self.code.region_bits()) && self.can_link(branch_pc, target) {
            return link_id;
        }
        self.dispatch_next_id(target)
    }

    #[cold]
    #[inline(never)]
    pub fn region_service_loop(
        &mut self,
        deadline: u64,
        executed: u32,
        branch_pc: u32,
        target: u32,
    ) -> bool {
        self.cpu.pc = target;
        self.sync_region(executed, 0);
        let old_msr = self.cpu.msr;
        let old_vis = self.visibility;
        self.service();
        self.refresh_execution_limits(deadline);
        self.last_exception
            .is_none_or(|event| event.time != self.time)
            && self.cpu.pc == target
            && self.cpu.msr == old_msr
            && self.visibility == old_vis
            && self.time < deadline
            && !self.yielded
            && !self.render_backpressure
            && self.stop_pc != Some(target)
            && self.stop.is_none()
            && self.can_link(branch_pc, target)
    }

    /// Commit the effects of an already executed FIFO store and resume at its successor.
    pub fn region_fifo_exit(
        &mut self,
        deadline: u64,
        executed_before: u32,
        interval_before: u16,
        pc: u32,
    ) {
        self.region_device_exit(deadline, executed_before, interval_before, pc);
    }

    /// Retire a completed device access that needs the hardware schedule refreshed.
    #[cold]
    #[inline(never)]
    pub fn region_device_exit(
        &mut self,
        deadline: u64,
        executed_before: u32,
        interval_before: u16,
        pc: u32,
    ) {
        // Rebuild deadlines at the access's start cycle, as the boundary path does.
        self.sync_region(executed_before, interval_before);
        self.sync_clock();
        self.cpu.pc = pc;
        self.refresh_hardware_schedule();
        self.cpu.pc = pc.wrapping_add(4);
        self.translated += 1;
        self.finish_instruction(pc, self.cpu.msr, 0, Ok(()));
        self.refresh_execution_limits(deadline);
    }

    /// After a device access, the remaining words of this block are interior
    /// entries. Run them through the exact boundary path without redispatching
    /// each word. Re-enter dispatch if servicing the access changed execution.
    #[cold]
    #[inline(never)]
    pub fn region_device_tail(
        &mut self,
        deadline: u64,
        executed_before: u32,
        interval_before: u16,
        pc: u32,
        remaining: u32,
    ) {
        let guard = self.call_guard();
        let generation = self.code.generation();
        self.region_device_exit(deadline, executed_before, interval_before, pc);
        if remaining != 0
            && self.call_guard() == guard
            && self.code.generation() == generation
            && self.cpu.pc == pc.wrapping_add(4)
            && !self.entry_check_needed
            && self.time < self.fast_limit
            && self.bound_instruction_id(self.cpu.pc) == 2
        {
            let before = self.translated;
            self.compiled_boundary_run(deadline, remaining, false, |_, _| {});
            self.boundary_origin = BoundaryOrigin::Device;
            self.count_boundary_run(before);
            self.refresh_execution_limits(deadline);
        }
    }

    fn count_boundary_run(&mut self, translated_before: u64) {
        let executed = self.translated - translated_before;
        let origin = std::mem::take(&mut self.boundary_origin);
        let stats = self.dispatch_stats_mut();
        stats.boundary_runs += 1;
        stats.boundary_instructions += executed;
        stats.boundary_runs_by_origin[origin as usize] += 1;
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn region_abort(
        &mut self,
        deadline: u64,
        executed: u32,
        interval: u16,
        block_pc: u32,
        len_done: u32,
        depth: u32,
    ) -> u32 {
        self.region_abort_with(
            deadline,
            executed,
            interval,
            block_pc,
            len_done,
            depth,
            |_, _| {},
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn region_abort_with(
        &mut self,
        deadline: u64,
        executed: u32,
        interval: u16,
        block_pc: u32,
        len_done: u32,
        depth: u32,
        observe: impl FnMut(&Self, &Op),
    ) -> u32 {
        let block_len = (len_done >> 16) as u16;
        let completed = (len_done & 0xffff) as u16;
        let mut iv = interval + completed;
        self.sync_region(executed + u32::from(completed), iv);
        if iv >= 2048 && self.time < self.back_limit {
            iv -= 2048;
            self.interval = iv;
        }
        self.sync_clock();
        self.cpu.pc = block_pc.wrapping_add(u32::from(completed) * 4);
        let remaining = block_len.saturating_sub(completed).max(1);
        let before = self.translated;
        self.compiled_boundary_run(deadline, u32::from(remaining), depth == 0, observe);
        self.count_boundary_run(before);
        self.refresh_execution_limits(deadline);
        if depth == 0
            && self.fast_limit != 0
            && self.time < deadline
            && self.stop.is_none()
            && !self.yielded
            && !self.render_backpressure
            && self.stop_pc != Some(self.cpu.pc)
        {
            self.dispatch_next_id(self.cpu.pc)
        } else {
            0
        }
    }

    /// Run a translated polling block through the boundary path when its bulk path aborts.
    /// The emitter supplies the load sites and widths for one period, along with the
    /// effective addresses of the loads completed by the bulk path.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn region_abort_idle(
        &mut self,
        deadline: u64,
        executed: u32,
        interval: u16,
        block_pc: u32,
        len_done: u32,
        depth: u32,
        polls: &mut [(u32, u8)],
        load_sites: &[u8],
    ) -> u32 {
        let instructions = (len_done >> 16) as u16;
        let completed = (len_done & 0xffff) as u16;
        let cost = u64::from(self.config.cycles_per_instruction);
        let start = self.time.saturating_add(u64::from(executed) * cost);
        let end = start.saturating_add(u64::from(instructions) * cost);
        let guard = self.call_guard();
        // Slots before the failed instruction already contain their bulk-path addresses.
        let mut captured = load_sites.partition_point(|&site| u16::from(site) < completed);
        let stable_poll = |machine: &Self, address, width| {
            machine
                .idle_poll_deadline(address, width, start)
                .is_some_and(|limit| limit > end)
        };
        // Bound each poll before its read can synchronize the DSP or change a device deadline.
        let mut stable = self.fast_idle
            && polls.len() == load_sites.len()
            && self.next_idle_event() > end
            && polls[..captured]
                .iter()
                .all(|&(address, width)| stable_poll(self, address, width));
        let next = self.region_abort_with(
            deadline,
            executed,
            interval,
            block_pc,
            len_done,
            depth,
            |machine, op| {
                if stable
                    && let Some(&site) = load_sites.get(captured)
                    && machine.cpu.pc == block_pc.wrapping_add(u32::from(site) * 4)
                {
                    let Op::Memory(load) = op else {
                        stable = false;
                        return;
                    };
                    let address = load.address.get(&machine.cpu);
                    let poll = &mut polls[captured];
                    poll.0 = address;
                    captured += 1;
                    stable = stable_poll(machine, address, poll.1);
                }
            },
        );
        if stable
            && captured == polls.len()
            && self.time == end
            && self.cpu.pc == block_pc
            && self.call_guard() == guard
            && self.last_exception.is_none_or(|event| event.time < start)
        {
            self.skip_fast_idle(deadline, instructions, polls);
            if self.time >= deadline {
                return 0;
            }
        }
        next
    }

    pub fn schedule(&mut self, time: u64, event: Event) {
        self.decrementer_deadline = 0;
        let id = self.event_id();
        self.play_forget_quiet();
        self.events.insert((time, id), event);
        self.reclamp_dsp();
    }

    pub fn complete_read(&mut self, bytes: Result<&[u8], String>) -> Result<(), String> {
        let Some(Stop::Waiting(request)) = self.stop.clone() else {
            return Err("no pending disc read".into());
        };
        let result = bytes.and_then(|bytes| {
            if bytes.len() != request.size as usize {
                return Err(format!(
                    "disc read expected {} bytes, received {}",
                    request.size,
                    bytes.len()
                ));
            }
            self.write_physical(request.address, bytes)
        });
        if self.with_hardware(|hardware, cx| hardware.complete_read(result.is_ok(), cx))
            == Some(true)
        {
            self.stop = None;
            self.service();
            return Ok(());
        }
        match result {
            Ok(()) => {
                self.stop = None;
                Ok(())
            }
            Err(error) => {
                self.set_stop(Stop::Fatal(error.clone()));
                Err(error)
            }
        }
    }

    pub fn run(&mut self, budget: u64) -> Stop {
        let stop = self.run_slice(budget);
        if let Some(output) = &mut self.render_output {
            output.sink.returning_to_host();
        }
        stop
    }

    fn run_slice(&mut self, budget: u64) -> Stop {
        if self.config.cycles_per_instruction == 0 || self.config.core_hz == 0 {
            return Stop::Fatal("zero core clock or instruction cost".into());
        }
        let deadline = self.time.saturating_add(budget);
        self.decrementer_deadline = 0;
        self.yielded = false;
        self.render_backpressure = false;
        self.sync_dbat_table();
        self.sync_ibat_table();
        self.disarm_inline_gather();
        if let Some(hardware) = &mut self.hardware {
            let interrupt = hardware.interrupt();
            let (reset, cover_closed) =
                hardware.switches(self.host.switches(), self.host.external_signals());
            self.hardware_schedule_dirty |= interrupt != hardware.interrupt();
            if reset {
                self.press_wii_button(wii::Button::Reset);
            }
            if cover_closed {
                self.with_hardware(|hardware, cx| hardware.cover_closed(cx));
            }
        }
        if !self.started || self.hardware_due <= self.time {
            self.started = true;
            self.service();
        }
        if self.start_fast_dsp() {
            self.refresh_hardware_schedule();
        }
        self.refresh_limits(deadline);
        while self.time < deadline
            && !self.yielded
            && !self.render_backpressure
            && self.stop_pc != Some(self.cpu.pc)
        {
            if let Some(stop) = self.stop.clone() {
                self.sync_clock();
                return stop;
            }
            let pc = self.cpu.pc;
            let old_msr = self.cpu.msr;
            let slot = ((pc >> 2) & 7) as usize;
            let cached = self
                .fallback_line
                .as_ref()
                .filter(|line| line.ea == pc & !31);
            // A remembered line inside a bound section, where the JIT never compiles.
            let bound_line = cached.is_some();
            #[cfg(feature = "play-v2")]
            let cached = cached.or_else(|| {
                if self.force_fallback || self.coverage.is_some() || pc & 3 != 0 {
                    return None;
                }
                self.unbound_lines[(pc as usize >> 5) & UNBOUND_LINE_MASK]
                    .as_ref()
                    .filter(|entry| self.unbound_line_holds(entry, pc))
                    .map(|entry| &entry.line)
            });
            if let Some(line) = cached
                && line.entries & (1 << slot) == 0
                && (!bound_line || line.guard == self.call_guard())
                && self.ibat_valid
            {
                // The same instruction, reason and line contents the lookups below would give.
                let word = line.words[slot];
                let ops = Rc::clone(&line.ops);
                // Undiscovered here (no bound entry, the bind probe missed): JIT code may run.
                if !bound_line && self.jit_ready() && self.run_jit(deadline) {
                    continue;
                }
                self.fallback += 1;
                self.fallback_counts
                    .record(code::FallbackReason::NotDiscovered);
                self.fallback_ran_on(pc);
                if self.jit.is_some() {
                    self.jit_note_eval_op(&ops[slot]);
                }
                let result = self.evaluate_exact(&ops[slot]);
                let ok = result.is_ok();
                self.finish_instruction(pc, old_msr, word, result);
                if ok
                    && !bound_line
                    && (self.cpu.msr ^ old_msr) & !ppc::MSR_EE == 0
                    && self.jit_ready()
                {
                    self.jit_note_undiscovered(pc);
                }
                self.library_after_fallback_link(pc, word, deadline);
                continue;
            }
            let fast_physical = self.instruction_address_fast(pc);
            let physical = if let Some(physical) = fast_physical {
                physical
            } else {
                match self.instruction_address_mut(pc) {
                    Ok(physical) => physical,
                    Err(error) => {
                        self.failed_fetch(pc, error);
                        continue;
                    }
                }
            };
            if !self.force_fallback
                && let Some((run, index)) = self.code.bound_entry(physical)
            {
                self.run_entry(run, index, pc, deadline);
                continue;
            }
            // JIT code only after the bound-entry lookup. A JIT block here also implies that the
            // bind probe below would miss: blocks never cover an address where it could bind, and
            // those relying on a cached miss retire when the misses are cleared (`jit::Jit`).
            if self.jit_ready() && self.run_jit(deadline) {
                continue;
            }
            let word = match self.fetch_word(pc, physical) {
                Ok(word) => word,
                Err(error) => {
                    self.failed_fetch(pc, error);
                    continue;
                }
            };
            let reason = if self.force_fallback {
                code::FallbackReason::Forced
            } else {
                match self.compiled(physical, word) {
                    Ok((run, index)) => {
                        self.run_entry(run, index, pc, deadline);
                        continue;
                    }
                    Err(reason) => reason,
                }
            };
            self.fallback += 1;
            self.fallback_counts.record(reason);
            if self.coverage.is_some() {
                self.note_fallback(pc, physical, reason);
            }
            let guard = self.call_guard();
            #[cfg(feature = "play-v2")]
            let stamp = (self.unbound_stamp(), self.line_version(physical));
            let result = self.execute_visible(physical);
            if matches!(reason, code::FallbackReason::NotDiscovered)
                && (fast_physical.is_some() || cfg!(feature = "play-v2"))
                && self.ibat_valid
            {
                self.remember_fallback_line(
                    pc,
                    physical,
                    guard,
                    #[cfg(feature = "play-v2")]
                    (fast_physical.is_none(), stamp),
                );
            }
            let ok = result.is_ok();
            self.finish_instruction(pc, old_msr, word, result);
            if ok
                && (self.cpu.msr ^ old_msr) & !ppc::MSR_EE == 0
                && matches!(reason, code::FallbackReason::NotDiscovered)
                && self.jit_ready()
            {
                self.jit_note_undiscovered(pc);
            }
            self.library_after_fallback_link(pc, word, deadline);
        }
        self.catch_up_dsp();
        self.sync_clock();
        self.stop.clone().unwrap_or(Stop::Budget)
    }

    /// Whether the dispatcher may run or compile JIT code: opted in, and not forcing fallback,
    /// learning coverage, stopping
    /// at a program counter or sampling.
    #[inline]
    fn jit_ready(&self) -> bool {
        self.jit.is_some()
            && !self.force_fallback
            && self.coverage.is_none()
            && self.stop_pc.is_none()
            && !self.report_samples()
    }

    #[cold]
    fn failed_fetch(&mut self, pc: u32, error: Error) {
        self.advance(pc);
        self.sync_clock();
        self.handle_error(error, pc, 0);
        if self.interval >= 2048 || self.time >= self.hardware_due {
            self.service();
        }
        self.limits_dirty = true;
    }

    #[cold]
    #[inline(never)]
    fn entry_did_not_run(&mut self, index: u32, pc: u32) {
        self.set_stop(Stop::Fatal(format!(
            "compiled entry {index} at {pc:#x} did not execute"
        )));
    }

    #[inline(always)]
    fn run_entry(&mut self, run: Entry, index: u32, pc: u32, deadline: u64) {
        let time = self.time;
        // With the table of regions in place, the one runner of all sections is `run_regions`.
        if self.code.single_runner && !self.call_table.is_empty() {
            self.run_regions(index, deadline);
        } else {
            run(self, index, deadline);
        }
        if self.time == time && self.stop.is_none() {
            self.entry_did_not_run(index, pc);
        }
    }

    #[inline]
    pub(crate) fn ensure_line_cached(&mut self, ea: u32, physical: u32) -> ppc::Result<usize> {
        let line = physical & !31;
        let idx = ((line >> 5) as usize) & LINE_CACHE_MASK;
        if let Some(cached) = &self.line_cache[idx]
            && cached.line == line
        {
            return Ok(idx);
        }
        self.fill_line_cache(ea, physical, line, idx)
    }

    #[cold]
    #[inline(never)]
    fn fill_line_cache(
        &mut self,
        ea: u32,
        physical: u32,
        line: u32,
        idx: usize,
    ) -> ppc::Result<usize> {
        let raw = if let Some(raw) = self.instructions.get(&line) {
            *raw
        } else {
            let Some(bytes) = self.ram(line, 32) else {
                return Err(self.unmapped(physical, ea));
            };
            let raw: [u8; 32] = bytes.try_into().expect("fixed-width slice");
            self.instructions.insert(line, raw);
            raw
        };
        let chunks = raw.as_chunks::<4>().0;
        let words: [u32; 8] = std::array::from_fn(|i| u32::from_be_bytes(chunks[i]));
        let ops = match self.decoded_lines.get(&line) {
            Some(decoded) if decoded.words == words => Rc::clone(&decoded.ops),
            _ => {
                let ops: Rc<[Op; 8]> = Rc::new(std::array::from_fn(|i| ppc::lower(words[i])));
                if self.decoded_lines.len() >= DECODED_LINES_LIMIT {
                    self.decoded_lines.clear();
                }
                let decoded = CachedLine {
                    line,
                    words,
                    ops: Rc::clone(&ops),
                };
                self.decoded_lines.insert(line, decoded);
                ops
            }
        };
        self.line_cache[idx] = Some(CachedLine { line, words, ops });
        Ok(idx)
    }

    #[inline]
    pub(crate) fn execute_visible(&mut self, physical: u32) -> ppc::Result<()> {
        let idx = self.ensure_line_cached(self.cpu.pc, physical)?;
        let slot = ((physical & 31) >> 2) as usize;
        let ops = Rc::clone(
            &self.line_cache[idx]
                .as_ref()
                .expect("decoded line was cached")
                .ops,
        );
        if self.jit.is_some() {
            self.jit_note_eval_op(&ops[slot]);
        }
        self.evaluate_exact(&ops[slot])
    }

    /// Keeps the line of an instruction that fell back for being undiscovered inside a bound
    /// region, so the rest of the line skips address translation, entry lookup and fetch.
    #[cold]
    #[inline(never)]
    fn remember_fallback_line(
        &mut self,
        pc: u32,
        physical: u32,
        guard: u64,
        #[cfg(feature = "play-v2")] (paged, stamp): (bool, ((u64, u64, u64), u32)),
    ) {
        let line = physical & !31;
        let Some(entries) = self.code.line_entries(line) else {
            self.fallback_line = None;
            #[cfg(feature = "play-v2")]
            if self.coverage.is_none()
                && pc & 3 == 0
                && let Some(decoded) =
                    self.line_cache[((line >> 5) as usize) & LINE_CACHE_MASK].as_ref()
                && decoded.line == line
                && (self.unbound_stamp(), self.line_version(line)) == stamp
            {
                let ea = pc & !31;
                let entry = &mut self.unbound_lines[(pc as usize >> 5) & UNBOUND_LINE_MASK];
                if entry.as_ref().is_none_or(|old| {
                    old.line.ea != ea || old.physical != line || (old.stamp, old.version) != stamp
                }) {
                    *entry = Some(UnboundLine {
                        physical: line,
                        paged,
                        stamp: stamp.0,
                        version: stamp.1,
                        line: FallbackLine {
                            ea,
                            guard,
                            entries: u8::MAX,
                            words: decoded.words,
                            ops: Rc::clone(&decoded.ops),
                        },
                    });
                }
                if let Some(entry) = entry {
                    entry.line.entries &= !(1 << ((pc >> 2) & 7));
                }
            }
            return;
        };
        // The guard of this line says nothing about the TLB.
        #[cfg(feature = "play-v2")]
        if paged {
            self.fallback_line = None;
            return;
        }
        let idx = ((line >> 5) as usize) & LINE_CACHE_MASK;
        self.fallback_line = self.line_cache[idx]
            .as_ref()
            .filter(|cached| cached.line == line)
            .map(|cached| FallbackLine {
                ea: pc & !31,
                guard,
                entries,
                words: cached.words,
                ops: Rc::clone(&cached.ops),
            });
    }

    /// What looking for sections to bind has cost, and how many library functions and loops
    /// each `icbi` looked at.
    #[cfg(feature = "desktop")]
    fn code_lookups(&self) -> (code::ProbeCounts, u64) {
        let library = self.library.as_ref().map_or(0, |library| library.checked());
        (self.code.probe_counts(), library)
    }

    pub fn fallback_counts(&self) -> FallbackCounts {
        self.fallback_counts
    }

    /// The instructions of `fallback_counts().not_open_coded`, by kind.
    pub fn unopened_kinds(&self) -> &UnopenedKinds {
        &self.unopened_kinds
    }

    /// Track emitted entries that still run through the reference evaluator.
    pub fn count_unopened_instruction(&mut self, word: u32) {
        self.fallback_counts.not_open_coded += 1;
        self.unopened_kinds.record(word);
    }

    /// Checks that a segment can execute without reaching a service point.
    /// Fast memory operations must leave a slow access uncommitted for the caller to retry.
    #[inline(never)]
    pub fn begin_compiled_segment(&mut self, deadline: u64, count: u16) -> bool {
        if !self.dbat_valid {
            self.sync_dbat_table();
        }
        self.update_fast_mem_mask();
        if !self.ibat_valid {
            self.sync_ibat_table();
        }
        self.refresh_entry_check();
        let pc = self.cpu.pc;
        let last_pc = pc.wrapping_add(u32::from(count - 1) * 4);
        let cost = u64::from(self.config.cycles_per_instruction);
        let cycles = u64::from(count) * cost;
        let Some(window) = self.time.checked_add(cycles) else {
            return false;
        };
        window <= deadline
            && window - cost < self.hardware_due
            && u32::from(self.interval) + u32::from(count) <= 2048
            && (last_pc ^ pc) < 0x20_000
            && self.stop.is_none()
            && !self.yielded
            && !self.render_backpressure
            && self
                .stop_pc
                .is_none_or(|stop| stop.wrapping_sub(pc) >= u32::from(count) * 4)
    }

    /// Look up a bound translated block that the installed runner can dispatch directly.
    /// A memo hit is answered inline; everything else goes to `dispatch_next_id_miss`.
    #[inline(always)]
    pub fn dispatch_next_id(&mut self, target: u32) -> u32 {
        if !self.code.single_runner || self.force_fallback {
            return 0;
        }
        #[cfg(feature = "play-v2")]
        {
            let guard = self.call_guard();
            let generation = self.code.generation();
            let memo = &mut *self.dispatch_memo;
            let slot = (target.wrapping_mul(0x9e37_79b1) >> DISPATCH_MEMO_SHIFT) as usize;
            let [known, id, tag] = memo.slots[slot];
            if known == target
                && tag == memo.tag
                && memo.guard == guard
                && memo.generation == generation
            {
                memo.stats.lookups += 1;
                memo.stats.memo_hits += 1;
                debug_assert_eq!(id, self.lookup_next_id(target));
                return id;
            }
            self.dispatch_next_id_miss(target, guard, generation)
        }
        #[cfg(not(feature = "play-v2"))]
        {
            self.dispatch_stats.lookups += 1;
            self.lookup_next_id(target)
        }
    }

    /// `dispatch_next_id` past a memo hit: start the memo over if the call guard or the
    /// bindings changed, then answer from the memo or look the target up and remember it.
    #[cfg(feature = "play-v2")]
    #[cold]
    #[inline(never)]
    fn dispatch_next_id_miss(&mut self, target: u32, guard: u64, generation: u64) -> u32 {
        let memo = &mut *self.dispatch_memo;
        memo.stats.lookups += 1;
        if memo.guard != guard || memo.generation != generation {
            let left = (memo.guard, memo.generation, memo.tag);
            if (memo.previous.0, memo.previous.1) == (guard, generation) {
                memo.tag = memo.previous.2;
                memo.previous = left;
            } else {
                memo.previous = left;
                memo.newest = memo.newest.wrapping_add(1);
                if memo.newest == 0 {
                    memo.slots = [[0; 3]; DISPATCH_MEMO_SLOTS];
                    memo.previous = (u64::MAX, 0, 0);
                    memo.newest = 1;
                }
                memo.tag = memo.newest;
                memo.stats.memo_resets += 1;
            }
            memo.guard = guard;
            memo.generation = generation;
        }
        let slot = (target.wrapping_mul(0x9e37_79b1) >> DISPATCH_MEMO_SHIFT) as usize;
        let [known, id, tag] = memo.slots[slot];
        if known == target && tag == memo.tag {
            memo.stats.memo_hits += 1;
            debug_assert_eq!(id, self.lookup_next_id(target));
            return id;
        }
        let id = self.lookup_next_id(target);
        let memo = &mut *self.dispatch_memo;
        memo.slots[slot] = [target, id, memo.tag];
        id
    }

    /// `dispatch_next_id` without its memo.
    #[inline]
    fn lookup_next_id(&self, target: u32) -> u32 {
        let id = self.bound_instruction_id(target);
        if id >= (1 << self.code.region_bits()) {
            id
        } else {
            0
        }
    }

    fn dispatch_stats_mut(&mut self) -> &mut DispatchStats {
        #[cfg(feature = "play-v2")]
        {
            &mut self.dispatch_memo.stats
        }
        #[cfg(not(feature = "play-v2"))]
        {
            &mut self.dispatch_stats
        }
    }

    /// Bound-entry lookups of dispatch and boundary runs, for `--stats`.
    pub fn dispatch_stats(&self) -> DispatchStats {
        #[cfg(feature = "play-v2")]
        {
            self.dispatch_memo.stats
        }
        #[cfg(not(feature = "play-v2"))]
        {
            self.dispatch_stats
        }
    }

    /// `dispatch_next_id` for translated code, counted apart.
    #[inline]
    pub(crate) fn dispatch_next_id_from_code(&mut self, target: u32) -> u32 {
        self.dispatch_stats_mut().from_code += 1;
        self.dispatch_next_id(target)
    }

    /// Commits a batched segment ending in a branch or fallthrough and returns the next
    /// compiled block id (or 0 to return to `Machine::run`).
    #[inline(never)]
    pub fn commit_branch(&mut self, deadline: u64, count: u16, target: u32, link_id: u32) -> u32 {
        let pc = self.cpu.pc;
        let pc_last = pc.wrapping_add(u32::from(count - 1) * 4);
        let cost = self.config.cycles_per_instruction;
        let end = self.time + u64::from(count) * u64::from(cost);
        self.cpu.pc = target;
        self.finish_segment(pc, cost, count, end);
        if target <= pc_last || end >= self.hardware_due || self.interval >= 2048 {
            let old_msr = self.cpu.msr;
            let old_vis = self.visibility;
            self.service();
            if self
                .last_exception
                .is_some_and(|event| event.time == self.time)
                || self.cpu.pc != target
                || self.cpu.msr != old_msr
                || self.visibility != old_vis
                || self.stop.is_some()
                || self.yielded
                || self.render_backpressure
            {
                return 0;
            }
        }
        if end >= deadline || self.stop_pc == Some(target) {
            return 0;
        }
        if link_id > 1 && self.can_link(pc_last, target) {
            return link_id;
        }
        self.dispatch_next_id(target)
    }

    /// Commits a batched loop iteration ending in a taken backward branch to the same block.
    #[inline(never)]
    pub fn commit_local_branch(&mut self, deadline: u64, count: u16, target: u32) -> bool {
        let pc = self.cpu.pc;
        let pc_branch = pc.wrapping_add(u32::from(count - 1) * 4);
        let cost = self.config.cycles_per_instruction;
        let end = self.time + u64::from(count) * u64::from(cost);
        self.cpu.pc = target;
        self.finish_segment(pc, cost, count, end);
        let old_msr = self.cpu.msr;
        let old_vis = self.visibility;
        self.service();
        self.last_exception
            .is_none_or(|event| event.time != self.time)
            && self.cpu.pc == target
            && self.cpu.msr == old_msr
            && self.visibility == old_vis
            && end < deadline
            && !self.yielded
            && !self.render_backpressure
            && self.stop_pc != Some(target)
            && self.stop.is_none()
            && self.can_link(pc_branch, target)
    }

    /// Commits the completed prefix of the checked segment in guest instruction order.
    #[inline(never)]
    pub fn end_compiled_segment(&mut self, deadline: u64, executed: u16) -> bool {
        let pc = self.cpu.pc;
        let cost = self.config.cycles_per_instruction;
        let end = self.time + u64::from(executed) * u64::from(cost);
        let next = pc.wrapping_add(u32::from(executed) * 4);
        if executed != 0 {
            self.cpu.pc = next;
            self.finish_segment(pc, cost, executed, end);
            if end >= self.hardware_due || self.interval >= 2048 {
                let old_msr = self.cpu.msr;
                let old_vis = self.visibility;
                self.service();
                if self
                    .last_exception
                    .is_some_and(|event| event.time == self.time)
                    || self.cpu.pc != next
                    || self.cpu.msr != old_msr
                    || self.visibility != old_vis
                    || self.stop.is_some()
                    || self.yielded
                    || self.render_backpressure
                {
                    return false;
                }
            }
        }
        end < deadline && self.stop_pc != Some(next)
    }

    fn finish_segment(&mut self, pc: u32, cost: u32, count: u16, end: u64) {
        self.sync_clock();
        let before = self.time;
        self.time = end;
        self.interval += count;
        self.translated += u64::from(count);
        self.handler_entry = None;
        if let Some(report) = &mut self.report {
            report.sample_segment(pc, before, end, cost, self.config.core_hz, count);
        }
        self.advance_clock(end - before);
    }

    /// Skip complete iterations after the translated loop has taken its backward branch.
    /// The emitter certifies that all loop-carried registers already hold their stable values.
    pub fn skip_idle(&mut self, deadline: u64, instructions: u16) {
        debug_assert!(instructions != 0 && self.interval == 0);
        self.sync_clock();
        let pc = self.cpu.pc;
        if self.coverage.is_some()
            || self
                .stop_pc
                .is_some_and(|stop| stop.wrapping_sub(pc) < u32::from(instructions) * 4)
        {
            return;
        }
        let mut event = self.hardware_due;
        if let Some((&(time, _), _)) = self.events.first_key_value() {
            event = event.min(time);
        }
        if self.cpu.msr & MSR_EE != 0 {
            if self.decrementer_pending {
                return;
            }
            let bus = u128::from(self.config.bus_hz);
            if bus != 0 {
                let ticks = u128::from(self.cpu.spr[22]) + 1;
                let needed = ticks * 4 * u128::from(self.config.core_hz) - self.fraction;
                let cycles = needed.div_ceil(bus).min(u128::from(u64::MAX)) as u64;
                event = event.min(self.time.saturating_add(cycles));
            }
        }
        let cost = self.config.cycles_per_instruction;
        let iteration = u64::from(cost) * u64::from(instructions);
        let room = deadline
            .min(event.saturating_sub(1))
            .saturating_sub(self.time);
        let iterations = room / iteration;
        if iterations == 0 {
            return;
        }
        let cycles = iterations * iteration;
        let before = self.time;
        self.time += cycles;
        let skipped = iterations * u64::from(instructions);
        self.translated += skipped;
        self.idle_skipped += skipped;
        if let Some(report) = &mut self.report {
            report.sample_segment(
                pc,
                before,
                self.time,
                cost,
                self.config.core_hz,
                instructions,
            );
        }
        self.advance_clock(cycles);
        self.refresh_execution_limits(deadline);
    }

    // RAM and device state remain stable up to the DMA or device update that
    // delivers the event. MMIO polls add their own read-specific transitions.
    fn next_idle_event(&self) -> u64 {
        self.events
            .first_key_value()
            .map_or(self.hardware_due, |(&(time, _), _)| {
                time.min(self.hardware_due)
            })
    }

    /// Retire a complete read-only period, then retire as many identical periods
    /// as fit before both the proven horizon and the next execution boundary.
    /// The back limit includes report samples, so the ordinary path observes
    /// each sample at its original PC, including samples inside the callee.
    fn skip_idle_leaf(&mut self, until: u64, executed: u32, period: u32, head: u32) -> bool {
        if self.coverage.is_some() || self.stop_pc.is_some() || self.handler_entry.is_some() {
            return false;
        }
        let cost = u64::from(self.config.cycles_per_instruction);
        let now = self.time + u64::from(executed) * cost;
        let room = until
            .min(self.back_limit)
            .saturating_sub(1)
            .saturating_sub(now);
        let iterations = (room / (u64::from(period) * cost)).min(u64::from(u32::MAX / period));
        if iterations == 0 {
            return false;
        }
        let skipped = iterations as u32 * period;
        self.cpu.pc = head;
        self.sync_region(executed, 0);
        self.advance_region_clock(skipped);
        self.idle_skipped += u64::from(skipped);
        true
    }

    /// Skip whole iterations of a stable polling loop after a taken back edge.
    /// The emitter certifies that the loop's register outputs repeat while its loads are stable.
    #[cold]
    #[inline(never)]
    pub fn skip_fast_idle(&mut self, deadline: u64, instructions: u16, loads: &[(u32, u8)]) {
        if !self.fast_idle
            || !(1..=32).contains(&instructions)
            || self.interval != 0
            || self.stop.is_some()
            || self.yielded
            || self.render_backpressure
            || self.resets
            || self.handler_entry.is_some()
        {
            return;
        }
        let pc = self.cpu.pc;
        if self
            .stop_pc
            .is_some_and(|stop| stop.wrapping_sub(pc) < u32::from(instructions) * 4)
        {
            return;
        }
        self.sync_clock();
        if self.cpu.msr & MSR_EE != 0
            && (self.decrementer_pending
                || self.external
                || self.hardware.as_ref().is_some_and(hw::Chipset::interrupt))
        {
            return;
        }
        let mut limit = self.next_idle_event().min(self.decrementer_due());
        for &(address, width) in loads {
            let Some(transition) = self.idle_poll_deadline(address, width, self.time) else {
                return;
            };
            limit = limit.min(transition);
        }
        self.retire_fast_idle(deadline, instructions, limit);
    }

    fn retire_fast_idle(&mut self, deadline: u64, instructions: u16, limit: u64) {
        let cost = self.config.cycles_per_instruction;
        let iteration = u64::from(cost) * u64::from(instructions);
        let room = deadline
            .min(limit.saturating_sub(1))
            .saturating_sub(self.time);
        let Some(iterations) = room.checked_div(iteration).filter(|&count| count != 0) else {
            return;
        };
        let before = self.time;
        let cycles = iterations * iteration;
        let skipped = iterations * u64::from(instructions);
        self.time += cycles;
        self.translated += skipped;
        self.fast_idle_stats.fast_idle_loops_skipped += 1;
        self.fast_idle_stats.fast_idle_instructions_skipped += skipped;
        if let Some(report) = &mut self.report {
            report.sample_segment(
                self.cpu.pc,
                before,
                self.time,
                cost,
                self.config.core_hz,
                instructions,
            );
        }
        self.advance_clock(cycles);
        self.refresh_execution_limits(deadline);
    }

    pub fn idle_skipped(&self) -> u64 {
        self.idle_skipped
    }

    /// Executes one instruction at `self.cpu.pc` when a block is entered mid-block,
    /// near a deadline or service boundary, or after a fast-path memory abort.
    #[inline(never)]
    pub fn compiled_boundary_step(&mut self, deadline: u64, expected: u32, unopened: bool) -> bool {
        if self.time >= deadline
            || self.stop.is_some()
            || self.yielded
            || self.render_backpressure
            || self.stop_pc == Some(self.cpu.pc)
        {
            return false;
        }
        let pc = self.cpu.pc;
        let msr = self.cpu.msr;
        let visibility = self.visibility;
        let (word, result) = match self.fetch(pc) {
            Ok((physical, word)) => {
                if unopened {
                    self.count_unopened_instruction(word);
                }
                (word, self.execute_visible(physical))
            }
            Err(error) => (0, Err(error)),
        };
        self.translated += 1;
        self.finish_compiled((pc, msr, visibility), deadline, word, expected, result)
    }

    // A chained block must take the boundary path even if entered through generated code.
    // Otherwise it could run a compiled idle loop or cross an observation point differently.
    fn boundary_chain_length(&mut self, deadline: u64, cost: u64) -> u32 {
        if self.hardware_due.saturating_sub(self.time) > 24
            || self.entry_check_needed
            || self.time >= deadline
            || self.stop.is_some()
            || self.yielded
            || self.render_backpressure
            || self.stop_pc.is_some()
            || self.handler_entry.is_some()
        {
            return 0;
        }
        let id = self.dispatch_next_id(self.cpu.pc);
        if id < (1 << self.code.region_bits()) {
            return 0;
        }
        let block = self
            .boundary_lengths
            .get((id - (1 << self.code.region_bits())) as usize)
            .copied()
            .unwrap_or(0);
        if u64::from(block) * cost < self.hardware_due.saturating_sub(self.time) {
            return 0;
        }
        u32::from(block)
    }

    #[inline]
    fn evaluate_boundary(&mut self, op: &Op) -> ppc::Result<()> {
        if let Op::Special {
            reg,
            special: ppc::Special::Msr,
            write: true,
        } = *op
        {
            return self.compiled_mtmsr(reg);
        }
        if let Op::Memory(transfer) = *op
            && transfer.kind == ppc::TransferKind::Multiple
        {
            let address = transfer.address.get(&self.cpu);
            let start = usize::from(transfer.register);
            let completed = if transfer.store {
                self.compiled_ram_store_multiple(address, start)
            } else {
                transfer
                    .address
                    .base
                    .is_none_or(|base| base < transfer.register)
                    && self.compiled_ram_load_multiple(address, start)
            };
            if completed {
                self.cpu.pc = self.cpu.pc.wrapping_add(4);
                return Ok(());
            }
        }
        self.evaluate_exact(op)
    }

    #[inline]
    fn evaluate_exact(&mut self, op: &Op) -> ppc::Result<()> {
        if cfg!(feature = "fast-float") && matches!(op, Op::Float(_)) {
            self.float_counts.not_translated += 1;
        }
        ppc::evaluate(self, op)
    }

    // Runs a block through the boundary path, continuing into a target that would abort too.
    #[inline(never)]
    fn compiled_boundary_run(
        &mut self,
        deadline: u64,
        count: u32,
        chain: bool,
        mut observe: impl FnMut(&Self, &Op),
    ) {
        if self.time >= deadline
            || self.stop.is_some()
            || self.yielded
            || self.render_backpressure
            || self.stop_pc == Some(self.cpu.pc)
        {
            return;
        }
        let cost = u64::from(self.config.cycles_per_instruction);
        let mut active_words = [0u32; 8];
        let mut active_ops: Option<Rc<[Op; 8]>> = None;
        let mut active_guard = u64::MAX;
        let mut active_line = u32::MAX;
        let mut guard = self.call_guard();

        let mut remaining = count;
        while remaining != 0 {
            remaining -= 1;
            let pc = self.cpu.pc;
            let msr = self.cpu.msr;
            let visibility = self.visibility;
            let expected = pc.wrapping_add(4);
            let line = pc & !31;
            // Instruction translation preserves the offset inside a cache line.
            let slot = ((pc & 31) >> 2) as usize;

            let (word, result) = if let Some(ops) = &active_ops
                && line == active_line
                && guard == active_guard
            {
                observe(self, &ops[slot]);
                (active_words[slot], self.evaluate_boundary(&ops[slot]))
            } else {
                let phys_res = if self.ibat_valid
                    && let Some(physical) = self.instruction_address_fast(pc)
                {
                    Ok(physical)
                } else {
                    self.instruction_address_mut(pc)
                };
                match phys_res {
                    Ok(physical) => match self.ensure_line_cached(pc, physical) {
                        Ok(idx) => {
                            let cached = self.line_cache[idx].as_ref().expect("line just cached");
                            active_words = cached.words;
                            let ops = Rc::clone(&cached.ops);
                            active_guard = guard;
                            active_line = line;
                            observe(self, &ops[slot]);
                            let res = self.evaluate_boundary(&ops[slot]);
                            active_ops = Some(ops);
                            (active_words[slot], res)
                        }
                        Err(error) => {
                            active_ops = None;
                            (0, Err(error))
                        }
                    },
                    Err(error) => {
                        active_ops = None;
                        (0, Err(error))
                    }
                }
            };

            self.translated += 1;
            let after = self.account_instruction(pc, cost);
            self.pending_clock_cycles += cost;

            if result.is_ok()
                && self.cpu.pc == expected
                && self.cpu.msr == msr
                && self.visibility == visibility
                && self.interval < 2048
                && after < self.hardware_due
                && expected > pc
                && self.dbat_valid
                && self.ibat_valid
            {
                self.handler_entry = None;
                if after >= deadline
                    || self.yielded
                    || self.render_backpressure
                    || self.stop_pc == Some(expected)
                    || self.stop.is_some()
                    || ((pc ^ expected) >= 0x1000 && !self.can_link(pc, expected))
                {
                    break;
                }
                if chain && remaining == 0 {
                    remaining = self.boundary_chain_length(deadline, cost);
                }
                continue;
            }

            let took_branch = remaining == 0
                && result.is_ok()
                && self.cpu.pc != expected
                && active_ops
                    .as_ref()
                    .is_some_and(|ops| matches!(ops[slot], Op::Branch(_)));
            self.finish_boundary_instruction(pc, msr, word, result);
            let ok = self
                .last_exception
                .is_none_or(|event| event.time != self.time)
                && self.cpu.msr == msr
                && self.visibility == visibility
                && self.time < deadline
                && !self.yielded
                && !self.render_backpressure
                && self.stop_pc != Some(self.cpu.pc)
                && self.stop.is_none();
            if !ok {
                break;
            }
            if self.cpu.pc != expected {
                if !chain || !took_branch {
                    break;
                }
                remaining = self.boundary_chain_length(deadline, cost);
            } else if !self.can_link(pc, expected) {
                break;
            } else if chain && remaining == 0 {
                remaining = self.boundary_chain_length(deadline, cost);
            }
            // Only the slow path can leave this loop running under a new fetch guard.
            guard = self.call_guard();
        }
        // The caller refreshes the limits and synchronizes the clock before resuming.
    }

    /// Executes one statically emitted instruction and reports whether straight-line code
    /// can continue with its next instruction. Control and cache changes return to dispatch.
    #[inline]
    pub fn compiled_instruction(
        &mut self,
        deadline: u64,
        word: u32,
        execute: impl FnOnce(&mut Machine) -> ppc::Result<()>,
    ) -> bool {
        self.compiled_jump(deadline, word, self.cpu.pc.wrapping_add(4), execute)
    }

    #[inline]
    pub fn compiled_jump(
        &mut self,
        deadline: u64,
        word: u32,
        expected: u32,
        execute: impl FnOnce(&mut Machine) -> ppc::Result<()>,
    ) -> bool {
        if self.time >= deadline
            || self.stop.is_some()
            || self.yielded
            || self.render_backpressure
            || self.stop_pc == Some(self.cpu.pc)
        {
            return false;
        }
        let pc = self.cpu.pc;
        let msr = self.cpu.msr;
        let visibility = self.visibility;
        self.translated += 1;
        let result = execute(self);
        self.finish_compiled((pc, msr, visibility), deadline, word, expected, result)
    }

    // Keep instruction accounting and the service/dispatch checks shared across generated
    // blocks. Only the instruction itself is specialized at each emitted call site.
    #[inline(never)]
    fn finish_compiled(
        &mut self,
        previous: (u32, u32, u64),
        deadline: u64,
        word: u32,
        expected: u32,
        result: ppc::Result<()>,
    ) -> bool {
        let (pc, msr, visibility) = previous;
        self.finish_instruction(pc, msr, word, result);
        self.last_exception
            .is_none_or(|event| event.time != self.time)
            && self.cpu.pc == expected
            && self.can_link(pc, expected)
            && self.cpu.msr == msr
            && self.visibility == visibility
            && self.time < deadline
            && !self.yielded
            && !self.render_backpressure
            && self.stop_pc != Some(self.cpu.pc)
            && self.stop.is_none()
    }

    fn finish_instruction(&mut self, pc: u32, old_msr: u32, word: u32, result: ppc::Result<()>) {
        self.advance(pc);
        self.finish_boundary_instruction(pc, old_msr, word, result);
    }

    fn finish_boundary_instruction(
        &mut self,
        pc: u32,
        old_msr: u32,
        word: u32,
        result: ppc::Result<()>,
    ) {
        if let Err(error) = result {
            self.sync_clock();
            self.handle_error(error, pc, word);
        } else {
            self.handler_entry = None;
        }
        if self.interval >= 2048
            || self.time >= self.hardware_due
            || self.cpu.pc <= pc
            || (old_msr ^ self.cpu.msr) & MSR_EE != 0
        {
            self.service();
        }
        let changed = old_msr ^ self.cpu.msr;
        if !self.dbat_valid || changed & MSR_PR != 0 {
            self.sync_dbat_table();
        } else if changed & ppc::MSR_DR != 0 {
            self.update_fast_mem_mask();
        }
        if !self.ibat_valid || changed & MSR_PR != 0 {
            self.sync_ibat_table();
        } else if changed & ppc::MSR_IR != 0 {
            self.refresh_entry_check();
        }
        self.limits_dirty = true;
    }

    /// What the evaluator does from the end of a hardware access on, for a store to the graphics
    /// port at `pc` that JIT code ran (`RegionStore::FifoExit`). `time` and the pending clock
    /// already hold the store's `cost`; the hardware's schedule is refreshed as of its start.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    fn finish_jit_port_store(&mut self, pc: u32, cost: u64) {
        self.time -= cost;
        self.pending_clock_cycles -= cost;
        self.sync_clock();
        self.start_fast_dsp();
        self.refresh_hardware_schedule();
        self.time += cost;
        self.advance_clock(cost);
        self.finish_boundary_instruction(pc, self.cpu.msr, 0, Ok(()));
    }

    fn handle_error(&mut self, error: Error, pc: u32, word: u32) {
        match error {
            Error::Fault(fault) => self.exception(fault, pc, word, true),
            Error::Fatal(message) => self.set_stop(Stop::Fatal(message)),
        }
    }

    #[inline]
    fn advance(&mut self, pc: u32) {
        self.sync_clock();
        let cost = u64::from(self.config.cycles_per_instruction);
        self.account_instruction(pc, cost);
        self.advance_clock(cost);
    }

    #[inline]
    fn account_instruction(&mut self, pc: u32, cost: u64) -> u64 {
        let before = self.time;
        let after = before.saturating_add(cost);
        self.time = after;
        self.interval = self.interval.saturating_add(1);
        if let Some(report) = &mut self.report {
            report.sample_pc(pc, before, after, self.config.core_hz);
        }
        after
    }

    #[inline(always)]
    fn advance_clock(&mut self, cycles: u64) {
        // The fraction, and maybe the time base, DEC and its interrupt, change.
        self.play_forget_mtmsr_due();
        self.play_forget_time_base();
        let bus = u64::from(self.config.bus_hz);
        let divisor = 4 * u64::from(self.config.core_hz);
        if cycles <= 0x0fff_ffff && self.fraction < u128::from(divisor) {
            let frac = self.fraction as u64 + cycles * bus;
            if frac < divisor {
                self.fraction = u128::from(frac);
                return;
            }
            let delta = if frac < divisor * 2 {
                self.fraction = u128::from(frac - divisor);
                1u64
            } else {
                self.fraction = u128::from(frac % divisor);
                frac / divisor
            };
            self.tb = self.tb.wrapping_add(delta);
            let dec = self.cpu.spr[22];
            self.decrementer_pending |= delta > u64::from(dec);
            self.cpu.spr[22] = dec.wrapping_sub(delta as u32);
            return;
        }
        self.advance_clock_slow(cycles);
    }

    #[cold]
    #[inline(never)]
    fn advance_clock_slow(&mut self, cycles: u64) {
        self.fraction += u128::from(cycles) * u128::from(self.config.bus_hz);
        let divisor = 4 * u128::from(self.config.core_hz);
        if self.fraction < divisor {
            return;
        }
        let delta = if self.fraction < divisor * 2 {
            self.fraction -= divisor;
            1
        } else {
            let delta = self.fraction / divisor;
            self.fraction %= divisor;
            delta
        };
        self.tb = self.tb.wrapping_add(delta as u64);
        let dec = self.cpu.spr[22];
        // Count to the next 0 -> 0xffffffff transition, including when DEC starts negative.
        self.decrementer_pending |= delta > u128::from(dec);
        self.cpu.spr[22] = dec.wrapping_sub(delta as u32);
    }

    fn region_sync_dsp_poll(&mut self, time: u64) -> bool {
        let external = self.external;
        let interrupt = self.hardware.as_ref().is_some_and(hw::Chipset::interrupt);
        let mask = self.fast_mem_mask;
        let device_event = self
            .next_non_processor_event
            .map_or(u64::MAX, |(key, _)| key.0);
        let (reschedule, next) = self
            .hardware_operation(time, |hw, cx| hw.service_dsp_processor(cx, device_event))
            .expect("DSP poll checked for hardware");
        // The processor may have advanced within the same scheduled checkpoint.
        // If its deadline differs, refresh at the access boundary so clamping uses
        // the synchronized CPU clock. The generated block has already loaded the value.
        reschedule
            || next != self.hardware_events[hw::DSP_PROCESSOR_EVENT].map_or(u64::MAX, |key| key.0)
            || external != self.external
            || interrupt != self.hardware.as_ref().is_some_and(hw::Chipset::interrupt)
            || self.hardware_schedule_dirty
            || mask != self.fast_mem_mask
            || self.stop.is_some()
            || self.yielded
            || self.render_backpressure
    }

    /// The FIFO uses the exact instruction cycle while region clock accounting is deferred.
    #[cold]
    #[inline(never)]
    fn region_fifo_burst(&mut self, bytes: &[u8], time: u64) -> bool {
        let external = self.external;
        // Graphics can modify RAM, reservations and rendering through Context.
        // Code bindings and the CPU clock are outside that context.
        let reschedule = self
            .hardware_operation(time, |hw, cx| hw.region_fifo_burst(bytes, cx))
            .unwrap_or(true);
        reschedule
            || self.external != external
            || self.stop.is_some()
            || self.yielded
            || self.render_backpressure
    }

    fn with_hardware<T>(
        &mut self,
        operation: impl FnOnce(&mut hw::Chipset, &mut hw::Context<'_>) -> T,
    ) -> Option<T> {
        let result = self.hardware_operation(self.time, operation)?;
        self.start_fast_dsp();
        self.refresh_hardware_schedule();
        Some(result)
    }

    #[inline]
    fn hardware_operation<T>(
        &mut self,
        time: u64,
        operation: impl FnOnce(&mut hw::Chipset, &mut hw::Context<'_>) -> T,
    ) -> Option<T> {
        self.disarm_inline_gather();
        let hw = self.hardware.as_mut()?;
        let mut cx = hw::Context {
            time,
            hz: self.config.core_hz,
            ram: &mut self.mem1,
            mem2: &mut self.mem2,
            services: &self.ipc_services,
            report: &mut self.report,
            cpu: &self.cpu,
            profile: self.config.profile,
            host: &mut *self.host,
            render_output: &mut self.render_output,
            reservation: &mut self.reservation,
            memory_changes: self.dsp_dirty.as_deref_mut().map_or(
                hw::quantum::MemoryChanges::None,
                hw::quantum::MemoryChanges::Dirty,
            ),
            yield_requested: false,
            launch: None,
            launch_disc: None,
            format_refused: None,
            stm_stop: None,
        };
        let result = operation(hw, &mut cx);
        self.yielded |= cx.yield_requested;
        self.render_backpressure |= cx
            .render_output
            .as_ref()
            .is_some_and(|out| out.sink.needs_drain());
        if let Some(path) = cx.format_refused {
            self.set_stop(Stop::FormatRefused(path));
        } else if let Some(code) = cx.launch_disc {
            self.set_stop(Stop::LaunchDisc(code));
        } else if let Some(title) = cx.launch {
            self.set_stop(Stop::Launch(title));
        } else if let Some((action, argument)) = cx.stm_stop {
            self.set_stop(Stop::Stm(action, argument));
        }
        if self.yielded || self.render_backpressure {
            self.suspend_bulk();
        }
        self.update_fast_mem_mask();
        Some(result)
    }

    fn refresh_hardware_schedule(&mut self) {
        self.disarm_inline_gather();
        let Some(hw) = &mut self.hardware else {
            return;
        };
        hw.refresh_interrupt();
        let mut deadlines = hw.deadlines(self.config.core_hz);
        deadlines[hw::DSP_PROCESSOR_EVENT] =
            self.clamp_dsp_deadline(deadlines[hw::DSP_PROCESSOR_EVENT]);
        let mut next = self.next_non_processor_event;
        // Service can remove the old head before the devices supply their next deadlines.
        let mut rescan = next.is_some_and(|(key, index)| self.hardware_events[index] != Some(key));
        for (index, deadline) in deadlines.into_iter().enumerate() {
            if self.set_hardware_deadline(index, deadline) && index != hw::DSP_PROCESSOR_EVENT {
                if next.is_some_and(|(_, head)| head == index) {
                    rescan = true;
                }
                if let Some(key) = self.hardware_events[index] {
                    let event = (key, index);
                    if next.is_none_or(|head| event < head) {
                        next = Some(event);
                    }
                }
            }
        }
        self.hardware_schedule_dirty = false;
        if rescan {
            self.restore_hardware_schedule();
        } else {
            self.next_non_processor_event = next;
            self.update_hardware_due();
        }
    }

    // Rebuild the derived deadline when the scheduled head changes or a snapshot loads.
    fn restore_hardware_schedule(&mut self) {
        self.next_non_processor_event = self
            .hardware_events
            .iter()
            .enumerate()
            .filter(|&(index, _)| index != hw::DSP_PROCESSOR_EVENT)
            .filter_map(|(index, &event)| event.map(|key| (key, index)))
            .min();
        self.update_hardware_due();
    }

    fn set_hardware_deadline(&mut self, index: usize, deadline: u64) -> bool {
        // The DSP deadline is one of `play_mtmsr_due`'s inputs.
        self.play_forget_mtmsr_due();
        if deadline == u64::MAX {
            return self.hardware_events[index].take().is_some();
        }
        if self.hardware_events[index].is_some_and(|(time, _)| deadline == time) {
            return false;
        }
        self.hardware_events[index] = Some((deadline, self.event_id()));
        true
    }

    #[inline]
    fn next_hardware_event(&self) -> Option<HardwareEvent> {
        let processor =
            self.hardware_events[hw::DSP_PROCESSOR_EVENT].map(|key| (key, hw::DSP_PROCESSOR_EVENT));
        match (processor, self.next_non_processor_event) {
            (Some(processor), Some(other)) => Some(processor.min(other)),
            (processor, other) => processor.or(other),
        }
    }

    #[inline]
    fn update_hardware_due(&mut self) {
        self.hardware_due = self
            .next_hardware_event()
            .map_or(u64::MAX, |((time, _), _)| time);
    }

    fn service_dsp_processor(&mut self, time: u64) {
        if self.dsp_dirty.is_some() {
            if let Some(Err(error)) =
                self.hardware_operation(time, |hw, cx| hw.advance_fast_dsp(cx, false))
            {
                self.set_stop(Stop::Fatal(error));
            }
            self.refresh_hardware_schedule();
            return;
        }
        let device_event = self
            .next_non_processor_event
            .map_or(u64::MAX, |(key, _)| key.0);
        if let Some((reschedule, next)) =
            self.hardware_operation(time, |hw, cx| hw.service_dsp_processor(cx, device_event))
        {
            if reschedule || self.hardware_schedule_dirty {
                self.refresh_hardware_schedule();
            } else {
                let next = self.clamp_dsp_deadline(next);
                self.set_hardware_deadline(hw::DSP_PROCESSOR_EVENT, next);
                self.update_hardware_due();
            }
        }
    }

    /// Spec 05 section 4. While each DSP step is due at its own cycle, the CPU is serviced at
    /// every step, so an interrupt is taken at the first step after it becomes pending. The DSP
    /// runs in batches up to its horizon, and the deadline is brought back to the step at which
    /// such a service could do something: now if an interrupt is pending, else the decrementer
    /// underflow or the next scheduled event, rounded down to the step grid.
    fn clamp_dsp_deadline(&mut self, deadline: u64) -> u64 {
        let Some(step) = self
            .hardware
            .as_ref()
            .and_then(|hw| hw.dsp_cpu_slot(self.time))
        else {
            return deadline;
        };
        if deadline <= step {
            return deadline;
        }
        let ee = self.cpu.msr & MSR_EE != 0;
        let pending = self.resets
            || (ee
                && (self.external
                    || self.decrementer_pending
                    || self.hardware.as_ref().is_some_and(hw::Chipset::interrupt)));
        let mut limit = if pending {
            0
        } else if ee {
            self.decrementer_due()
        } else {
            u64::MAX
        };
        if let Some((&(time, _), _)) = self.events.first_key_value() {
            limit = limit.min(time);
        }
        // An instruction spanning a step is serviced at its end.
        let limit = limit.saturating_sub(u64::from(self.config.cycles_per_instruction));
        let aligned = if limit <= step {
            step
        } else {
            step.saturating_add((limit - step) / hw::DSP_STEP_CYCLES * hw::DSP_STEP_CYCLES)
        };
        deadline.min(aligned)
    }

    /// The cycle at which the decrementer next passes zero.
    fn decrementer_due(&mut self) -> u64 {
        self.sync_clock();
        self.scheduled_decrementer_deadline()
    }

    #[inline]
    fn scheduled_decrementer_deadline(&mut self) -> u64 {
        // Advancing the clock consumes time and ticks together, so the absolute
        // deadline is stable until DEC is written or that deadline is reached.
        if self.time < self.decrementer_deadline {
            return self.decrementer_deadline;
        }
        self.refresh_decrementer_deadline()
    }

    #[cold]
    #[inline(never)]
    fn refresh_decrementer_deadline(&mut self) -> u64 {
        let ticks = u64::from(self.cpu.spr[22]) + 1;
        let bus = u64::from(self.config.bus_hz);
        let deadline = if bus != 0
            && u64::from(self.config.core_hz) == 3 * bus
            && self.fraction <= u128::from(u64::MAX)
        {
            self.time
                .saturating_add(self.standard_decrementer_cycles(ticks, bus))
        } else {
            self.decrementer_due_slow(ticks)
        };
        self.decrementer_deadline = deadline;
        deadline
    }

    #[inline]
    fn standard_decrementer_cycles(&self, ticks: u64, bus: u64) -> u64 {
        // With 12 core cycles per tick, ceil((ticks * 12 * bus - fraction) / bus)
        // reduces to an integer subtraction after removing the fractional bus cycle.
        (ticks * 12).saturating_sub((self.fraction as u64) / bus)
    }

    #[inline(never)]
    fn decrementer_due_slow(&self, ticks: u64) -> u64 {
        let bus = u128::from(self.config.bus_hz);
        if bus == 0 {
            return u64::MAX;
        }
        let needed =
            (u128::from(ticks) * 4 * u128::from(self.config.core_hz)).saturating_sub(self.fraction);
        let cycles = needed.div_ceil(bus).min(u128::from(u64::MAX)) as u64;
        self.time.saturating_add(cycles)
    }

    /// Brings the DSP deadline forward after a change to what `clamp_dsp_deadline` reads.
    pub(crate) fn reclamp_dsp(&mut self) {
        if let Some((time, _)) = self.hardware_events[hw::DSP_PROCESSOR_EVENT] {
            let clamped = self.clamp_dsp_deadline(time);
            if clamped < time {
                self.set_hardware_deadline(hw::DSP_PROCESSOR_EVENT, clamped);
                self.update_hardware_due();
                self.limits_dirty = true;
            }
        }
    }

    // At the end of a run, a DSP that steps with the CPU has run every step up to now,
    // as if each had been serviced at its cycle.
    fn catch_up_dsp(&mut self) {
        let due = self.hardware_events[hw::DSP_PROCESSOR_EVENT].map(|(time, _)| time);
        let behind = self
            .hardware
            .as_ref()
            .and_then(hw::Chipset::dsp_step_with_cpu)
            .is_some_and(|step| step <= self.time);
        if behind && due.is_some_and(|due| due > self.time) {
            self.hardware_operation(self.time, hw::Chipset::catch_up_dsp);
            self.refresh_hardware_schedule();
        }
    }

    fn event_id(&mut self) -> u64 {
        let id = self.next_event_id;
        self.next_event_id += 1;
        id
    }

    fn service(&mut self) {
        self.sync_clock();
        if self.stop.is_some() {
            return;
        }
        self.interval = 0;
        if (self.hardware_due <= self.time || !self.events.is_empty()) && !self.service_due_events()
        {
            return;
        }
        // Collect dirty pages after device events due at this boundary have been serviced.
        if self.start_fast_dsp() {
            self.refresh_hardware_schedule();
        }
        if self.resets {
            self.resets = false;
            self.exception(Fault::Reset, self.cpu.pc, 0, false);
        } else if self.cpu.msr & MSR_EE != 0 {
            if self.external || self.hardware.as_ref().is_some_and(hw::Chipset::interrupt) {
                self.exception(Fault::External, self.cpu.pc, 0, false);
            } else if self.decrementer_pending {
                self.decrementer_pending = false;
                self.exception(Fault::Decrementer, self.cpu.pc, 0, false);
            }
        }
        self.reclamp_dsp();
    }

    #[inline(never)]
    fn service_due_events(&mut self) -> bool {
        loop {
            let hardware = if self.hardware_due <= self.time {
                self.next_hardware_event()
            } else {
                None
            };
            if let Some((&key, &event)) = self.events.first_key_value()
                && key.0 <= self.time
                && hardware.is_none_or(|(device_key, _)| key < device_key)
            {
                self.events.pop_first();
                match event {
                    Event::External(level) => {
                        self.external = level;
                        self.play_forget_mtmsr_due();
                    }
                    Event::Reset => {
                        self.resets = true;
                        self.play_forget_quiet();
                    }
                }
            } else if let Some(((time, _), index)) = hardware {
                if self.yielded {
                    break;
                }
                self.hardware_events[index] = None;
                if index == hw::DSP_PROCESSOR_EVENT {
                    self.service_dsp_processor(self.hardware_due.max(time));
                } else {
                    let request = if self.dsp_dirty.is_some() {
                        let request =
                            self.hardware_operation(time, |hw, cx| hw.service(index, time, cx));
                        self.refresh_hardware_schedule();
                        request
                    } else {
                        self.with_hardware(|hw, cx| hw.service(index, time, cx))
                    };
                    if let Some(request) = request.flatten() {
                        self.set_stop(Stop::Waiting(request));
                        return false;
                    }
                }
                if self.stop.is_some() {
                    return false;
                }
                if self.host.yield_requested() {
                    self.yielded = true;
                    self.suspend_bulk();
                }
            } else {
                break;
            }
        }
        true
    }

    fn exception(&mut self, fault: Fault, pc: u32, word: u32, synchronous: bool) {
        let cpu = &mut self.cpu;
        let old = cpu.msr;
        let mut cause = 0;
        let mut resume = pc;
        let vector = match fault {
            Fault::Reset => 0x100,
            Fault::MachineCheck(bits) => {
                if old & MSR_ME == 0 {
                    self.set_stop(Stop::Fatal(format!(
                        "machine check at {pc:#010x} with MSR[ME] clear ({bits:#x})"
                    )));
                    return;
                }
                cause = bits;
                0x200
            }
            Fault::Storage {
                cause: bits,
                instruction: true,
                ..
            } => {
                cause = bits;
                0x400
            }
            Fault::Storage {
                address,
                cause,
                instruction: false,
            } => {
                cpu.spr[19] = address;
                cpu.spr[18] = cause;
                0x300
            }
            Fault::External => 0x500,
            Fault::Alignment(address) => {
                cpu.spr[19] = address;
                cpu.spr[18] = alignment_dsisr(word);
                0x600
            }
            Fault::Program(bits) => {
                cause = bits;
                0x700
            }
            Fault::FloatingPointUnavailable => 0x800,
            Fault::Decrementer => 0x900,
            Fault::SystemCall => {
                resume = pc.wrapping_add(4);
                0xc00
            }
        };
        cpu.spr[26] = resume;
        cpu.spr[27] = (old & 0x87c0_ffff) | cause;
        if matches!(fault, Fault::MachineCheck(_)) {
            cpu.spr[27] = (old & 0xffff) | cause;
        }
        let vector = (if old & MSR_IP != 0 { 0xfff0_0000 } else { 0 }) | vector;
        let record = ExceptionRecord {
            kind: fault,
            time: self.time,
            srr0: cpu.spr[26],
            srr1: cpu.spr[27],
        };
        self.last_exception = Some(record);
        // Walk the interrupted stack while its data address translation is still active.
        self.observe_exception(vector, record);
        let cpu = &mut self.cpu;
        cpu.msr = (old & (0x0001_0000 | MSR_ME | MSR_IP)) | ((old >> 16) & 1);
        if matches!(fault, Fault::MachineCheck(_)) {
            cpu.msr &= !MSR_ME;
        }
        cpu.pc = vector;
        if (old ^ cpu.msr) & MSR_PR != 0 {
            self.dbat_valid = false;
            self.ibat_valid = false;
        }
        self.disarm_inline_gather();
        self.disarm_locked_stores();
        self.set_fast_mem_mask(0);
        self.entry_check_needed = true;
        self.suspend_bulk();
        if let Some(entry) = &mut self.handler_entry {
            if synchronous && entry.vector == pc {
                entry.faults += 1;
            }
            entry.vector = vector;
            if entry.faults >= 1000 {
                let message = format!(
                    "exception storm: first exception {:?} at {:#010x} (cycle {})",
                    entry.first.kind, entry.first.srr0, entry.first.time
                );
                self.set_stop(Stop::Fatal(message));
            }
        } else {
            self.handler_entry = Some(HandlerEntry {
                first: record,
                vector,
                faults: 0,
            });
        }
    }
}

fn alignment_dsisr(word: u32) -> u32 {
    let registers = (word >> 16) & 0x3ff;
    match word >> 26 {
        31 => {
            registers
                | ((word & 0x0000_0006) << 14)
                | ((word & 0x0000_0040) << 8)
                | ((word & 0x0000_0780) << 3)
        }
        _ => registers | ((word >> 12) & 0x4000) | ((word >> 17) & 0x3c00),
    }
}

#[cfg(test)]
mod call_tests {
    use super::*;

    #[cfg(feature = "play-v2")]
    #[test]
    fn unbound_slot_observes_code_writes_after_aliased_icbi() {
        use ppc::State;
        const PC: u32 = 0x8000_4000;
        const ALIAS: u32 = 0xc000_4000;
        let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
        m.map_boot_memory();
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR;
        let step = |m: &mut Machine| {
            m.cpu.pc = PC;
            assert_eq!(m.run(1), Stop::Budget);
            m.cpu.gpr[3]
        };
        m.write_physical(0x4000, &0x3860_0001u32.to_be_bytes())
            .unwrap();
        assert_eq!(step(&mut m), 1);
        let cached = m.unbound_lines[(PC as usize >> 5) & UNBOUND_LINE_MASK]
            .as_ref()
            .unwrap();
        assert_eq!(cached.line.entries & 1, 0);
        let guard = cached.line.guard;
        m.compiled_store::<4>(ALIAS, 0x3860_0002).unwrap();
        assert_eq!(step(&mut m), 1);
        m.invalidate(ALIAS).unwrap();
        assert_ne!(m.call_guard(), guard);
        assert_eq!(step(&mut m), 2);
    }

    #[test]
    fn decrementer_deadline_tracks_the_next_underflow() {
        let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
        m.cpu.spr[22] = 2;
        assert_eq!(m.decrementer_due(), 36);

        m.time = 13;
        m.pending_clock_cycles = 13;
        assert_eq!(m.decrementer_due(), 36);

        m.time = 36;
        m.pending_clock_cycles = 23;
        assert_eq!(m.decrementer_due(), 36 + 12 * (1u64 << 32));
        assert!(m.decrementer_pending);

        m.write_register(22, 3).unwrap();
        assert_eq!(m.decrementer_due(), 84);

        m.cpu.spr[22] = 4;
        m.refresh_limits(100);
        assert_eq!(m.decrementer_due(), 96);
    }

    #[test]
    fn device_tail_matches_individual_boundary_steps() {
        const PC: u32 = 0x8000_1000;
        const WORDS: [[u8; 4]; 4] = [
            0x6000_0000u32.to_be_bytes(), // Already completed by the device fast path.
            0x3863_0001u32.to_be_bytes(), // addi r3, r3, 1
            0x3863_0002u32.to_be_bytes(), // addi r3, r3, 2
            0x4800_0008u32.to_be_bytes(), // b +8
        ];
        static TABLE: RuntimeTable = RuntimeTable {
            version: INTERFACE_VERSION,
            regions: &[Region {
                module: 0,
                section: 0,
                address: Some(PC),
                original: WORDS.as_flattened(),
                entries: [[0, 0, 0, 32], [0, 0, 0, 2], [0, 0, 0, 2], [0, 0, 0, 2]].as_flattened(),
                relocations: &[],
                unresolved_offset: None,
                run: |_, _, _| unreachable!("the test steps the bound instructions directly"),
            }],
        };
        let execute = |deadline, batch| {
            let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
            m.install(&TABLE).unwrap();
            m.cpu.pc = PC;
            m.cpu.msr = ppc::MSR_IR;
            m.map_boot_memory();
            m.write_physical(0x1000, WORDS.as_flattened()).unwrap();
            assert!(m.compiled(0x1000, u32::from_be_bytes(WORDS[0])).is_ok());
            m.refresh_limits(deadline);
            assert!(!m.entry_check_needed);

            if batch {
                m.region_device_tail(deadline, 0, 2046, PC, 3);
            } else {
                m.region_device_exit(deadline, 0, 2046, PC);
                while m.time < deadline && m.bound_instruction_id(m.cpu.pc) == 2 {
                    m.compiled_boundary_step(deadline, 0, false);
                }
            }
            m.sync_clock();
            (
                m.cpu.pc,
                m.cpu.gpr[3],
                m.time,
                m.translated,
                m.interval,
                m.tb,
                m.fraction,
            )
        };
        for deadline in [2, 3, 4, 5] {
            assert_eq!(execute(deadline, true), execute(deadline, false));
        }
        assert_eq!(execute(5, true).0, PC + 20);
    }

    /// Play v2 remembers dispatch lookups by target. Every answer must equal a fresh lookup
    /// while the bindings, MSR[IR] and the instruction mapping change, and the boundary run
    /// after a device access is counted with its instructions.
    #[cfg(feature = "play-v2")]
    #[test]
    fn dispatch_memo_answers_as_a_fresh_lookup() {
        use alchemii_ppc::State as _;
        const PC: u32 = 0x8000_1000;
        const WORDS: [[u8; 4]; 4] = [
            0x6000_0000u32.to_be_bytes(), // nop
            0x3863_0001u32.to_be_bytes(), // addi r3, r3, 1
            0x3863_0002u32.to_be_bytes(), // addi r3, r3, 2
            0x4800_0008u32.to_be_bytes(), // b +8
        ];
        static TABLE: RuntimeTable = RuntimeTable {
            version: INTERFACE_VERSION,
            regions: &[Region {
                module: 0,
                section: 0,
                address: Some(PC),
                original: WORDS.as_flattened(),
                entries: [[0, 0, 0, 32], [0, 0, 0, 2], [0, 0, 0, 33], [0, 0, 0, 34]].as_flattened(),
                relocations: &[],
                unresolved_offset: None,
                run: |_, _, _| unreachable!("the test only looks entries up"),
            }],
        };
        let lookups = |m: &mut Machine| -> Vec<u32> {
            [PC, PC + 4, PC + 8, PC + 12, 0x1000]
                .into_iter()
                .map(|target| {
                    let id = m.dispatch_next_id(target);
                    assert_eq!(id, m.lookup_next_id(target));
                    id
                })
                .collect()
        };
        let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
        m.install(&TABLE).unwrap();
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR;
        m.map_boot_memory();
        m.write_physical(0x1000, WORDS.as_flattened()).unwrap();
        assert_eq!(lookups(&mut m), [0; 5]);

        assert!(m.compiled(0x1000, u32::from_be_bytes(WORDS[0])).is_ok());
        let bound = [32, 0, 33, 34, 0];
        assert_eq!(lookups(&mut m), bound);
        let before = m.dispatch_stats();
        assert_eq!(lookups(&mut m), bound);
        let after = m.dispatch_stats();
        assert_eq!(after.lookups - before.lookups, 5);
        assert_eq!(after.memo_hits - before.memo_hits, 5);
        assert_eq!(after.memo_resets, before.memo_resets);

        // Untranslated, the effective addresses are physical: only 0x1000 is bound.
        m.cpu.msr = 0;
        assert_eq!(lookups(&mut m), [0, 0, 0, 0, 32]);
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR;
        assert_eq!(lookups(&mut m), bound);
        // Coming back is not a new state, but the other state's answers took these slots.
        let before = m.dispatch_stats();
        assert_eq!(before.memo_resets, after.memo_resets + 1);
        assert_eq!(before.memo_hits, after.memo_hits);

        // An interrupt that looks up only its own target leaves the other answers in place.
        m.cpu.msr = 0;
        assert_eq!(m.dispatch_next_id(0x1000), 32);
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR;
        assert_eq!(lookups(&mut m), bound);
        let after = m.dispatch_stats();
        assert_eq!(after.memo_resets, before.memo_resets);
        assert_eq!(after.memo_hits, before.memo_hits + 4);

        // A boundary run after a device access counts the instructions it executed.
        m.cpu.pc = PC;
        m.refresh_limits(10);
        m.region_device_tail(10, 0, 0, PC, 3);
        let stats = m.dispatch_stats();
        assert_eq!((stats.boundary_runs, stats.boundary_instructions), (1, 3));
        assert_eq!(m.cpu.pc, PC + 20);

        // Invalidating the code unbinds the section, and the remembered answers go with it.
        m.invalidate(PC).unwrap();
        assert_eq!(lookups(&mut m), [0; 5]);
    }

    #[test]
    fn local_calls_respect_mapping_service_and_stack_guards() {
        const DEADLINE: u64 = 100;
        const PC: u32 = 0x8000_1010;
        const TARGET: u32 = PC - 16;
        extern "C" fn returning(m: &mut Machine, entry: u32, _: u64, depth: u32) -> u32 {
            assert_eq!(
                (m.cpu.pc, entry, depth, m.region_interval()),
                (TARGET, 1, 1, 0)
            );
            m.cpu.pc = PC + 4;
            0
        }
        // An entry needing verification, or a backward edge needing service,
        // must use the active call table (which may contain an invalidation stub).
        extern "C" fn active(_: &mut Machine, _: u32, _: u64, _: u32) -> u32 {
            96
        }

        for (guarded, service, depth, expected) in [
            (false, false, 0, None),
            (true, false, 0, Some(96)),
            (false, true, 0, Some(96)),
            (false, false, 64, Some(33)),
        ] {
            let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
            m.refresh_limits(DEADLINE);
            m.entry_check_needed = guarded;
            if service {
                m.back_limit = 0;
            }
            m.call_table.push(active);
            let guard = m.call_guard();
            assert_eq!(
                m.call_local(
                    DEADLINE,
                    1,
                    depth << 16,
                    PC,
                    TARGET,
                    guard,
                    33,
                    false,
                    returning
                ),
                expected
            );
            assert_eq!(m.translated, 1);
        }
    }

    #[test]
    fn calls_unwind_when_bulk_execution_is_suspended() {
        struct Backpressure;
        impl rendering::Sink for Backpressure {
            fn submit(&mut self, _: rendering::Command) {}
            fn needs_drain(&self) -> bool {
                true
            }
        }

        const DEADLINE: u64 = 100;
        for suspend in [
            |m: &mut Machine| m.set_stop(Stop::Halted(0)),
            |m: &mut Machine| {
                m.hardware_operation(m.time, |_, cx| cx.yield_requested = true);
            },
            |m: &mut Machine| {
                m.set_render_sink(RenderMode::Mirror, Backpressure);
                m.hardware_operation(m.time, |_, _| {});
            },
            |m: &mut Machine| m.exception(Fault::Reset, m.cpu.pc, 0, false),
        ] {
            let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
            m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, hw::SilentHost);
            m.refresh_limits(DEADLINE);
            let guard = m.call_guard();
            assert!(m.call_can_continue(DEADLINE, guard));

            suspend(&mut m);
            assert_eq!(m.call_guard(), guard);
            assert_eq!((m.fast_limit, m.back_limit), (0, 0));
            assert!(!m.call_can_continue(DEADLINE, guard));
            m.limits_dirty = true;
            assert!(!m.call_can_continue(DEADLINE, guard));
        }

        let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
        m.refresh_limits(DEADLINE);
        let guard = m.call_guard();
        m.limits_dirty = true;
        assert!(m.call_can_continue(DEADLINE, guard));
        m.invalidate_all();
        assert!(!m.call_can_continue(DEADLINE, guard));
    }
}

#[cfg(all(test, feature = "play-layout"))]
mod play_service_tests {
    use super::*;
    use ppc::State;
    use region_abi::PLAY_SERVICE_EDGE;

    const PC: u32 = 0x8000_4000;
    const DEADLINE: u64 = 1_000_000;
    /// A block of ten cycles, with its length in the flags' high half.
    const BLOCK: u32 = 10;
    const FLAGS: u32 = 10 << 16;

    fn machine() -> Machine {
        let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
        m.map_boot_memory();
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR;
        m.cpu.pc = PC;
        m.refresh_execution_limits(DEADLINE);
        m.entry_check_needed = false;
        // As the driver leaves it before it calls a direct function.
        m.play_state.stale = 0;
        m
    }

    /// A machine with an event at cycle 100, in a slice entered at cycle 0 and run down to
    /// cycle 94, where a block of ten cycles does not fit.
    fn event_inside_block(event: Event) -> Machine {
        let mut m = machine();
        m.schedule(100, event);
        m.refresh_execution_limits(DEADLINE);
        m.entry_check_needed = false;
        assert_eq!(
            m.play_enter_slice(DEADLINE),
            99,
            "the slice ends before the event"
        );
        m
    }

    fn stats(m: &Machine, slot: usize) -> u64 {
        m.play_block_service_stats()[slot]
    }

    #[test]
    fn a_block_that_fits_a_fresh_slice_goes_on_in_place() {
        let mut m = machine();
        let budget = m.play_enter_slice(DEADLINE);
        let fresh = m.play_block_service(5, DEADLINE, PC, BLOCK, FLAGS);
        assert_eq!(m.time, budget as u64 - 5, "the spent cycles are charged");
        assert!(fresh >= BLOCK as i32);
        assert_eq!(m.play_state.slice_end, m.time + fresh as u64);
        assert_eq!((m.cpu.pc, m.play_state.pending_abort_kind), (PC, 0));
        assert_eq!(stats(&m, PlayBlockService::STAYED), 1);
    }

    /// The service interval where direct code leaves to dispatch and comes back: a backward
    /// branch out starts it at the branch (it stores `reset_cd`), and a forward one, which
    /// stores nothing, goes on with what the slice began with or the last backward one left.
    #[test]
    fn the_interval_goes_on_across_dispatch_from_the_last_backward_branch() {
        let mut m = machine();
        m.interval = 100;
        let budget = m.play_enter_slice(DEADLINE);
        m.play_sync_exit(budget - 50);
        assert_eq!(
            (m.time, m.interval),
            (50, 150),
            "forward out of a new slice"
        );
        let budget = m.play_enter_slice(DEADLINE);
        m.play_sync_exit(budget - 7);
        assert_eq!((m.time, m.interval), (57, 157), "forward after coming back");
        let budget = m.play_enter_slice(DEADLINE);
        m.play_state.reset_cd = budget - 30;
        m.play_sync_exit(budget - 50);
        assert_eq!(
            (m.time, m.interval),
            (107, 20),
            "20 cycles after a backward branch"
        );
        let budget = m.play_enter_slice(DEADLINE);
        m.play_sync_exit(budget - 5);
        assert_eq!(
            (m.time, m.interval),
            (112, 25),
            "the next slice forgets where, not when"
        );
        let budget = m.play_enter_slice(DEADLINE);
        m.play_state.reset_cd = budget - 9;
        m.play_sync_exit(budget - 9);
        assert_eq!(
            (m.time, m.interval),
            (121, 0),
            "at the backward branch itself"
        );
    }

    #[test]
    fn a_block_reaching_the_next_event_is_left_to_the_boundary_path() {
        let mut m = event_inside_block(Event::External(false));
        for _ in 0..2 {
            // However often it is asked, it never goes on with a slice the block does not fit.
            let cd = (m.play_state.slice_end - 94) as i32;
            assert_eq!(
                m.play_block_service(cd, DEADLINE, PC, BLOCK, FLAGS),
                i32::MIN
            );
            assert_eq!(m.time, 94);
            let state = &m.play_state;
            assert_eq!(
                (
                    state.pending_abort_kind,
                    state.pending_abort_pc,
                    state.pending_abort_info
                ),
                (4, PC, FLAGS),
                "as a budget abort leaves the block"
            );
        }
        assert_eq!(stats(&m, PlayBlockService::UNWOUND), 2);
        // At a call or tail transfer nothing is left pending: dispatch goes on at the target.
        let mut m = event_inside_block(Event::External(false));
        let edge = m.play_block_service(0, DEADLINE, PC, 1, PLAY_SERVICE_EDGE);
        assert_eq!(edge, i32::MIN);
        assert_eq!(
            (m.time, m.cpu.pc, m.play_state.pending_abort_kind),
            (99, PC, 0)
        );
        assert_eq!(
            stats(&m, PlayBlockService::EDGE + PlayBlockService::UNWOUND),
            1
        );
    }

    #[test]
    fn a_function_whose_code_changed_since_its_entry_unwinds() {
        let mut m = machine();
        m.play_enter_slice(DEADLINE);
        m.play_state.stale = 1;
        assert_eq!(
            m.play_block_service(5, DEADLINE, PC, BLOCK, FLAGS),
            i32::MIN
        );
        assert_eq!((m.cpu.pc, m.play_state.pending_abort_kind), (PC, 4));
        assert_eq!(stats(&m, PlayBlockService::UNWOUND), 1);
    }

    #[test]
    fn block_service_respects_the_deadline_and_yield() {
        let flags = FLAGS;
        let mut m = machine();
        assert_eq!(m.play_enter_slice(100), 99);
        assert_eq!(m.play_block_service(5, 100, PC, BLOCK, flags), i32::MIN);
        assert_eq!(m.play_state.pending_abort_kind, 4);

        let mut m = event_inside_block(Event::External(false));
        m.yielded = true;
        assert_eq!(
            m.play_block_service(5, DEADLINE, PC, BLOCK, flags),
            i32::MIN
        );
        assert!(!m.events.is_empty(), "nothing was serviced");
        assert_eq!(m.play_state.pending_abort_kind, 4);
    }

    /// A machine with hardware, interrupts off and DEC far away, in a fresh slice where a
    /// `mtmsr` that sets EE goes in place.
    fn quiet_slice() -> (Machine, i32) {
        let mut m = machine();
        m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, hw::SilentHost);
        m.write_spr(22, 0x7fff_ffff).unwrap();
        m.cpu.msr &= !MSR_EE;
        m.refresh_limits(DEADLINE);
        m.entry_check_needed = false;
        let cd = m.play_enter_slice(DEADLINE);
        assert!(cd > 0);
        assert_ne!(
            m.play_state.mtmsr_due, 0,
            "the slice checked for setting EE"
        );
        (m, cd)
    }

    #[test]
    fn setting_ee_in_place_is_forgotten_wherever_its_inputs_change() {
        type Change = (&'static str, fn(&mut Machine));
        let changes: [Change; 8] = [
            ("hardware access", |m| {
                m.hardware_operation(m.time, |_, _| {});
            }),
            ("DEC written", |m| m.write_spr(22, 0x7fff_0000).unwrap()),
            ("event scheduled", |m| {
                m.schedule(m.time + 50, Event::External(true))
            }),
            ("clock synced", |m| {
                m.pending_clock_cycles += 12;
                m.time += 12;
                m.sync_clock();
            }),
            ("DSP deadline set", |m| {
                m.set_hardware_deadline(hw::DSP_PROCESSOR_EVENT, m.time + 7);
            }),
            ("limits refreshed by the host", |m| {
                m.refresh_limits(DEADLINE)
            }),
            ("hardware schedule refreshed", |m| {
                m.refresh_hardware_schedule()
            }),
            ("snapshot loaded", |m| {
                let state = m.save_state().unwrap();
                m.restore_state(&state).unwrap();
            }),
        ];
        let (mut m, cd) = quiet_slice();
        let msr = m.cpu.msr | MSR_EE;
        assert!(region_abi::play_inline_mtmsr(&mut m, msr, cd));
        assert_eq!(m.cpu.msr, msr);
        for (name, change) in changes {
            let (mut m, cd) = quiet_slice();
            change(&mut m);
            assert_eq!(m.play_state.mtmsr_due, 0, "{name}");
            let msr = m.cpu.msr | MSR_EE;
            assert!(!region_abi::play_inline_mtmsr(&mut m, msr, cd), "{name}");
            // The next slice checks again.
            if m.play_enter_slice(DEADLINE) > 0 && !m.resets && m.events.is_empty() {
                assert_ne!(m.play_state.mtmsr_due, 0, "{name}: checked again");
            }
        }
        // Clearing EE in place needs only the quiet flag, which a hardware access keeps.
        let (mut m, cd) = quiet_slice();
        m.cpu.msr |= MSR_EE;
        m.hardware_operation(m.time, |_, _| {});
        let msr = m.cpu.msr & !MSR_EE;
        assert!(region_abi::play_inline_mtmsr(&mut m, msr, cd));
        // The helper checks again after it applies the write.
        let (mut m, cd) = quiet_slice();
        m.hardware_operation(m.time, |_, _| {});
        let msr = m.cpu.msr | MSR_EE;
        assert_eq!(m.play_mtmsr_ee(cd, msr, DEADLINE), cd);
        assert_ne!(m.play_state.mtmsr_due, 0);
    }

    #[test]
    fn mftb_in_place_matches_the_helper() {
        let mut m = machine();
        let bus = u64::from(m.config.bus_hz);
        for fraction in [
            0,
            1,
            bus - 1,
            bus,
            5 * bus + 3,
            12 * bus - 1,
            12 * bus,
            40 * bus,
        ] {
            for pending in [0u64, 11, 0x0fff_fff0] {
                m.fraction = u128::from(fraction);
                m.tb = 0x1234_5678_9abc_def0;
                m.pending_clock_cycles = 0;
                m.time = 1_000;
                let budget = m.play_enter_slice(DEADLINE);
                m.pending_clock_cycles = pending;
                m.time += pending;
                for cd in [budget, budget - 1, budget / 2, 0, -1, -300, i32::MIN + 1] {
                    for offset in [0, 3, 6, 0x7000] {
                        let want = m.play_time_base(cd, offset);
                        match region_abi::play_inline_time_base(&m, cd, offset) {
                            Some(got) => assert_eq!(
                                got, want,
                                "fraction {fraction} pending {pending} cd {cd} offset {offset}"
                            ),
                            None => assert!(
                                fraction >= 12 * bus
                                    || pending.saturating_add(
                                        m.play_state
                                            .slice_end
                                            .wrapping_sub(i64::from(cd) as u64)
                                            .wrapping_add(u64::from(offset))
                                            .saturating_sub(m.time)
                                    ) > 0x0fff_ffff,
                                "in place: fraction {fraction} pending {pending} cd {cd}"
                            ),
                        }
                    }
                }
            }
        }
        // The clock, the time base and a snapshot all leave the time base to the helper.
        let changes: [fn(&mut Machine); 4] = [
            |m| m.advance_clock(1),
            |m| m.write_spr(284, 5).unwrap(),
            |m| m.write_spr(285, 5).unwrap(),
            |m| m.refresh_limits(DEADLINE),
        ];
        for change in changes {
            let mut m = machine();
            let cd = m.play_enter_slice(DEADLINE);
            assert!(region_abi::play_inline_time_base(&m, cd, 0).is_some());
            change(&mut m);
            assert_eq!(region_abi::play_inline_time_base(&m, cd, 0), None);
        }
        // Without 12 core cycles per tick nothing is computed in place.
        let mut config = Config::new(Profile::GameCube);
        config.core_hz = config.bus_hz * 4;
        let mut m = Machine::new(config, NullBus);
        m.refresh_execution_limits(DEADLINE);
        let cd = m.play_enter_slice(DEADLINE);
        assert_eq!(region_abi::play_inline_time_base(&m, cd, 0), None);
    }

    #[test]
    fn redispatch_does_what_the_trampoline_and_dispatch_did() {
        // A normal return: the time is charged and execution goes on at the return address.
        // With no translated code bound, dispatch stops there, at any depth.
        for depth in [0, 1] {
            let mut m = machine();
            let budget = m.play_enter_slice(DEADLINE);
            let packed = m.play_return(budget - 30, PC + 8, DEADLINE, depth);
            assert_eq!(packed, 0, "depth {depth}");
            assert_eq!((m.time, m.cpu.pc), (30, PC + 8));
            assert_eq!(m.play_state.slice_end, m.time);
        }
        // After an unwind a pending budget abort is replayed as before.
        let mut m = machine();
        m.play_enter_slice(DEADLINE);
        m.play_record_abort(0, PC, FLAGS, 3);
        assert_eq!(m.play_redispatch(DEADLINE, 0), 0);
        assert_eq!(m.play_state.pending_abort_kind, 0);
        // A stop leaves the id at zero and starts nothing.
        let mut m = machine();
        let budget = m.play_enter_slice(DEADLINE);
        m.yielded = true;
        assert_eq!(m.play_return(budget, PC, DEADLINE, 0), 0);
    }

    #[test]
    fn a_negative_countdown_charges_the_cycles_past_the_slice() {
        let mut m = machine();
        let budget = m.play_enter_slice(DEADLINE);
        m.play_sync_exit(-7);
        assert_eq!(m.time, budget as u64 + 7);
        assert_eq!(m.play_state.slice_end, m.time);
        let budget = m.play_enter_slice(DEADLINE);
        let start = m.time;
        assert_eq!(m.play_time_base(-3, 0), m.play_time_base(0, 3));
        let fresh = m.play_block_service(-3, DEADLINE, PC, BLOCK, FLAGS);
        assert_eq!(m.time, start + budget as u64 + 3);
        assert!(fresh >= BLOCK as i32);
    }
}
