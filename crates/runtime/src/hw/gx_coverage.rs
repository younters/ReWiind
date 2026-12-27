//! Attribution of graphics FIFO traffic to the guest code that produced it, and structural
//! recognition of the functions that write the port (spec 05 §10.6.1 and §10.6.4).
//!
//! Every byte written to the write-gather port is tagged with its *writer*: the function
//! containing the store, found from the store's address. Tags follow the bytes through the
//! gather buffer, into the 32-byte blocks written to RAM, and to the decoder, so each command
//! is credited to the writer of its first byte. Commands executed from a display list are
//! credited to the list, and each list to whichever writer recorded its bytes into RAM
//! through the port, if any did.
//!
//! The recogniser holds no guest code or patterns. It derives a function's extent, a
//! location-independent fingerprint and a coarse *class* from the code in guest memory, using
//! the shapes below. Fingerprints exist only in the run report.

#![cfg_attr(not(feature = "desktop"), allow(dead_code))]

use serde::Serialize;
use std::collections::{BTreeMap, HashMap, VecDeque};

/// Bytes whose writer is unknown, for example FIFO ring blocks written before tracing began.
const UNTRACED: u32 = 0;
/// Bytes sent to the port by locked-cache DMA.
const LOCKED_DMA: u32 = 1;
const FIRST_WRITER: u32 = 2;

const PORT: u32 = 0xcc00_8000;
const BLR: u32 = 0x4e80_0020;
const MAX_WORDS: usize = 1024;
const MAX_SPAN: u32 = 0x4000;
/// Bound on the block map, which holds recorded display lists between uses.
const MAX_BLOCKS: usize = 1 << 20;
const TOP_UNRECOGNISED: usize = 40;
const TOP_LISTS: usize = 24;

#[derive(Clone, Copy, Default, Serialize)]
pub(crate) struct Traffic {
    /// Bytes this writer stored to the port.
    pub written_bytes: u64,
    /// Top-level commands whose first byte it wrote (NOP runs excluded).
    pub commands: u64,
    /// Bytes of those commands, including vertex data other code may have written.
    pub command_bytes: u64,
    /// Draw commands among them, and their vertex counts.
    pub draws: u64,
    pub vertices: u64,
    /// Call-display-list commands among them.
    pub list_calls: u64,
}

impl Traffic {
    fn add(&mut self, other: &Traffic) {
        self.written_bytes += other.written_bytes;
        self.commands += other.commands;
        self.command_bytes += other.command_bytes;
        self.draws += other.draws;
        self.vertices += other.vertices;
        self.list_calls += other.list_calls;
    }
}

/// How a writer's entry address was found.
#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum EntrySource {
    /// The direct call before the link register targets it, and it encloses the store.
    LinkRegister,
    /// Scanning backwards from the store to the previous return.
    Scan,
}

struct Writer {
    entry: u32,
    source: EntrySource,
    shape: Shape,
    stores: u64,
    calls: u64,
    traffic: Traffic,
}

/// What the recogniser derived from a function's code.
#[derive(Clone)]
struct Shape {
    /// Location-independent fingerprint of the masked code, when its extent was found.
    fingerprint: Option<u64>,
    class: Result<&'static str, &'static str>,
    words: u32,
    port_stores: u32,
    calls: u32,
    looped: bool,
}

impl Shape {
    fn structural_id(&self) -> Option<String> {
        let fingerprint = self.fingerprint?;
        let class = self.class.unwrap_or("none");
        Some(format!("{class}:{fingerprint:016x}"))
    }
}

#[derive(Default)]
struct ListStats {
    length: u32,
    calls: u64,
    bytes: u64,
    commands: u64,
    draws: u64,
    vertices: u64,
    /// Writer tag that recorded most of the list through the port, when known.
    builder: Option<u32>,
    recorded_bytes: u32,
}

struct Block {
    runs: Vec<(u32, u8)>,
    hash: u64,
}

#[derive(Default)]
pub(crate) struct Coverage {
    writers: Vec<Writer>,
    by_entry: HashMap<u32, u32>,
    by_pc: HashMap<u32, u32>,
    last_pc: u32,
    last_tag: u32,
    sequence: (u32, u32, u64),
    special: [Traffic; 2],
    gather_runs: Vec<(u32, u8)>,
    ram_gather_runs: Vec<(u32, u8)>,
    burst_runs: Vec<(u32, u8)>,
    blocks: HashMap<u32, Block>,
    stream: VecDeque<(u64, u32)>,
    list: Option<u32>,
    lists: HashMap<u32, ListStats>,
    consumed_bytes: u64,
    untagged_blocks: u64,
    pc_not_store: u64,
}

fn fnv(bytes: impl IntoIterator<Item = u8>) -> u64 {
    bytes.into_iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn add_run(runs: &mut Vec<(u32, u8)>, tag: u32, len: u8) {
    if len == 0 {
        return;
    }
    if let Some(last) = runs.last_mut()
        && last.0 == tag
    {
        last.1 += len;
    } else {
        runs.push((tag, len));
    }
}

/// Code and data words by effective address, for analysis. Cached and uncached views of both
/// memories map to physical addresses; others read as absent.
fn word(cx: &super::Context<'_>, address: u32) -> Option<u32> {
    if !matches!(address >> 28, 0x8 | 0x9 | 0xc | 0xd) || address & 3 != 0 {
        return None;
    }
    let bytes = cx.read_ram(address & 0x1fff_ffff, 4)?;
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

fn is_store(word: u32) -> bool {
    let op = word >> 26;
    match op {
        36..=39 | 44..=45 | 47 | 52..=55 | 60 | 61 => true,
        31 => matches!(
            (word >> 1) & 1023,
            151 | 183 | 215 | 247 | 407 | 439 | 663 | 695 | 727 | 759 | 983 | 662 | 918
        ),
        4 => matches!((word >> 1) & 63, 7 | 39),
        _ => false,
    }
}

impl Coverage {
    /// Tag bytes the CPU is storing to the port now, and return the tag.
    fn writer(&mut self, cx: &super::Context<'_>) -> u32 {
        let pc = cx.cpu.pc;
        if pc == self.last_pc && self.last_tag != UNTRACED {
            return self.last_tag;
        }
        let tag = if let Some(&tag) = self.by_pc.get(&pc) {
            tag
        } else {
            if !word(cx, pc).is_some_and(is_store) {
                self.pc_not_store += 1;
            }
            let read = |address| word(cx, address);
            let (entry, source) = find_entry(&read, pc, cx.cpu.lr);
            let tag = if let Some(&tag) = self.by_entry.get(&entry) {
                tag
            } else {
                let tag = FIRST_WRITER + self.writers.len() as u32;
                let port_arguments = (3..=10)
                    .filter(|&n| cx.cpu.gpr[n].wrapping_sub(PORT) < 32)
                    .fold(0, |bits, n| bits | (1 << n));
                let shape = analyse(
                    &read,
                    entry,
                    [cx.cpu.gpr[2], cx.cpu.gpr[13]],
                    port_arguments,
                );
                self.writers.push(Writer {
                    entry,
                    source,
                    shape,
                    stores: 0,
                    calls: 0,
                    traffic: Traffic::default(),
                });
                self.by_entry.insert(entry, tag);
                tag
            };
            self.by_pc.insert(pc, tag);
            tag
        };
        self.last_pc = pc;
        self.last_tag = tag;
        tag
    }

    fn traffic(&mut self, tag: u32) -> &mut Traffic {
        match tag {
            UNTRACED | LOCKED_DMA => &mut self.special[tag as usize],
            _ => &mut self.writers[(tag - FIRST_WRITER) as usize].traffic,
        }
    }

    /// Account for a CPU store or DMA burst into the gather buffer, `pending` bytes already
    /// held. Leaves the runs of a completed burst in `burst_runs`.
    pub fn store(&mut self, cx: &super::Context<'_>, len: usize, dma: bool, pending: usize) {
        let tag = if dma { LOCKED_DMA } else { self.writer(cx) };
        self.record(tag, cx.cpu.pc, cx.time, len, pending);
    }

    /// A store from translated code at `pc`, whose writer must already be known: the first
    /// store from each address runs on the interpreter, which resolves its function.
    pub fn region_store(&mut self, pc: u32, time: u64, len: usize, pending: usize) -> bool {
        let tag = if pc == self.last_pc && self.last_tag != UNTRACED {
            self.last_tag
        } else if let Some(&tag) = self.by_pc.get(&pc) {
            self.last_pc = pc;
            self.last_tag = tag;
            tag
        } else {
            return false;
        };
        self.record(tag, pc, time, len, pending);
        true
    }

    fn record(&mut self, tag: u32, pc: u32, time: u64, len: usize, pending: usize) {
        if tag >= FIRST_WRITER {
            let writer = &mut self.writers[(tag - FIRST_WRITER) as usize];
            // A straight-line function starts a new call when its stores restart; a looping
            // one is counted once per run of consecutive stores. One instruction can make
            // several bus writes, at one time.
            let (last_tag, last_pc, last_time) = self.sequence;
            let restart = pc < last_pc || (pc == last_pc && time != last_time);
            if last_tag != tag || (restart && !writer.shape.looped) {
                writer.calls += 1;
            }
            if (pc, time) != (last_pc, last_time) {
                writer.stores += 1;
            }
            self.sequence = (tag, pc, time);
        } else {
            self.sequence = (tag, 0, 0);
        }
        self.traffic(tag).written_bytes += len as u64;
        Self::split(
            &mut self.gather_runs,
            &mut self.burst_runs,
            tag,
            len,
            pending,
        );
    }

    /// Same for the gather pipe redirected to RAM.
    pub fn store_ram(&mut self, cx: &super::Context<'_>, len: usize, pending: usize) -> u32 {
        let tag = self.writer(cx);
        self.traffic(tag).written_bytes += len as u64;
        Self::split(
            &mut self.ram_gather_runs,
            &mut self.burst_runs,
            tag,
            len,
            pending,
        );
        tag
    }

    fn split(
        runs: &mut Vec<(u32, u8)>,
        burst: &mut Vec<(u32, u8)>,
        tag: u32,
        len: usize,
        pending: usize,
    ) {
        if pending + len < 32 {
            add_run(runs, tag, len as u8);
            return;
        }
        let head = 32 - pending;
        add_run(runs, tag, head as u8);
        burst.clear();
        burst.append(runs);
        add_run(runs, tag, (len - head) as u8);
    }

    pub fn discard_gather(&mut self) {
        self.gather_runs.clear();
        self.ram_gather_runs.clear();
    }

    /// A completed burst of `block` was written to RAM at `address`.
    pub fn burst_written(&mut self, address: u32, block: &[u8; 32]) {
        if self.blocks.len() >= MAX_BLOCKS {
            self.blocks.clear();
        }
        let runs = std::mem::take(&mut self.burst_runs);
        self.blocks.insert(
            address & !31,
            Block {
                runs,
                hash: fnv(block.iter().copied()),
            },
        );
    }

    /// The command processor is about to decode `block`, read from `address`, starting at
    /// stream position `position`.
    pub fn consume(&mut self, address: u32, block: &[u8; 32], position: u64) {
        self.consumed_bytes += 32;
        let runs = match self.blocks.remove(&address) {
            Some(tagged) if tagged.hash == fnv(block.iter().copied()) => tagged.runs,
            _ => {
                self.untagged_blocks += 1;
                vec![(UNTRACED, 32)]
            }
        };
        let mut at = position;
        for (tag, len) in runs {
            if self.stream.back().is_none_or(|&(_, last)| last != tag) {
                self.stream.push_back((at, tag));
            }
            at += u64::from(len);
        }
    }

    /// Drop stream runs that end before `position`, the start of the oldest command not yet
    /// executed.
    pub fn trim(&mut self, position: u64) {
        while self.stream.len() > 1 && self.stream[1].0 <= position {
            self.stream.pop_front();
        }
    }

    fn tag_at(&self, position: u64) -> u32 {
        let index = self.stream.partition_point(|&(start, _)| start <= position);
        index
            .checked_sub(1)
            .map_or(UNTRACED, |index| self.stream[index].1)
    }

    pub fn command(&mut self, command: &[u8], position: u64, in_list: bool) {
        let opcode = command[0];
        let draw = opcode & 0x80 != 0 && command.len() >= 3;
        let vertices = if draw {
            u64::from(u16::from_be_bytes([command[1], command[2]]))
        } else {
            0
        };
        if in_list {
            if let Some(list) = self.list.and_then(|address| self.lists.get_mut(&address))
                && opcode != 0
            {
                list.commands += 1;
                list.draws += u64::from(draw);
                list.vertices += vertices;
            }
            return;
        }
        self.list = None;
        let tag = self.tag_at(position);
        let traffic = self.traffic(tag);
        traffic.command_bytes += command.len() as u64;
        if opcode != 0 {
            traffic.commands += 1;
        }
        if draw {
            traffic.draws += 1;
            traffic.vertices += vertices;
        }
        if opcode & 0xf8 == 0x40 {
            traffic.list_calls += 1;
        }
    }

    /// A display list at physical `address` is about to run. `read` returns RAM.
    pub fn display_list(&mut self, address: u32, length: u32, read: impl Fn(u32) -> Option<u64>) {
        let stats = self.lists.entry(address).or_default();
        stats.calls += 1;
        stats.bytes += u64::from(length);
        self.list = Some(address);
        if stats.length == length && !(stats.calls - 1).is_multiple_of(256) {
            return;
        }
        stats.length = length;
        // Find who recorded the list's blocks, verifying they still hold those bytes.
        let mut by_tag: HashMap<u32, u32> = HashMap::new();
        let mut recorded = 0;
        for block in (0..length.div_ceil(32)).map(|i| address + i * 32) {
            if let Some(tagged) = self.blocks.get(&block)
                && read(block) == Some(tagged.hash)
            {
                recorded += 32;
                for &(tag, len) in &tagged.runs {
                    *by_tag.entry(tag).or_default() += u32::from(len);
                }
            }
        }
        let stats = self.lists.get_mut(&address).expect("inserted above");
        stats.recorded_bytes = recorded.min(length);
        stats.builder = by_tag
            .into_iter()
            .max_by_key(|&(tag, bytes)| (bytes, std::cmp::Reverse(tag)))
            .map(|(tag, _)| tag);
    }

    pub fn block_hash(bytes: &[u8]) -> u64 {
        fnv(bytes.iter().copied())
    }

    pub fn report(&self) -> CoverageReport {
        let mut library = Traffic::default();
        let mut unrecognised = Traffic::default();
        let mut rejections: BTreeMap<&'static str, Rejection> = BTreeMap::new();
        let mut classes: BTreeMap<&'static str, ClassReport> = BTreeMap::new();
        let mut functions = Vec::new();
        let mut others = Vec::new();
        for writer in &self.writers {
            let row = WriterReport {
                entry: format!("{:#010x}", writer.entry),
                structural_id: writer.shape.structural_id(),
                class: writer.shape.class.ok(),
                rejection: writer.shape.class.err(),
                entry_source: writer.source,
                words: writer.shape.words,
                port_stores: writer.shape.port_stores,
                callees: writer.shape.calls,
                looped: writer.shape.looped,
                stores: writer.stores,
                calls: writer.calls,
                traffic: writer.traffic,
            };
            match writer.shape.class {
                Ok(class) => {
                    library.add(&writer.traffic);
                    let entry = classes.entry(class).or_default();
                    entry.functions += 1;
                    entry.traffic.add(&writer.traffic);
                    functions.push(row);
                }
                Err(reason) => {
                    unrecognised.add(&writer.traffic);
                    let entry = rejections.entry(reason).or_default();
                    entry.functions += 1;
                    entry.written_bytes += writer.traffic.written_bytes;
                    entry.draws += writer.traffic.draws;
                    others.push(row);
                }
            }
        }
        let key =
            |row: &WriterReport| std::cmp::Reverse((row.traffic.written_bytes, row.traffic.draws));
        functions.sort_by_key(key);
        others.sort_by_key(key);
        let unrecognised_writers = others.len();
        others.truncate(TOP_UNRECOGNISED);

        let mut lists = ListsReport::default();
        let mut top: Vec<(&u32, &ListStats)> = self.lists.iter().collect();
        for (_, stats) in &top {
            lists.calls += stats.calls;
            lists.bytes += stats.bytes;
            lists.commands += stats.commands;
            lists.draws += stats.draws;
            lists.vertices += stats.vertices;
            let built = stats
                .builder
                .filter(|&tag| tag >= FIRST_WRITER)
                .map(|tag| &self.writers[(tag - FIRST_WRITER) as usize]);
            match built {
                Some(writer) if writer.shape.class.is_ok() => {
                    lists.bytes_recorded_by_library += stats.bytes
                }
                Some(_) => lists.bytes_recorded_by_other_code += stats.bytes,
                None => lists.bytes_not_recorded += stats.bytes,
            }
        }
        lists.distinct = top.len();
        top.sort_by_key(|(address, stats)| (std::cmp::Reverse(stats.bytes), **address));
        lists.top = top
            .into_iter()
            .take(TOP_LISTS)
            .map(|(&address, stats)| ListReport {
                address: format!("{address:#010x}"),
                memory: if address >= 0x1000_0000 {
                    "mem2"
                } else {
                    "mem1"
                },
                length: stats.length,
                calls: stats.calls,
                bytes: stats.bytes,
                draws: stats.draws,
                recorded_bytes: stats.recorded_bytes,
                builder: stats.builder.filter(|&tag| tag >= FIRST_WRITER).map(|tag| {
                    format!(
                        "{:#010x}",
                        self.writers[(tag - FIRST_WRITER) as usize].entry
                    )
                }),
            })
            .collect();

        let [untraced, locked_dma] = self.special;
        let other_draws = unrecognised.draws + untraced.draws + locked_dma.draws;
        let total_draws = library.draws + lists.draws + other_draws;
        let other_bytes =
            unrecognised.written_bytes + locked_dma.written_bytes + untraced.command_bytes;
        let total_bytes = library.written_bytes + lists.bytes + other_bytes;
        let fraction = |part: u64, whole: u64| {
            if whole == 0 {
                0.0
            } else {
                part as f64 / whole as f64
            }
        };
        CoverageReport {
            share: Share {
                draws: total_draws,
                library_draws: fraction(library.draws, total_draws),
                display_list_draws: fraction(lists.draws, total_draws),
                other_draws: fraction(other_draws, total_draws),
                bytes: total_bytes,
                library_bytes: fraction(library.written_bytes, total_bytes),
                display_list_bytes: fraction(lists.bytes, total_bytes),
                other_bytes: fraction(other_bytes, total_bytes),
            },
            by_class: ByClass {
                library,
                unrecognised,
                locked_cache_dma: locked_dma,
                untraced,
            },
            consumed_bytes: self.consumed_bytes,
            untraced_blocks: self.untagged_blocks,
            writer_pc_not_a_store: self.pc_not_store,
            recognised_functions: functions.len(),
            unrecognised_writers,
            classes,
            rejections,
            functions,
            top_unrecognised: others,
            display_lists: lists,
        }
    }
}

#[derive(Clone, Default, Serialize)]
pub(crate) struct ClassReport {
    functions: u64,
    #[serde(flatten)]
    traffic: Traffic,
}

#[derive(Clone, Default, Serialize)]
pub(crate) struct Rejection {
    functions: u64,
    written_bytes: u64,
    draws: u64,
}

#[derive(Clone, Serialize)]
pub(crate) struct WriterReport {
    entry: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    structural_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    class: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rejection: Option<&'static str>,
    entry_source: EntrySource,
    words: u32,
    port_stores: u32,
    callees: u32,
    looped: bool,
    stores: u64,
    calls: u64,
    #[serde(flatten)]
    traffic: Traffic,
}

#[derive(Clone, Serialize)]
pub(crate) struct ListReport {
    address: String,
    memory: &'static str,
    length: u32,
    calls: u64,
    bytes: u64,
    draws: u64,
    recorded_bytes: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    builder: Option<String>,
}

#[derive(Clone, Default, Serialize)]
pub(crate) struct ListsReport {
    distinct: usize,
    calls: u64,
    bytes: u64,
    commands: u64,
    draws: u64,
    vertices: u64,
    bytes_recorded_by_library: u64,
    bytes_recorded_by_other_code: u64,
    bytes_not_recorded: u64,
    top: Vec<ListReport>,
}

#[derive(Clone, Serialize)]
pub(crate) struct Share {
    draws: u64,
    library_draws: f64,
    display_list_draws: f64,
    other_draws: f64,
    bytes: u64,
    library_bytes: f64,
    display_list_bytes: f64,
    other_bytes: f64,
}

#[derive(Clone, Serialize)]
pub(crate) struct ByClass {
    library: Traffic,
    unrecognised: Traffic,
    locked_cache_dma: Traffic,
    untraced: Traffic,
}

#[derive(Clone, Serialize)]
pub(crate) struct CoverageReport {
    share: Share,
    by_class: ByClass,
    consumed_bytes: u64,
    untraced_blocks: u64,
    writer_pc_not_a_store: u64,
    recognised_functions: usize,
    unrecognised_writers: usize,
    classes: BTreeMap<&'static str, ClassReport>,
    rejections: BTreeMap<&'static str, Rejection>,
    functions: Vec<WriterReport>,
    top_unrecognised: Vec<WriterReport>,
    display_lists: ListsReport,
}

fn branch_target(address: u32, word: u32) -> u32 {
    let op = word >> 26;
    let (offset, absolute) = if op == 18 {
        (((word & 0x03ff_fffc) << 6) as i32 >> 6, word & 2 != 0)
    } else {
        (i32::from((word & 0xfffc) as i16), word & 2 != 0)
    };
    if absolute {
        offset as u32
    } else {
        address.wrapping_add(offset as u32)
    }
}

/// Targets of a `bctr` that dispatches through a table of code addresses: the table address
/// built by `lis`/`addi` into one register, bounded by an earlier unsigned compare.
fn jump_table(read: &dyn Fn(u32) -> Option<u32>, bctr: u32) -> Option<Vec<u32>> {
    let back = |count: u32| (1..=count).filter_map(move |k| read(bctr.wrapping_sub(4 * k)));
    let mut table = None;
    let mut low = None;
    for word in back(12) {
        let (op, rd, ra) = (word >> 26, (word >> 21) & 31, (word >> 16) & 31);
        match (op, low) {
            (14, None) if rd == ra && ra != 0 => low = Some((rd, word & 0xffff)),
            (15, Some((register, lo))) if ra == 0 && rd == register => {
                table =
                    Some(((word & 0xffff) << 16).wrapping_add(i32::from(lo as u16 as i16) as u32));
                break;
            }
            _ => {}
        }
    }
    let table = table?;
    let bound = back(24)
        .find(|word| word >> 26 == 10)
        .map(|word| word & 0xffff)?;
    if bound >= 512 {
        return None;
    }
    (0..=bound)
        .map(|i| read(table.wrapping_add(4 * i)))
        .collect()
}

/// Entry of the function containing the store at `pc`.
fn find_entry(read: &dyn Fn(u32) -> Option<u32>, pc: u32, lr: u32) -> (u32, EntrySource) {
    if let Some(call) = read(lr.wrapping_sub(4))
        && call & 0xfc00_0003 == 0x4800_0001
    {
        let target = branch_target(lr.wrapping_sub(4), call);
        if target <= pc
            && pc - target < MAX_SPAN
            && (target..pc)
                .step_by(4)
                .all(|address| read(address).is_some_and(|word| word != BLR))
        {
            return (target, EntrySource::LinkRegister);
        }
    }
    let mut entry = pc;
    for _ in 0..MAX_SPAN / 4 {
        match read(entry.wrapping_sub(4)) {
            Some(BLR | 0) | None => break,
            Some(_) => entry = entry.wrapping_sub(4),
        }
    }
    (entry, EntrySource::Scan)
}

// Sources of a value, as bit flags.
const ARG: u8 = 1;
const IMM: u8 = 2;
const MEM: u8 = 4;
const OTHER: u8 = 8;
/// Loaded through a pointer that arrived in an argument.
const ARG_MEM: u8 = 16;

#[derive(Clone, Copy)]
struct Value {
    flags: u8,
    constant: Option<u32>,
}

impl Value {
    const fn of(flags: u8) -> Self {
        Self {
            flags,
            constant: None,
        }
    }

    const fn constant(value: u32, flags: u8) -> Self {
        Self {
            flags,
            constant: Some(value),
        }
    }
}

/// Derive a function's extent, fingerprint and class from its code.
/// `bases` are the small-data base registers r2 and r13 at the time of analysis, and
/// `port_arguments` the argument registers (bit n for rn) that then held the port address.
fn analyse(
    read: &dyn Fn(u32) -> Option<u32>,
    entry: u32,
    bases: [u32; 2],
    port_arguments: u32,
) -> Shape {
    let mut shape = Shape {
        fingerprint: None,
        class: Err("unreadable"),
        words: 0,
        port_stores: 0,
        calls: 0,
        looped: false,
    };
    // Extent: follow fallthrough and branches that stay inside the function.
    let mut seen: BTreeMap<u32, u32> = BTreeMap::new();
    let mut internal_targets = Vec::new();
    let mut work = vec![entry];
    let mut indirect_jump = false;
    let mut indirect_calls = 0;
    let inside = |target: u32| {
        target >= entry
            && target - entry < MAX_SPAN
            && !matches!(read(target.wrapping_sub(4)), Some(BLR | 0))
    };
    while let Some(mut address) = work.pop() {
        loop {
            if seen.contains_key(&address) {
                break;
            }
            if address < entry || address - entry >= MAX_SPAN {
                shape.class = Err("extent_unbounded");
                return shape;
            }
            if seen.len() >= MAX_WORDS {
                shape.class = Err("too_long");
                return shape;
            }
            let Some(instruction) = read(address) else {
                return shape;
            };
            seen.insert(address, instruction);
            let link = instruction & 1 != 0;
            match instruction >> 26 {
                18 => {
                    let target = branch_target(address, instruction);
                    if link {
                        shape.calls += 1;
                    } else if inside(target) || target == entry {
                        internal_targets.push((address, target));
                        work.push(target);
                        break;
                    } else {
                        // A tail call ends the function.
                        shape.calls += 1;
                        break;
                    }
                }
                16 => {
                    let target = branch_target(address, instruction);
                    let always = (instruction >> 21) & 0x14 == 0x14;
                    if link {
                        shape.calls += 1;
                    } else if target >= entry && target - entry < MAX_SPAN {
                        internal_targets.push((address, target));
                        work.push(target);
                    } else {
                        shape.calls += 1;
                    }
                    if always && !link {
                        break;
                    }
                }
                19 => {
                    let always = (instruction >> 21) & 0x14 == 0x14;
                    match (instruction >> 1) & 1023 {
                        16 if link => indirect_calls += 1,
                        16 if always => break,
                        528 if link => indirect_calls += 1,
                        528 if always => {
                            match jump_table(read, address) {
                                Some(targets) => {
                                    work.extend(targets.into_iter().filter(|&target| {
                                        target >= entry && target - entry < MAX_SPAN
                                    }))
                                }
                                None => indirect_jump = true,
                            }
                            break;
                        }
                        50 => break,
                        _ => {}
                    }
                }
                _ => {}
            }
            address += 4;
        }
    }
    shape.words = seen.len() as u32;
    shape.looped = internal_targets
        .iter()
        .any(|&(from, target)| target <= from);
    shape.calls += indirect_calls;
    let internal: std::collections::HashSet<u32> =
        internal_targets.iter().map(|&(from, _)| from).collect();

    // Fingerprint: mask bits that depend on where code and data were placed.
    let mut address_registers = 0u32;
    let mut hash_input = Vec::with_capacity(seen.len() * 8);
    for (&address, &instruction) in &seen {
        let op = instruction >> 26;
        let rd = (instruction >> 21) & 31;
        let ra = (instruction >> 16) & 31;
        let mut masked = instruction;
        match op {
            18 if !internal.contains(&address) => masked &= 0xfc00_0003,
            16 if !internal.contains(&address) => masked &= 0xffff_0003,
            15 if ra == 0 => {
                let high = instruction & 0xffff;
                let placed =
                    matches!(high >> 8, 0x80..=0x81 | 0x90..=0x93 | 0xc0..=0xc1 | 0xd0..=0xd3);
                if placed {
                    masked &= 0xffff_0000;
                    address_registers |= 1 << rd;
                } else {
                    address_registers &= !(1 << rd);
                }
            }
            14 | 24 | 32..=55 | 56 | 57 | 60 | 61 => {
                if ra == 2 || ra == 13 || address_registers & (1 << ra) != 0 {
                    masked &= if matches!(op, 56 | 57 | 60 | 61) {
                        0xffff_f000
                    } else {
                        0xffff_0000
                    };
                }
                // A store leaves its base and source alone; anything else redefines rd
                // (or ra for ori).
                if !matches!(op, 36..=39 | 44 | 45 | 47 | 52..=55 | 60 | 61) {
                    let written = if op == 24 { ra } else { rd };
                    address_registers &= !(1 << written);
                }
            }
            _ => {}
        }
        hash_input.extend_from_slice(&(address - entry).to_be_bytes());
        hash_input.extend_from_slice(&masked.to_be_bytes());
    }
    shape.fingerprint = Some(fnv(hash_input));

    // Data flow, in address order: which inputs feed each value stored to the port.
    let mut gpr = [Value::of(OTHER); 32];
    let mut fpr = [OTHER; 32];
    gpr[3..=10].fill(Value::of(ARG));
    fpr[1..=8].fill(ARG);
    for (register, value) in gpr.iter_mut().enumerate().take(11).skip(3) {
        if port_arguments & (1 << register) != 0 {
            *value = Value::constant(PORT, ARG);
        }
    }
    gpr[1] = Value::of(0);
    gpr[2] = Value::constant(bases[0], 0);
    gpr[13] = Value::constant(bases[1], 0);
    let mut port_values = 0u8;
    let mut immediate_port_store = false;
    for &instruction in seen.values() {
        let op = instruction >> 26;
        let rd = ((instruction >> 21) & 31) as usize;
        let ra = ((instruction >> 16) & 31) as usize;
        let rb = ((instruction >> 11) & 31) as usize;
        let simm = i32::from(instruction as u16 as i16) as u32;
        let uimm = instruction & 0xffff;
        let loaded_from = |gpr: &[Value; 32]| {
            if ra != 0 && gpr[ra].flags & ARG != 0 && gpr[ra].constant.is_none() {
                ARG_MEM
            } else {
                MEM
            }
        };
        let base = |gpr: &[Value; 32]| {
            if ra == 0 { Some(0) } else { gpr[ra].constant }
        };
        let mut port_store = |width_value: u8, ea: Option<u32>| {
            if ea.is_some_and(|ea| ea.wrapping_sub(PORT) < 32) {
                shape.port_stores += 1;
                port_values |= width_value;
                if width_value == IMM {
                    immediate_port_store = true;
                }
                true
            } else {
                false
            }
        };
        match op {
            14 | 15 => {
                let shift = if op == 15 { 16 } else { 0 };
                gpr[rd] = if ra == 0 {
                    Value::constant(simm << shift, IMM)
                } else {
                    Value {
                        flags: gpr[ra].flags,
                        constant: gpr[ra].constant.map(|c| c.wrapping_add(simm << shift)),
                    }
                };
            }
            24 | 25 | 26 | 28 => {
                let value = gpr[rd];
                gpr[ra] = Value {
                    flags: value.flags | IMM,
                    constant: value.constant.map(|c| match op {
                        24 => c | uimm,
                        25 => c | (uimm << 16),
                        26 => c ^ uimm,
                        _ => c & uimm,
                    }),
                };
            }
            7 | 8 => gpr[rd] = Value::of(gpr[ra].flags),
            20 => gpr[ra] = Value::of(gpr[ra].flags | gpr[rd].flags),
            21 | 23 => gpr[ra] = Value::of(gpr[rd].flags),
            32..=35 | 40..=43 => {
                let ea = base(&gpr).map(|b| b.wrapping_add(simm));
                let loaded = if op == 32 || op == 33 {
                    ea.and_then(read)
                } else {
                    None
                };
                gpr[rd] = match loaded {
                    Some(PORT) => Value::constant(PORT, MEM),
                    _ => Value::of(loaded_from(&gpr)),
                };
            }
            48..=51 | 56 | 57 => fpr[rd] = loaded_from(&gpr),
            36..=39 | 44 | 45 | 52..=55 | 60 | 61 => {
                let ea = base(&gpr).map(|b| {
                    b.wrapping_add(if matches!(op, 60 | 61) {
                        ((instruction & 0xfff) << 20) as i32 as u32 >> 20
                    } else {
                        simm
                    })
                });
                let flags = if op >= 52 { fpr[rd] } else { gpr[rd].flags };
                port_store(flags, ea);
                if op & 1 == 1 && op != 47 && ra != 0 {
                    gpr[ra] = Value {
                        flags: gpr[ra].flags,
                        constant: ea,
                    };
                }
            }
            31 => {
                let xo = (instruction >> 1) & 1023;
                match xo {
                    // Indexed stores.
                    151 | 183 | 215 | 247 | 407 | 439 | 663 | 695 | 727 | 759 | 983 => {
                        let ea = base(&gpr)
                            .zip(gpr[rb].constant)
                            .map(|(a, b)| a.wrapping_add(b));
                        let flags = if xo >= 663 { fpr[rd] } else { gpr[rd].flags };
                        port_store(flags, ea);
                    }
                    // Indexed loads.
                    23 | 55 | 87 | 119 | 279 | 311 | 343 | 375 | 790 | 534 => {
                        gpr[rd] = Value::of(MEM)
                    }
                    535 | 567 | 599 | 631 => fpr[rd] = MEM,
                    // or, which includes mr.
                    444 => {
                        gpr[ra] = if rd == rb {
                            gpr[rd]
                        } else {
                            Value::of(gpr[rd].flags | gpr[rb].flags)
                        }
                    }
                    // Other logical and shift forms write ra from rs and rb.
                    28 | 60 | 124 | 284 | 316 | 412 | 476 | 24 | 536 | 792 | 824 | 26 | 922
                    | 954 => gpr[ra] = Value::of(gpr[rd].flags | gpr[rb].flags),
                    // mfspr, mftb, mfmsr, mfcr: machine state.
                    339 | 371 | 83 | 19 => gpr[rd] = Value::of(OTHER),
                    467 | 144 | 146 | 210 | 242 => {}
                    _ => gpr[rd] = Value::of(gpr[ra].flags | gpr[rb].flags),
                }
            }
            59 | 63 | 4 => {
                // Floating and paired arithmetic: sources fa, fb, fc.
                let fc = ((instruction >> 6) & 31) as usize;
                if op == 4 && matches!((instruction >> 1) & 63, 7 | 39) {
                    let ea = base(&gpr)
                        .zip(gpr[rb].constant)
                        .map(|(a, b)| a.wrapping_add(b));
                    port_store(fpr[rd], ea);
                } else {
                    fpr[rd] = fpr[ra] | fpr[rb] | fpr[fc];
                }
            }
            18 | 16 if instruction & 1 != 0 => {
                for value in &mut gpr[3..=12] {
                    *value = Value::of(OTHER);
                }
                fpr[0..=13].fill(OTHER);
            }
            _ => {}
        }
    }
    shape.class = if shape.port_stores == 0 {
        Err("port_base_unresolved")
    } else if indirect_jump {
        Err("indirect_jump")
    } else if !shape.looped && shape.calls == 0 && shape.words <= 96 {
        Ok(if port_values & MEM != 0 {
            "state-command"
        } else if port_values & ARG_MEM != 0 {
            "memory-copy"
        } else if port_values & ARG == 0 {
            "fixed-command"
        } else if immediate_port_store {
            "header-args"
        } else {
            "args-data"
        })
    } else if shape.looped && shape.calls == 0 && shape.words <= 160 {
        Ok("loop-command")
    } else if !shape.looped && shape.calls <= 8 && shape.words <= 160 {
        Ok("command-with-calls")
    } else if shape.looped && shape.calls <= 2 && shape.words <= 128 {
        Ok("loop-with-calls")
    } else if shape.looped {
        Err("loop_with_calls_or_long")
    } else {
        Err("long_or_many_calls")
    };
    shape
}

#[cfg(test)]
mod tests {
    use super::*;

    // Project-assembled instructions.
    const LIS_R4_PORT_HIGH: u32 = 0x3c80_cc01;
    const LI_R0_0X61: u32 = 0x3800_0061;
    const STB_R0_PORT_R4: u32 = 0x9804_8000;
    const STW_R3_PORT_R4: u32 = 0x9064_8000;
    const STH_R3_PORT_R4: u32 = 0xb064_8000;

    fn memory(words: &[(u32, u32)]) -> impl Fn(u32) -> Option<u32> + '_ {
        move |address| {
            words
                .iter()
                .find(|&&(at, _)| at == address)
                .map(|&(_, word)| word)
        }
    }

    fn place(at: u32, code: &[u32]) -> Vec<(u32, u32)> {
        let mut words = vec![(at - 4, BLR)];
        words.extend(
            code.iter()
                .enumerate()
                .map(|(i, &word)| (at + 4 * i as u32, word)),
        );
        words
    }

    #[test]
    fn header_and_argument_writer() {
        let words = place(
            0x8000_1000,
            &[
                LIS_R4_PORT_HIGH,
                LI_R0_0X61,
                STB_R0_PORT_R4,
                STW_R3_PORT_R4,
                BLR,
            ],
        );
        let shape = analyse(&memory(&words), 0x8000_1000, [0, 0], 0);
        assert_eq!(shape.class, Ok("header-args"));
        assert_eq!((shape.words, shape.port_stores, shape.calls), (5, 2, 0));
        assert!(!shape.looped);
    }

    #[test]
    fn fingerprint_ignores_placement_of_code_and_data() {
        // lwz r4, d(r13) loads the port address from a small-data slot.
        let base = 0x8040_0000u32;
        let at = |entry: u32, offset: u16| {
            let mut words = place(
                entry,
                &[
                    0x808d_0000 | u32::from(offset),
                    LI_R0_0X61,
                    0x9804_0000,
                    0x9064_0000,
                    BLR,
                ],
            );
            words.push((base.wrapping_add(i32::from(offset as i16) as u32), PORT));
            words
        };
        let first = at(0x8000_1000, 0x8010);
        let second = at(0x8023_4560, 0x9020);
        let a = analyse(&memory(&first), 0x8000_1000, [0, base], 0);
        let b = analyse(&memory(&second), 0x8023_4560, [0, base], 0);
        assert_eq!(a.class, Ok("header-args"));
        assert_eq!(a.port_stores, 2);
        assert_eq!(a.fingerprint, b.fingerprint);
    }

    #[test]
    fn changed_store_width_changes_the_fingerprint() {
        let entry = 0x8000_1000;
        let plain = place(entry, &[LIS_R4_PORT_HIGH, STW_R3_PORT_R4, BLR]);
        let altered = place(entry, &[LIS_R4_PORT_HIGH, STH_R3_PORT_R4, BLR]);
        let a = analyse(&memory(&plain), entry, [0, 0], 0);
        let b = analyse(&memory(&altered), entry, [0, 0], 0);
        assert_eq!(a.class, Ok("args-data"));
        assert_ne!(a.fingerprint, b.fingerprint);
    }

    #[test]
    fn value_merged_from_memory_is_a_state_command() {
        // lwz r5,16(r13); rlwimi r5,r3,0,24,31; stw r5,16(r13); lis r4,port; stw r5,port(r4)
        let entry = 0x8000_2000;
        let words = place(
            entry,
            &[
                0x80ad_0010,
                0x5065_063e,
                0x90ad_0010,
                LIS_R4_PORT_HIGH,
                0x90a4_8000,
                BLR,
            ],
        );
        let shape = analyse(&memory(&words), entry, [0, 0x8040_0000], 0);
        assert_eq!(shape.class, Ok("state-command"));
    }

    #[test]
    fn loops_and_unresolved_ports() {
        let entry = 0x8000_3000;
        // lis r4,port; stw r3,port(r4); addic. r5,r5,-1; bne -8
        let looping = place(
            entry,
            &[
                LIS_R4_PORT_HIGH,
                STW_R3_PORT_R4,
                0x34a5_ffff,
                0x4082_fff8,
                BLR,
            ],
        );
        let shape = analyse(&memory(&looping), entry, [0, 0], 0);
        assert_eq!(shape.class, Ok("loop-command"));
        assert!(shape.looped);
        // The port address arrives in an argument register.
        let unresolved = place(entry, &[STW_R3_PORT_R4 & !0xffff, BLR]);
        let shape = analyse(&memory(&unresolved), entry, [0, 0], 0);
        assert_eq!(shape.class, Err("port_base_unresolved"));
        assert!(shape.fingerprint.is_some());
    }

    #[test]
    fn entry_from_link_register_or_scan() {
        let entry = 0x8000_1000;
        let mut words = place(
            entry,
            &[
                LIS_R4_PORT_HIGH,
                LI_R0_0X61,
                STB_R0_PORT_R4,
                STW_R3_PORT_R4,
                BLR,
            ],
        );
        // bl from 0x80002000 back to the entry.
        words.push((0x8000_2000, 0x4bff_f001));
        let read = memory(&words);
        assert!(find_entry(&read, 0x8000_100c, 0x8000_2004) == (entry, EntrySource::LinkRegister));
        assert!(find_entry(&read, 0x8000_100c, 0x8000_3004) == (entry, EntrySource::Scan));
    }

    #[test]
    fn port_passed_as_argument() {
        // psq_l f0,0(r3); psq_l f1,8(r3); psq_st f0,0(r4); psq_st f1,0(r4)
        let entry = 0x8000_4000;
        let words = place(
            entry,
            &[0xe003_0000, 0xe023_0008, 0xf004_0000, 0xf024_0000, BLR],
        );
        let unknown = analyse(&memory(&words), entry, [0, 0], 0);
        assert_eq!(unknown.class, Err("port_base_unresolved"));
        let shape = analyse(&memory(&words), entry, [0, 0], 1 << 4);
        assert_eq!(shape.class, Ok("memory-copy"));
        assert_eq!(shape.port_stores, 2);
    }

    #[test]
    fn jump_table_cases_are_part_of_the_function() {
        let entry = 0x8000_5000;
        let case = |n: u32| entry + 0x24 + 12 * n;
        let mut words = place(
            entry,
            &[
                0x2805_0002, // cmplwi r5,2
                0x4181_0040, // bgt to the end
                0x3d20_8040, // lis r9,0x8040
                0x3929_1000, // addi r9,r9,0x1000
                0x54a0_103a, // slwi r0,r5,2
                0x7c09_002e, // lwzx r0,r9,r0
                0x7c09_03a6, // mtctr r0
                0x4e80_0420, // bctr
                0x6000_0000, // nop
                LIS_R4_PORT_HIGH,
                STW_R3_PORT_R4,
                BLR,
                LIS_R4_PORT_HIGH,
                STH_R3_PORT_R4,
                BLR,
                LIS_R4_PORT_HIGH,
                0x9864_8000,
                BLR,
            ],
        );
        words.extend((0..3).map(|n| (0x8040_1000 + 4 * n, case(n))));
        let shape = analyse(&memory(&words), entry, [0, 0], 0);
        assert_eq!(shape.port_stores, 3);
        assert_eq!(shape.class, Ok("args-data"));
        assert!(!shape.looped);
    }

    #[test]
    fn burst_runs_split_at_32_bytes() {
        let (mut runs, mut burst) = (Vec::new(), Vec::new());
        Coverage::split(&mut runs, &mut burst, 2, 28, 0);
        Coverage::split(&mut runs, &mut burst, 3, 8, 28);
        assert_eq!(burst, [(2, 28), (3, 4)]);
        assert_eq!(runs, [(3, 4)]);
    }

    #[test]
    fn commands_credit_the_writer_of_their_first_byte() {
        let mut coverage = Coverage::default();
        let block = [0u8; 32];
        coverage.blocks.insert(
            0x1000,
            Block {
                runs: vec![(UNTRACED, 5), (LOCKED_DMA, 27)],
                hash: fnv(block),
            },
        );
        coverage.consume(0x1000, &block, 100);
        // A BP write at 100, then a draw at 105 whose bytes run past the block.
        coverage.command(&[0x61, 0, 0, 0, 0], 100, false);
        coverage.command(&[0x90, 0, 3, 1, 2, 3], 105, false);
        assert_eq!(coverage.special[UNTRACED as usize].commands, 1);
        assert_eq!(coverage.special[LOCKED_DMA as usize].draws, 1);
        assert_eq!(coverage.special[LOCKED_DMA as usize].vertices, 3);
        coverage.trim(111);
        assert_eq!(coverage.stream.len(), 1);
    }
}
