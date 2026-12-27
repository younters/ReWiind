use crate::{Machine, RegionFn};
use std::{
    collections::{BTreeMap, HashMap},
    ops::Range,
};

pub type Entry = fn(&mut Machine, u32, u64);
pub(crate) type LibraryView = Option<(u32, &'static Region)>;

pub struct RuntimeTable {
    pub version: u32,
    pub regions: &'static [Region],
}

pub struct Region {
    pub module: u32,
    pub section: u8,
    pub address: Option<u32>,
    pub original: &'static [u8],
    /// One big-endian program index per instruction slot, or zero for an undiscovered entry.
    pub entries: &'static [u8],
    pub relocations: &'static [Relocation],
    pub unresolved_offset: Option<u32>,
    pub run: Entry,
}

impl Region {
    #[inline]
    fn entry(&self, offset: u32) -> Option<u32> {
        let value = self.entry_id(offset);
        (value != 0).then_some(value)
    }

    #[inline]
    fn entry_id(&self, offset: u32) -> u32 {
        self.entries
            .get(offset as usize..)
            .and_then(<[u8]>::first_chunk::<4>)
            .map_or(0, |&bytes| u32::from_be_bytes(bytes))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Relocation {
    pub offset: u32,
    pub kind: u8,
    pub target_module: u32,
    pub target_section: u8,
    pub addend: u32,
}

impl Relocation {
    pub fn width(self) -> usize {
        if (3..=6).contains(&self.kind) { 2 } else { 4 }
    }

    pub fn mask(self) -> u32 {
        match self.kind {
            1 => u32::MAX,
            2 | 10 => 0x03ff_fffc,
            3..=6 => 0xffff,
            8 | 9 | 12 | 13 => 0x0020_fffc,
            _ => 0xfffc,
        }
    }

    /// What a linker writes into the field at `source` to refer to `target`.
    pub fn encode(self, target: u32, source: u32) -> u32 {
        let value = if self.kind >= 10 {
            target.wrapping_sub(source)
        } else {
            target
        };
        match self.kind {
            5 => value >> 16,
            6 => value.wrapping_add(0x8000) >> 16,
            8 | 9 | 12 | 13 => {
                // For the hint relocations the taken bit is inverted on a backwards branch.
                let taken = matches!(self.kind, 8 | 12) ^ ((value as i32) < 0);
                u32::from(taken) << 21 | (value & 0xfffc)
            }
            _ => value & self.mask(),
        }
    }

    /// Where the branch at `source` goes with this value in its field. None for a data kind.
    fn branch_target(self, value: u32, source: u32) -> Option<u32> {
        let near = (value as u16 & 0xfffc) as i16 as u32;
        let far = (((value << 6) as i32) >> 6) as u32;
        Some(match self.kind {
            2 => far,
            7..=9 => near,
            10 => source.wrapping_add(far),
            11..=13 => source.wrapping_add(near),
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct FallbackCounts {
    pub not_discovered: u64,
    pub unbound_module: u64,
    pub invalidated: u64,
    pub not_open_coded: u64,
    pub forced: u64,
}

/// The instructions counted in `FallbackCounts::not_open_coded`, by kind: the instruction
/// word with its register fields cleared, keeping the primary and extended opcodes and the
/// special-purpose register number of `mfspr`, `mtspr` and `mftb`. A small open-addressed
/// table, so counting costs a few loads; kinds past its capacity count as `other`.
#[derive(Clone, Debug)]
pub struct UnopenedKinds {
    /// Each used slot holds its kind with the low bit set (no kind has that bit).
    keys: [u32; UNOPENED_SLOTS],
    counts: [u64; UNOPENED_SLOTS],
    pub other: u64,
}

const UNOPENED_SLOTS: usize = 64;

impl Default for UnopenedKinds {
    fn default() -> Self {
        Self {
            keys: [0; UNOPENED_SLOTS],
            counts: [0; UNOPENED_SLOTS],
            other: 0,
        }
    }
}

impl UnopenedKinds {
    /// The kind of `word`, as described on the type.
    pub fn kind(word: u32) -> u32 {
        let primary = word >> 26;
        let extended = (word >> 1) & 0x3ff;
        match primary {
            4 | 19 | 31 | 59 | 63 => {
                let spr = if primary == 31 && matches!(extended, 339 | 371 | 467) {
                    0x001f_f800
                } else {
                    0
                };
                word & (0xfc00_07fe | spr)
            }
            _ => word & 0xfc00_0000,
        }
    }

    #[inline]
    pub fn record(&mut self, word: u32) {
        let key = Self::kind(word) | 1;
        let mut slot = (key ^ (key >> 15)).wrapping_mul(0x9e37_79b1) as usize >> 26;
        for _ in 0..UNOPENED_SLOTS {
            if self.keys[slot] == key {
                self.counts[slot] += 1;
                return;
            }
            if self.keys[slot] == 0 {
                self.keys[slot] = key;
                self.counts[slot] = 1;
                return;
            }
            slot = (slot + 1) % UNOPENED_SLOTS;
        }
        self.other += 1;
    }

    /// The counted kinds, most frequent first.
    pub fn sorted(&self) -> Vec<(u32, u64)> {
        let mut kinds: Vec<_> = self
            .keys
            .iter()
            .zip(&self.counts)
            .filter(|(key, _)| **key != 0)
            .map(|(key, count)| (key & !1, *count))
            .collect();
        kinds.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        kinds
    }

    /// A kind's mnemonic, followed by `:` and the register number for `mfspr`, `mtspr` and
    /// `mftb`.
    pub fn describe(kind: u32) -> String {
        let name = alchemii_ppc::mnemonic(kind);
        let spr = (kind >> 11) & 0x3ff;
        if kind >> 26 == 31 && matches!((kind >> 1) & 0x3ff, 339 | 371 | 467) {
            format!("{name}:{}", (spr >> 5) | ((spr & 31) << 5))
        } else {
            name.to_owned()
        }
    }

    /// `name=count` pairs, most frequent first, then `other=` when the table overflowed.
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = self
            .sorted()
            .into_iter()
            .map(|(kind, count)| format!("{}={count}", Self::describe(kind)))
            .collect();
        if self.other != 0 {
            parts.push(format!("other={}", self.other));
        }
        parts.join(",")
    }
}

/// Operations lowered from instruction words that translated code hands back at run time:
/// instructions it does not open-code, `rfi` and `isync` continuations and floating-point
/// helpers. Only a few distinct words reach those calls, millions of times each, and
/// `ppc::lower` depends on nothing but the word, so a small direct-mapped table keeps the
/// decode instead of repeating it.
pub(crate) struct LoweredOps {
    entries: Box<[Option<(u32, alchemii_ppc::Op)>; LOWERED_SLOTS]>,
}

const LOWERED_SLOTS: usize = 64;

impl Default for LoweredOps {
    fn default() -> Self {
        Self {
            entries: Box::new(std::array::from_fn(|_| None)),
        }
    }
}

impl LoweredOps {
    /// `ppc::lower(word)`.
    #[inline]
    pub(crate) fn get(&mut self, word: u32) -> &alchemii_ppc::Op {
        let slot = (word ^ (word >> 15)).wrapping_mul(0x9e37_79b1) >> 26;
        let entry = &mut self.entries[slot as usize];
        if !matches!(entry, Some((key, _)) if *key == word) {
            *entry = Some((word, lower(word)));
        }
        &entry.as_ref().expect("cache entry just initialized").1
    }
}

/// Whether some section may start with an instruction word, given the word after it (see
/// `Code::bind_probe`). The answer depends on nothing but the two words, and a title that
/// rewrites its code has the same ones compiled again and again, while a common word starts
/// thousands of entries; a direct-mapped table keeps the answers.
/// It is empty until the first question, as only the JIT asks.
#[derive(Default)]
struct StartWords(Vec<Option<(u32, u32, bool)>>);

const START_WORD_SLOTS: usize = 1 << 13;

impl StartWords {
    #[cfg_attr(
        not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos"))),
        allow(dead_code)
    )]
    #[inline]
    fn get(&mut self, word: u32, next: u32, find: impl FnOnce() -> bool) -> bool {
        if self.0.is_empty() {
            self.0.resize(START_WORD_SLOTS, None);
        }
        let hash = (word ^ next.rotate_left(16)).wrapping_mul(0x9e37_79b1);
        let slot = &mut self.0[(hash >> 19) as usize];
        match *slot {
            Some((a, b, starts)) if (a, b) == (word, next) => starts,
            _ => {
                let starts = find();
                *slot = Some((word, next, starts));
                starts
            }
        }
    }
}

#[cold]
#[inline(never)]
fn lower(word: u32) -> alchemii_ppc::Op {
    alchemii_ppc::lower(word)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum FallbackReason {
    NotDiscovered,
    UnboundModule,
    Invalidated,
    Forced,
}

impl FallbackReason {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::NotDiscovered => "not_discovered",
            Self::UnboundModule => "unbound_module",
            Self::Invalidated => "invalidated",
            Self::Forced => "forced",
        }
    }
}

impl FallbackCounts {
    pub(crate) fn record(&mut self, reason: FallbackReason) {
        *match reason {
            FallbackReason::NotDiscovered => &mut self.not_discovered,
            FallbackReason::UnboundModule => &mut self.unbound_module,
            FallbackReason::Invalidated => &mut self.invalidated,
            FallbackReason::Forced => &mut self.forced,
        } += 1;
    }
}

const PAGE_MAP_LEN: usize = 6144 + 16384; // 24 MiB MEM1 + 64 MiB MEM2 in 4 KiB pages
const PAGE_UNBOUND: u16 = u16::MAX;
const PAGE_MULTI: u16 = u16::MAX - 1;

/// Section entries by their instruction word and the word after it, for finding sections that
/// could bind at an address. The entries whose two words have the same relocated bits form a
/// class, sorted by the other bits, so a probe takes one search in each of a few classes
/// however many entries start with a common word. Sorted lists rather than a map of small
/// vectors: a large title has hundreds of thousands of entries, and the map's vectors cost
/// the browser megabytes (spec 05d).
#[derive(Default)]
struct EntryWords {
    /// For each section, the position of its first word: an entry's position is that plus its
    /// word index, so positions order entries by section and then by offset.
    bases: Vec<u32>,
    classes: Vec<EntryClass>,
}

#[derive(Default)]
struct EntryClass {
    /// The bits of the entry's word, and of the word after it, that a relocation may change.
    /// Every bit of the latter also where the section ends or nothing is known of it.
    mask: u32,
    next_mask: u32,
    /// The other bits of both words, ascending.
    words: Vec<(u32, u32)>,
    /// For each entry, `tail_hash` of the words at `TAIL` around it, ascending for equal
    /// words. Empty in a class whose sections end or have relocated bits there.
    tails: Vec<u32>,
    /// The position of each entry, ascending for equal words and tails.
    positions: Vec<u32>,
    /// With tails, a bit for each `entry_hash` that some entry has (modulo its size, a power
    /// of two): most code of a title that is in no section fails this one test.
    filter: Vec<u64>,
}

fn entry_hash(word: u32, next: u32, tail: u32) -> usize {
    let hash = (u64::from(word) << 32 | u64::from(next)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    ((hash ^ u64::from(tail)).wrapping_mul(0xff51_afd7_ed55_8ccd) >> 32) as usize
}

/// Where the other words that tell sections apart lie, in words from an entry: thousands of
/// entries can share a pair, and also what follows it, such as the end of one function and the
/// start of the next.
const TAIL: [i32; 6] = [-2, -1, 2, 3, 4, 5];

fn tail_hash(words: [u32; TAIL.len()]) -> u32 {
    let hash = words.into_iter().fold(0u64, |hash, word| {
        (hash.rotate_left(23) ^ u64::from(word)).wrapping_mul(0x9e37_79b9_7f4a_7c15)
    });
    (hash >> 32) as u32
}

/// An entry while `EntryWords::new` sorts it: its word, the word after, its tail, its position.
type NewEntry = (u32, u32, u32, u32);

impl EntryClass {
    /// The entries that may start with `word` and go on with `next`.
    fn range(&self, word: u32, next: u32) -> Range<usize> {
        let key = (word & !self.mask, next & !self.next_mask);
        let start = self.words.partition_point(|&words| words < key);
        let len = self.words[start..].partition_point(|&words| words == key);
        start..start + len
    }

    /// Whether some entry may have these words and this tail, from the filter alone.
    fn may_have(&self, word: u32, next: u32, tail: Option<u32>) -> bool {
        self.filter.is_empty()
            || tail.is_some_and(|tail| {
                let hash = entry_hash(word & !self.mask, next & !self.next_mask, tail);
                let bit = hash % (self.filter.len() * 64);
                self.filter[bit / 64] & 1 << (bit % 64) != 0
            })
    }

    /// Those of `range` whose tail may be `tail` (`None` where not all of it is memory).
    fn with_tail(&self, range: Range<usize>, tail: Option<u32>) -> Range<usize> {
        if self.filter.is_empty() {
            return range;
        }
        let Some(tail) = tail else {
            return 0..0;
        };
        let tails = &self.tails[range.clone()];
        let start = tails.partition_point(|&other| other < tail);
        let len = tails[start..].partition_point(|&other| other == tail);
        range.start + start..range.start + start + len
    }
}

impl EntryWords {
    fn new(regions: &[Region]) -> Self {
        let mut bases = Vec::with_capacity(regions.len());
        let mut base = 0;
        let mut classes: BTreeMap<(u32, u32, bool), Vec<NewEntry>> = BTreeMap::new();
        for region in regions {
            bases.push(base);
            for (slot, bytes) in region.original.as_chunks::<4>().0.iter().enumerate() {
                let offset = (slot * 4) as u32;
                if region.entry(offset).is_none() {
                    continue;
                }
                let mask = relocated_bits(region.relocations, offset);
                let next = region.original.get(slot * 4 + 4..slot * 4 + 8);
                let next_mask =
                    next.map_or(u32::MAX, |_| relocated_bits(region.relocations, offset + 4));
                let mut tail = Some([0; TAIL.len()]);
                for (i, at) in TAIL.into_iter().enumerate() {
                    let at = offset.checked_add_signed(at * 4);
                    let word = at
                        .filter(|&at| relocated_bits(region.relocations, at) == 0)
                        .and_then(|at| region.original.get(at as usize..at as usize + 4));
                    tail = tail.zip(word).map(|(mut tail, word)| {
                        tail[i] = be(word);
                        tail
                    });
                }
                let class = (mask, next_mask, tail.is_some());
                classes.entry(class).or_default().push((
                    be(bytes) & !mask,
                    next.map_or(0, be) & !next_mask,
                    tail.map_or(0, tail_hash),
                    base + slot as u32,
                ));
            }
            base += region.original.len().div_ceil(4) as u32;
        }
        let classes = classes
            .into_iter()
            .map(|((mask, next_mask, has_tail), mut entries)| {
                entries.sort_unstable();
                let mut filter = Vec::new();
                if has_tail {
                    filter.resize((entries.len() * 8).next_power_of_two().div_ceil(64), 0);
                    for &(word, next, tail, _) in &entries {
                        let bit = entry_hash(word, next, tail) % (filter.len() * 64);
                        filter[bit / 64] |= 1u64 << (bit % 64);
                    }
                }
                EntryClass {
                    filter,
                    mask,
                    next_mask,
                    words: entries
                        .iter()
                        .map(|&(word, next, _, _)| (word, next))
                        .collect(),
                    tails: entries
                        .iter()
                        .filter(|_| has_tail)
                        .map(|&(_, _, tail, _)| tail)
                        .collect(),
                    positions: entries
                        .iter()
                        .map(|&(_, _, _, position)| position)
                        .collect(),
                }
            })
            .collect();
        Self { bases, classes }
    }

    /// Whether some entry may start with `word`.
    fn any(&self, word: u32) -> bool {
        self.classes.iter().any(|class| {
            let key = word & !class.mask;
            let start = class.words.partition_point(|&(word, _)| word < key);
            class.words.get(start).is_some_and(|&(word, _)| word == key)
        })
    }

    /// Whether some entry may start with `word` and go on with `next`.
    fn any_with_next(&self, word: u32, next: u32) -> bool {
        self.classes
            .iter()
            .any(|class| !class.range(word, next).is_empty())
    }

    /// The entries that may start with `word` and go on with `next` (`None` where no memory
    /// follows, so that only the last word of a section fits), as `(section index, offset)`:
    /// those whose word has no relocated bits first, each part by section and offset. `tail` is
    /// the `tail_hash` of the words around these, where all of them are memory.
    fn find(&self, word: u32, next: Option<u32>, tail: Option<u32>) -> Vec<(usize, u32)> {
        let mut found: Vec<_> = self
            .classes
            .iter()
            .filter(|class| next.is_some() || class.next_mask == u32::MAX)
            .filter(|class| class.may_have(word, next.unwrap_or(0), tail))
            .flat_map(|class| {
                let range = class.with_tail(class.range(word, next.unwrap_or(0)), tail);
                class.positions[range]
                    .iter()
                    .map(|&position| (class.mask != 0, position))
            })
            .collect();
        found.sort_unstable();
        found
            .into_iter()
            .map(|(_, position)| {
                // The last section that starts here holds the word: empty ones come before.
                let index = self.bases.partition_point(|&base| base <= position) - 1;
                (index, (position - self.bases[index]) * 4)
            })
            .collect()
    }
}

/// The bits of the word at `offset` that `relocations` (sorted by offset) may change.
fn relocated_bits(relocations: &[Relocation], offset: u32) -> u32 {
    relocations_from(relocations, offset)
        .iter()
        .take_while(|r| r.offset < offset + 4)
        .filter(|r| r.offset + r.width() as u32 > offset)
        .fold(0, |bits, r| {
            bits | match (r.width(), r.offset.wrapping_sub(offset)) {
                (4, 0) | (2, 2) => r.mask(),
                (2, 0) => r.mask() << 16,
                _ => u32::MAX,
            }
        })
}

/// The `relocations` (sorted by offset) from the first that could reach past `offset`.
fn relocations_from(relocations: &[Relocation], offset: u32) -> &[Relocation] {
    &relocations[relocations.partition_point(|r| r.offset.saturating_add(4) <= offset)..]
}

/// Bind-probe misses by physical and effective address. The hash takes the effective address
/// alone (the last word written), which nearly always tells them apart.
type MissSet = std::collections::HashSet<(u32, u32), crate::U32BuildHasher>;

/// The words that bind-probe misses read in an instruction line that was not fetched, with
/// their values then: what those misses ruled out stays ruled out while the words are the same.
struct WatchedLine {
    words: [Option<u32>; 8],
    /// Its index in `Code::watched_order`.
    at: usize,
}

/// See `Machine::no_write_since_last_icbi`.
#[derive(Clone, Copy)]
pub(crate) struct LastIcbi {
    pub(crate) pc: u32,
    /// The physical page it invalidated a line of.
    pub(crate) page: u32,
    pub(crate) time: u64,
    /// When the next hardware event was due.
    pub(crate) due: u64,
    /// How long a round of its loop takes, once that is known to write nothing; else 0.
    pub(crate) round: u64,
}

/// How many `WatchedLine`s each `icbi` compares with memory.
const LINES_CHECKED: usize = 4;

/// The fewest and most instructions that one search for sections answers for.
const STRETCH_MIN: u32 = 8;
const STRETCH_MAX: u32 = 64;

/// How many ends of searches are kept, by address: a title calls from one stretch of code into
/// another and comes back.
const STRETCHES: usize = 64;

fn stretch_slot(end: u32) -> usize {
    (end / 4) as usize % STRETCHES
}

/// The instruction words around a search, as they would be fetched.
struct Window {
    /// The address of its first word, which starts a line.
    first: u32,
    words: Vec<Option<u32>>,
    /// For each line, whether it was fetched.
    fetched: Vec<bool>,
}

impl Window {
    fn index(&self, address: u32) -> Option<usize> {
        let index = (address.checked_sub(self.first)? / 4) as usize;
        (index < self.words.len()).then_some(index)
    }

    fn word(&self, address: u32) -> Option<u32> {
        self.words[self.index(address)?]
    }
}

/// What looking for sections to bind has cost, for `--stats`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ProbeCounts {
    /// Searches: probes with no cached miss.
    pub(crate) searches: u64,
    /// Later addresses those searches answered for as well.
    pub(crate) ahead: u64,
    /// Section entries those searches looked at.
    pub(crate) entries: u64,
    /// Sections they compared from the start, as the words around the entry matched.
    pub(crate) sections: u64,
    /// Cached misses forgotten one by one.
    pub(crate) forgotten: u64,
}

/// What a bind probe read, for how long a miss holds (`Code::remember_miss`).
#[derive(Default)]
struct ProbeReads {
    /// The instruction lines it read, fetched or not.
    lines: Vec<u32>,
    /// The words it read from lines not fetched, with their values.
    unfetched: Vec<(u32, u32)>,
    /// The word noted last: many sections fail at the same one.
    last: Option<u32>,
    /// Whether it depends on more than single words.
    volatile: bool,
    /// Whether a module's code is there although the module could not be bound.
    in_module: bool,
}

/// At most this many line entries for cached misses; past it every miss is forgotten.
const MISS_LINE_ENTRIES_MAX: usize = 1 << 20;

/// Why a section cannot bind at a placement, for deciding how long a probe miss holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlacementFailure {
    /// Nothing that can change: the placement leaves memory or contradicts the section.
    Fixed,
    /// The bytes from the first to the second address (inclusive) differ from the section's.
    Bytes(u32, u32),
    /// Something else, such as a pending copy or relocations inconsistent with each other.
    Other,
}

#[derive(Default)]
struct SectionCalls {
    slots: Vec<Range<usize>>,
    bound: bool,
    shared: bool,
}

pub struct Code {
    #[cfg(feature = "play-v2")]
    region_bits: u32,
    regions: &'static [Region],
    section_calls: Vec<SectionCalls>,
    requires_entry_check: bool,
    bindings: BTreeMap<u32, &'static Region>,
    bound_list: Vec<(u32, u32, &'static Region)>,
    primary_start: u32,
    primary_entries: &'static [[u8; 4]],
    page_map: Box<[u16; PAGE_MAP_LEN]>,
    pub(crate) single_runner: bool,
    candidates: EntryWords,
    // Answers from `candidates`, for `bind_probe`.
    start_words: StartWords,
    /// The effective address ranges of the sections with a fixed address, merged and sorted.
    fixed_ranges: Vec<(u32, u32)>,
    misses: MissSet,
    /// The last `icbi` (`Machine::no_write_since_last_icbi`).
    pub(crate) last_icbi: Option<LastIcbi>,
    // For each instruction line, the misses that read it: a miss stays valid until an `icbi`
    // of one of its lines (spec 01 section 7), so only those misses are forgotten then.
    miss_lines: crate::LineMap<Vec<(u32, u32)>>,
    // The number of entries across `miss_lines`, stale ones included.
    miss_line_entries: usize,
    // What misses read from lines not fetched. A store there is visible at once, and a loader
    // might never invalidate it: each `icbi` checks a few of these lines in turn.
    // `miss_lines` lists the misses that read each.
    watched: crate::LineMap<WatchedLine>,
    watched_order: Vec<u32>,
    next_watched: usize,
    // Where the answers of recent searches end, and for how many instructions each answered.
    stretches: [(u32, u32); STRETCHES],
    // Misses that depend on more than single words, forgotten at every `icbi`.
    volatile_misses: Vec<(u32, u32)>,
    probe_counts: ProbeCounts,
    // The physical addresses of the misses the last `invalidate_range` forgot.
    forgotten_misses: Vec<u32>,
    unbound_misses: MissSet,
    invalidated: BTreeMap<u32, u32>,
    code_invalidated: bool,
    // Advances whenever the bindings or the page map change (see `generation`).
    generation: u64,
    // Advances whenever `misses` is cleared (see `probe_epoch`).
    probe_epoch: u64,
    // The interface version, for the table fingerprint of save states.
    version: u32,
    // The table fingerprint, computed on the first save or load (spec 06e section 2).
    fingerprint: std::sync::OnceLock<u64>,
}

impl Default for Code {
    fn default() -> Self {
        Self {
            #[cfg(feature = "play-v2")]
            region_bits: 5,
            regions: &[],
            section_calls: Vec::new(),
            requires_entry_check: false,
            bindings: BTreeMap::new(),
            bound_list: Vec::new(),
            primary_start: 0,
            primary_entries: &[],
            page_map: vec![PAGE_UNBOUND; PAGE_MAP_LEN]
                .into_boxed_slice()
                .try_into()
                .expect("the page map was allocated with PAGE_MAP_LEN entries"),
            single_runner: true,
            candidates: EntryWords::default(),
            start_words: StartWords::default(),
            fixed_ranges: Vec::new(),
            misses: MissSet::default(),
            last_icbi: None,
            miss_lines: crate::LineMap::default(),
            miss_line_entries: 0,
            watched: crate::LineMap::default(),
            watched_order: Vec::new(),
            next_watched: 0,
            stretches: [(0, 0); STRETCHES],
            volatile_misses: Vec::new(),
            probe_counts: ProbeCounts::default(),
            forgotten_misses: Vec::new(),
            unbound_misses: MissSet::default(),
            invalidated: BTreeMap::new(),
            code_invalidated: false,
            generation: 0,
            probe_epoch: 0,
            version: 0,
            fingerprint: std::sync::OnceLock::new(),
        }
    }
}

/// FNV-1a over `bytes`, continuing from `hash`.
fn fnv(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

const FNV_START: u64 = 0xcbf2_9ce4_8422_2325;

/// What identifies a translated section across builds: its module, section, link address and
/// original bytes (spec 06e section 2).
fn section_key(region: &Region) -> (u32, u8, Option<u32>, u64) {
    (
        region.module,
        region.section,
        region.address,
        fnv(FNV_START, region.original),
    )
}

#[inline]
pub(crate) fn ram_page(physical: u32) -> Option<usize> {
    if physical < 0x0180_0000 {
        Some((physical >> 12) as usize)
    } else if (0x1000_0000..0x1400_0000).contains(&physical) {
        Some(6144 + ((physical - 0x1000_0000) >> 12) as usize)
    } else {
        None
    }
}

/// Ranges sorted, with those that touch or overlap joined.
fn merged_ranges(ranges: impl Iterator<Item = (u32, u32)>) -> Vec<(u32, u32)> {
    let mut sorted: Vec<_> = ranges.filter(|&(start, end)| start < end).collect();
    sorted.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::new();
    for (start, end) in sorted {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

impl Code {
    /// Whether some section with a fixed address covers `ea`, so that it could bind there.
    #[inline]
    fn in_fixed_range(&self, ea: u32) -> bool {
        let after = self.fixed_ranges.partition_point(|&(start, _)| start <= ea);
        after != 0 && ea < self.fixed_ranges[after - 1].1
    }

    #[inline]
    pub(crate) fn region_bits(&self) -> u32 {
        #[cfg(feature = "play-v2")]
        {
            self.region_bits
        }
        #[cfg(not(feature = "play-v2"))]
        {
            5
        }
    }

    pub(crate) fn new(table: &'static RuntimeTable) -> Self {
        let first_run = table.regions.first().map(|r| r.run as usize);
        let single_runner = table
            .regions
            .iter()
            .all(|r| Some(r.run as usize) == first_run);
        let mut code = Self {
            #[cfg(feature = "play-v2")]
            region_bits: if table.version == crate::PLAY_INTERFACE_VERSION {
                6
            } else {
                5
            },
            fixed_ranges: merged_ranges(table.regions.iter().filter_map(|region| {
                let start = region.address?;
                let len = region.original.len().max(region.entries.len());
                Some((start, start.saturating_add(len as u32)))
            })),
            regions: table.regions,
            version: table.version,
            section_calls: (0..table.regions.len())
                .map(|_| SectionCalls::default())
                .collect(),
            single_runner,
            ..Self::default()
        };
        let mut owners = HashMap::new();
        for (index, region) in table.regions.iter().enumerate() {
            let mut slots: Vec<_> = region
                .entries
                .as_chunks::<4>()
                .0
                .iter()
                .filter_map(|&bytes| {
                    ((u32::from_be_bytes(bytes) >> code.region_bits()) as usize).checked_sub(1)
                })
                .collect();
            slots.sort_unstable();
            slots.dedup();
            for slot in slots {
                let owner = *owners.entry(slot).or_insert(index);
                if owner != index {
                    code.section_calls[owner].shared = true;
                    code.section_calls[index].shared = true;
                }
                let ranges = &mut code.section_calls[index].slots;
                if let Some(last) = ranges.last_mut()
                    && last.end == slot
                {
                    last.end += 1;
                } else {
                    ranges.push(slot..slot + 1);
                }
            }
        }
        code.candidates = EntryWords::new(table.regions);
        code
    }

    /// Identifies the translated table: equal for two builds with the same sections and
    /// entries, so their bindings and misses mean the same thing.
    fn fingerprint(&self) -> u64 {
        *self.fingerprint.get_or_init(|| {
            let mut hash = fnv(FNV_START, &self.version.to_le_bytes());
            for region in self.regions {
                let (module, section, address, original) = section_key(region);
                hash = fnv(hash, &module.to_le_bytes());
                hash = fnv(hash, &[section]);
                hash = fnv(hash, &address.map_or(u64::MAX, u64::from).to_le_bytes());
                hash = fnv(hash, &original.to_le_bytes());
                hash = fnv(hash, region.entries);
            }
            hash
        })
    }

    pub(crate) fn visibility(&self) -> super::snapshot::CodeVisibility {
        let bindings = self
            .bindings
            .iter()
            .map(|(&start, &region)| (start, section_index(self.regions, region)))
            .collect();
        let sections = self
            .bindings
            .iter()
            .map(|(&start, &region)| {
                let (module, section, address, original) = section_key(region);
                super::snapshot::BoundSection {
                    start,
                    module,
                    section,
                    address,
                    original,
                }
            })
            .collect();
        let mut misses: Vec<_> = self.misses.iter().copied().collect();
        misses.sort_unstable();
        super::snapshot::CodeVisibility {
            bindings,
            misses,
            code_invalidated: self.code_invalidated,
            table: Some(self.fingerprint()),
            sections,
        }
    }

    pub(crate) fn restore_visibility(
        &mut self,
        visibility: super::snapshot::CodeVisibility,
    ) -> Result<(), String> {
        self.forget_misses();
        self.last_icbi = None;
        let same_table = visibility
            .table
            .is_none_or(|table| table == self.fingerprint());
        if same_table {
            self.bindings = visibility
                .bindings
                .into_iter()
                .map(|(start, index)| {
                    self.regions
                        .get(index)
                        .map(|region| (start, region))
                        .ok_or_else(|| format!("save state needs translated region {index}"))
                })
                .collect::<Result<_, _>>()?;
            // What a restored miss read is not known: forget it at the next `icbi`.
            self.volatile_misses.clone_from(&visibility.misses);
            self.misses = visibility.misses.into_iter().collect();
        } else {
            // Another build: bind the same sections where this build has them, and probe
            // everything else again when it runs (spec 06e section 2).
            let keys: HashMap<_, _> = self
                .regions
                .iter()
                .map(|region| (section_key(region), region))
                .collect();
            self.bindings = visibility
                .sections
                .into_iter()
                .filter_map(|bound| {
                    let key = (bound.module, bound.section, bound.address, bound.original);
                    keys.get(&key).map(|&region| (bound.start, region))
                })
                .collect();
        }
        self.invalidated.clear();
        self.code_invalidated = visibility.code_invalidated;
        self.rebuild_page_map();
        Ok(())
    }

    pub(crate) fn has_sections(&self) -> bool {
        !self.regions.is_empty()
    }

    /// Whether a bound region starts before physical `address` and continues past it.
    pub(crate) fn binding_spans(&self, address: u32) -> bool {
        self.bindings
            .range(..address)
            .any(|(&start, region)| start.saturating_add(region.original.len() as u32) > address)
    }

    #[inline]
    pub(crate) fn requires_entry_check(&self) -> bool {
        self.requires_entry_check
    }

    /// Rebuild the table from the binding set. Shared slots stay callable if any
    /// owner is bound, with the actual entry checked against the guest PC.
    pub(crate) fn sync_call_table(&mut self, original: &[RegionFn], active: &mut [RegionFn]) {
        active.fill(invalidated_region_stub);
        self.requires_entry_check = false;
        for calls in &mut self.section_calls {
            calls.bound = false;
        }
        let mut end = 0u32;
        for (&start, &region) in &self.bindings {
            let calls = &mut self.section_calls[section_index(self.regions, region)];
            let already_bound = std::mem::replace(&mut calls.bound, true);
            self.requires_entry_check |= already_bound
                || calls.shared
                // A later binding takes precedence at its start, even for an empty section.
                || start < end
                || region.address.is_some_and(|address| start != (address & 0x1fff_ffff));
            end = end.max(start.saturating_add(region.original.len() as u32));
            if already_bound || region.original.is_empty() {
                continue;
            }
            for slots in &calls.slots {
                if let Some(dst) = active.get_mut(slots.clone()) {
                    dst.copy_from_slice(&original[slots.clone()]);
                }
            }
        }
    }

    /// Changes whenever a lookup of a bound entry could answer differently: every change to
    /// the bindings reaches `rebuild_page_map` or `clear`, the only writers of the page map.
    #[inline]
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    fn rebuild_page_map(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.page_map.fill(PAGE_UNBOUND);
        self.bound_list.clear();
        self.primary_entries = &[];
        let mut primary = None;
        for (&start, &region) in &self.bindings {
            let len = region.original.len() as u32;
            if len == 0 {
                continue;
            }
            let end = start.saturating_add(len);
            if start & 3 == 0 && end <= 0x0180_0000 && primary.is_none_or(|(_, size, _)| len > size)
            {
                primary = Some((start, len, region));
            }
            let idx = self.bound_list.len();
            self.bound_list.push((start, end, region));
            let first = start & !0xfff;
            let last = end.saturating_sub(1) & !0xfff;
            let mut page_addr = first;
            loop {
                if let Some(slot) = ram_page(page_addr) {
                    if self.page_map[slot] == PAGE_UNBOUND && idx < PAGE_MULTI as usize {
                        self.page_map[slot] = idx as u16;
                    } else {
                        self.page_map[slot] = PAGE_MULTI;
                    }
                }
                if page_addr == last {
                    break;
                }
                page_addr = page_addr.wrapping_add(0x1000);
            }
        }
        if let Some((start, len, region)) = primary {
            // A later binding takes precedence from its start, even if it covers only
            // part of this region. Keep the unshadowed prefix on the direct path.
            let end = self
                .bindings
                .range(start + 1..start + len)
                .next()
                .map_or(start + len, |(&next, _)| next);
            let prefix = ((end - start) as usize).min(region.entries.len());
            self.primary_start = start;
            self.primary_entries = region.entries[..prefix].as_chunks::<4>().0;
        }
    }

    fn record_invalidated(&mut self, start: u32, len: u32) {
        self.invalidated
            .entry(start)
            .and_modify(|existing| *existing = (*existing).max(len))
            .or_insert(len);
    }

    pub(crate) fn clear(&mut self) -> bool {
        let removed = !self.bindings.is_empty();
        for (start, region) in std::mem::take(&mut self.bindings) {
            self.record_invalidated(start, region.original.len() as u32);
        }
        if removed {
            self.code_invalidated = true;
        }
        self.generation = self.generation.wrapping_add(1);
        self.bound_list.clear();
        self.primary_entries = &[];
        self.page_map.fill(PAGE_UNBOUND);
        self.forget_misses();
        removed
    }

    /// Forget every cached bind-probe miss, and advance the probe epoch so that JIT blocks
    /// relying on one retire.
    fn forget_misses(&mut self) {
        self.misses.clear();
        self.unbound_misses.clear();
        self.miss_lines.clear();
        self.miss_line_entries = 0;
        self.watched.clear();
        self.watched_order.clear();
        self.volatile_misses.clear();
        self.probe_epoch = self.probe_epoch.wrapping_add(1);
    }

    /// Cache a bind-probe miss at `key`. It holds until an `icbi` of one of the instruction
    /// lines it read, until a word it read from a line not fetched is found changed, or until
    /// any `icbi` if it is volatile.
    fn remember_miss(&mut self, key: (u32, u32), reads: ProbeReads) {
        let ProbeReads {
            mut lines,
            unfetched,
            volatile,
            in_module,
            ..
        } = reads;
        if self.miss_line_entries + lines.len() > MISS_LINE_ENTRIES_MAX {
            self.forget_misses();
        }
        self.misses.insert(key);
        if in_module {
            self.unbound_misses.insert(key);
        }
        if volatile {
            self.volatile_misses.push(key);
            return;
        }
        lines.sort_unstable();
        lines.dedup();
        self.miss_line_entries += lines.len();
        for line in lines {
            self.miss_lines.entry(line).or_default().push(key);
        }
        for (address, value) in unfetched {
            let line = address & !31;
            let at = self.watched_order.len();
            let watched = self.watched.entry(line).or_insert_with(|| {
                self.watched_order.push(line);
                WatchedLine {
                    words: [None; 8],
                    at,
                }
            });
            // A word that has changed since an earlier miss read it keeps the earlier value,
            // so that the next check of the line finds the change.
            watched.words[(address & 31) as usize / 4].get_or_insert(value);
        }
    }

    /// Forget the misses that read `line`, and stop watching it.
    fn forget_line(&mut self, line: u32) {
        if let Some(keys) = self.miss_lines.remove(&line) {
            self.miss_line_entries -= keys.len();
            for key in keys {
                self.forget_miss(key);
            }
        }
        if let Some(watched) = self.watched.remove(&line) {
            self.watched_order.swap_remove(watched.at);
            if let Some(moved) = self.watched_order.get(watched.at) {
                let moved = self.watched.get_mut(moved);
                moved.expect("each line in the order is watched").at = watched.at;
            }
        }
    }

    /// How many instructions from `physical` on the next search should answer for. A title
    /// that runs a long stretch of code which is in no section would search for each of its
    /// instructions; a search that goes on where a recent one ended covers twice as many.
    fn stretch_from(&self, physical: u32) -> u32 {
        let (end, len) = self.stretches[stretch_slot(physical)];
        if len != 0 && end == physical {
            (len * 2).clamp(STRETCH_MIN, STRETCH_MAX)
        } else {
            STRETCH_MIN
        }
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn probe_counts(&self) -> ProbeCounts {
        self.probe_counts
    }

    fn forget_miss(&mut self, key: (u32, u32)) {
        if self.misses.remove(&key) {
            self.unbound_misses.remove(&key);
            self.probe_counts.forgotten += 1;
            self.forgotten_misses.push(key.0);
        }
    }

    /// The physical addresses of the misses the last `invalidate` forgot: a JIT block that
    /// relied on one of them must retire.
    pub(crate) fn take_forgotten_misses(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.forgotten_misses)
    }

    fn invalidate(&mut self, line: u32) -> bool {
        self.invalidate_range(line..line.saturating_add(32))
    }

    /// Whether a bound section may overlap `range`, from the page map alone.
    fn may_be_bound(&self, range: &Range<u32>) -> bool {
        let last = range.end.saturating_sub(1).max(range.start);
        (range.start ^ last) >= 0x1000
            || ram_page(range.start).is_none_or(|page| self.page_map[page] != PAGE_UNBOUND)
    }

    fn invalidate_range(&mut self, range: Range<u32>) -> bool {
        let mut invalidated = Vec::new();
        if self.may_be_bound(&range) {
            self.bindings.retain(|start, region| {
                let len = region.original.len() as u32;
                let keep = start.saturating_add(len) <= range.start || *start >= range.end;
                if !keep {
                    invalidated.push((*start, len));
                }
                keep
            });
        }
        let removed = !invalidated.is_empty();
        if removed {
            self.code_invalidated = true;
            for (start, len) in invalidated {
                self.record_invalidated(start, len);
            }
            self.rebuild_page_map();
        }
        // A miss can change only where it read an invalidated line (spec 01 section 7), or
        // where `Machine::check_watched_lines` finds a change.
        self.forgotten_misses.clear();
        for key in std::mem::take(&mut self.volatile_misses) {
            self.forget_miss(key);
        }
        let mut line = range.start & !31;
        while line < range.end {
            self.forget_line(line);
            let Some(next) = line.checked_add(32) else {
                break;
            };
            line = next;
        }
        removed
    }

    /// Changes whenever the cache of failed bind probes is cleared, so that an address where
    /// `Machine::compiled` missed may bind a section on its next probe.
    #[inline]
    pub(crate) fn probe_epoch(&self) -> u64 {
        self.probe_epoch
    }

    #[cfg_attr(
        not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos"))),
        allow(dead_code)
    )]
    /// Whether `physical` lies inside a bound section (an entry or not).
    #[inline]
    pub(crate) fn in_bound(&self, physical: u32) -> bool {
        self.at_fast(physical).is_some()
    }

    /// What a bind probe (`Machine::compiled`) at an address outside every bound section would
    /// do with the instruction `word` there, without probing: whether some section has an entry
    /// that could bind at this address, and if so whether the probe already missed here.
    #[cfg_attr(
        not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos"))),
        allow(dead_code)
    )]
    ///
    /// `next` is the instruction word after `word` as it would be fetched, where the caller
    /// knows it cannot change without also retiring what it decides from this (an `icbi` of
    /// the same line). Entries whose section continues with another word are then ruled out,
    /// as `Machine::compiled` rules them out.
    pub(crate) fn bind_probe(
        &mut self,
        physical: u32,
        ea: u32,
        word: u32,
        next: Option<u32>,
    ) -> BindProbe {
        if self.regions.is_empty() {
            return BindProbe::Never;
        }
        let candidates = &self.candidates;
        let starts = match next {
            Some(next) => self
                .start_words
                .get(word, next, || candidates.any_with_next(word, next)),
            None => candidates.any(word),
        };
        let direct = || {
            self.in_fixed_range(ea)
                && self.regions.iter().any(|region| {
                    region
                        .address
                        .and_then(|address| ea.checked_sub(address))
                        .is_some_and(|offset| region.entry(offset).is_some())
                })
        };
        let candidate = starts || direct();
        if !candidate {
            BindProbe::Never
        } else if self.misses.contains(&(physical, ea)) {
            BindProbe::Missed
        } else {
            BindProbe::Open
        }
    }

    #[inline]
    pub(crate) fn bound_entry(&self, physical: u32) -> Option<(Entry, u32)> {
        let (region, offset) = self.at_fast(physical)?;
        region.entry(offset).map(|id| (region.run, id))
    }

    /// For a 32-byte line wholly inside one bound region, a mask of the slots that have
    /// translated entries. `None` when any part of the line is outside a bound region.
    pub(crate) fn line_entries(&self, line: u32) -> Option<u8> {
        let (region, offset) = self.at_fast(line)?;
        if (offset as usize).checked_add(32)? > region.original.len() {
            return None;
        }
        Some((0..8).fold(0, |mask, slot| {
            mask | (u8::from(region.entry(offset + slot * 4).is_some()) << slot)
        }))
    }

    #[inline]
    pub(crate) fn bound_id_fast(&self, physical: u32) -> u32 {
        // Instruction translation supplies a word-aligned physical address.
        let slot = (physical.wrapping_sub(self.primary_start) >> 2) as usize;
        if let Some(&entry) = self.primary_entries.get(slot) {
            return u32::from_be_bytes(entry);
        }
        self.at_fast(physical)
            .map_or(0, |(region, offset)| region.entry_id(offset))
    }

    pub(crate) fn library_view(&self, physical: u32) -> LibraryView {
        self.at_fast(physical)
            .map(|(region, offset)| (physical - offset, region))
    }

    /// Read the immutable instruction view used by the bound translation.
    /// A relocated word needs the binding's relocation result, so leave it to guest execution.
    pub(crate) fn library_word(&self, physical: u32) -> Option<u32> {
        let (region, offset) = self.at_fast(physical)?;
        let relocation = region.relocations.partition_point(|r| r.offset < offset);
        if region
            .relocations
            .get(relocation)
            .is_some_and(|r| r.offset < offset + 4)
        {
            return None;
        }
        let offset = offset as usize;
        Some(u32::from_be_bytes(
            region.original.get(offset..offset + 4)?.try_into().ok()?,
        ))
    }

    fn miss_reason(&self, physical: u32, ea: u32) -> FallbackReason {
        if self
            .invalidated
            .range(..=physical)
            .rev()
            .any(|(&start, &len)| physical - start < len)
        {
            FallbackReason::Invalidated
        } else if self.unbound_misses.contains(&(physical, ea)) {
            FallbackReason::UnboundModule
        } else {
            FallbackReason::NotDiscovered
        }
    }

    #[inline]
    fn at_fast(&self, physical: u32) -> Option<(&'static Region, u32)> {
        let Some(page) = ram_page(physical) else {
            return self.at(physical);
        };
        let slot = self.page_map[page];
        if slot < PAGE_MULTI {
            let &(start, end, region) = &self.bound_list[slot as usize];
            if physical >= start && physical < end {
                return Some((region, physical - start));
            }
            return None;
        }
        if slot == PAGE_UNBOUND {
            return None;
        }
        self.at(physical)
    }

    pub(crate) fn at(&self, physical: u32) -> Option<(&'static Region, u32)> {
        let (start, region) = self.bindings.range(..=physical).next_back()?;
        let offset = physical - start;
        ((offset as usize) < region.original.len()).then_some((region, offset))
    }
}

/// See `Code::bind_probe`.
#[cfg_attr(
    not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos"))),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BindProbe {
    /// No section has an entry that could bind here.
    Never,
    /// A section could bind here, but the probe already missed and the miss is still cached.
    Missed,
    /// The next probe here could bind a section.
    Open,
}

fn section_index(regions: &[Region], region: &Region) -> usize {
    // All bindings refer to elements of the installed section slice.
    (std::ptr::from_ref(region).addr() - regions.as_ptr().addr()) / std::mem::size_of::<Region>()
}

#[cold]
pub(crate) extern "C" fn invalidated_region_stub(
    machine: &mut Machine,
    _: u32,
    deadline: u64,
    _: u32,
) -> u32 {
    machine.compiled_boundary_step(deadline, 0, false);
    0
}

fn be(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0, |value, byte| (value << 8) | u32::from(*byte))
}

impl Machine {
    pub(crate) fn compiled(
        &mut self,
        physical: u32,
        word: u32,
    ) -> Result<(Entry, u32), FallbackReason> {
        if self.code.regions.is_empty() {
            return Err(FallbackReason::NotDiscovered);
        }
        let ea = self.cpu.pc;
        if let Some((region, offset)) = self.code.at(physical) {
            return region
                .entry(offset)
                .map(|id| (region.run, id))
                .ok_or(FallbackReason::NotDiscovered);
        }
        if self.code.misses.contains(&(physical, ea)) {
            return Err(self.code.miss_reason(physical, ea));
        }
        let len = self.code.stretch_from(physical);
        let window = self.window(physical, len);
        let mut counts = self.code.probe_counts;
        counts.searches += 1;
        let mut answered = 0;
        while answered < len {
            let (Some(at), at_ea) = (
                physical.checked_add(answered * 4),
                ea.wrapping_add(answered * 4),
            ) else {
                break;
            };
            let at_word = match (answered, window.word(at)) {
                (0, _) => word,
                (_, Some(word)) if self.code.at(at).is_none() => word,
                _ => break,
            };
            if answered == 0 || !self.code.misses.contains(&(at, at_ea)) {
                match self.search_sections(&window, at, at_ea, at_word, &mut counts) {
                    Ok((region, offset)) if answered == 0 => {
                        self.code.probe_counts = counts;
                        self.bind_section(region, physical - offset);
                        return region
                            .entry(offset)
                            .map(|id| (region.run, id))
                            .ok_or(FallbackReason::NotDiscovered);
                    }
                    // Binding waits until the title runs the section.
                    Ok(_) => break,
                    Err(reads) => self.code.remember_miss((at, at_ea), reads),
                }
            }
            answered += 1;
        }
        counts.ahead += u64::from(answered - 1);
        self.code.probe_counts = counts;
        let end = physical.wrapping_add(answered * 4);
        self.code.stretches[stretch_slot(end)] = (end, answered);
        Err(self.code.miss_reason(physical, ea))
    }

    /// The words that a search for sections at each of `len` instructions from `physical` on
    /// may compare: their lines, the one before and those the entries' later words reach.
    fn window(&self, physical: u32, len: u32) -> Window {
        let first = (physical & !31).saturating_sub(32);
        let last = physical.saturating_add((len + 5) * 4) & !31;
        let mut window = Window {
            first,
            words: Vec::new(),
            fetched: Vec::new(),
        };
        for line in (first..=last).step_by(32) {
            let fetched = self.instructions.get(&line);
            window.fetched.push(fetched.is_some());
            let bytes = self.ram_backing(line, 32).map(|raw| match fetched {
                Some(bytes) => bytes.as_slice(),
                None => raw,
            });
            window
                .words
                .extend((0..8).map(|i| bytes.map(|bytes| be(&bytes[i * 4..i * 4 + 4]))));
        }
        window
    }

    /// The section that can bind so that its entry at the returned offset is the instruction
    /// `word` at `physical` (address `ea`), or what ruled every section out.
    fn search_sections(
        &self,
        window: &Window,
        physical: u32,
        ea: u32,
        word: u32,
        counts: &mut ProbeCounts,
    ) -> Result<(&'static Region, u32), ProbeReads> {
        let fixed = if self.code.in_fixed_range(ea) {
            self.code.regions
        } else {
            &[]
        };
        let direct = fixed.iter().enumerate().filter_map(|(index, region)| {
            let address = region.address?;
            let offset = ea.checked_sub(address)?;
            region.entry(offset)?;
            Some((index, offset))
        });
        // The words after `physical` as they would be fetched. A title that generates code
        // probes many addresses whose word starts some section entries; comparing the next
        // words rules most of them out without reading the section start.
        let around = |i: i32| {
            physical
                .checked_add_signed(i * 4)
                .and_then(|address| window.word(address))
        };
        let next = around(1);
        let words = TAIL.map(around);
        // What this probe reads, for how long a miss holds (`Code::remember_miss`).
        let mut reads = ProbeReads::default();
        for (at, word) in [(0, Some(word)), (1, next)]
            .into_iter()
            .chain(TAIL.into_iter().zip(words))
        {
            if word.is_some() {
                self.note_probe_read(physical.wrapping_add_signed(at * 4), window, &mut reads);
            }
        }
        let tail = words.iter().all(Option::is_some);
        let tail = tail.then(|| tail_hash(words.map(Option::unwrap_or_default)));
        let matching = self.code.candidates.find(word, next, tail);
        // Sections can still share all of those. The words around the probed address rule
        // nearly all of them out, and then the miss depends on those few lines alone rather
        // than on where each of the sections would start.
        let near = (physical & !31).saturating_sub(32).max(window.first);
        for (index, offset) in direct.chain(matching) {
            counts.entries += 1;
            let region = &self.code.regions[index];
            let Some(start) = physical.checked_sub(offset) else {
                continue;
            };
            let placed = match self.differs_near(region, start, offset, window, near) {
                Some(address) => Err(PlacementFailure::Bytes(address, address)),
                None => {
                    counts.sections += 1;
                    self.check_section(region, start, ea.wrapping_sub(offset))
                }
            };
            match placed {
                Ok(()) => return Ok((region, offset)),
                Err(PlacementFailure::Fixed) => {}
                Err(PlacementFailure::Bytes(first, last)) => {
                    self.note_probe_read(first, window, &mut reads);
                    self.note_probe_read(last, window, &mut reads);
                }
                Err(PlacementFailure::Other) => reads.volatile = true,
            }
            // The module window reads only the line of `physical`, noted above.
            if region.module != 0 && !reads.in_module {
                reads.in_module = self.matches_module_window(region, start, offset);
            }
        }
        Err(reads)
    }

    /// Bind `region`, which `search_sections` found at physical `start`.
    fn bind_section(&mut self, region: &'static Region, start: u32) {
        let end = start + region.original.len() as u32;
        for line in (start & !31..end).step_by(32) {
            if !self.instructions.contains_key(&line) {
                let bytes = self
                    .ram_backing(line, 32)
                    .and_then(<[u8]>::first_chunk::<32>)
                    .copied()
                    .expect("a matched RAM section has complete instruction lines");
                self.instructions.insert(line, bytes);
            }
        }
        self.code.bindings.insert(start, region);
        self.code.invalidated.remove(&start);
        self.code.rebuild_page_map();
        self.sync_call_table();
        self.jit_invalidate_range(start, end);
    }

    fn matches_module_window(&self, region: &Region, start: u32, offset: u32) -> bool {
        // A full unrelocated instruction line is evidence of a module here even if the
        // remainder could not be bound. A lone matching opcode is shared by many modules.
        let Some(address) = start.checked_add(offset) else {
            return false;
        };
        let offset = offset.saturating_sub(address & 31) as usize;
        let end = offset + 32;
        if (start + offset as u32) & 31 != 0
            || end > region.original.len()
            || relocations_from(region.relocations, offset as u32)
                .iter()
                .take_while(|rel| (rel.offset as usize) < end)
                .any(|rel| rel.offset as usize + rel.width() > offset)
        {
            return false;
        }
        self.instructions
            .get(&(start + offset as u32))
            .is_some_and(|bytes| bytes.as_slice() == &region.original[offset..end])
    }

    /// The instruction word at physical `address` as it would be fetched now: from the fetched
    /// line that holds it, or else from memory.
    pub(crate) fn visible_word(&self, address: u32) -> Option<u32> {
        let raw = self.ram_backing(address, 4)?;
        let at = (address & 31) as usize;
        Some(match self.instructions.get(&(address & !31)) {
            Some(line) => be(&line[at..at + 4]),
            None => be(raw),
        })
    }

    /// Note that a bind probe read the instruction byte at physical `address`. A store to a
    /// line not fetched is visible at once, so there the word's value is noted as well.
    fn note_probe_read(&self, address: u32, window: &Window, reads: &mut ProbeReads) {
        let address = address & !3;
        if reads.last.replace(address) == Some(address) {
            return;
        }
        let line = address & !31;
        if reads.lines.last() != Some(&line) {
            reads.lines.push(line);
        }
        let (fetched, word) = match window.index(address) {
            Some(index) => (window.fetched[index / 8], window.words[index]),
            None => (
                self.instructions.contains_key(&line),
                self.visible_word(address),
            ),
        };
        if !fetched {
            match word {
                Some(value) => reads.unfetched.push((address, value)),
                None => reads.volatile = true,
            }
        }
    }

    /// Forget cached bind-probe misses that a store without an `icbi` of its line changed: each
    /// call compares a few of the lines they read with memory, and in turn all of them.
    fn check_watched_lines(&mut self) {
        for _ in 0..LINES_CHECKED.min(self.code.watched_order.len()) {
            if self.code.next_watched >= self.code.watched_order.len() {
                self.code.next_watched = 0;
            }
            let Some(&line) = self.code.watched_order.get(self.code.next_watched) else {
                break;
            };
            let same = (0..).zip(&self.code.watched[&line].words).all(|(i, word)| {
                word.is_none_or(|word| self.visible_word(line + i * 4) == Some(word))
            });
            if same {
                self.code.next_watched += 1;
            } else {
                self.code.forget_line(line);
            }
        }
    }

    /// Drop what relies on the instructions of `line` having been fetched, after an `icbi`:
    /// the sections bound there and the bind-probe misses that read it. Returns whether a
    /// section was bound.
    pub(crate) fn invalidate_code(&mut self, line: u32) -> bool {
        let removed = self.code.invalidate(line);
        self.check_watched_lines();
        removed
    }

    /// The address of a word that `region`, placed at physical `start`, does not have there: of
    /// the 24 words of `window` from address `near` on, those from the entry at `offset` on
    /// first, then those before it.
    fn differs_near(
        &self,
        region: &Region,
        start: u32,
        offset: u32,
        window: &Window,
        near: u32,
    ) -> Option<u32> {
        let entry = start + offset;
        let differs = |&address: &u32| {
            let Some(at) = address.checked_sub(start) else {
                return false;
            };
            let own = region.original.get(at as usize..at as usize + 4);
            let (Some(own), Some(visible)) = (own, window.word(address)) else {
                return false;
            };
            let changed = be(own) ^ visible;
            changed != 0 && changed & !relocated_bits(region.relocations, at) != 0
        };
        let end = near.saturating_add(96);
        (entry..end)
            .step_by(4)
            .find(differs)
            .or_else(|| (near..entry).step_by(4).rev().find(differs))
    }

    /// Whether `region` can bind at physical `start` (address `effective`), and if not, what
    /// the failure depends on (see `PlacementFailure`).
    fn check_section(
        &self,
        region: &Region,
        start: u32,
        effective: u32,
    ) -> Result<(), PlacementFailure> {
        // A retained copy might alter a line that neither the CPU nor this region
        // has fetched. Decline binding until instruction visibility is known.
        if self
            .render_output
            .as_ref()
            .is_some_and(|output| output.may_have_pending_gx_copy(start, region.original.len()))
        {
            return Err(PlacementFailure::Other);
        }
        let Some(raw) = self.ram_backing(start, region.original.len()) else {
            return Err(PlacementFailure::Fixed);
        };
        // Most misses fail a byte comparison near the beginning. Fetch visibility is taken
        // from populated instruction lines, including other entries in the same line.
        let byte = |offset: usize| {
            let address = start + offset as u32;
            self.instructions
                .get(&(address & !31))
                .map_or(raw[offset], |line| line[(address & 31) as usize])
        };
        let differs = |offset: usize| {
            let address = start + offset as u32;
            PlacementFailure::Bytes(address, address)
        };
        let mut cursor = 0;
        type Constraints = BTreeMap<(u32, u8), Vec<(Relocation, u32, u32)>>;
        let mut inferred = Constraints::new();
        for rel in region.relocations.iter().copied() {
            let pos = rel.offset as usize;
            let width = rel.width();
            if pos < cursor || pos + width > raw.len() {
                return Err(PlacementFailure::Fixed);
            }
            if let Some(i) = (cursor..pos).find(|&i| byte(i) != region.original[i]) {
                return Err(differs(i));
            }
            let field =
                PlacementFailure::Bytes(start + pos as u32, start + (pos + width) as u32 - 1);
            let patched = (pos..pos + width).fold(0, |value, i| (value << 8) | u32::from(byte(i)));
            if (patched ^ be(&region.original[pos..pos + width])) & !rel.mask() != 0 {
                return Err(field);
            }
            cursor = pos + width;
            let source = effective.wrapping_add(rel.offset);
            let patched = patched & rel.mask();
            if rel.target_module == 0 {
                // The field of a branch out of reach is cut off, and the CPU goes elsewhere.
                if rel.encode(rel.addend, source) != patched
                    || rel
                        .branch_target(patched, source)
                        .is_some_and(|target| target != rel.addend)
                {
                    return Err(field);
                }
            } else if rel.target_module == region.module && rel.target_section == region.section {
                if rel.encode(effective.wrapping_add(rel.addend), source) != patched {
                    return Err(field);
                }
            } else if !(matches!(rel.kind, 2 | 7..=13)
                && region.unresolved_offset.is_some_and(|offset| {
                    rel.encode(effective.wrapping_add(offset), source) == patched
                }))
            {
                inferred
                    .entry((rel.target_module, rel.target_section))
                    .or_default()
                    .push((rel, source, patched));
            }
        }
        if let Some(i) = (cursor..raw.len()).find(|&i| byte(i) != region.original[i]) {
            return Err(differs(i));
        }
        if inferred.values().all(|constraints| consistent(constraints)) {
            Ok(())
        } else {
            Err(PlacementFailure::Other)
        }
    }

    /// Relocated instructions are lowered from binding-verified instruction words. This
    /// preserves prediction bits, patched low immediates and the guest's unresolved branches.
    pub fn compiled_relocated(&mut self, deadline: u64) {
        // Use the visible word for both evaluation and exception encoding.
        match self.fetch(self.cpu.pc) {
            Ok((physical, word)) => {
                self.compiled_instruction(deadline, word, |machine| {
                    machine.count_unopened_instruction(word);
                    machine.execute_visible(physical)
                });
            }
            Err(error) => {
                self.compiled_instruction(deadline, 0, |_| Err(error));
            }
        }
    }
}

fn consistent(rows: &[(Relocation, u32, u32)]) -> bool {
    let exact = rows.iter().find_map(|(rel, source, value)| {
        let target = if rel.kind == 1 {
            *value
        } else {
            rel.branch_target(*value, *source)?
        };
        Some(target.wrapping_sub(rel.addend))
    });
    let agrees = |base: u32| {
        rows.iter().all(|(rel, source, value)| {
            rel.encode(base.wrapping_add(rel.addend), *source) == *value
        })
    };
    if let Some(base) = exact {
        return agrees(base);
    }

    let low = rows.iter().find_map(|(rel, _, value)| {
        matches!(rel.kind, 3 | 4).then_some(value.wrapping_sub(rel.addend) & 0xffff)
    });
    let high = rows.iter().find(|(rel, _, _)| matches!(rel.kind, 5 | 6));
    if let Some((rel, _, value)) = high {
        let first = (value << 16)
            .wrapping_sub(rel.addend)
            .wrapping_sub(if rel.kind == 6 { 0x8000 } else { 0 });
        if let Some(low) = low {
            agrees(first.wrapping_add(low.wrapping_sub(first) & 0xffff))
        } else {
            rows.iter()
                .filter(|(rel, _, _)| matches!(rel.kind, 5 | 6))
                .any(|(rel, _, value)| {
                    agrees(
                        (value << 16)
                            .wrapping_sub(rel.addend)
                            .wrapping_sub(if rel.kind == 6 { 0x8000 } else { 0 }),
                    )
                })
        }
    } else {
        agrees(low.unwrap_or(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RuntimeTable;

    /// The entries `EntryWords::find` gives, checked against trying every entry in turn.
    #[test]
    fn entry_words_find_what_a_search_of_every_entry_finds() {
        const NOP: u32 = 0x6000_0000;
        const CALL: u32 = 0x4800_0001;
        const LOAD: u32 = 0x3c60_0000;
        const ALONE: u32 = 0x7c08_02a6;
        // Common words with relocated and plain neighbours, a section without words, a word
        // that ends its section, and one without an entry.
        let words: [&'static [u32]; 6] = [
            &[NOP, CALL, LOAD, NOP, LOAD, NOP],
            &[],
            &[CALL, CALL, NOP, CALL, LOAD, 0x3863_0000],
            &[NOP, NOP, CALL],
            &[8, 9, ALONE, NOP, 1, 2, 3, 4],
            &[8, 9, ALONE, NOP, 1, 2, 3, 5],
        ];
        let rel = |offset, kind| Relocation {
            offset,
            kind,
            target_module: 0,
            target_section: 0,
            addend: 0,
        };
        let relocations = [
            vec![rel(4, 10), rel(10, 6)],
            vec![],
            vec![rel(0, 10), rel(4, 10), rel(18, 6), rel(22, 4)],
            vec![rel(8, 10)],
            vec![],
            vec![],
        ];
        let regions: Vec<Region> = (0..6)
            .map(|i| Region {
                module: i as u32,
                section: 0,
                address: None,
                original: words[i]
                    .iter()
                    .flat_map(|word| word.to_be_bytes())
                    .collect::<Vec<_>>()
                    .leak(),
                entries: (0..words[i].len() as u32)
                    .flat_map(|slot| {
                        if (i, slot) == (0, 3) {
                            0
                        } else {
                            32 * (slot + 1)
                        }
                        .to_be_bytes()
                    })
                    .collect::<Vec<_>>()
                    .leak(),
                relocations: relocations[i].clone().leak(),
                unresolved_offset: None,
                run: |_, _, _| unreachable!("nothing runs here"),
            })
            .collect();
        let table = EntryWords::new(&regions);
        // Every tail some section has, and none.
        let mut tails: Vec<_> = words
            .iter()
            .flat_map(|words| words.windows(8))
            .map(|w| Some(tail_hash([w[0], w[1], w[4], w[5], w[6], w[7]])))
            .chain([None])
            .collect();
        tails.sort_unstable();
        tails.dedup();
        let found = |word, next| {
            let mut found: Vec<_> = tails
                .iter()
                .flat_map(|&tail| table.find(word, next, tail))
                .map(|(index, offset)| {
                    let relocated = relocated_bits(regions[index].relocations, offset) != 0;
                    (relocated, index, offset)
                })
                .collect();
            found.sort_unstable();
            found.dedup();
            found
                .into_iter()
                .map(|(_, index, offset)| (index, offset))
                .collect::<Vec<_>>()
        };
        // Two sections have tails without relocations: only its own tail finds each.
        let tail = |words: [u32; TAIL.len()]| Some(tail_hash(words));
        let tailed = |tail| table.find(ALONE, Some(NOP), tail);
        assert_eq!(tailed(tail([8, 9, 1, 2, 3, 4])), [(4, 8)]);
        assert_eq!(tailed(tail([8, 9, 1, 2, 3, 5])), [(5, 8)]);
        assert!(tailed(tail([8, 9, 1, 2, 3, 6])).is_empty());
        assert!(tailed(tail([8, 7, 1, 2, 3, 4])).is_empty() && tailed(None).is_empty());
        let probes = [
            NOP,
            CALL,
            CALL | 0x1230,
            LOAD,
            LOAD | 0x8000,
            0x3863_1234,
            ALONE,
            7,
        ];
        for word in probes {
            for next in probes.map(Some).into_iter().chain([None]) {
                let mut expected = Vec::new();
                for relocated in [false, true] {
                    for (index, region) in regions.iter().enumerate() {
                        for slot in 0..words[index].len() {
                            let offset = slot as u32 * 4;
                            let mask = relocated_bits(region.relocations, offset);
                            let next_fits = match (words[index].get(slot + 1), next) {
                                (None, _) => true,
                                (Some(_), None) => false,
                                (Some(own), Some(next)) => {
                                    (own ^ next) & !relocated_bits(region.relocations, offset + 4)
                                        == 0
                                }
                            };
                            if region.entry(offset).is_some()
                                && (mask != 0) == relocated
                                && (words[index][slot] ^ word) & !mask == 0
                                && next_fits
                            {
                                expected.push((index, offset));
                            }
                        }
                    }
                }
                assert_eq!(found(word, next), expected, "{word:#x} {next:x?}");
                if let Some(next) = next {
                    assert_eq!(table.any_with_next(word, next), !expected.is_empty());
                }
            }
            let any = probes.iter().any(|&next| table.any_with_next(word, next));
            assert!(table.any(word) || !any, "{word:#x}");
        }
        assert!(!table.any(7) && table.any(NOP));
        assert!(EntryWords::default().find(1, None, None).is_empty());
    }

    #[test]
    fn relocated_bits_cover_every_field_that_reaches_the_word() {
        let rel = |offset, kind| Relocation {
            offset,
            kind,
            target_module: 0,
            target_section: 0,
            addend: 0,
        };
        let relocations = [rel(4, 4), rel(6, 6), rel(8, 10), rel(14, 2)];
        assert_eq!(relocated_bits(&relocations, 0), 0);
        assert_eq!(relocated_bits(&relocations, 4), u32::MAX);
        assert_eq!(relocated_bits(&relocations[1..], 4), 0xffff);
        assert_eq!(relocated_bits(&relocations, 8), 0x03ff_fffc);
        // A field across two words may change any bit of both.
        assert_eq!(relocated_bits(&relocations, 12), u32::MAX);
        assert_eq!(relocated_bits(&relocations, 16), u32::MAX);
        assert_eq!(relocated_bits(&relocations, 20), 0);
    }

    #[test]
    fn start_words_keep_each_pairs_own_answer_across_collisions() {
        let answer = |word: u32, next: u32| (word ^ next.rotate_left(7)).is_multiple_of(3);
        let mut table = StartWords::default();
        let mut state = 0x1234_5678u32;
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        // More pairs than slots, among them pairs that share a word and swapped pairs.
        let words: Vec<u32> = (0..128).map(|_| random()).collect();
        let mut asked = 0;
        for _ in 0..3 {
            for &word in &words {
                for &next in &words {
                    let found = table.get(word, next, || {
                        asked += 1;
                        answer(word, next)
                    });
                    assert_eq!(found, answer(word, next), "{word:#010x} {next:#010x}");
                    let again = table.get(word, next, || panic!("the answer was just kept"));
                    assert_eq!(again, found);
                }
            }
        }
        assert!(asked > words.len() * words.len());
    }

    #[test]
    fn lowered_ops_match_lower_across_collisions() {
        let mut ops = LoweredOps::default();
        // Enough distinct words to collide in every slot, then the same words again.
        let words: Vec<u32> = (0..512u32)
            .map(|i| i.wrapping_mul(0x0123_4567) ^ 0x4c00_012c)
            .chain([
                0x4c00_0064,
                0x4c00_012c,
                0x4c00_0065,
                0x4c00_012d,
                0,
                u32::MAX,
            ])
            .collect();
        for _ in 0..2 {
            for &word in &words {
                assert_eq!(*ops.get(word), alchemii_ppc::lower(word), "{word:#010x}");
            }
        }
    }

    #[test]
    fn nested_and_shorter_invalidations_keep_enclosing_region_classified_as_invalidated() {
        let mut code = Code::default();
        code.record_invalidated(0x1000, 0x1000);
        code.record_invalidated(0x1200, 0x100);
        code.record_invalidated(0x1000, 0x100);
        assert!(matches!(
            code.miss_reason(0x1500, 0x8000_1500),
            FallbackReason::Invalidated
        ));
        assert!(matches!(
            code.miss_reason(0x2000, 0x8000_2000),
            FallbackReason::NotDiscovered
        ));
    }

    /// Two sections of 16 words that differ only in word 3, with one entry, at word 8: a probe
    /// there reads the entry's line, then the line before it, where the start decides.
    const LOOKUP_WORDS: [[[u8; 4]; 16]; 2] = {
        let mut words = [[0x6000_0000u32.to_be_bytes(); 16]; 2];
        let mut i = 0;
        while i < 2 {
            words[i][3] = (0x3860_0001 + i as u32).to_be_bytes();
            words[i][8] = 0x3884_0004u32.to_be_bytes();
            words[i][9] = 0x38a5_0005u32.to_be_bytes();
            i += 1;
        }
        words
    };
    const LOOKUP_ENTRIES: [[u8; 4]; 16] = {
        let mut entries = [[0; 4]; 16];
        entries[8] = [0, 0, 0, 32];
        entries
    };
    const fn lookup_region(index: usize, module: u32, original: &'static [u8]) -> Region {
        Region {
            module,
            section: index as u8,
            address: None,
            original,
            entries: LOOKUP_ENTRIES.as_flattened(),
            relocations: &[],
            unresolved_offset: None,
            run: |_, _, _| unreachable!("the test only looks for sections"),
        }
    }
    static LOOKUP_REGIONS: [Region; 2] = [
        lookup_region(0, 0, LOOKUP_WORDS[0].as_flattened()),
        lookup_region(1, 7, LOOKUP_WORDS[1].as_flattened()),
    ];
    static LOOKUP_TABLE: RuntimeTable = RuntimeTable {
        version: crate::INTERFACE_VERSION,
        regions: &LOOKUP_REGIONS,
    };

    /// A machine with the sections' words at each of `starts`, except word 3.
    fn lookup_machine(starts: &[u32]) -> Machine {
        let config = crate::Config::new(crate::Profile::GameCube);
        let mut m = Machine::new(config, crate::NullBus);
        m.install(&LOOKUP_TABLE).unwrap();
        m.map_boot_memory();
        m.cpu.msr = alchemii_ppc::MSR_IR | alchemii_ppc::MSR_DR;
        for &start in starts {
            m.write_physical(start, LOOKUP_WORDS[0].as_flattened())
                .unwrap();
            m.write_physical(start + 12, &[0; 4]).unwrap();
        }
        m
    }

    /// The section that a probe at the entry of a copy at `start` binds.
    fn look_up(m: &mut Machine, start: u32) -> Option<u8> {
        m.cpu.pc = 0x8000_0000 + start + 32;
        let (physical, word) = m.fetch(m.cpu.pc).unwrap();
        m.compiled(physical, word).ok()?;
        Some(m.code.at(physical).unwrap().0.section)
    }

    fn icbi(m: &mut Machine, physical: u32) {
        alchemii_ppc::State::invalidate(m, 0x8000_0000 + physical).unwrap();
    }

    #[test]
    fn an_address_without_a_section_is_searched_once_until_its_code_changes() {
        const START: u32 = 0x2000;
        // With the start of the section fetched before the search, after it, and not at all.
        for fetched in [Some(false), Some(true), None] {
            let mut m = lookup_machine(&[START]);
            if fetched == Some(false) {
                m.fetch(0x8000_0000 + START).unwrap();
            }
            assert_eq!(look_up(&mut m, START), None);
            if fetched == Some(true) {
                m.fetch(0x8000_0000 + START).unwrap();
            }
            for line in 0..100 {
                icbi(&mut m, 0x8000 + line * 32);
                assert_eq!(look_up(&mut m, START), None);
            }
            assert_eq!(m.code.probe_counts.searches, 1);

            // The start becomes the first section's, and then its line is invalidated.
            m.write_physical(START + 12, &LOOKUP_WORDS[0][3]).unwrap();
            assert_eq!(look_up(&mut m, START), None);
            icbi(&mut m, START);
            assert_eq!(look_up(&mut m, START), Some(0), "{fetched:?}");

            // Other code replaces it: nothing translated, then the other section, and back.
            for (word, section) in [
                ([0; 4], None),
                (LOOKUP_WORDS[1][3], Some(1)),
                (LOOKUP_WORDS[0][3], Some(0)),
            ] {
                m.write_physical(START + 12, &word).unwrap();
                icbi(&mut m, START);
                assert_eq!(look_up(&mut m, START), section, "{fetched:?}");
            }
        }
    }

    /// Many sections share an entry's two words: the words around it rule them out, so a miss
    /// depends on a few lines however many sections there are, and still holds only as long
    /// as those keep their words.
    #[test]
    fn a_miss_on_common_words_depends_on_the_lines_around_it() {
        const SECTIONS: u32 = 300;
        const AT: u32 = 0x1_0000;
        let regions: Vec<Region> = (0..SECTIONS)
            .map(|i| {
                // The entry lies further into each section, and a word before it differs.
                let mut words = vec![0x6000_0000u32; i as usize * 8 + 16];
                let entry = i as usize * 8 + 8;
                words[entry - 3] = 0x3860_0000 | i;
                let mut entries = vec![0u32; words.len()];
                entries[entry] = 32;
                let bytes = |words: Vec<u32>| -> &'static [u8] {
                    words
                        .iter()
                        .flat_map(|word| word.to_be_bytes())
                        .collect::<Vec<_>>()
                        .leak()
                };
                Region {
                    entries: bytes(entries),
                    ..lookup_region(0, i, bytes(words))
                }
            })
            .collect();
        let table: &'static RuntimeTable = Box::leak(Box::new(RuntimeTable {
            version: crate::INTERFACE_VERSION,
            regions: regions.leak(),
        }));
        let config = crate::Config::new(crate::Profile::GameCube);
        let mut m = Machine::new(config, crate::NullBus);
        m.install(table).unwrap();
        m.map_boot_memory();
        m.cpu.msr = alchemii_ppc::MSR_IR | alchemii_ppc::MSR_DR;
        for address in (0..0x2_0000).step_by(4) {
            m.write_physical(address, &0x6000_0000u32.to_be_bytes())
                .unwrap();
        }
        let look = |m: &mut Machine| {
            m.cpu.pc = 0x8000_0000 + AT;
            let (physical, word) = m.fetch(m.cpu.pc).unwrap();
            m.compiled(physical, word).ok()?;
            Some(m.code.at(physical).unwrap().0.module)
        };
        assert_eq!(look(&mut m), None);
        let counts = m.code.probe_counts;
        assert_eq!(
            (counts.entries, counts.sections),
            (u64::from(SECTIONS * STRETCH_MIN), 0)
        );
        assert!(m.code.miss_line_entries <= 3 * STRETCH_MIN as usize);
        icbi(&mut m, 0x8000);
        assert_eq!(look(&mut m), None);
        assert_eq!(m.code.probe_counts.searches, 1);
        for module in [0, 123, SECTIONS - 1] {
            m.write_physical(AT - 12, &(0x3860_0000 | module).to_be_bytes())
                .unwrap();
            icbi(&mut m, AT - 12);
            assert_eq!(look(&mut m), Some(module));
        }
    }

    /// A long stretch of code in no section takes a few searches, not one an instruction, and
    /// a section written into it later is still found.
    #[test]
    fn a_straight_stretch_without_a_section_is_searched_in_a_few_steps() {
        const LEN: u32 = 1000;
        const FROM: u32 = 0x4000;
        const START: u32 = FROM + 0x800;
        // The section's own words lie in the stretch already, or are all written later; with
        // an `icbi` of the lines written, or of others.
        for (there, elsewhere) in [(true, false), (true, true), (false, false), (false, true)] {
            let mut m = lookup_machine(if there { &[START] } else { &[] });
            for i in 0..LEN {
                let address = FROM + i * 4;
                if !there || !(START..START + 64).contains(&address) {
                    let word = 0x3860_0000 | i;
                    m.write_physical(address, &word.to_be_bytes()).unwrap();
                }
            }
            let walk = |m: &mut Machine| {
                for i in 0..LEN {
                    let physical = FROM + i * 4;
                    m.cpu.pc = 0x8000_0000 + physical;
                    let (physical, word) = m.fetch(m.cpu.pc).unwrap();
                    if m.compiled(physical, word).is_ok() {
                        return Some(m.code.at(physical).unwrap().0.section);
                    }
                }
                None
            };
            assert_eq!(walk(&mut m), None);
            let searches = m.code.probe_counts.searches;
            assert!(searches <= 6 + u64::from(LEN.div_ceil(STRETCH_MAX)));
            assert_eq!(m.code.probe_counts.ahead + searches, u64::from(LEN) + 16);
            assert_eq!(walk(&mut m), None);
            icbi(&mut m, 0x10_0000);
            assert_eq!(walk(&mut m), None);
            assert_eq!(m.code.probe_counts.searches, searches);

            m.write_physical(START, LOOKUP_WORDS[1].as_flattened())
                .unwrap();
            if !elsewhere {
                icbi(&mut m, START);
                icbi(&mut m, START + 32);
                assert_eq!(walk(&mut m), Some(1));
            } else {
                // The lines were fetched as they ran, so they keep the old words.
                icbi(&mut m, 0x10_0000);
                assert_eq!(walk(&mut m), None);
            }
        }

        // What a search answered ahead of the title, in lines not fetched yet.
        let mut m = lookup_machine(&[]);
        for i in 0..64 {
            m.cpu.pc = 0x8000_0000 + FROM + i * 4;
            let (physical, word) = m.fetch(m.cpu.pc).unwrap();
            assert!(m.compiled(physical, word).is_err());
        }
        let start = FROM + 72 * 4;
        assert!(
            m.code
                .misses
                .contains(&(start + 32, 0x8000_0000 + start + 32))
        );
        m.write_physical(start, LOOKUP_WORDS[0].as_flattened())
            .unwrap();
        for _ in 0..m.code.watched_order.len().div_ceil(LINES_CHECKED) {
            icbi(&mut m, 0x10_0000);
        }
        assert_eq!(look_up(&mut m, start), Some(0));
    }

    /// Memory holds a relocated field's final value, not the section's own: it must not rule
    /// the section out, while the rest of the word still does.
    #[test]
    fn a_relocated_word_near_the_entry_does_not_rule_a_section_out() {
        const START: u32 = 0x2000;
        const RELOCATIONS: [Relocation; 1] = [Relocation {
            offset: 42, // the low half of word 10
            kind: 4,
            target_module: 0,
            target_section: 0,
            addend: 0x1234,
        }];
        static TABLE: RuntimeTable = RuntimeTable {
            version: crate::INTERFACE_VERSION,
            regions: &[Region {
                relocations: &RELOCATIONS,
                ..lookup_region(0, 7, LOOKUP_WORDS[0].as_flattened())
            }],
        };
        for (word, section) in [
            (0x6000_1234u32, Some(0)),
            (0x6000_1235, None),
            (0x6400_1234, None),
        ] {
            let config = crate::Config::new(crate::Profile::GameCube);
            let mut m = Machine::new(config, crate::NullBus);
            m.install(&TABLE).unwrap();
            m.map_boot_memory();
            m.cpu.msr = alchemii_ppc::MSR_IR | alchemii_ppc::MSR_DR;
            m.write_physical(START, LOOKUP_WORDS[0].as_flattened())
                .unwrap();
            m.write_physical(START + 40, &word.to_be_bytes()).unwrap();
            assert_eq!(look_up(&mut m, START), section, "{word:#x}");
        }
    }

    /// An entry whose later words lie in the next line, where only they decide.
    #[test]
    fn a_miss_depends_on_the_later_words_of_an_entry() {
        const START: u32 = 0x2000;
        const ENTRIES: [[u8; 4]; 16] = {
            let mut entries = [[0; 4]; 16];
            entries[6] = [0, 0, 0, 32];
            entries
        };
        static TABLE: RuntimeTable = RuntimeTable {
            version: crate::INTERFACE_VERSION,
            regions: &[Region {
                entries: ENTRIES.as_flattened(),
                ..lookup_region(0, 0, LOOKUP_WORDS[0].as_flattened())
            }],
        };
        for elsewhere in [false, true] {
            let config = crate::Config::new(crate::Profile::GameCube);
            let mut m = Machine::new(config, crate::NullBus);
            m.install(&TABLE).unwrap();
            m.map_boot_memory();
            m.cpu.msr = alchemii_ppc::MSR_IR | alchemii_ppc::MSR_DR;
            m.write_physical(START, LOOKUP_WORDS[0].as_flattened())
                .unwrap();
            m.write_physical(START + 36, &[0; 4]).unwrap();
            let look = |m: &mut Machine| {
                m.cpu.pc = 0x8000_0000 + START + 24;
                let (physical, word) = m.fetch(m.cpu.pc).unwrap();
                m.compiled(physical, word).is_ok()
            };
            assert!(!look(&mut m));
            icbi(&mut m, 0x8000);
            assert!(!look(&mut m));
            assert_eq!(m.code.probe_counts.searches, 1);
            m.write_physical(START + 36, &LOOKUP_WORDS[0][9]).unwrap();
            icbi(&mut m, if elsewhere { 0x8000 } else { START + 32 });
            assert!(look(&mut m));
        }
    }

    #[test]
    fn code_written_without_an_icbi_of_its_line_is_found_unless_the_old_was_fetched() {
        const START: u32 = 0x2000;
        for fetched in [false, true] {
            let mut m = lookup_machine(&[START]);
            assert_eq!(look_up(&mut m, START), None);
            if fetched {
                m.fetch(0x8000_0000 + START).unwrap();
            }
            m.write_physical(START + 12, &LOOKUP_WORDS[1][3]).unwrap();
            icbi(&mut m, 0x8000);
            // A fetched line keeps its old words until its own `icbi`.
            assert_eq!(look_up(&mut m, START), (!fetched).then_some(1));
            icbi(&mut m, START);
            assert_eq!(look_up(&mut m, START), Some(1));
        }

        // With many addresses remembered, a bounded number of `icbi`s finds any of them.
        let starts: Vec<u32> = (0..200).map(|i| 0x2000 + i * 64).collect();
        for changed in [0, 77, 199] {
            let mut m = lookup_machine(&starts);
            for &start in &starts {
                assert_eq!(look_up(&mut m, start), None);
            }
            let start = starts[changed];
            m.write_physical(start + 12, &LOOKUP_WORDS[0][3]).unwrap();
            let watched = m.code.watched_order.len();
            for _ in 0..watched.div_ceil(LINES_CHECKED) {
                icbi(&mut m, 0x10_0000);
            }
            // Only what read the changed line is searched for again.
            assert!((1..=2 * u64::from(STRETCH_MIN)).contains(&m.code.probe_counts.forgotten));
            assert_eq!(m.code.watched_order.len(), watched - 1);
            assert_eq!(m.code.watched.len(), watched - 1);
            assert_eq!(look_up(&mut m, start), Some(0));
        }
    }

    /// A Wii that has fetched the line at each of `lines`, holding `li r3, 1`.
    fn remembering(lines: &[u32]) -> Machine {
        static EMPTY: RuntimeTable = RuntimeTable {
            version: crate::INTERFACE_VERSION,
            regions: &[],
        };
        let mut m = Machine::new(crate::Config::new(crate::Profile::Wii), crate::NullBus);
        m.install(&EMPTY).unwrap();
        m.map_boot_memory();
        m.cpu.msr = alchemii_ppc::MSR_IR | alchemii_ppc::MSR_DR;
        for &line in lines {
            m.write_physical(line, &0x3860_0001u32.to_be_bytes())
                .unwrap();
            assert_eq!(fetched(&mut m, line), 1);
        }
        m
    }

    /// The operand of the instruction that would run at physical `at`.
    fn fetched(m: &mut Machine, at: u32) -> u32 {
        m.fetch(0x8000_0000 + at).unwrap().1 & 0xffff
    }

    fn rewrite(m: &mut Machine, line: u32) {
        m.write_physical(line, &0x3860_0002u32.to_be_bytes())
            .unwrap();
    }

    const PAGE: u32 = 0x1000;

    #[test]
    fn an_icbi_drops_the_changed_lines_near_it() {
        // A module over an old one, with an `icbi` of a line that was never fetched.
        const START: u32 = 0x20_0040;
        let lines: Vec<u32> = (0..3 * 128).map(|i| START + i * 32).collect();
        for restored in [false, true] {
            let mut m = remembering(&lines);
            for &line in lines.iter().filter(|&&line| line % 96 != 0) {
                rewrite(&mut m, line);
            }
            if restored {
                // A state saved with old lines, as every version before this rule could.
                m.attach_gamecube(
                    crate::HardwareConfig::default(),
                    vec![],
                    None,
                    crate::hw::SilentHost,
                );
                let state = m.save_state().unwrap();
                m.restore_state(&state).unwrap();
            }
            assert!(lines.iter().all(|&line| fetched(&mut m, line) == 1));
            icbi(&mut m, START - 32);
            for &line in &lines {
                let kept = line % 96 == 0;
                // What did not change stays remembered, and what did is read again.
                assert_eq!(m.instructions.contains_key(&line), kept);
                assert_eq!(fetched(&mut m, line), if kept { 1 } else { 2 });
            }
        }
    }

    #[test]
    fn the_search_for_changed_lines_ends_after_four_unchanged_pages() {
        const AT: u32 = 0x40_0000;
        for up in [true, false] {
            let page = |n: u32| if up { AT + n * PAGE } else { AT - n * PAGE };
            // Pages 1 to 3 have only unchanged lines, 5 to 8 have none at all.
            let mut m = remembering(&[page(0), page(1), page(2), page(4), page(9)]);
            for n in [0, 4, 9] {
                rewrite(&mut m, page(n));
            }
            icbi(&mut m, page(0) + 64);
            let now = [0, 1, 2, 4, 9].map(|n| fetched(&mut m, page(n)));
            // The limit of the rule: page 9 keeps its old line until an `icbi` nearer to it.
            assert_eq!(now, [2, 1, 1, 2, 1], "up {up}");
            // Nothing changed in the page of the `icbi`, so its neighbours are not looked at.
            icbi(&mut m, if up { page(8) } else { page(10) });
            assert_eq!(fetched(&mut m, page(9)), 1);
            icbi(&mut m, page(9) + 128);
            assert_eq!(fetched(&mut m, page(9)), 2);
        }
    }

    #[test]
    fn changed_lines_are_found_at_both_ends_of_both_memories() {
        for (start, len) in [(0, 24 << 20), (0x1000_0000, 64 << 20)] {
            let end = start + len;
            for (near, far) in [
                (start + 64, start),
                (start, start + PAGE),
                (start + PAGE, start + 32),
                (end - 64, end - 32),
                (end - 32, end - PAGE - 32),
                (end - PAGE - 32, end - 32),
            ] {
                // The search goes on only from a page with a changed line.
                let mut m = remembering(&[near, far]);
                rewrite(&mut m, near);
                rewrite(&mut m, far);
                icbi(&mut m, near ^ 128);
                let now = [near, far].map(|at| fetched(&mut m, at));
                assert_eq!(now, [2, 2], "{near:#x} and {far:#x}");
            }
        }
        // The last page of one memory and the first of the other are not neighbours.
        let (last, first) = ((24 << 20) - 32, 0x1000_0000);
        let mut m = remembering(&[last, first]);
        rewrite(&mut m, last);
        rewrite(&mut m, first);
        icbi(&mut m, last - 32);
        assert_eq!((fetched(&mut m, last), fetched(&mut m, first)), (2, 1));
        icbi(&mut m, first + 32);
        assert_eq!(fetched(&mut m, first), 2);
    }

    /// An `icbi` as the loop of three instructions at `LOOP` runs it, `passed` cycles after the
    /// last.
    fn loop_icbi(m: &mut Machine, line: u32, passed: u64) {
        m.cpu.pc = 0x8000_0000 + LOOP;
        m.time += passed;
        icbi(m, line);
    }
    const LOOP: u32 = 0x3000;
    /// `icbi 0, r3`, `addi r3, r3, 32`, `bdnz` to the `icbi`.
    const RANGE_LOOP: [u32; 3] = [0x7c00_1fac, 0x3863_0020, 0x4200_fff8];

    fn put_loop(m: &mut Machine, words: [u32; 3]) {
        for (at, word) in (LOOP..).step_by(4).zip(words) {
            m.write_physical(at, &word.to_be_bytes()).unwrap();
        }
    }

    #[test]
    fn a_loop_that_invalidates_a_range_looks_at_each_page_once_unless_memory_may_change() {
        const AT: u32 = 0x40_0000;
        // What happens between the second and the third `icbi`, and whether the third looks.
        let cases: [(&str, bool); 8] = [
            ("the loop", false),
            ("one more instruction", true),
            ("an event", true),
            ("an event soon", true),
            ("a write of the host", true),
            ("a store in the loop", true),
            ("a loop entered elsewhere", true),
            ("another page", true),
        ];
        for (what, looks) in cases {
            let mut m = remembering(&[AT, AT + PAGE]);
            put_loop(
                &mut m,
                match what {
                    "a store in the loop" => [RANGE_LOOP[0], 0x9065_0000, RANGE_LOOP[2]],
                    "a loop entered elsewhere" => [RANGE_LOOP[0], RANGE_LOOP[1], 0x4200_fff4],
                    _ => RANGE_LOOP,
                },
            );
            loop_icbi(&mut m, AT + 32, 100);
            if what == "an event soon" {
                m.hardware_due = m.time + 5;
            }
            loop_icbi(&mut m, AT + 64, 3);
            // Past every way the runtime could notice.
            let mut line = AT;
            if what == "another page" {
                line += PAGE;
            }
            m.mem1[line as usize + 3] = 2;
            match what {
                "one more instruction" => m.time += 1,
                "an event" => m.code.last_icbi.as_mut().unwrap().due = m.time + 3,
                "a write of the host" => m.write_physical(0x5000, &[0]).unwrap(),
                _ => {}
            }
            loop_icbi(&mut m, line + 96, 3);
            assert_eq!(fetched(&mut m, line), 1 + u32::from(looks), "{what}");
        }
    }

    /// Host time of an `icbi` of every line of a large range: `cargo test ... -- --ignored`.
    #[test]
    #[ignore = "prints times"]
    fn time_large_invalidations() {
        const AT: u32 = 0x40_0000;
        for bytes in [1u32 << 20, 4 << 20] {
            for (what, known, changed) in [
                ("nothing remembered", false, false),
                ("all remembered", true, false),
                ("all changed", true, true),
            ] {
                let best = (0..5)
                    .map(|_| {
                        let lines: Vec<u32> = (AT..AT + bytes).step_by(32).collect();
                        let mut m = remembering(if known { &lines } else { &[] });
                        if changed {
                            lines.iter().for_each(|&line| rewrite(&mut m, line));
                        }
                        put_loop(&mut m, RANGE_LOOP);
                        let from = std::time::Instant::now();
                        lines.iter().for_each(|&line| loop_icbi(&mut m, line, 3));
                        from.elapsed()
                    })
                    .min();
                println!("{} MiB, {what}: {best:?}", bytes >> 20);
            }
        }
    }
}
