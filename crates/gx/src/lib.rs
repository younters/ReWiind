#![cfg_attr(test, allow(clippy::unwrap_used))]

//! GX command and vertex decoding, implementing spec 02b part 2b sections 6–8 and the
//! exact graphics caches in spec 05 section 8.3.

#![forbid(unsafe_code)]

mod ram;

use ram::Bank;

use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, hash_map::Entry};
use std::hash::{BuildHasher, BuildHasherDefault, Hash, Hasher};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

/// Reads guest physical memory. Fills `out` completely. False if any byte is outside memory,
/// and then `out` is all zero.
pub trait Memory {
    fn main_address_mask(&self) -> u32 {
        0x1fff_ffff
    }

    fn read(&self, address: u32, out: &mut [u8]) -> bool;

    /// Read a display-list chunk if it differs from its cached snapshot.
    /// Returns `None` for an unreadable range or `Some(false)` on a match.
    /// On `Some(true)`, `out` contains the current bytes.
    fn read_changed(&self, address: u32, out: &mut [u8], cached: &[u8]) -> Option<bool> {
        self.read(address, out).then(|| out != cached)
    }

    /// Optionally lend the `len` bytes at `address` as they are now, when they lie in one
    /// span of RAM that nothing writes while the slice is borrowed. `None` means the caller
    /// reads them with `read` or `read_changed` instead.
    fn slice(&self, _address: u32, _len: usize) -> Option<&[u8]> {
        None
    }

    /// Optionally lend physical RAM for indexed arrays. Use `arrays` to check
    /// whether the draw might touch RAM that requires read side effects.
    /// The decoder falls back to `read` when RAM is not lent or a read is out of bounds.
    fn with_vertex_memory(
        &self,
        _arrays: VertexArrays<'_>,
        _decode: &mut dyn FnMut(VertexMemory<'_>),
    ) {
    }

    /// Follow writes to `ranges` (addresses and lengths) from now on. Returns a stamp for
    /// [`Self::unchanged`], or none if this memory does not follow writes.
    fn watch(&self, _ranges: &[(u32, u32)]) -> Option<u64> {
        None
    }

    /// Whether nothing can have written to `ranges` since [`Self::watch`] gave `stamp` for
    /// them. May be false for other reasons.
    fn unchanged(&self, _ranges: &[(u32, u32)], _stamp: u64) -> bool {
        false
    }
}

type ListBounds<'a> = (&'a RefCell<Vec<(u32, u8, u16, u16)>>, &'a Cell<usize>, u32);

/// The address ranges that an indexed draw can read with its current CP state.
pub struct VertexArrays<'a> {
    layout: &'a Layout,
    state: &'a State,
    bytes: &'a [u8],
    format: u8,
    bounds: Option<ListBounds<'a>>,
}

impl VertexArrays<'_> {
    /// CP register bank version for this draw's vertex array bases, strides, VCD and VAT.
    #[inline(always)]
    pub fn cp_version(&self) -> u64 {
        self.state.bank_versions()[0]
    }

    /// VAT format index (`0..=7`) for this draw.
    #[inline(always)]
    pub fn format(&self) -> u8 {
        self.format
    }

    /// Whether the draw may read a range for which `overlaps(address, length)` is true.
    /// `overlaps` must be true for a range whenever it is true for a part of it.
    pub fn may_overlap(&self, overlaps: impl FnMut(u32, usize) -> bool) -> bool {
        self.may_overlap_classified(overlaps).0
    }

    /// Like [`Self::may_overlap`], also returning whether the vertex-independent coarse
    /// `[0..max_index]` span alone ruled out any overlap (so the caller can cache the result
    /// across subsequent draws with the same CP state and format).
    pub fn may_overlap_classified(&self, overlaps: impl FnMut(u32, usize) -> bool) -> (bool, bool) {
        self.layout
            .arrays_may_overlap(self.state, self.bytes, self.bounds, overlaps)
    }
}

/// Physical MEM1 and MEM2 spans available during a single draw.
pub struct VertexMemory<'a> {
    mem1: Bank<'a>,
    mem2: Bank<'a>,
    failed: bool,
}

impl<'a> VertexMemory<'a> {
    pub fn new(mem1: &'a [u8], mem2: &'a [u8]) -> Self {
        Self::from_banks(Bank::new(mem1), Bank::new(mem2))
    }

    fn from_banks(mem1: Bank<'a>, mem2: Bank<'a>) -> Self {
        Self {
            mem1,
            mem2,
            failed: false,
        }
    }
}

trait VertexSource {
    fn decode<T>(&mut self, address: u32, size: usize, decode: impl FnOnce(&[u8]) -> T) -> T;
    fn copy_into(&mut self, address: u32, dst: &mut [u8]);
}

#[inline(always)]
fn copy_bytes(dst: &mut [u8], src: &[u8]) {
    match dst.len() {
        1 => dst[0] = src[0],
        2 => dst[..2].copy_from_slice(&src[..2]),
        3 => dst[..3].copy_from_slice(&src[..3]),
        4 => dst[..4].copy_from_slice(&src[..4]),
        6 => dst[..6].copy_from_slice(&src[..6]),
        8 => dst[..8].copy_from_slice(&src[..8]),
        12 => dst[..12].copy_from_slice(&src[..12]),
        _ => dst.copy_from_slice(src),
    }
}

impl VertexSource for VertexMemory<'_> {
    #[inline]
    fn decode<T>(&mut self, address: u32, size: usize, decode: impl FnOnce(&[u8]) -> T) -> T {
        let mut scratch = [0; 36];
        let bytes = &mut scratch[..size];
        self.copy_into(address, bytes);
        decode(bytes)
    }

    #[inline(always)]
    fn copy_into(&mut self, address: u32, dst: &mut [u8]) {
        let (ram, start) = if address < 0x1000_0000 {
            (self.mem1, address as usize)
        } else {
            (self.mem2, (address - 0x1000_0000) as usize)
        };
        if !ram.copy_to(start, dst) {
            self.failed = true;
            dst.fill(0);
        }
    }
}

impl<F: FnMut(u32, &mut [u8])> VertexSource for F {
    #[inline]
    fn decode<T>(&mut self, address: u32, size: usize, decode: impl FnOnce(&[u8]) -> T) -> T {
        let mut scratch = [0; 36];
        let bytes = &mut scratch[..size];
        self(address, bytes);
        decode(bytes)
    }

    #[inline(always)]
    fn copy_into(&mut self, address: u32, dst: &mut [u8]) {
        self(address, dst);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Primitive {
    Quads,
    Triangles,
    TriangleStrip,
    TriangleFan,
    Lines,
    LineStrip,
    Points,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "VertexBits", into = "VertexBits")]
pub struct Vertex {
    pub position_matrix: u8,
    pub texture_matrices: [u8; 8],
    pub position: [f32; 3],
    pub normals: [[f32; 3]; 3],
    pub colours: [[u8; 4]; 2],
    pub textures: [[f32; 2]; 8],
}

#[derive(Serialize, Deserialize)]
struct VertexBits {
    position_matrix: u8,
    texture_matrices: [u8; 8],
    position: [u32; 3],
    normals: [[u32; 3]; 3],
    colours: [[u8; 4]; 2],
    textures: [[u32; 2]; 8],
}

impl From<Vertex> for VertexBits {
    fn from(vertex: Vertex) -> Self {
        Self {
            position_matrix: vertex.position_matrix,
            texture_matrices: vertex.texture_matrices,
            position: vertex.position.map(f32::to_bits),
            normals: vertex.normals.map(|normal| normal.map(f32::to_bits)),
            colours: vertex.colours,
            textures: vertex.textures.map(|st| st.map(f32::to_bits)),
        }
    }
}

impl From<VertexBits> for Vertex {
    fn from(vertex: VertexBits) -> Self {
        Self {
            position_matrix: vertex.position_matrix,
            texture_matrices: vertex.texture_matrices,
            position: vertex.position.map(f32::from_bits),
            normals: vertex.normals.map(|normal| normal.map(f32::from_bits)),
            colours: vertex.colours,
            textures: vertex.textures.map(|st| st.map(f32::from_bits)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    UnknownCommand { byte: u8, position: u64 },
    NestedDisplayList { address: u32 },
    TruncatedDisplayList { address: u32 },
    UnreadableMemory { address: u32, length: u32 },
}

/// Vertex data owned by a completed draw. Direct attributes already live entirely in
/// the FIFO, so their expansion can run on the display thread using the draw's state.
#[derive(Debug)]
pub enum VertexBatch {
    Decoded(Vec<Vertex>),
    Direct(DirectVertices),
}

#[derive(Debug)]
pub struct DirectVertices {
    format: u8,
    count: usize,
    bytes: Vec<u8>,
}

impl DirectVertices {
    pub fn from_fifo(format: u8, count: usize, bytes: Vec<u8>) -> Self {
        Self {
            format,
            count,
            bytes,
        }
    }

    pub fn fifo(&self) -> (u8, usize, &[u8]) {
        (self.format, self.count, &self.bytes)
    }

    /// Decode a worker draw from its FIFO bytes (or gathered indexed-to-direct bytes when
    /// bit 7 of `format` is set). Ungathered indexed layouts are rejected because the
    /// worker does not own the guest's vertex arrays.
    pub fn decode_fifo(
        state: &State,
        format: u8,
        count: usize,
        bytes: &[u8],
        vertices: &mut Vec<Vertex>,
    ) -> bool {
        let gathered = format & 0x80 != 0;
        let vat = format & 0x7f;
        if vat >= 8 || count > u16::MAX as usize {
            return false;
        }
        let mut layout = Layout::new(state, vat);
        if gathered {
            layout = layout.as_direct();
        } else if !layout.direct {
            return false;
        }
        if layout.size * count != bytes.len() {
            return false;
        }
        layout.decode_direct_into(count, bytes, state, vertices);
        true
    }
}

/// The CP words a vertex layout is built from: the two VCD words and the format's three VAT
/// words. Matrix indices and array bases and strides do not change a layout.
type LayoutKey = [u32; 5];

fn layout_key(state: &State, format: u8) -> LayoutKey {
    let [lo, hi] = vcd(state);
    let [a, b, c] = vat(state, format);
    [lo, hi, a, b, c]
}

/// Per-consumer cache of decoded direct/gathered vertex layouts, keyed by the CP words that
/// define each layout.
#[derive(Clone, Default)]
pub struct DirectLayoutCache {
    direct: [Option<(LayoutKey, Layout)>; 8],
    gathered: [Option<(LayoutKey, Layout)>; 8],
    statistics: LayoutCacheStatistics,
}

/// How often a [`DirectLayoutCache`] found a draw's layout already built.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutCacheStatistics {
    pub hits: u64,
    pub misses: u64,
}

impl DirectLayoutCache {
    pub fn statistics(&self) -> LayoutCacheStatistics {
        self.statistics
    }

    pub fn decode_fifo(
        &mut self,
        state: &State,
        format: u8,
        count: usize,
        bytes: &[u8],
        vertices: &mut Vec<Vertex>,
    ) -> bool {
        let gathered = format & 0x80 != 0;
        let vat = format & 0x7f;
        if vat >= 8 || count > u16::MAX as usize {
            return false;
        }
        let key = layout_key(state, vat);
        let slots = if gathered {
            &mut self.gathered
        } else {
            &mut self.direct
        };
        let slot = &mut slots[usize::from(vat)];
        // Decode through the cached layout in place: a copy of it for each draw was a
        // measurable part of the worker's decoding.
        let layout = match slot {
            Some((cached, layout)) if *cached == key => {
                self.statistics.hits += 1;
                &*layout
            }
            _ => {
                self.statistics.misses += 1;
                let layout = Layout::new(state, vat);
                let layout = if gathered { layout.as_direct() } else { layout };
                &slot.insert((key, layout)).1
            }
        };
        if !layout.direct {
            return false;
        }
        if layout.size * count != bytes.len() {
            return false;
        }
        layout.decode_direct_into(count, bytes, state, vertices);
        true
    }
}

impl VertexBatch {
    pub fn decode_with_cache(self, state: &State, cache: &mut DirectLayoutCache) -> Vec<Vertex> {
        match self {
            Self::Decoded(vertices) => vertices,
            Self::Direct(DirectVertices {
                format,
                count,
                bytes,
            }) => {
                let mut vertices = Vec::with_capacity(count);
                assert!(cache.decode_fifo(state, format, count, &bytes, &mut vertices));
                vertices
            }
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Decoded(vertices) => vertices.len(),
            Self::Direct(direct) => direct.count,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn decode(self, state: &State) -> Vec<Vertex> {
        match self {
            Self::Decoded(vertices) => vertices,
            Self::Direct(direct) => {
                let mut vertices = Vec::new();
                let (format, count, bytes) = direct.fifo();
                assert!(DirectVertices::decode_fifo(
                    state,
                    format,
                    count,
                    bytes,
                    &mut vertices
                ));
                vertices
            }
        }
    }
}

/// What the decoder reports, in stream order.
pub trait Sink {
    fn draw(&mut self, state: &State, primitive: Primitive, vertices: &[Vertex]);
    fn defer_direct_vertices(&self) -> bool {
        false
    }

    fn borrows_direct_vertices(&self) -> bool {
        false
    }

    fn draw_batch(&mut self, state: &State, primitive: Primitive, vertices: VertexBatch) {
        self.draw(state, primitive, &vertices.decode(state));
    }

    fn draw_direct(
        &mut self,
        state: &State,
        primitive: Primitive,
        format: u8,
        count: usize,
        bytes: &[u8],
    ) {
        self.draw_batch(
            state,
            primitive,
            VertexBatch::Direct(DirectVertices::from_fifo(format, count, bytes.to_vec())),
        );
    }

    /// Draws that follow each other with the same state, primitive and format. `bytes` holds
    /// the vertices of them all, and `counts`, whose entries are not zero, how many each has.
    fn draw_direct_run(
        &mut self,
        state: &State,
        primitive: Primitive,
        format: u8,
        counts: &[u16],
        bytes: &[u8],
    ) {
        for (count, bytes) in split_run(counts, bytes) {
            self.draw_direct(state, primitive, format, count, bytes);
        }
    }

    /// Whether the sink can draw a run again from the vertices it was first given.
    fn keeps_runs(&self) -> bool {
        false
    }

    /// Draw a run like [`Self::draw_direct_run`] and keep its counts and vertices. Returns the
    /// number to draw it again with, or none if it is not kept.
    fn draw_new_run(
        &mut self,
        state: &State,
        primitive: Primitive,
        format: u8,
        counts: &[u16],
        bytes: &[u8],
    ) -> Option<u64> {
        self.draw_direct_run(state, primitive, format, counts, bytes);
        None
    }

    /// Draw the kept run `id`, which had `vertices` of `format`, with the state as it is now.
    /// Returns false, having drawn nothing, if the sink no longer keeps it.
    fn draw_kept_run(
        &mut self,
        _state: &State,
        _primitive: Primitive,
        _format: u8,
        _vertices: usize,
        _id: u64,
    ) -> bool {
        false
    }

    fn bp_write(&mut self, state: &State, register: u8, value: u32);
    fn display_list(&mut self, address: u32, length: u32);
    fn problem(&mut self, problem: Problem);

    /// Called before each command executes while command tracing is on
    /// (`Decoder::set_trace_commands`). `position` is the stream offset of a top-level
    /// command's first byte; inside a display list it is the offset after the call.
    fn command(&mut self, _command: &[u8], _position: u64, _in_list: bool) {}
}

/// The vertex count and bytes of each draw in a run ([`Sink::draw_direct_run`]).
pub fn split_run<'a>(
    counts: &'a [u16],
    mut bytes: &'a [u8],
) -> impl Iterator<Item = (usize, &'a [u8])> {
    let vertices: usize = counts.iter().copied().map(usize::from).sum();
    let size = bytes.len() / vertices.max(1);
    counts.iter().map(move |&count| {
        let count = usize::from(count);
        let (draw, rest) = bytes.split_at(count * size);
        bytes = rest;
        (count, draw)
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    pub nops: u64,
    pub cp_loads: u64,
    pub xf_loads: u64,
    pub indexed_xf_loads: u64,
    pub display_lists: u64,
    pub cache_invalidates: u64,
    #[serde(default)]
    pub ignored_44: u64,
    pub bp_loads: u64,
    pub draws: u64,
    pub vertices: u64,
    pub errors: u64,
}

static NEXT_BANK_VERSION: AtomicU64 = AtomicU64::new(1);

// Stamps each thread takes from `NEXT_BANK_VERSION` at a time.
const BANK_VERSION_BLOCK: u64 = 1 << 16;

thread_local! {
    // This thread's unused stamps: the next one and the end of its block.
    static BANK_VERSIONS: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

/// `count` consecutive stamps that no other bank write on any thread is given. Stamps are
/// only compared for equality, so each thread hands them out from its own block without
/// touching the shared counter for every write.
#[inline]
fn next_bank_versions(count: u64) -> u64 {
    let take = |cell: &Cell<(u64, u64)>| {
        let (next, end) = cell.get();
        if end - next >= count {
            cell.set((next + count, end));
            return next;
        }
        let block = BANK_VERSION_BLOCK.max(count);
        let base = NEXT_BANK_VERSION.fetch_add(block, Ordering::Relaxed);
        cell.set((base + count, base + block));
        base
    };
    BANK_VERSIONS
        .try_with(take)
        .unwrap_or_else(|_| NEXT_BANK_VERSION.fetch_add(count, Ordering::Relaxed))
}

#[inline]
fn next_bank_version() -> u64 {
    next_bank_versions(1)
}

/// Per-bank and per-64-word-quarter mutation stamps ignored by architectural equality,
/// hashing, and serialization.
#[derive(Clone, Copy, Debug)]
struct BankVersions {
    banks: [u64; 7],
    quarters: [[u64; 4]; 7],
}

impl BankVersions {
    fn fresh() -> Self {
        let base = next_bank_versions(7);
        let banks = std::array::from_fn(|i| base.wrapping_add(i as u64));
        let quarters = std::array::from_fn(|i| [banks[i]; 4]);
        Self { banks, quarters }
    }

    #[inline]
    fn bump(&mut self, bank: usize) {
        let v = next_bank_version();
        self.banks[bank] = v;
        self.quarters[bank] = [v; 4];
    }

    #[inline]
    fn bump_word(&mut self, bank: usize, word: usize) {
        let v = next_bank_version();
        self.banks[bank] = v;
        self.quarters[bank][word >> 6] = v;
    }

    #[inline]
    fn bump_range(&mut self, bank: usize, start: usize, end: usize) {
        let v = next_bank_version();
        self.banks[bank] = v;
        let q0 = start >> 6;
        let q1 = (end.saturating_sub(1)) >> 6;
        self.quarters[bank][q0..=q1].fill(v);
    }
}

impl PartialEq for BankVersions {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for BankVersions {}

impl Hash for BankVersions {
    fn hash<H: Hasher>(&self, _state: &mut H) {}
}

// Banks each thread keeps for its next copies, per bank in snapshot order. A host that
// snapshots the state for every changed draw gives back as many banks as it copies.
const SPARE_BANK_LIMIT: usize = 256;

/// Register banks that finished snapshots gave back ([`State::recycle`]), reused by the next
/// copy of a shared bank on the same thread instead of a new allocation.
struct SpareBanks {
    banks: [Vec<Arc<Vec<u32>>>; 7],
    statistics: BankStatistics,
}

thread_local! {
    static SPARE_BANKS: RefCell<SpareBanks> = const {
        RefCell::new(SpareBanks {
            banks: [const { Vec::new() }; 7],
            statistics: BankStatistics {
                copies: 0,
                reuses: 0,
                recycled: 0,
                returned: 0,
                released: 0,
            },
        })
    };
}

/// How this thread's register writes copied banks that snapshots still shared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BankStatistics {
    /// Writes that found their bank shared and copied it.
    pub copies: u64,
    /// Of those, copies made into a bank a finished snapshot gave back.
    pub reuses: u64,
    /// Banks finished snapshots gave back.
    pub recycled: u64,
    /// Banks another thread set aside from snapshots it dropped ([`ReturnedBanks`]) and
    /// gave to this thread.
    pub returned: u64,
    /// Shared bank references those other threads dropped for this thread.
    pub released: u64,
}

impl BankStatistics {
    /// The counts for the calling thread.
    pub fn current() -> Self {
        SPARE_BANKS
            .try_with(|spare| spare.borrow().statistics)
            .unwrap_or_default()
    }
}

/// Banks that snapshots dropped on another thread held alone, kept to be given to the
/// decoder's thread for its next copies of shared banks ([`Self::give_back`]). The thread
/// that drops a snapshot also drops its references to banks still shared, so the decoder's
/// thread does not touch them again.
#[derive(Debug, Default)]
pub struct ReturnedBanks {
    banks: [Vec<Arc<Vec<u32>>>; 7],
    released: u64,
}

impl ReturnedBanks {
    /// Drop `state`, keeping the banks nothing else shares.
    pub fn take(&mut self, state: State) {
        for (index, bank) in state.into_shared_register_banks().into_iter().enumerate() {
            // Only this reference can make the count one, so a stale larger count drops a
            // bank that could have been kept.
            if Arc::strong_count(&bank) == 1 && self.banks[index].len() < SPARE_BANK_LIMIT {
                self.banks[index].push(bank);
            } else {
                self.released += 1;
            }
        }
    }

    /// Give the kept banks to the calling thread's spare banks.
    pub fn give_back(&mut self) {
        let released = std::mem::take(&mut self.released);
        let _ = SPARE_BANKS.try_with(|spare| {
            let spare = &mut *spare.borrow_mut();
            spare.statistics.released += released;
            for (kept, banks) in self.banks.iter_mut().zip(&mut spare.banks) {
                let room = SPARE_BANK_LIMIT.saturating_sub(banks.len()).min(kept.len());
                spare.statistics.returned += room as u64;
                banks.extend(kept.drain(kept.len() - room..));
            }
        });
        // Banks past the limit are freed here.
        self.banks.iter_mut().for_each(Vec::clear);
    }
}

/// The bank at `index` in snapshot order, writable. A bank a snapshot still shares is copied
/// first, into a spare bank when this thread has one.
#[inline]
fn bank_mut(bank: &mut Arc<Vec<u32>>, index: usize) -> &mut Vec<u32> {
    // Only this reference can make the count one, so a stale larger count costs a copy.
    if Arc::strong_count(bank) != 1 {
        copy_shared_bank(bank, index);
    }
    Arc::make_mut(bank)
}

#[inline(never)]
fn copy_shared_bank(bank: &mut Arc<Vec<u32>>, index: usize) {
    let _ = SPARE_BANKS.try_with(|spare| {
        let spare = &mut *spare.borrow_mut();
        spare.statistics.copies += 1;
        if let Some(mut reused) = spare.banks[index].pop()
            && let Some(words) = Arc::get_mut(&mut reused)
            && words.len() == bank.len()
        {
            words.copy_from_slice(bank);
            *bank = reused;
            spare.statistics.reuses += 1;
        }
    });
    // Without a spare, `Arc::make_mut` copies into a new bank.
}

/// GX register state. Draw packets keep a snapshot of it, so each bank is shared
/// copy-on-write: a snapshot costs a few reference counts, and a later write copies
/// only the bank it changes. The serialized form is the flat register file.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct State {
    cp: Arc<Vec<u32>>,
    xf_memory: XfMemory,
    xf_registers: Arc<Vec<u32>>,
    bp: Arc<Vec<u32>>,
    bp_mask: u32,
    #[serde(skip, default = "BankVersions::fresh")]
    bank_versions: BankVersions,
}

/// XF memory, held as the four banks that the transform reads. Addresses outside the
/// banks read as zero and ignore writes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct XfMemory {
    banks: [Arc<Vec<u32>>; 4],
}

const XF_BANKS: [(u16, u16); 4] = [(0, 0x100), (0x400, 0x60), (0x500, 0x100), (0x600, 0x80)];
const XF_MEMORY_WORDS: usize = 0x800;

impl XfMemory {
    fn new() -> Self {
        Self {
            banks: XF_BANKS.map(|(_, words)| Arc::new(vec![0; words as usize])),
        }
    }

    #[inline(always)]
    fn slot(address: u16) -> Option<(usize, usize)> {
        // The transform reads XF per vertex, so spell out the ranges in XF_BANKS.
        let bank = match address {
            0x000..=0x0FF => 0,
            0x400..=0x45F => 1,
            0x500..=0x5FF => 2,
            0x600..=0x67F => 3,
            _ => return None,
        };
        Some((bank, usize::from(address - XF_BANKS[bank].0)))
    }

    fn valid(&self) -> bool {
        self.banks
            .iter()
            .zip(XF_BANKS)
            .all(|(bank, (_, words))| bank.len() == usize::from(words))
    }
}

impl Serialize for XfMemory {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut flat = vec![0; XF_MEMORY_WORDS];
        for (bank, (base, _)) in self.banks.iter().zip(XF_BANKS) {
            let base = usize::from(base);
            flat[base..base + bank.len()].copy_from_slice(bank);
        }
        flat.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for XfMemory {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let flat = Vec::<u32>::deserialize(deserializer)?;
        // A flat file of the wrong length leaves every bank empty, which the state
        // validity check rejects.
        Ok(Self {
            banks: XF_BANKS.map(|(base, words)| {
                let range = usize::from(base)..usize::from(base + words);
                Arc::new(if flat.len() == XF_MEMORY_WORDS {
                    flat[range].to_vec()
                } else {
                    Vec::new()
                })
            }),
        })
    }
}

impl State {
    pub const REGISTER_SNAPSHOT_WORDS: usize = 256
        + XF_BANKS[0].1 as usize
        + XF_BANKS[1].1 as usize
        + XF_BANKS[2].1 as usize
        + XF_BANKS[3].1 as usize
        + 0x58
        + 256
        + 1;

    fn new() -> Self {
        Self {
            cp: Arc::new(vec![0; 256]),
            xf_memory: XfMemory::new(),
            xf_registers: Arc::new(vec![0; 0x58]),
            bp: Arc::new(vec![0; 256]),
            bp_mask: 0xFF_FFFF,
            bank_versions: BankVersions::fresh(),
        }
    }

    /// Monotonic version stamp per shared register bank in snapshot order:
    /// `[cp, xf_pos, xf_norm, xf_post, xf_lights, xf_regs, bp]`.
    #[inline]
    pub fn bank_versions(&self) -> [u64; 7] {
        self.bank_versions.banks
    }

    /// Monotonic version stamp per 64-word quarter within each shared register bank.
    #[inline]
    pub fn quarter_versions(&self) -> &[[u64; 4]; 7] {
        &self.bank_versions.quarters
    }

    pub fn cp(&self, register: u8) -> u32 {
        canonical_cp(register).map_or(0, |r| self.cp[r as usize])
    }

    #[inline]
    pub fn xf(&self, address: u16) -> u32 {
        match address {
            0x0000..=0x0FFF => {
                XfMemory::slot(address).map_or(0, |(bank, index)| self.xf_memory.banks[bank][index])
            }
            0x1000..=0x1012 | 0x1018..=0x1026 | 0x103F..=0x1047 | 0x1050..=0x1057 => {
                self.xf_registers[(address - 0x1000) as usize]
            }
            _ => 0,
        }
    }

    /// Contiguous XF banks used by the vertex transform, in address order:
    /// position, normal, post-transform, lights, then registers from 0x1000.
    #[inline]
    pub fn xf_banks(&self) -> [&[u32]; 5] {
        let [position, normal, post, lights] = &self.xf_memory.banks;
        [position, normal, post, lights, &self.xf_registers]
    }

    /// Contiguous BP register bank (`0x00..=0xFF`).
    #[inline]
    pub fn bp_words(&self) -> &[u32] {
        &self.bp
    }

    /// Pending BP write mask (`0xFE`) applied to the next BP register write.
    #[inline]
    pub fn bp_mask(&self) -> u32 {
        self.bp_mask
    }

    /// Register banks in snapshot order, including the BP write mask as the final word.
    pub fn register_banks(&self) -> [&[u32]; 8] {
        let [position, normal, post, lights, xf] = self.xf_banks();
        [
            &self.cp,
            position,
            normal,
            post,
            lights,
            xf,
            &self.bp,
            std::slice::from_ref(&self.bp_mask),
        ]
    }

    pub fn register_words(&self) -> impl Iterator<Item = u32> + '_ {
        self.register_banks().into_iter().flatten().copied()
    }

    fn shared_register_banks(&self) -> [&Arc<Vec<u32>>; 7] {
        let [position, normal, post, lights] = &self.xf_memory.banks;
        [
            &self.cp,
            position,
            normal,
            post,
            lights,
            &self.xf_registers,
            &self.bp,
        ]
    }

    fn into_shared_register_banks(self) -> [Arc<Vec<u32>>; 7] {
        let Self {
            cp,
            xf_memory:
                XfMemory {
                    banks: [position, normal, post, lights],
                },
            xf_registers,
            bp,
            ..
        } = self;
        [cp, position, normal, post, lights, xf_registers, bp]
    }

    /// Digest each snapshot bank. Cached digests must use the same hash builder.
    pub fn register_bank_hashes(
        &self,
        hasher: &impl BuildHasher,
        cached: Option<(&Self, &[u64; 7])>,
    ) -> [u64; 7] {
        let banks = self.shared_register_banks();
        let cached = cached.map(|(state, hashes)| (state.shared_register_banks(), hashes));
        std::array::from_fn(|index| match &cached {
            Some((previous, hashes)) if Arc::ptr_eq(previous[index], banks[index]) => hashes[index],
            _ => hasher.hash_one(banks[index]),
        })
    }

    /// Changed words between valid states, in register snapshot order.
    pub fn changed_register_words<'a>(
        &'a self,
        before: &'a Self,
    ) -> impl Iterator<Item = (usize, u32)> + 'a {
        let mut offset = 0;
        self.shared_register_banks()
            .into_iter()
            .zip(before.shared_register_banks())
            .flat_map(move |(bank, old)| {
                let start = offset;
                offset += bank.len();
                let words = if Arc::ptr_eq(bank, old) {
                    &[]
                } else {
                    bank.as_slice()
                };
                words.iter().zip(old.iter()).enumerate().filter_map(
                    move |(index, (&word, &previous))| {
                        (word != previous).then_some((start + index, word))
                    },
                )
            })
            .chain(
                (self.bp_mask != before.bp_mask)
                    .then_some((Self::REGISTER_SNAPSHOT_WORDS - 1, self.bp_mask)),
            )
    }

    /// Apply sorted, unique changes in register snapshot order. Reuse the other banks.
    pub fn with_register_changes(&self, changes: &[(usize, u32)]) -> Option<Self> {
        if !self.valid_state() || changes.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
            return None;
        }
        let mut state = self.clone();
        let [position, normal, post, lights] = &mut state.xf_memory.banks;
        let mut remaining = changes;
        let mut start = 0;
        for bank in [
            &mut state.cp,
            position,
            normal,
            post,
            lights,
            &mut state.xf_registers,
            &mut state.bp,
        ] {
            let end = start + bank.len();
            let (updates, rest) =
                remaining.split_at(remaining.partition_point(|&(index, _)| index < end));
            if !updates.is_empty() {
                let words = Arc::make_mut(bank);
                for &(index, word) in updates {
                    words[index - start] = word;
                }
            }
            remaining = rest;
            start = end;
        }
        match remaining {
            [] => (),
            [(at, mask)] if *at == start => state.bp_mask = *mask,
            _ => return None,
        }
        state.bank_versions = BankVersions::fresh();
        state.valid_state().then_some(state)
    }

    /// Apply sorted, unique changes in register snapshot order in place, reusing uniquely
    /// owned register banks without allocation. Leaves `self` unchanged if rejected.
    pub fn apply_register_changes_mut(&mut self, changes: &[(usize, u32)]) -> bool {
        if changes.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
            return false;
        }
        const BP_START: usize = State::REGISTER_SNAPSHOT_WORDS - 257;
        for &(index, word) in changes {
            if index >= Self::REGISTER_SNAPSHOT_WORDS {
                return false;
            }
            if index >= BP_START && word > 0xff_ffff {
                return false;
            }
        }
        let [position, normal, post, lights] = &mut self.xf_memory.banks;
        let mut remaining = changes;
        let mut start = 0;
        let mut touched = 0u8;
        for (bank_idx, bank) in [
            &mut self.cp,
            position,
            normal,
            post,
            lights,
            &mut self.xf_registers,
            &mut self.bp,
        ]
        .into_iter()
        .enumerate()
        {
            let end = start + bank.len();
            let (updates, rest) =
                remaining.split_at(remaining.partition_point(|&(index, _)| index < end));
            if !updates.is_empty() {
                let words = Arc::make_mut(bank);
                for &(index, word) in updates {
                    words[index - start] = word;
                }
                touched |= 1 << bank_idx;
            }
            remaining = rest;
            start = end;
        }
        if let &[(at, mask)] = remaining {
            debug_assert_eq!(at, start);
            self.bp_mask = mask;
        }
        for bank_idx in 0..7 {
            if touched & (1 << bank_idx) != 0 {
                self.bank_versions.bump(bank_idx);
            }
        }
        true
    }

    /// Rebuild a snapshot without expanding the unused address ranges in XF memory.
    pub fn from_register_words(words: &[u32; Self::REGISTER_SNAPSHOT_WORDS]) -> Option<Self> {
        let mut remaining = words.as_slice();
        let mut bank = |count| {
            let (words, rest) = remaining.split_at(count);
            remaining = rest;
            Arc::new(words.to_vec())
        };
        let cp = bank(256);
        let xf_memory = XfMemory {
            banks: XF_BANKS.map(|(_, count)| bank(usize::from(count))),
        };
        let xf_registers = bank(0x58);
        let bp = bank(256);
        let state = Self {
            cp,
            xf_memory,
            xf_registers,
            bp,
            bp_mask: remaining[0],
            bank_versions: BankVersions::fresh(),
        };
        state.valid_state().then_some(state)
    }

    /// Drop a snapshot the caller has finished with. Banks nothing else shares are kept for
    /// this thread's next copies of shared banks; the contents a later state sees are the same.
    pub fn recycle(self) {
        let banks = self.into_shared_register_banks();
        let _ = SPARE_BANKS.try_with(|spare| {
            let spare = &mut *spare.borrow_mut();
            for (index, bank) in banks.into_iter().enumerate() {
                if Arc::strong_count(&bank) == 1 && spare.banks[index].len() < SPARE_BANK_LIMIT {
                    spare.banks[index].push(bank);
                    spare.statistics.recycled += 1;
                }
            }
        });
    }

    pub fn bp(&self, register: u8) -> u32 {
        if register == 0xFE {
            self.bp_mask
        } else {
            self.bp[register as usize]
        }
    }

    pub fn valid_state(&self) -> bool {
        self.cp.len() == 256
            && self.xf_memory.valid()
            && self.xf_registers.len() == 0x58
            && self.bp.len() == 256
            && self.bp_mask <= 0xff_ffff
            && self.bp.iter().all(|&word| word <= 0xff_ffff)
    }

    fn write_cp(&mut self, register: u8, value: u32) -> Option<u8> {
        let register = canonical_cp(register)?;
        let value = match register {
            0xB0..=0xBF => value & 0xFF,
            _ => value,
        };
        let changed = self.cp[register as usize] != value;
        if changed {
            bank_mut(&mut self.cp, 0)[register as usize] = value;
            self.bank_versions.bump_word(0, register as usize);
        }
        changed.then_some(register)
    }

    fn write_xf_words(&mut self, first: u16, words: &[[u8; 4]]) {
        if let Some((bank, index)) = XfMemory::slot(first) {
            let bank_vec = &mut self.xf_memory.banks[bank];
            let end = index + words.len();
            if end <= bank_vec.len() {
                let changed = if let Some(current) = Arc::get_mut(bank_vec) {
                    // No draw shares the bank: compare and write in one pass.
                    let mut changed = None;
                    for (i, (target, &word)) in
                        current[index..end].iter_mut().zip(words).enumerate()
                    {
                        let word = u32::from_be_bytes(word);
                        if *target != word {
                            *target = word;
                            changed = Some((changed.map_or(i, |(first, _)| first), i));
                        }
                    }
                    changed
                } else {
                    // A draw shares this bank. Keep it shared for identical loads
                    // and clone only once for a load that changes several words.
                    let current = &bank_vec[index..end];
                    let differs = |(&old, &new): (&u32, &[u8; 4])| old != u32::from_be_bytes(new);
                    let first = current.iter().zip(words).position(differs);
                    let last = current.iter().zip(words).rposition(differs);
                    let changed = first.zip(last);
                    if let Some((first, last)) = changed {
                        for (target, &word) in bank_mut(bank_vec, 1 + bank)
                            [index + first..=index + last]
                            .iter_mut()
                            .zip(&words[first..=last])
                        {
                            *target = u32::from_be_bytes(word);
                        }
                    }
                    changed
                };
                if let Some((first, last)) = changed {
                    self.bank_versions
                        .bump_range(1 + bank, index + first, index + last + 1);
                }
                return;
            }
        }
        // A load can cross bank edges or register holes. The individual writes
        // preserve the address checks for those spans.
        for (i, &word) in words.iter().enumerate() {
            if let Some(address) = first.checked_add(i as u16) {
                self.write_xf(address, u32::from_be_bytes(word));
            }
        }
    }

    fn write_xf(&mut self, address: u16, value: u32) {
        let (bank, index) = match address {
            0x0000..=0x0FFF => match XfMemory::slot(address) {
                Some(slot) => slot,
                None => return,
            },
            0x1000..=0x1012 | 0x1018..=0x1026 | 0x103F..=0x1047 | 0x1050..=0x1057 => {
                (XF_BANKS.len(), usize::from(address - 0x1000))
            }
            _ => return,
        };
        let words = match self.xf_memory.banks.get_mut(bank) {
            Some(words) => words,
            None => &mut self.xf_registers,
        };
        if words[index] != value {
            bank_mut(words, 1 + bank)[index] = value;
            self.bank_versions.bump_word(1 + bank, index);
        }
    }

    fn write_bp(&mut self, register: u8, value: u32) -> u32 {
        let value = value & 0xFF_FFFF;
        if register == 0xFE {
            self.bp_mask = value;
            return value;
        }
        let old = self.bp[register as usize];
        let new = (old & !self.bp_mask) | (value & self.bp_mask);
        if new != old {
            bank_mut(&mut self.bp, 6)[register as usize] = new;
            self.bank_versions.bump_word(6, register as usize);
        }
        self.bp_mask = 0xFF_FFFF;
        new
    }
}

// Where each shared bank starts in register snapshot order; the BP write mask follows the last.
const BANK_STARTS: [usize; 8] = {
    let lengths = [
        256,
        XF_BANKS[0].1 as usize,
        XF_BANKS[1].1 as usize,
        XF_BANKS[2].1 as usize,
        XF_BANKS[3].1 as usize,
        0x58,
        256,
    ];
    let mut starts = [0; 8];
    let mut i = 0;
    while i < 7 {
        starts[i + 1] = starts[i] + lengths[i];
        i += 1;
    }
    starts
};

/// The register words a consumer was last given, so that a later state goes to it as only
/// the words that changed since ([`State::apply_register_delta`]). It compares only the
/// 64-word quarters whose stamps moved, against its own copy of the words: it shares no bank
/// with the states it reads, so their later writes never copy a bank for it.
#[derive(Clone, Debug)]
pub struct RegisterMirror {
    versions: BankVersions,
    bp_mask: u32,
    words: Box<[u32]>,
}

/// How many states a [`RegisterMirror`] turned into changed words, and how many words.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeltaStatistics {
    /// States that changed at least one word.
    pub deltas: u64,
    /// Words those states changed.
    pub words: u64,
    /// 64-word quarters compared because their stamps moved.
    pub quarters: u64,
}

impl RegisterMirror {
    /// A mirror of `state`'s registers.
    pub fn new(state: &State) -> Self {
        let words = state
            .shared_register_banks()
            .into_iter()
            .flat_map(|bank| bank.iter());
        Self {
            versions: state.bank_versions,
            bp_mask: state.bp_mask,
            words: words.copied().collect(),
        }
    }

    /// Whether `state` carries the stamps the mirror last recorded, and so the same words.
    #[inline]
    pub fn same(&self, state: &State) -> bool {
        self.versions.banks == state.bank_versions.banks && self.bp_mask == state.bp_mask
    }

    /// Append the words of `state` that differ from the mirror to `changes` as
    /// `(snapshot index, word)` in register snapshot order, and take them into the mirror.
    pub fn record_changes(
        &mut self,
        state: &State,
        changes: &mut Vec<(u16, u32)>,
        statistics: &mut DeltaStatistics,
    ) {
        let before = changes.len();
        for (index, bank) in state.shared_register_banks().into_iter().enumerate() {
            if self.versions.banks[index] == state.bank_versions.banks[index] {
                continue;
            }
            let start = BANK_STARTS[index];
            let mirror = &mut self.words[start..start + bank.len()];
            let quarters = &mut self.versions.quarters[index];
            for (quarter, (&stamp, seen)) in state.bank_versions.quarters[index]
                .iter()
                .zip(quarters.iter_mut())
                .enumerate()
            {
                let first = quarter * 64;
                if stamp == *seen || first >= bank.len() {
                    continue;
                }
                *seen = stamp;
                statistics.quarters += 1;
                let last = (first + 64).min(bank.len());
                changed_words(
                    &bank[first..last],
                    &mut mirror[first..last],
                    start + first,
                    changes,
                );
            }
            self.versions.banks[index] = state.bank_versions.banks[index];
        }
        if self.bp_mask != state.bp_mask {
            self.bp_mask = state.bp_mask;
            changes.push((BANK_STARTS[7] as u16, state.bp_mask));
        }
        let added = changes.len() - before;
        if added != 0 {
            statistics.deltas += 1;
            statistics.words += added as u64;
        }
    }
}

/// Append the words of `words` that differ from `seen` with their snapshot index, copying them
/// into `seen`. Runs of eight words are compared at once.
#[inline]
fn changed_words(words: &[u32], seen: &mut [u32], start: usize, changes: &mut Vec<(u16, u32)>) {
    let (runs, tail) = words.as_chunks::<8>();
    let (seen_runs, seen_tail) = seen.as_chunks_mut::<8>();
    let mut push = |index: usize, word: u32, seen: &mut u32| {
        if word != *seen {
            *seen = word;
            changes.push(((start + index) as u16, word));
        }
    };
    for (run_index, (run, seen)) in runs.iter().zip(seen_runs).enumerate() {
        if run != seen {
            for (offset, (&word, seen)) in run.iter().zip(seen).enumerate() {
                push(run_index * 8 + offset, word, seen);
            }
        }
    }
    let base = runs.len() * 8;
    for (offset, (&word, seen)) in tail.iter().zip(seen_tail).enumerate() {
        push(base + offset, word, seen);
    }
}

impl State {
    /// Apply `(snapshot index, word)` changes from [`RegisterMirror::record_changes`] in place.
    /// A bank another state still shares is copied first. Each changed bank and quarter takes
    /// a new stamp. Rejects, leaving `self` unchanged, changes out of order or out of range and
    /// BP words wider than 24 bits.
    pub fn apply_register_delta(&mut self, changes: &[(u16, u32)]) -> bool {
        let mut previous = None;
        for &(index, word) in changes {
            let index = usize::from(index);
            if previous.is_some_and(|previous| previous >= index)
                || index >= Self::REGISTER_SNAPSHOT_WORDS
                || (index >= BANK_STARTS[6] && word > 0xff_ffff)
            {
                return false;
            }
            previous = Some(index);
        }
        let stamp = next_bank_version();
        let versions = &mut self.bank_versions;
        let [position, normal, post, lights] = &mut self.xf_memory.banks;
        let mut remaining = changes;
        for (index, bank) in [
            &mut self.cp,
            position,
            normal,
            post,
            lights,
            &mut self.xf_registers,
            &mut self.bp,
        ]
        .into_iter()
        .enumerate()
        {
            let (start, end) = (BANK_STARTS[index], BANK_STARTS[index + 1]);
            let (updates, rest) =
                remaining.split_at(remaining.partition_point(|&(at, _)| usize::from(at) < end));
            remaining = rest;
            if updates.is_empty() {
                continue;
            }
            let words = bank_mut(bank, index);
            for &(at, word) in updates {
                let at = usize::from(at) - start;
                words[at] = word;
                versions.quarters[index][at >> 6] = stamp;
            }
            versions.banks[index] = stamp;
        }
        if let &[(_, mask)] = remaining {
            self.bp_mask = mask;
        }
        true
    }
}

fn canonical_cp(register: u8) -> Option<u8> {
    match register {
        0x30..=0x3F => Some(0x30),
        0x40..=0x4F => Some(0x40),
        0x50..=0x57 => Some(0x50),
        0x60..=0x67 => Some(0x60),
        0x70..=0x77 | 0x80..=0x87 | 0x90..=0x97 | 0xA0..=0xAF | 0xB0..=0xBF => Some(register),
        _ => None,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Pending {
    bytes: Vec<u8>,
    expected: usize,
}

impl Pending {
    fn next<'a, 'input: 'a>(
        &'a mut self,
        input: &mut &'input [u8],
        layout_size: impl FnOnce(u8) -> usize,
    ) -> Option<&'a [u8]> {
        if self.bytes.is_empty() {
            let len = if input.first() == Some(&0) {
                input
                    .iter()
                    .position(|&byte| byte != 0)
                    .unwrap_or(input.len())
            } else {
                command_len(input, layout_size)?
            };
            if let Some((command, rest)) = input.split_at_checked(len) {
                *input = rest;
                return Some(command);
            }
            self.expected = len;
            self.bytes.extend_from_slice(input);
            *input = &[];
            return None;
        }

        let header = header_len(self.bytes[0]);
        if self.bytes.len() < header {
            self.append(input, header);
            self.expected = command_len(&self.bytes, layout_size)
                .expect("pending command has at least its opcode");
        }
        self.append(input, self.expected);
        (self.bytes.len() == self.expected).then_some(self.bytes.as_slice())
    }

    fn append(&mut self, input: &mut &[u8], target: usize) {
        let (piece, rest) = input.split_at((target - self.bytes.len()).min(input.len()));
        self.bytes.extend_from_slice(piece);
        *input = rest;
    }

    fn clear(&mut self) {
        self.bytes.clear();
        self.expected = 0;
    }
}

fn header_len(opcode: u8) -> usize {
    match opcode {
        0x08 => 6,
        0x10 | 0x20 | 0x28 | 0x30 | 0x38 | 0x61 => 5,
        0x40 => 9,
        0x80..=0xBF => 3,
        _ => 1,
    }
}

fn command_len(bytes: &[u8], layout_size: impl FnOnce(u8) -> usize) -> Option<usize> {
    let &opcode = bytes.first()?;
    let header = header_len(opcode);
    Some(match opcode {
        0x80..=0xBF if bytes.len() >= header => {
            header + usize::from(read_u16(&bytes[1..])) * layout_size(opcode & 7)
        }
        0x10 if bytes.len() >= header => header + 4 * (usize::from(bytes[2] & 0x0F) + 1),
        _ => header,
    })
}

const LIST_CHUNK_BYTES: usize = 4096;
const MAX_CACHED_LIST_BYTES: u32 = 64 * 1024;
const LIST_GENERATION_ENTRIES: usize = 4096;
const LIST_GENERATION_BYTES: usize = 4 * 1024 * 1024;

/// What the draw command `opcode` draws.
fn primitive(opcode: u8) -> Primitive {
    match opcode & 0xF8 {
        0x80 | 0x88 => Primitive::Quads,
        0x90 => Primitive::Triangles,
        0x98 => Primitive::TriangleStrip,
        0xA0 => Primitive::TriangleFan,
        0xA8 => Primitive::Lines,
        0xB0 => Primitive::LineStrip,
        _ => Primitive::Points,
    }
}

/// A display list as last parsed. It lives in the cache table itself, so a call checks its
/// formats and finds its contents without first loading a separate allocation.
#[derive(Debug)]
struct CachedList {
    vcd: [u32; 2],
    vat: [[u32; 3]; 8],
    used_formats: u8,
    contents: ListContents,
}

/// A cached list's bytes and the end of each command in them. A call moves them out of the
/// table while the list's commands run.
#[derive(Debug, Default)]
struct ListContents {
    bytes: Vec<u8>,
    ends: Vec<u32>,
    /// Lazy memo of `(command_index, array) -> (min, max)` vertex index bounds for
    /// indexed draws in this cached list. Cleared whenever list bytes or formats change.
    array_bounds: RefCell<Vec<(u32, u8, u16, u16)>>,
    runs: Runs,
}

/// The runs of draws found in a list so far, in order. They hold while its bytes do.
#[derive(Debug, Default)]
struct Runs {
    runs: Vec<Run>,
    /// The vertex data of their draws, without the headers.
    bytes: Vec<u8>,
    /// How many vertices each of their draws has.
    counts: Vec<u16>,
    /// What the sink keeps of each run.
    kept: Vec<KeptRun>,
    /// Every command before this one that is not in a run has to be executed on its own.
    searched: usize,
}

/// One entry of [`Runs`].
#[derive(Clone, Copy, Debug)]
struct Run {
    /// The index of its first command, and how many commands there are.
    first: usize,
    commands: usize,
    vertices: usize,
    /// Where its part of [`Runs::bytes`] and [`Runs::counts`] begins.
    bytes: usize,
    counts: usize,
}

/// What a sink keeps of a run ([`Sink::draw_new_run`]), and when that is still its vertices: the
/// arrays are where they were, and nothing wrote to the parts of them it reads.
#[derive(Clone, Debug, Default)]
struct KeptRun {
    id: Option<u64>,
    stamp: u64,
    ranges: Vec<(u32, u32)>,
    /// The base and stride of each array.
    arrays: Vec<[u32; 2]>,
    /// How many times in a row its arrays were written to before it was drawn again.
    misses: u8,
}

impl KeptRun {
    /// Vertices written anew this often are not worth following.
    const MAX_MISSES: u8 = 4;
}

/// A draw on its own is worth keeping from this many vertices.
const MIN_LONE_VERTICES: usize = 12;

/// More vertices than this go in another run, so a record stays small.
const MAX_RUN_VERTICES: usize = 8192;

impl Runs {
    fn clear(&mut self) {
        self.runs.clear();
        self.bytes.clear();
        self.counts.clear();
        self.kept.clear();
        self.searched = 0;
    }

    /// The bytes and counts of the run at `index`, and what is kept of it.
    fn parts(&mut self, index: usize) -> (Run, &[u8], &[u16], &mut KeptRun) {
        let run = self.runs[index];
        let (bytes, counts) = match self.runs.get(index + 1) {
            Some(next) => (next.bytes, next.counts),
            None => (self.bytes.len(), self.counts.len()),
        };
        (
            run,
            &self.bytes[run.bytes..bytes],
            &self.counts[run.counts..counts],
            &mut self.kept[index],
        )
    }
}

impl ListContents {
    /// Look for a run that begins with the command at index `first` and byte `start`, and keep
    /// it. Its commands are draws with the same opcode that have vertices and end by byte
    /// `limit`. A list is checked in chunks, so `limit` is the same each time. With `lone`, a
    /// single draw of some size makes a run.
    fn find_run(&mut self, first: usize, start: usize, limit: usize, lone: bool) {
        self.runs.searched = first + 1;
        let opcode = self.bytes[start];
        if !matches!(opcode, 0x80..=0xBF) {
            return;
        }
        let (bytes, counts) = (self.runs.bytes.len(), self.runs.counts.len());
        let (mut at, mut vertices) = (start, 0);
        for &end in &self.ends[first..] {
            let end = end as usize;
            if end > limit || self.bytes[at] != opcode {
                break;
            }
            let count = read_u16(&self.bytes[at + 1..]);
            if count == 0 || vertices + usize::from(count) > MAX_RUN_VERTICES {
                break;
            }
            vertices += usize::from(count);
            self.runs.counts.push(count);
            self.runs.bytes.extend_from_slice(&self.bytes[at + 3..end]);
            at = end;
        }
        let commands = self.runs.counts.len() - counts;
        if commands < 2 && !(lone && vertices >= MIN_LONE_VERTICES) {
            self.runs.bytes.truncate(bytes);
            self.runs.counts.truncate(counts);
            return;
        }
        self.runs.searched = first + commands;
        self.runs.kept.push(KeptRun::default());
        self.runs.runs.push(Run {
            first,
            commands,
            vertices,
            bytes,
            counts,
        });
    }

    fn heap_bytes(&self) -> usize {
        self.bytes.capacity()
            + self.ends.capacity() * size_of::<u32>()
            + self.array_bounds.borrow().capacity() * size_of::<(u32, u8, u16, u16)>()
            + self.runs.runs.capacity() * size_of::<Run>()
            + self.runs.bytes.capacity()
            + self.runs.counts.capacity() * size_of::<u16>()
            + self.runs.kept.capacity() * size_of::<KeptRun>()
            + self
                .runs
                .kept
                .iter()
                .map(|kept| {
                    kept.ranges.capacity() * size_of::<(u32, u32)>()
                        + kept.arrays.capacity() * size_of::<[u32; 2]>()
                })
                .sum::<usize>()
    }

    /// The vertex formats the draws in the first `parsed` bytes use.
    fn used_formats(&self, parsed: usize) -> u8 {
        let mut used = 0;
        let mut start = 0;
        for &end in &self.ends {
            let opcode = self.bytes[start];
            if matches!(opcode, 0x80..=0xBF) {
                used |= 1 << (opcode & 7);
            }
            start = end as usize;
        }
        // A different VAT can make a formerly truncated draw fit in the list.
        if let Some(opcode @ 0x80..=0xBF) = self.bytes.get(parsed) {
            used |= 1 << (opcode & 7);
        }
        used
    }
}

impl CachedList {
    fn new(state: &State) -> Self {
        Self {
            vcd: vcd(state),
            vat: std::array::from_fn(|format| vat(state, format as u8)),
            used_formats: 0,
            contents: ListContents::default(),
        }
    }

    fn reset(&mut self, state: &State) {
        self.vcd = vcd(state);
        self.vat = std::array::from_fn(|format| vat(state, format as u8));
        self.contents.bytes.clear();
        self.contents.ends.clear();
        self.contents.array_bounds.borrow_mut().clear();
        self.contents.runs.clear();
    }

    fn refresh_formats(&mut self, state: &State) -> bool {
        if self.vcd != vcd(state) {
            return false;
        }
        let current = std::array::from_fn(|format| vat(state, format as u8));
        for (format, &words) in current.iter().enumerate() {
            if self.used_formats & (1 << format) != 0 && self.vat[format] != words {
                return false;
            }
        }
        // A changed chunk can introduce draws using previously unused formats.
        self.vat = current;
        true
    }
}

fn vcd(state: &State) -> [u32; 2] {
    [state.cp(0x50), state.cp(0x60)]
}

fn vat(state: &State, format: u8) -> [u32; 3] {
    [
        state.cp(0x70 + format),
        state.cp(0x80 + format),
        state.cp(0x90 + format),
    ]
}

/// Hashes a display list's address and length. The keys are guest addresses, not input an
/// attacker controls on the host, so one multiply per word mixes them well enough.
#[derive(Default)]
struct ListKeyHasher(u64);

impl Hasher for ListKeyHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u32(u32::from(byte));
        }
    }

    #[inline]
    fn write_u32(&mut self, word: u32) {
        self.0 = (self.0.rotate_left(26) ^ u64::from(word)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

/// How this thread's decoders found display lists in their caches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListStatistics {
    /// Calls that found their list in the cache's current generation and ran it in place.
    pub found: u64,
    /// Calls that found their list in the previous generation and moved it to the current.
    pub promoted: u64,
    /// Lists added to the cache.
    pub inserted: u64,
}

thread_local! {
    static LIST_STATISTICS: Cell<ListStatistics> = const {
        Cell::new(ListStatistics {
            found: 0,
            promoted: 0,
            inserted: 0,
        })
    };
}

impl ListStatistics {
    /// The counts for the calling thread.
    pub fn current() -> Self {
        LIST_STATISTICS.try_with(Cell::get).unwrap_or_default()
    }

    fn count(update: impl FnOnce(&mut Self)) {
        let _ = LIST_STATISTICS.try_with(|cell| {
            let mut statistics = cell.get();
            update(&mut statistics);
            cell.set(statistics);
        });
    }
}

/// Cached lists by address and length. `bytes` counts the contents in the table, not those
/// a running call has moved out.
#[derive(Debug, Default)]
struct ListGeneration {
    entries: HashMap<(u32, u32), CachedList, BuildHasherDefault<ListKeyHasher>>,
    bytes: usize,
}

#[derive(Debug, Default)]
struct ListCache {
    current: ListGeneration,
    previous: ListGeneration,
}

impl ListCache {
    /// The cached list for `key`, moved into the current generation if it was in the
    /// previous one.
    fn find(&mut self, key: (u32, u32)) -> Option<&mut CachedList> {
        match self.current.entries.entry(key) {
            Entry::Occupied(entry) => {
                ListStatistics::count(|statistics| statistics.found += 1);
                Some(entry.into_mut())
            }
            Entry::Vacant(entry) => {
                // The current generation can pass its limits by the lists moved into it;
                // the next new list rotates the generations.
                let list = self.previous.entries.remove(&key)?;
                let bytes = list.contents.heap_bytes();
                self.previous.bytes -= bytes;
                self.current.bytes += bytes;
                ListStatistics::count(|statistics| statistics.promoted += 1);
                Some(entry.insert(list))
            }
        }
    }

    /// Put back the contents a call moved out of the list [`Self::find`] gave, with the formats of the
    /// draws in them when they were parsed again.
    fn put_back(&mut self, key: (u32, u32), contents: ListContents, used_formats: Option<u8>) {
        if let Some(list) = self.current.entries.get_mut(&key) {
            self.current.bytes += contents.heap_bytes();
            list.contents = contents;
            if let Some(used) = used_formats {
                list.used_formats = used;
            }
        }
    }

    /// Drop the list for `key`, whose contents a call has moved out.
    fn forget(&mut self, key: (u32, u32)) {
        self.current.entries.remove(&key);
    }

    fn insert(&mut self, key: (u32, u32), list: CachedList) {
        let bytes = list.contents.heap_bytes();
        if bytes > LIST_GENERATION_BYTES {
            return;
        }
        if self.current.entries.len() >= LIST_GENERATION_ENTRIES
            || self.current.bytes + bytes > LIST_GENERATION_BYTES
        {
            // The next call to a list promotes it into the current generation.
            // Rotating keeps hot lists without shifting an access-order queue.
            std::mem::swap(&mut self.current, &mut self.previous);
            self.current.entries.clear();
            self.current.bytes = 0;
        }
        ListStatistics::count(|statistics| statistics.inserted += 1);
        self.current.bytes += bytes;
        self.current.entries.insert(key, list);
    }
}

#[derive(Debug)]
struct ListScratch {
    chunk: [u8; LIST_CHUNK_BYTES],
    pending: Pending,
}

impl ListScratch {
    fn new() -> Self {
        Self {
            chunk: [0; LIST_CHUNK_BYTES],
            pending: Pending::default(),
        }
    }
}

/// Streaming GX decoder. Saved state includes partial FIFO commands (spec 02b part 2b).
#[derive(Debug, Serialize, Deserialize)]
pub struct Decoder {
    state: State,
    counts: Counts,
    position: u64,
    pending: Pending,
    #[serde(skip)]
    layouts: [Option<Layout>; 8],
    #[serde(skip)]
    lists: ListCache,
    #[serde(skip)]
    list_scratch: Option<Box<ListScratch>>,
    #[serde(skip)]
    gather_scratch: Vec<u8>,
    #[serde(skip)]
    trace_commands: bool,
}

impl Clone for Decoder {
    // Cloning preserves the same guest state as serialization.
    fn clone(&self) -> Self {
        Self {
            state: self.state.clone(),
            counts: self.counts,
            position: self.position,
            pending: self.pending.clone(),
            layouts: [None; 8],
            lists: ListCache::default(),
            list_scratch: None,
            gather_scratch: Vec::new(),
            trace_commands: self.trace_commands,
        }
    }
}

impl PartialEq for Decoder {
    fn eq(&self, other: &Self) -> bool {
        self.state == other.state
            && self.counts == other.counts
            && self.position == other.position
            && self.pending == other.pending
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub fn new() -> Self {
        Self {
            state: State::new(),
            counts: Counts::default(),
            position: 0,
            pending: Pending::default(),
            layouts: [None; 8],
            lists: ListCache::default(),
            list_scratch: None,
            gather_scratch: Vec::new(),
            trace_commands: false,
        }
    }

    /// Report each command to `Sink::command` before it executes.
    pub fn set_trace_commands(&mut self, trace: bool) {
        self.trace_commands = trace;
    }

    /// Stream offset of the first byte of the next command, counted over all bytes fed.
    /// Bytes of an incomplete command (`pending`) follow it.
    pub fn position(&self) -> u64 {
        self.position
    }

    /// Consumes a contiguous FIFO span, saving any incomplete command for the next span.
    pub fn feed(&mut self, mut bytes: &[u8], memory: &dyn Memory, sink: &mut dyn Sink) {
        let mut pending = std::mem::take(&mut self.pending);
        while let Some(command) = pending.next(&mut bytes, |format| self.vertex_size(format)) {
            let position = self.position;
            self.position = self.position.saturating_add(command.len() as u64);
            self.execute(command, position, false, None, memory, sink);
            pending.clear();
        }
        self.pending = pending;
    }

    fn vertex_size(&mut self, format: u8) -> usize {
        Layout::cached(&mut self.layouts, &self.state, format).size
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn counts(&self) -> Counts {
        self.counts
    }

    pub fn valid_state(&self) -> bool {
        let state = &self.state;
        if !state.valid_state() {
            return false;
        }
        let bytes = &self.pending.bytes;
        match command_len(bytes, |format| Layout::new(state, format).size) {
            Some(len) => self.pending.expected == len && bytes.len() < len,
            None => self.pending.expected == 0,
        }
    }

    pub fn pending(&self) -> usize {
        self.pending.bytes.len()
    }

    fn problem(&mut self, sink: &mut dyn Sink, problem: Problem) {
        self.counts.errors += 1;
        sink.problem(problem);
    }

    /// Run one command. Register loads, most of the stream, run here in the caller's loop;
    /// the other commands go to [`Self::execute_other`], which sets up their larger frame.
    #[inline(always)]
    fn execute(
        &mut self,
        command: &[u8],
        position: u64,
        in_list: bool,
        bounds: Option<ListBounds<'_>>,
        memory: &dyn Memory,
        sink: &mut dyn Sink,
    ) {
        if self.trace_commands {
            sink.command(command, position, in_list);
        }
        match command[0] {
            0x00 => self.counts.nops += command.len() as u64,
            0x08 => self.load_cp(command, memory),
            0x10 => {
                self.counts.xf_loads += 1;
                let first = read_u16(&command[3..]);
                let (words, _) = command[5..].as_chunks::<4>();
                self.state.write_xf_words(first, words);
            }
            0x61 => {
                self.counts.bp_loads += 1;
                let register = command[1];
                let value = read_u32(&command[1..]) & 0xFF_FFFF;
                let value = self.state.write_bp(register, value);
                sink.bp_write(&self.state, register, value);
            }
            _ => self.execute_other(command, position, in_list, bounds, memory, sink),
        }
    }

    #[inline]
    fn load_cp(&mut self, command: &[u8], memory: &dyn Memory) {
        self.counts.cp_loads += 1;
        let register = command[1];
        let mut value = read_u32(&command[2..]);
        if matches!(register, 0xA0..=0xAF) {
            value &= memory.main_address_mask();
        }
        match self.state.write_cp(register, value) {
            Some(0x50 | 0x60) => self.layouts.fill(None),
            Some(register @ (0x70..=0x77 | 0x80..=0x87 | 0x90..=0x97)) => {
                self.layouts[usize::from(register & 7)] = None;
            }
            _ => {}
        }
    }

    #[inline(never)]
    fn execute_other(
        &mut self,
        command: &[u8],
        position: u64,
        in_list: bool,
        bounds: Option<ListBounds<'_>>,
        memory: &dyn Memory,
        sink: &mut dyn Sink,
    ) {
        match command[0] {
            opcode @ (0x20 | 0x28 | 0x30 | 0x38) => {
                let unit = (opcode - 0x20) / 8;
                let index = u32::from(read_u16(&command[1..]));
                let info = read_u16(&command[3..]);
                self.indexed_xf(unit, index, info, memory, sink);
            }
            0x40 => {
                let address = read_u32(&command[1..]) & memory.main_address_mask() & !31;
                if in_list {
                    self.problem(sink, Problem::NestedDisplayList { address });
                } else {
                    let length = read_u32(&command[5..]) & !31;
                    self.counts.display_lists += 1;
                    sink.display_list(address, length);
                    self.display_list(address, length, memory, sink);
                }
            }
            0x00 | 0x08 | 0x10 | 0x61 => unreachable!("execute runs register loads"),
            0x44 => self.counts.ignored_44 += 1,
            0x48 => self.counts.cache_invalidates += 1,
            opcode @ 0x80..=0xBF => {
                self.draw(
                    primitive(opcode),
                    opcode & 7,
                    usize::from(read_u16(&command[1..])),
                    &command[3..],
                    bounds,
                    memory,
                    sink,
                );
            }
            byte => self.problem(sink, Problem::UnknownCommand { byte, position }),
        }
    }

    fn indexed_xf(
        &mut self,
        unit: u8,
        index: u32,
        info: u16,
        memory: &dyn Memory,
        sink: &mut dyn Sink,
    ) {
        self.counts.indexed_xf_loads += 1;
        let count = ((info >> 12) as usize & 0x0F) + 1;
        let first = info & 0x0FFF;
        let base = self.state.cp(0xAC + unit);
        let address = base.wrapping_add(index.wrapping_mul(self.state.cp(0xBC + unit)));
        let mut bytes = [0; 64];
        let length = count * 4;
        if !memory.read(address, &mut bytes[..length]) {
            bytes[..length].fill(0);
            self.problem(
                sink,
                Problem::UnreadableMemory {
                    address,
                    length: length as u32,
                },
            );
        }
        self.state
            .write_xf_words(first, bytes[..length].as_chunks::<4>().0);
    }

    #[inline(never)]
    fn display_list(
        &mut self,
        address: u32,
        length: u32,
        memory: &dyn Memory,
        sink: &mut dyn Sink,
    ) {
        if length == 0 {
            return;
        }
        let mut scratch = self
            .list_scratch
            .take()
            .unwrap_or_else(|| Box::new(ListScratch::new()));
        self.replay_list(address, length, memory, sink, &mut scratch);
        scratch.pending.clear();
        // A long or truncated draw can grow beyond the size of the cache.
        if scratch.pending.bytes.capacity() > MAX_CACHED_LIST_BYTES as usize {
            scratch.pending = Pending::default();
        }
        self.list_scratch = Some(scratch);
    }

    fn replay_list(
        &mut self,
        address: u32,
        length: u32,
        memory: &dyn Memory,
        sink: &mut dyn Sink,
        scratch: &mut ListScratch,
    ) {
        let key = (address, length);
        let mut replaying = false;
        // The formats of a list first seen in this call, added to the cache at its end.
        let mut fresh = None;
        let mut entry = None;
        if let Some(list) = self.lists.find(key) {
            replaying = list.refresh_formats(&self.state);
            if !replaying {
                list.reset(&self.state);
            }
            let contents = std::mem::take(&mut list.contents);
            // `find` leaves the list in the current generation.
            self.lists.current.bytes -= contents.heap_bytes();
            entry = Some(contents);
        } else if length <= MAX_CACHED_LIST_BYTES {
            fresh = Some(CachedList::new(&self.state));
            entry = Some(ListContents {
                bytes: Vec::with_capacity(length as usize),
                ends: Vec::new(),
                array_bounds: RefCell::new(Vec::new()),
                runs: Runs::default(),
            });
        }
        let ListScratch { chunk, pending } = scratch;
        let mut offset = 0;
        let mut parsed = 0;
        let mut next_command = 0;
        let bounds_cursor = Cell::new(0usize);
        let merges = !self.trace_commands && sink.borrows_direct_vertices();
        let keeps = merges && sink.keeps_runs();
        let mut next_run = 0;
        while offset < length as usize {
            let size = (length as usize - offset).min(chunk.len());
            let at = address.wrapping_add(offset as u32);
            let bytes = &mut chunk[..size];
            let end = offset + size;
            // Earlier commands can write RAM before this chunk is read. Verify only
            // the current snapshot and execute its commands before reading again.
            let cached = entry.as_ref().filter(|_| replaying);
            let changed = match cached.and_then(|list| list.bytes.get(offset..end)) {
                Some(snapshot) => memory.read_changed(at, bytes, snapshot),
                None => memory.read(at, bytes).then_some(true),
            };
            let Some(changed) = changed else {
                if fresh.is_none() && entry.is_some() {
                    self.lists.forget(key);
                }
                self.problem(
                    sink,
                    Problem::UnreadableMemory {
                        address: at,
                        length: size as u32,
                    },
                );
                return;
            };
            if let Some(list) = &mut entry {
                if !changed {
                    while let Some(command_end) = list
                        .ends
                        .get(next_command)
                        .map(|&end| end as usize)
                        .filter(|&command_end| command_end <= end)
                    {
                        if merges {
                            if next_command >= list.runs.searched {
                                list.find_run(next_command, parsed, end, keeps);
                            }
                            if let Some(&run) = list.runs.runs.get(next_run)
                                && run.first == next_command
                            {
                                next_run += 1;
                                let opcode = list.bytes[parsed];
                                let index = next_run - 1;
                                if self.draw_run(list, index, opcode, keeps, memory, sink) {
                                    next_command += run.commands;
                                    parsed = list.ends[next_command - 1] as usize;
                                    continue;
                                }
                            }
                        }
                        self.execute(
                            &list.bytes[parsed..command_end],
                            self.position,
                            true,
                            Some((&list.array_bounds, &bounds_cursor, next_command as u32)),
                            memory,
                            sink,
                        );
                        parsed = command_end;
                        next_command += 1;
                    }
                    offset = end;
                    continue;
                }
                if replaying {
                    // Resume a command split at the read boundary from the verified prefix.
                    pending.bytes.extend_from_slice(&list.bytes[parsed..offset]);
                    pending.expected =
                        command_len(&pending.bytes, |format| self.vertex_size(format)).unwrap_or(0);
                    list.bytes.truncate(offset);
                    list.ends.truncate(next_command);
                    list.array_bounds.borrow_mut().clear();
                    list.runs.clear();
                    bounds_cursor.set(0);
                    replaying = false;
                }
                list.bytes.extend_from_slice(bytes);
            }

            let mut input = &*bytes;
            while let Some(command) = pending.next(&mut input, |format| self.vertex_size(format)) {
                parsed = end - input.len();
                let cmd_bounds = if let Some(list) = &mut entry {
                    let cmd_idx = list.ends.len() as u32;
                    list.ends.push(parsed as u32);
                    Some((&list.array_bounds, &bounds_cursor, cmd_idx))
                } else {
                    None
                };
                self.execute(command, self.position, true, cmd_bounds, memory, sink);
                pending.clear();
            }
            offset = end;
        }
        if parsed != length as usize {
            self.problem(sink, Problem::TruncatedDisplayList { address });
        }
        if let Some(contents) = entry {
            let used_formats = (!replaying).then(|| contents.used_formats(parsed));
            if let Some(mut list) = fresh {
                list.used_formats = used_formats.unwrap_or(0);
                list.contents = contents;
                self.lists.insert(key, list);
            } else {
                self.lists.put_back(key, contents, used_formats);
            }
        }
    }

    /// Draw run number `index` of `list`, of draws with `opcode`, in one step. Returns false,
    /// having done nothing, if its commands have to be drawn one by one. With `keeps`, the sink
    /// draws the vertices it was given before if they cannot have changed.
    fn draw_run(
        &mut self,
        list: &mut ListContents,
        index: usize,
        opcode: u8,
        keeps: bool,
        memory: &dyn Memory,
        sink: &mut dyn Sink,
    ) -> bool {
        let (run, bytes, counts, kept) = list.runs.parts(index);
        let (primitive, format) = (primitive(opcode), opcode & 7);
        let layout = Layout::cached(&mut self.layouts, &self.state, format);
        let sent_format = if layout.direct { format } else { format | 0x80 };
        if let Some(id) = kept.id {
            if layout
                .array_bases(&self.state)
                .eq(kept.arrays.iter().copied())
                && (kept.ranges.is_empty() || memory.unchanged(&kept.ranges, kept.stamp))
            {
                if sink.draw_kept_run(&self.state, primitive, sent_format, run.vertices, id) {
                    kept.misses = 0;
                    self.counts.draws += run.commands as u64;
                    self.counts.vertices += run.vertices as u64;
                    return true;
                }
            } else {
                kept.misses += 1;
            }
            kept.id = None;
        }
        let keeps = keeps && kept.misses < KeptRun::MAX_MISSES;
        let vertices = if layout.direct {
            bytes
        } else {
            let mut gathered = None;
            memory.with_vertex_memory(
                VertexArrays {
                    layout,
                    state: &self.state,
                    bytes,
                    format,
                    bounds: None,
                },
                &mut |arrays| {
                    gathered = layout.gather_direct_banks(
                        run.vertices,
                        bytes,
                        &self.state,
                        arrays.mem1,
                        arrays.mem2,
                        &mut self.gather_scratch,
                    );
                },
            );
            // A vertex that names no position is skipped, so its draw has fewer.
            let Some((emitted, length)) = gathered else {
                return false;
            };
            if emitted != run.vertices {
                return false;
            }
            &self.gather_scratch[..length]
        };
        let followed = keeps && {
            kept.ranges.clear();
            kept.arrays.clear();
            kept.arrays.extend(layout.array_bases(&self.state));
            layout.array_ranges(&self.state, bytes, &mut kept.ranges)
                && (kept.ranges.is_empty()
                    || match memory.watch(&kept.ranges) {
                        Some(stamp) => {
                            kept.stamp = stamp;
                            true
                        }
                        None => false,
                    })
        };
        if followed {
            kept.id = sink.draw_new_run(&self.state, primitive, sent_format, counts, vertices);
        } else {
            sink.draw_direct_run(&self.state, primitive, sent_format, counts, vertices);
        }
        self.counts.draws += run.commands as u64;
        self.counts.vertices += run.vertices as u64;
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn draw(
        &mut self,
        primitive: Primitive,
        format: u8,
        count: usize,
        bytes: &[u8],
        bounds: Option<ListBounds<'_>>,
        memory: &dyn Memory,
        sink: &mut dyn Sink,
    ) {
        self.counts.draws += 1;
        let layout = Layout::cached(&mut self.layouts, &self.state, format);
        if sink.borrows_direct_vertices() {
            if layout.direct {
                self.counts.vertices += count as u64;
                sink.draw_direct(&self.state, primitive, format, count, bytes);
                return;
            }
            let mut scratch = std::mem::take(&mut self.gather_scratch);
            let mut borrowed = None;
            memory.with_vertex_memory(
                VertexArrays {
                    layout,
                    state: &self.state,
                    bytes,
                    format,
                    bounds,
                },
                &mut |arrays| {
                    let result = layout.gather_direct_banks(
                        count,
                        bytes,
                        &self.state,
                        arrays.mem1,
                        arrays.mem2,
                        &mut scratch,
                    );
                    borrowed = result;
                },
            );
            let (emitted, byte_len) = borrowed.unwrap_or_else(|| {
                let mut failed = false;
                let mut read = |address, out: &mut [u8]| {
                    if !memory.read(address, out) {
                        out.fill(0);
                        if !failed {
                            failed = true;
                            self.counts.errors += 1;
                            sink.problem(Problem::UnreadableMemory {
                                address,
                                length: out.len() as u32,
                            });
                        }
                    }
                };
                layout.gather_direct_into(count, bytes, &self.state, &mut read, &mut scratch)
            });
            self.counts.vertices += emitted as u64;
            sink.draw_direct(
                &self.state,
                primitive,
                format | 0x80,
                emitted,
                &scratch[..byte_len],
            );
            self.gather_scratch = scratch;
            return;
        }
        let vertices = if sink.defer_direct_vertices() {
            if layout.direct {
                VertexBatch::Direct(DirectVertices {
                    format,
                    count,
                    bytes: bytes.to_vec(),
                })
            } else {
                let mut borrowed = None;
                memory.with_vertex_memory(
                    VertexArrays {
                        layout,
                        state: &self.state,
                        bytes,
                        format,
                        bounds,
                    },
                    &mut |arrays| {
                        let mut out = Vec::new();
                        let result = layout.gather_direct_banks(
                            count,
                            bytes,
                            &self.state,
                            arrays.mem1,
                            arrays.mem2,
                            &mut out,
                        );
                        if let Some((emitted, byte_len)) = result {
                            out.truncate(byte_len);
                            borrowed = Some(DirectVertices {
                                format: format | 0x80,
                                count: emitted,
                                bytes: out,
                            });
                        }
                    },
                );
                VertexBatch::Direct(borrowed.unwrap_or_else(|| {
                    let mut failed = false;
                    let mut read = |address, out: &mut [u8]| {
                        if !memory.read(address, out) {
                            out.fill(0);
                            if !failed {
                                failed = true;
                                self.counts.errors += 1;
                                sink.problem(Problem::UnreadableMemory {
                                    address,
                                    length: out.len() as u32,
                                });
                            }
                        }
                    };
                    let mut out = Vec::new();
                    let (emitted, byte_len) =
                        layout.gather_direct_into(count, bytes, &self.state, &mut read, &mut out);
                    out.truncate(byte_len);
                    DirectVertices {
                        format: format | 0x80,
                        count: emitted,
                        bytes: out,
                    }
                }))
            }
        } else {
            let mut borrowed = None;
            if !layout.direct {
                memory.with_vertex_memory(
                    VertexArrays {
                        layout,
                        state: &self.state,
                        bytes,
                        format,
                        bounds,
                    },
                    &mut |mut arrays| {
                        let vertices = layout.decode(count, bytes, &self.state, &mut arrays);
                        if !arrays.failed {
                            borrowed = Some(vertices);
                        }
                    },
                );
            }
            VertexBatch::Decoded(borrowed.unwrap_or_else(|| {
                let mut failed = false;
                let mut read = |address, out: &mut [u8]| {
                    if !memory.read(address, out) {
                        out.fill(0);
                        if !failed {
                            failed = true;
                            self.counts.errors += 1;
                            sink.problem(Problem::UnreadableMemory {
                                address,
                                length: out.len() as u32,
                            });
                        }
                    }
                };
                layout.decode(count, bytes, &self.state, &mut read)
            }))
        };
        self.counts.vertices += vertices.len() as u64;
        sink.draw_batch(&self.state, primitive, vertices);
    }
}

fn read_u16(bytes: &[u8]) -> u16 {
    u16::from_be_bytes([bytes[0], bytes[1]])
}

fn read_u32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

#[derive(Clone, Copy)]
struct GatherOp {
    mode: u8,
    src_off: u8,
    size: u8,
    base: u32,
    stride: u32,
}

/// One copy into a gathered vertex: `kind` 1 copies `size` bytes of the vertex at `offset`;
/// 2 and 3 read an 8- or 16-bit index there and copy from array `array`, `array_offset`
/// bytes into the indexed element.
#[derive(Clone, Copy, Debug, Default)]
struct GatherStep {
    kind: u8,
    array: u8,
    offset: u8,
    size: u8,
    array_offset: u8,
}

// Matrix indices, position, three normal triples, two colours and eight texture coordinates.
const MAX_GATHER_STEPS: usize = 16;

// Steps up to this many run in a loop unrolled for their count.
const UNROLLED_GATHER_STEPS: usize = 8;

/// The copies that gather one vertex of an indexed layout, in gathered (direct) order. Built
/// once per layout; only the array bases and strides are read for each draw.
#[derive(Clone, Copy, Debug)]
struct GatherPlan {
    steps: [GatherStep; MAX_GATHER_STEPS],
    dst_offsets: [u8; MAX_GATHER_STEPS],
    count: u8,
    // The position index width (2 or 3) when an all-ones index drops the vertex, else 0.
    position_kind: u8,
    position_offset: u8,
    // Step index of the indexed position attribute when it is step 0 (at offset 0) or step 1
    // (after a direct step 0 at offset 0), else `u8::MAX`.
    pos_step: u8,
    // Packed 2-bit step kinds for up to the first 4 steps: (k0<<6)|(k1<<4)|(k2<<2)|k3.
    kinds_code: u8,
    // True when every step copies at most 16 bytes.
    all_le_16: bool,
}

/// How this thread's decoder gathered indexed draws from borrowed MEM1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GatherStatistics {
    /// Draws gathered with their layout's plan.
    pub planned_draws: u64,
    /// Of those, draws whose plan had few enough steps for an unrolled loop.
    pub unrolled_draws: u64,
    /// Vertices those draws gathered.
    pub planned_vertices: u64,
}

thread_local! {
    static GATHER_STATISTICS: Cell<GatherStatistics> = const {
        Cell::new(GatherStatistics {
            planned_draws: 0,
            unrolled_draws: 0,
            planned_vertices: 0,
        })
    };
}

impl GatherStatistics {
    /// The counts for the calling thread.
    pub fn current() -> Self {
        GATHER_STATISTICS.try_with(Cell::get).unwrap_or_default()
    }

    fn count(unrolled: bool, vertices: usize) {
        #[cfg(not(target_arch = "wasm32"))]
        let _ = GATHER_STATISTICS.try_with(|cell| {
            let mut statistics = cell.get();
            statistics.planned_draws += 1;
            statistics.unrolled_draws += u64::from(unrolled);
            statistics.planned_vertices += vertices as u64;
            cell.set(statistics);
        });
        #[cfg(target_arch = "wasm32")]
        let _ = (unrolled, vertices);
    }
}

/// Copy `size` bytes. Sizes up to 16 copy 16 bytes when both sides have them, so every step
/// is one load and one store; the bytes past `size` are overwritten by the next step or lie
/// past the gathered vertices. None if `src` is shorter than `size`.
#[inline(always)]
fn copy_wide(dst: &mut [u8], src: &[u8], size: usize) -> Option<()> {
    if size <= 16 {
        if let (Some(from), Some(to)) = (src.first_chunk::<16>(), dst.first_chunk_mut::<16>()) {
            *to = *from;
            return Some(());
        }
        copy_short(dst.get_mut(..size)?, src.get(..size)?);
        return Some(());
    }
    if size <= 32
        && let (Some(from), Some(to)) = (src.first_chunk::<32>(), dst.first_chunk_mut::<32>())
    {
        *to = *from;
        return Some(());
    }
    dst.get_mut(..size)?.copy_from_slice(src.get(..size)?);
    Some(())
}

/// `copy_wide` from `offset` in `bank`.
#[inline(always)]
fn copy_wide_from(dst: &mut [u8], bank: Bank<'_>, offset: usize, size: usize) -> Option<()> {
    if size <= 16
        && let (Some(from), Some(to)) = (bank.chunk::<16>(offset), dst.first_chunk_mut::<16>())
    {
        *to = from;
        return Some(());
    }
    if size <= 32
        && let (Some(from), Some(to)) = (bank.chunk::<32>(offset), dst.first_chunk_mut::<32>())
    {
        *to = from;
        return Some(());
    }
    bank.copy_to(offset, dst.get_mut(..size)?).then_some(())
}

/// Copy `src` (at most 16 bytes) to `dst` of the same length with fixed-size moves, so a short
/// tail never becomes a libc `memcpy` call.
#[inline(always)]
fn copy_short(dst: &mut [u8], src: &[u8]) {
    let n = src.len();
    if n >= 8 {
        dst[..8].copy_from_slice(&src[..8]);
        dst[n - 8..].copy_from_slice(&src[n - 8..]);
    } else if n >= 4 {
        dst[..4].copy_from_slice(&src[..4]);
        dst[n - 4..].copy_from_slice(&src[n - 4..]);
    } else {
        for (to, from) in dst.iter_mut().zip(src) {
            *to = *from;
        }
    }
}

/// Gather `count` vertices of `layout` into `out` with `steps` (its plan's), reading arrays at
/// `arrays` (bank, base in the bank, stride). `out` holds every gathered vertex plus 16 bytes.
/// Returns the vertices emitted, or None if an indexed read leaves its bank.
#[inline(always)]
fn gather_planned(
    steps: &[GatherStep],
    arrays: &[(Bank<'_>, u32, u32)],
    layout: &Layout,
    count: usize,
    bytes: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let vertex_size = layout.size;
    let position_kind = layout.plan.position_kind;
    let position_offset = usize::from(layout.plan.position_offset);
    let mut emitted = 0;
    let mut at = 0;
    let bytes_end = count * vertex_size;
    let vertices = bytes.get(..bytes_end)?;
    for (v_idx, vertex) in vertices.chunks_exact(vertex_size).enumerate() {
        let dropped = match position_kind {
            2 => vertex[position_offset] == 0xFF,
            3 => vertex[position_offset] == 0xFF && vertex[position_offset + 1] == 0xFF,
            _ => false,
        };
        if dropped {
            continue;
        }
        let start = v_idx * vertex_size;
        for (step, &(bank, base, stride)) in steps.iter().zip(arrays) {
            let offset = usize::from(step.offset);
            let size = usize::from(step.size);
            match step.kind {
                1 => copy_wide(&mut out[at..], &bytes[start + offset..], size)?,
                kind => {
                    let index = if kind == 2 {
                        u32::from(vertex[offset])
                    } else {
                        u32::from(u16::from_be_bytes([vertex[offset], vertex[offset + 1]]))
                    };
                    let from = base.wrapping_add(index.wrapping_mul(stride)) as usize;
                    copy_wide_from(&mut out[at..], bank, from, size)?;
                }
            }
            at += size;
        }
        emitted += 1;
    }
    Some(emitted)
}

#[inline(always)]
const fn pack_kinds(k0: u8, k1: u8, k2: u8, k3: u8) -> u8 {
    (k0 << 6) | (k1 << 4) | (k2 << 2) | k3
}

#[inline(always)]
fn resolve_step_slice<'a>(
    step: GatherStep,
    state: &State,
    mem1: Bank<'a>,
    mem2: Bank<'a>,
) -> Option<(&'a [u8], usize, u32, u32)> {
    let index = usize::from(step.array);
    let raw_base = state.cp[0xA0 + index].wrapping_add(u32::from(step.array_offset));
    let stride = state.cp[0xB0 + index];
    let (slice, base) = if raw_base >= 0x1000_0000 {
        (mem2.as_slice(), raw_base - 0x1000_0000)
    } else {
        (mem1.as_slice(), raw_base)
    };
    if slice.len() < 16 {
        return None;
    }
    Some((slice, slice.len() - 16, base, stride))
}

#[inline(always)]
fn copy_indexed_16(
    slice: &[u8],
    limit: usize,
    base: u32,
    stride: u32,
    idx: u32,
    dst: &mut [u8],
    dst_off: usize,
) -> Option<()> {
    let from = base.wrapping_add(idx.wrapping_mul(stride)) as usize;
    if from > limit {
        return None;
    }
    let src: [u8; 16] = slice[from..from + 16].try_into().ok()?;
    *dst[dst_off..].first_chunk_mut::<16>()? = src;
    Some(())
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn gather_const_step<const K: u8>(
    vertex: &[u8],
    dst: &mut [u8],
    slice: &[u8],
    limit: usize,
    base: u32,
    stride: u32,
    src_off: usize,
    dst_off: usize,
    size: usize,
) -> Option<()> {
    if K == 1 {
        if size == 1 {
            dst[dst_off] = vertex[src_off];
        } else {
            copy_short(
                &mut dst[dst_off..dst_off + size],
                &vertex[src_off..src_off + size],
            );
        }
        Some(())
    } else {
        let idx = if K == 2 {
            u32::from(vertex[src_off])
        } else {
            u32::from(u16::from_be_bytes([vertex[src_off], vertex[src_off + 1]]))
        };
        copy_indexed_16(slice, limit, base, stride, idx, dst, dst_off)
    }
}

/// Fast path for any `N` steps all <= 16 bytes (any mix of direct, 8-bit, and 16-bit indexed)
/// with `POS_KIND` (`0`, `2`, or `3`) hoisted out of the per-vertex loop.
#[inline(never)]
fn gather_le16<const N: usize, const POS_KIND: u8>(
    layout: &Layout,
    state: &State,
    mem1: Bank<'_>,
    mem2: Bank<'_>,
    count: usize,
    bytes: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let vertex_size = layout.size;
    let direct_size = layout.direct_size;
    let position_offset = usize::from(layout.plan.position_offset);
    let vertices = bytes.get(..count * vertex_size)?;
    let out = out.get_mut(..count * direct_size + 16)?;
    let steps: &[GatherStep; N] = layout.plan.steps.first_chunk()?;
    let dst_offs: &[u8; N] = layout.plan.dst_offsets.first_chunk()?;
    let mut info = [(0u8, &[][..], 0usize, 0u32, 0u32, 0usize, 0usize, 0usize); N];
    for i in 0..N {
        let step = steps[i];
        let (slice, limit, base, stride) = if step.kind >= 2 {
            resolve_step_slice(step, state, mem1, mem2)?
        } else {
            (&[][..], 0, 0, 0)
        };
        info[i] = (
            step.kind,
            slice,
            limit,
            base,
            stride,
            usize::from(step.offset),
            usize::from(dst_offs[i]),
            usize::from(step.size),
        );
    }
    let mut emitted = 0usize;
    let mut at = 0usize;
    for vertex in vertices.chunks_exact(vertex_size) {
        if POS_KIND == 2 && vertex[position_offset] == 0xFF {
            continue;
        }
        if POS_KIND == 3 && vertex[position_offset] == 0xFF && vertex[position_offset + 1] == 0xFF {
            continue;
        }
        let dst = &mut out[at..at + direct_size + 16];
        for &(kind, slice, limit, base, stride, src_off, dst_off, size) in &info {
            if kind == 1 {
                if size == 1 {
                    dst[dst_off] = vertex[src_off];
                } else {
                    copy_short(
                        &mut dst[dst_off..dst_off + size],
                        &vertex[src_off..src_off + size],
                    );
                }
            } else {
                let idx = if kind == 2 {
                    u32::from(vertex[src_off])
                } else {
                    u32::from(u16::from_be_bytes([vertex[src_off], vertex[src_off + 1]]))
                };
                copy_indexed_16(slice, limit, base, stride, idx, dst, dst_off)?;
            }
        }
        at += direct_size;
        emitted += 1;
    }
    Some(emitted)
}

/// [`gather_planned`] for exactly `N` steps, so the step loop unrolls.
#[inline(never)]
fn gather_unrolled<const N: usize>(
    layout: &Layout,
    arrays: &[(Bank<'_>, u32, u32); MAX_GATHER_STEPS],
    count: usize,
    bytes: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let steps: &[GatherStep; N] = layout.plan.steps.first_chunk()?;
    let arrays: &[(Bank<'_>, u32, u32); N] = arrays.first_chunk()?;
    gather_planned(steps, arrays, layout, count, bytes, out)
}

/// Specialized 3-step gather with compile-time step kinds (`1` = direct, `2` = u8, `3` = u16).
/// Caller guarantees `plan.pos_step == 0` when `K0 >= 2`, or `plan.pos_step == 1` when `K0 == 1`.
#[inline(never)]
fn gather_k3<const K0: u8, const K1: u8, const K2: u8>(
    layout: &Layout,
    state: &State,
    mem1: Bank<'_>,
    mem2: Bank<'_>,
    count: usize,
    bytes: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let vertex_size = layout.size;
    let direct_size = layout.direct_size;
    let vertices = bytes.get(..count * vertex_size)?;
    let out = out.get_mut(..count * direct_size + 16)?;
    let steps: &[GatherStep; 3] = layout.plan.steps.first_chunk()?;
    let dst_offs: &[u8; 3] = layout.plan.dst_offsets.first_chunk()?;

    let (s0, l0, b0, st0) = if K0 >= 2 {
        resolve_step_slice(steps[0], state, mem1, mem2)?
    } else {
        (&[][..], 0, 0, 0)
    };
    let (s1, l1, b1, st1) = if K1 >= 2 {
        resolve_step_slice(steps[1], state, mem1, mem2)?
    } else {
        (&[][..], 0, 0, 0)
    };
    let (s2, l2, b2, st2) = if K2 >= 2 {
        resolve_step_slice(steps[2], state, mem1, mem2)?
    } else {
        (&[][..], 0, 0, 0)
    };
    let (so0, do0, sz0) = (
        usize::from(steps[0].offset),
        usize::from(dst_offs[0]),
        usize::from(steps[0].size),
    );
    let (so1, do1, sz1) = (
        usize::from(steps[1].offset),
        usize::from(dst_offs[1]),
        usize::from(steps[1].size),
    );
    let (so2, do2, sz2) = (
        usize::from(steps[2].offset),
        usize::from(dst_offs[2]),
        usize::from(steps[2].size),
    );

    let mut emitted = 0usize;
    let mut at = 0usize;
    for vertex in vertices.chunks_exact(vertex_size) {
        if K0 >= 2 {
            let pos_idx = if K0 == 2 {
                let idx = u32::from(vertex[0]);
                if idx == 0xFF {
                    continue;
                }
                idx
            } else {
                let idx = u32::from(u16::from_be_bytes([vertex[0], vertex[1]]));
                if idx == 0xFFFF {
                    continue;
                }
                idx
            };
            let dst = &mut out[at..at + direct_size + 16];
            copy_indexed_16(s0, l0, b0, st0, pos_idx, dst, do0)?;
            gather_const_step::<K1>(vertex, dst, s1, l1, b1, st1, so1, do1, sz1)?;
            gather_const_step::<K2>(vertex, dst, s2, l2, b2, st2, so2, do2, sz2)?;
        } else {
            let pos_idx = if K1 == 2 {
                let idx = u32::from(vertex[so1]);
                if idx == 0xFF {
                    continue;
                }
                idx
            } else {
                let idx = u32::from(u16::from_be_bytes([vertex[so1], vertex[so1 + 1]]));
                if idx == 0xFFFF {
                    continue;
                }
                idx
            };
            let dst = &mut out[at..at + direct_size + 16];
            if sz0 == 1 {
                dst[0] = vertex[0];
            } else {
                copy_short(&mut dst[..sz0], &vertex[so0..so0 + sz0]);
            }
            copy_indexed_16(s1, l1, b1, st1, pos_idx, dst, do1)?;
            gather_const_step::<K2>(vertex, dst, s2, l2, b2, st2, so2, do2, sz2)?;
        }
        at += direct_size;
        emitted += 1;
    }
    Some(emitted)
}

/// Specialized 4-step gather with compile-time step kinds (`1` = direct, `2` = u8, `3` = u16).
/// Caller guarantees `plan.pos_step == 0` when `K0 >= 2`, or `plan.pos_step == 1` when `K0 == 1`.
#[inline(never)]
fn gather_k4<const K0: u8, const K1: u8, const K2: u8, const K3: u8>(
    layout: &Layout,
    state: &State,
    mem1: Bank<'_>,
    mem2: Bank<'_>,
    count: usize,
    bytes: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let vertex_size = layout.size;
    let direct_size = layout.direct_size;
    let vertices = bytes.get(..count * vertex_size)?;
    let out = out.get_mut(..count * direct_size + 16)?;
    let steps: &[GatherStep; 4] = layout.plan.steps.first_chunk()?;
    let dst_offs: &[u8; 4] = layout.plan.dst_offsets.first_chunk()?;

    let (s0, l0, b0, st0) = if K0 >= 2 {
        resolve_step_slice(steps[0], state, mem1, mem2)?
    } else {
        (&[][..], 0, 0, 0)
    };
    let (s1, l1, b1, st1) = if K1 >= 2 {
        resolve_step_slice(steps[1], state, mem1, mem2)?
    } else {
        (&[][..], 0, 0, 0)
    };
    let (s2, l2, b2, st2) = if K2 >= 2 {
        resolve_step_slice(steps[2], state, mem1, mem2)?
    } else {
        (&[][..], 0, 0, 0)
    };
    let (s3, l3, b3, st3) = if K3 >= 2 {
        resolve_step_slice(steps[3], state, mem1, mem2)?
    } else {
        (&[][..], 0, 0, 0)
    };
    let (so0, do0, sz0) = (
        usize::from(steps[0].offset),
        usize::from(dst_offs[0]),
        usize::from(steps[0].size),
    );
    let (so1, do1, sz1) = (
        usize::from(steps[1].offset),
        usize::from(dst_offs[1]),
        usize::from(steps[1].size),
    );
    let (so2, do2, sz2) = (
        usize::from(steps[2].offset),
        usize::from(dst_offs[2]),
        usize::from(steps[2].size),
    );
    let (so3, do3, sz3) = (
        usize::from(steps[3].offset),
        usize::from(dst_offs[3]),
        usize::from(steps[3].size),
    );

    let mut emitted = 0usize;
    let mut at = 0usize;
    for vertex in vertices.chunks_exact(vertex_size) {
        if K0 >= 2 {
            let pos_idx = if K0 == 2 {
                let idx = u32::from(vertex[0]);
                if idx == 0xFF {
                    continue;
                }
                idx
            } else {
                let idx = u32::from(u16::from_be_bytes([vertex[0], vertex[1]]));
                if idx == 0xFFFF {
                    continue;
                }
                idx
            };
            let dst = &mut out[at..at + direct_size + 16];
            copy_indexed_16(s0, l0, b0, st0, pos_idx, dst, do0)?;
            gather_const_step::<K1>(vertex, dst, s1, l1, b1, st1, so1, do1, sz1)?;
            gather_const_step::<K2>(vertex, dst, s2, l2, b2, st2, so2, do2, sz2)?;
            gather_const_step::<K3>(vertex, dst, s3, l3, b3, st3, so3, do3, sz3)?;
        } else {
            let pos_idx = if K1 == 2 {
                let idx = u32::from(vertex[so1]);
                if idx == 0xFF {
                    continue;
                }
                idx
            } else {
                let idx = u32::from(u16::from_be_bytes([vertex[so1], vertex[so1 + 1]]));
                if idx == 0xFFFF {
                    continue;
                }
                idx
            };
            let dst = &mut out[at..at + direct_size + 16];
            if sz0 == 1 {
                dst[0] = vertex[0];
            } else {
                copy_short(&mut dst[..sz0], &vertex[so0..so0 + sz0]);
            }
            copy_indexed_16(s1, l1, b1, st1, pos_idx, dst, do1)?;
            gather_const_step::<K2>(vertex, dst, s2, l2, b2, st2, so2, do2, sz2)?;
            gather_const_step::<K3>(vertex, dst, s3, l3, b3, st3, so3, do3, sz3)?;
        }
        at += direct_size;
        emitted += 1;
    }
    Some(emitted)
}

#[derive(Clone, Copy, Debug)]
struct Layout {
    direct: bool,
    matrix_mask: u32,
    matrix_bytes: usize,
    modes: [u8; 12],
    offsets: [u8; 12],
    attr_sizes: [u8; 12],
    indexed_mask: u16,
    position: ComponentSpec,
    normal: ComponentSpec,
    split_normals: bool,
    colours: [(u32, usize); 2],
    textures: [ComponentSpec; 8],
    texture_mask: u32,
    size: usize,
    direct_size: usize,
    plan: GatherPlan,
}

impl Layout {
    fn cached<'a>(slots: &'a mut [Option<Self>; 8], state: &State, format: u8) -> &'a Self {
        slots[usize::from(format)].get_or_insert_with(|| Self::new(state, format))
    }

    fn new(state: &State, format: u8) -> Self {
        let [lo, hi] = vcd(state);
        let [a, b, c] = vat(state, format);
        let modes = std::array::from_fn(|attribute| {
            if attribute < 4 {
                ((lo >> (9 + attribute * 2)) & 3) as u8
            } else {
                ((hi >> ((attribute - 4) * 2)) & 3) as u8
            }
        });
        let byte_dequant = a & 0x4000_0000 != 0;
        let position = ComponentSpec::coordinate(a, 2, byte_dequant);
        let normal = ComponentSpec::normal(a);
        let colours = [(a >> 14) & 7, (a >> 18) & 7].map(|format| (format, colour_size(format)));
        let split_normals = modes[1] >= 2 && normal.count == 9 && a & 0x8000_0000 != 0;
        let textures = std::array::from_fn(|index| {
            let fields = match index {
                0 => a >> 21,
                1 => b,
                2 => b >> 9,
                3 => b >> 18,
                4 => ((b >> 27) & 15) | ((c & 31) << 4),
                5 => c >> 5,
                6 => c >> 14,
                _ => c >> 23,
            };
            ComponentSpec::coordinate(fields, 1, byte_dequant)
        });
        let matrix_mask = lo & 0x1FF;
        let mut texture_mask = 0;
        let matrix_bytes = matrix_mask.count_ones() as usize;
        let mut size = matrix_bytes;
        let mut direct_size = matrix_bytes;
        let mut offsets = [0; 12];
        let mut attr_sizes = [0u8; 12];
        let mut indexed_mask = 0u16;
        for (attribute, &mode) in modes.iter().enumerate() {
            offsets[attribute] = size as u8; // A vertex uses at most 129 bytes.
            if attribute >= 4 && mode != 0 {
                texture_mask |= 1 << (attribute - 4);
            }
            if mode >= 2 {
                indexed_mask |= 1 << attribute;
            }
            if mode != 0 {
                let attr_size = match attribute {
                    0 => position.size(),
                    1 => normal.size(),
                    2 | 3 => colours[attribute - 2].1,
                    _ => textures[attribute - 4].size(),
                };
                attr_sizes[attribute] = attr_size as u8;
                direct_size += attr_size;
                size += match mode {
                    1 => attr_size,
                    _ if attribute == 1 && split_normals => 3 * usize::from(mode - 1),
                    _ => usize::from(mode - 1),
                };
            }
        }
        let mut layout = Self {
            direct: indexed_mask == 0,
            matrix_mask,
            matrix_bytes,
            modes,
            offsets,
            attr_sizes,
            indexed_mask,
            position,
            normal,
            split_normals,
            colours,
            textures,
            texture_mask,
            size,
            direct_size,
            plan: GatherPlan {
                steps: [GatherStep::default(); MAX_GATHER_STEPS],
                dst_offsets: [0; MAX_GATHER_STEPS],
                count: 0,
                position_kind: 0,
                position_offset: 0,
                pos_step: u8::MAX,
                kinds_code: 0,
                all_le_16: false,
            },
        };
        if !layout.direct {
            layout.plan = layout.gather_plan();
        }
        layout
    }

    fn attribute_size(&self, attribute: usize) -> usize {
        match attribute {
            0 => self.position.size(),
            1 => self.normal.size(),
            2 | 3 => self.colours[attribute - 2].1,
            _ => self.textures[attribute - 4].size(),
        }
    }

    /// The steps that gather one vertex in the order of `as_direct`: matrix indices, then
    /// each present attribute. Direct bytes that follow each other in the vertex are one step.
    fn gather_plan(&self) -> GatherPlan {
        let mut steps = [GatherStep::default(); MAX_GATHER_STEPS];
        let mut count = 0;
        // Attribute offsets and sizes fit in a byte: a vertex uses at most 129 bytes.
        let mut push = |kind: u8, array: usize, offset: usize, size: usize, array_offset: usize| {
            if kind == 1
                && let Some(last) = steps[..count].last_mut()
                && last.kind == 1
                && usize::from(last.offset) + usize::from(last.size) == offset
            {
                last.size += size as u8;
                return;
            }
            steps[count] = GatherStep {
                kind,
                array: array as u8,
                offset: offset as u8,
                size: size as u8,
                array_offset: array_offset as u8,
            };
            count += 1;
        };
        if self.matrix_bytes != 0 {
            push(1, 0, 0, self.matrix_bytes, 0);
        }
        for (attribute, &mode) in self.modes.iter().enumerate() {
            if mode == 0 {
                continue;
            }
            let offset = usize::from(self.offsets[attribute]);
            let size = self.attribute_size(attribute);
            if attribute == 1 && mode >= 2 && self.split_normals {
                let triple = size / 3;
                let width = usize::from(mode - 1);
                for index in 0..3 {
                    push(mode, 1, offset + index * width, triple, index * triple);
                }
            } else {
                push(mode, attribute, offset, size, 0);
            }
        }
        let position_kind = if self.modes[0] >= 2 { self.modes[0] } else { 0 };
        let mut dst_offsets = [0u8; MAX_GATHER_STEPS];
        let mut dst_at = 0u8;
        for i in 0..count {
            dst_offsets[i] = dst_at;
            dst_at = dst_at.wrapping_add(steps[i].size);
        }
        let all_le_16 = steps[..count].iter().all(|s| s.size <= 16);
        let pos_step = if position_kind >= 2 && count >= 1 {
            if self.offsets[0] == 0 && steps[0].offset == 0 && steps[0].kind == position_kind {
                0
            } else if count >= 2
                && steps[0].kind == 1
                && steps[0].offset == 0
                && steps[1].offset == self.offsets[0]
                && steps[1].kind == position_kind
            {
                1
            } else {
                u8::MAX
            }
        } else {
            u8::MAX
        };
        let kinds_code = pack_kinds(steps[0].kind, steps[1].kind, steps[2].kind, steps[3].kind);
        GatherPlan {
            steps,
            dst_offsets,
            count: count as u8,
            position_kind,
            position_offset: self.offsets[0],
            pos_step,
            kinds_code,
            all_le_16,
        }
    }

    /// The least and greatest index `bytes` name in `array`; the first is the greater when
    /// they name none.
    fn index_bounds(&self, array: usize, bytes: &[u8]) -> (u32, u32) {
        let mode = self.modes[array];
        let width = usize::from(mode - 1);
        let start = usize::from(self.offsets[array]);
        let mut min = if mode == 2 { 0xff } else { 0xffff };
        let mut max = 0;
        if array != 1 || !self.split_normals {
            if mode == 2 {
                if array == 0 {
                    for vertex in bytes.chunks_exact(self.size) {
                        let index = u32::from(vertex[start]);
                        if index != 0xff {
                            min = min.min(index);
                            max = max.max(index);
                        }
                    }
                } else {
                    for vertex in bytes.chunks_exact(self.size) {
                        let index = u32::from(vertex[start]);
                        min = min.min(index);
                        max = max.max(index);
                    }
                }
            } else if array == 0 {
                for vertex in bytes.chunks_exact(self.size) {
                    let index = u32::from(u16::from_be_bytes([vertex[start], vertex[start + 1]]));
                    if index != 0xffff {
                        min = min.min(index);
                        max = max.max(index);
                    }
                }
            } else {
                for vertex in bytes.chunks_exact(self.size) {
                    let index = u32::from(u16::from_be_bytes([vertex[start], vertex[start + 1]]));
                    min = min.min(index);
                    max = max.max(index);
                }
            }
        } else {
            let end = start + width * 3;
            for vertex in bytes.chunks_exact(self.size) {
                for index in vertex[start..end].chunks_exact(width) {
                    let index = read_index(index, u32::from(mode));
                    min = min.min(index);
                    max = max.max(index);
                }
            }
        }
        (min, max)
    }

    /// The addresses and lengths of the parts of the arrays that the vertices in `bytes`
    /// read, or none when one is out of the address space.
    fn array_ranges(&self, state: &State, bytes: &[u8], ranges: &mut Vec<(u32, u32)>) -> bool {
        (0..12)
            .filter(|array| self.indexed_mask & (1 << array) != 0)
            .all(|array| {
                let (min, max) = self.index_bounds(array, bytes);
                if min > max {
                    return true;
                }
                let base = state.cp[0xA0 + array];
                let stride = state.cp[0xB0 + array];
                let range = || {
                    let first = base.checked_add(stride.checked_mul(min)?)?;
                    let length = stride
                        .checked_mul(max - min)?
                        .checked_add(u32::from(self.attr_sizes[array]))?;
                    first.checked_add(length)?;
                    Some((first, length))
                };
                range().map(|range| ranges.push(range)).is_some()
            })
    }

    /// The bases and strides of the arrays the layout's vertices read.
    fn array_bases<'a>(&self, state: &'a State) -> impl Iterator<Item = [u32; 2]> + 'a {
        let mask = self.indexed_mask;
        (0..12)
            .filter(move |array| mask & (1 << array) != 0)
            .map(|array| [state.cp[0xA0 + array], state.cp[0xB0 + array]])
    }

    fn arrays_may_overlap(
        &self,
        state: &State,
        bytes: &[u8],
        bounds: Option<ListBounds<'_>>,
        mut overlaps: impl FnMut(u32, usize) -> bool,
    ) -> (bool, bool) {
        // Fast single-span coarse test when all indexed arrays lie in the same RAM bank
        // (MEM1 < 0x1000_0000 or MEM2 >= 0x1000_0000). One test rules out non-overlapping
        // draws and tells the caller the result is independent of vertex indices.
        let mut span: Option<(u32, u32)> = None;
        let mut bounded = true;
        let mut mask = self.indexed_mask;
        while mask != 0 {
            let array = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let mode = self.modes[array];
            let max_index = if mode == 2 { 0xff } else { 0xffff };
            let size = u32::from(self.attr_sizes[array]);
            let base = state.cp[0xA0 + array];
            let Some(last) = state.cp[0xB0 + array]
                .checked_mul(max_index)
                .and_then(|reach| base.checked_add(reach))
                .and_then(|end| end.checked_add(size.checked_sub(1)?))
            else {
                bounded = false;
                break;
            };
            span = match span {
                None => Some((base, last)),
                Some((first, end)) if (first ^ base) < 0x1000_0000 => {
                    Some((first.min(base), end.max(last)))
                }
                Some(_) => {
                    bounded = false;
                    break;
                }
            };
        }
        if bounded {
            let Some((first, last)) = span else {
                return (false, true);
            };
            if let Some(length) = ((last - first) as usize).checked_add(1)
                && !overlaps(first, length)
            {
                return (false, true);
            }
        }
        let mut mask = self.indexed_mask;
        while mask != 0 {
            let array = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let mode = self.modes[array];
            let max_index = if mode == 2 { 0xff } else { 0xffff };
            let size = u32::from(self.attr_sizes[array]);
            let base = state.cp[0xA0 + array];
            let stride = state.cp[0xB0 + array];
            let mut range_overlaps = |min: u32, max: u32| {
                let range = || {
                    let first = base.checked_add(stride.checked_mul(min)?)?;
                    let last = base
                        .checked_add(stride.checked_mul(max)?)?
                        .checked_add(size.checked_sub(1)?)?;
                    let length = ((last - first) as usize).checked_add(1)?;
                    Some((first, length))
                };
                range().is_none_or(|(first, length)| overlaps(first, length))
            };
            if !range_overlaps(0, max_index) {
                continue;
            }

            if let Some((cache, cursor, cmd_idx)) = bounds {
                let key = (cmd_idx, array as u8);
                let mut hit = None;
                {
                    let vec = cache.borrow();
                    let mut pos = cursor.get();
                    if pos > 0 && (pos > vec.len() || (vec[pos - 1].0, vec[pos - 1].1) >= key) {
                        pos = vec.partition_point(|&(c, a, _, _)| (c, a) < key);
                    }
                    while pos < vec.len() && (vec[pos].0, vec[pos].1) < key {
                        pos += 1;
                    }
                    if pos < vec.len() && (vec[pos].0, vec[pos].1) == key {
                        hit = Some((vec[pos].2, vec[pos].3));
                        pos += 1;
                    }
                    cursor.set(pos);
                }
                if let Some((cmin, cmax)) = hit {
                    if cmin <= cmax && range_overlaps(u32::from(cmin), u32::from(cmax)) {
                        return (true, false);
                    }
                    continue;
                }
            }

            // Wide indices can give a small draw a large theoretical address range.
            // Inspect only the array that might overlap before giving up borrowed RAM.
            let (min, max) = self.index_bounds(array, bytes);
            if let Some((cache, cursor, cmd_idx)) = bounds {
                let mut vec = cache.borrow_mut();
                if vec.len() < 4096 {
                    let key = (cmd_idx, array as u8);
                    let mut pos = cursor.get().min(vec.len());
                    if pos > 0 && (vec[pos - 1].0, vec[pos - 1].1) >= key {
                        pos = vec.partition_point(|&(c, a, _, _)| (c, a) < key);
                    }
                    while pos < vec.len() && (vec[pos].0, vec[pos].1) < key {
                        pos += 1;
                    }
                    let (cmin, cmax) = if min <= max {
                        (min as u16, max as u16)
                    } else {
                        (1, 0)
                    };
                    if pos == vec.len() {
                        vec.push((cmd_idx, array as u8, cmin, cmax));
                        cursor.set(pos + 1);
                    } else if (vec[pos].0, vec[pos].1) != key {
                        vec.insert(pos, (cmd_idx, array as u8, cmin, cmax));
                        cursor.set(pos + 1);
                    }
                }
            }
            if min <= max && range_overlaps(min, max) {
                return (true, false);
            }
        }
        (false, false)
    }

    fn mode(&self, attribute: usize) -> u32 {
        u32::from(self.modes[attribute])
    }

    fn as_direct(&self) -> Self {
        let mut layout = *self;
        layout.direct = true;
        layout.indexed_mask = 0;
        layout.split_normals = false;
        let mut size = layout.matrix_bytes;
        for attribute in 0..12 {
            layout.offsets[attribute] = size as u8;
            if layout.modes[attribute] != 0 {
                layout.modes[attribute] = 1;
                size += match attribute {
                    0 => layout.position.size(),
                    1 => layout.normal.size(),
                    2 | 3 => layout.colours[attribute - 2].1,
                    _ => layout.textures[attribute - 4].size(),
                };
            }
        }
        layout.size = size;
        layout
    }

    fn build_gather_ops(&self, state: &State) -> ([GatherOp; 14], usize) {
        let mut ops = [GatherOp {
            mode: 0,
            src_off: 0,
            size: 0,
            base: 0,
            stride: 0,
        }; 14];
        let mut op_count = 0usize;
        let mut push_op = |mode: u8, src_off: usize, size: usize, base: u32, stride: u32| {
            ops[op_count] = GatherOp {
                mode,
                src_off: src_off as u8,
                size: size as u8,
                base,
                stride,
            };
            op_count += 1;
        };
        let norm_mode = self.modes[1];
        if norm_mode == 1 {
            push_op(1, usize::from(self.offsets[1]), self.normal.size(), 0, 0);
        } else if norm_mode >= 2 {
            let norm_size = self.normal.size();
            let base = state.cp[0xA1];
            let stride = state.cp[0xB1];
            if self.split_normals {
                let norm_triple = norm_size / 3;
                let idx_width = usize::from(norm_mode - 1);
                for triple in 0..3 {
                    push_op(
                        norm_mode,
                        usize::from(self.offsets[1]) + triple * idx_width,
                        norm_triple,
                        base.wrapping_add((triple * norm_triple) as u32),
                        stride,
                    );
                }
            } else {
                push_op(
                    norm_mode,
                    usize::from(self.offsets[1]),
                    norm_size,
                    base,
                    stride,
                );
            }
        }
        for ch in 0..2 {
            let mode = self.modes[2 + ch];
            if mode != 0 {
                push_op(
                    mode,
                    usize::from(self.offsets[2 + ch]),
                    self.colours[ch].1,
                    state.cp[0xA2 + ch],
                    state.cp[0xB2 + ch],
                );
            }
        }
        let mut mask = self.texture_mask;
        while mask != 0 {
            let t = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let attr = 4 + t;
            push_op(
                self.modes[attr],
                usize::from(self.offsets[attr]),
                self.textures[t].size(),
                state.cp[0xA0 + attr],
                state.cp[0xB0 + attr],
            );
        }
        (ops, op_count)
    }

    /// Fast gather following the layout's plan, with each array read from the bank its base
    /// lies in (MEM1, or MEM2 from 0x1000_0000) and no bank check or trait dispatch per vertex.
    /// Returns `None` if any indexed read falls outside its array's bank so the caller falls
    /// back. `out` keeps 16 bytes of slack past the returned length.
    fn gather_direct_banks(
        &self,
        count: usize,
        bytes: &[u8],
        state: &State,
        mem1: Bank<'_>,
        mem2: Bank<'_>,
        out: &mut Vec<u8>,
    ) -> Option<(usize, usize)> {
        let plan = &self.plan;
        let needed = count * self.direct_size + 16;
        if out.len() < needed {
            out.resize(needed, 0);
        }
        let steps = usize::from(plan.count);
        let out = out.as_mut_slice();
        let fast = if plan.all_le_16 {
            let mut tried_specialized = true;
            let specialized = if plan.pos_step <= 1 {
                const K333: u8 = pack_kinds(3, 3, 3, 0);
                const K332: u8 = pack_kinds(3, 3, 2, 0);
                const K322: u8 = pack_kinds(3, 2, 2, 0);
                const K323: u8 = pack_kinds(3, 2, 3, 0);
                const K222: u8 = pack_kinds(2, 2, 2, 0);
                const K223: u8 = pack_kinds(2, 2, 3, 0);
                const K133: u8 = pack_kinds(1, 3, 3, 0);
                const K132: u8 = pack_kinds(1, 3, 2, 0);
                const K122: u8 = pack_kinds(1, 2, 2, 0);
                const K123: u8 = pack_kinds(1, 2, 3, 0);
                const K3333: u8 = pack_kinds(3, 3, 3, 3);
                const K3332: u8 = pack_kinds(3, 3, 3, 2);
                const K3331: u8 = pack_kinds(3, 3, 3, 1);
                const K3323: u8 = pack_kinds(3, 3, 2, 3);
                const K3322: u8 = pack_kinds(3, 3, 2, 2);
                const K3313: u8 = pack_kinds(3, 3, 1, 3);
                const K3312: u8 = pack_kinds(3, 3, 1, 2);
                const K3233: u8 = pack_kinds(3, 2, 3, 3);
                const K3232: u8 = pack_kinds(3, 2, 3, 2);
                const K3223: u8 = pack_kinds(3, 2, 2, 3);
                const K3222: u8 = pack_kinds(3, 2, 2, 2);
                const K3213: u8 = pack_kinds(3, 2, 1, 3);
                const K3212: u8 = pack_kinds(3, 2, 1, 2);
                const K3133: u8 = pack_kinds(3, 1, 3, 3);
                const K3132: u8 = pack_kinds(3, 1, 3, 2);
                const K3122: u8 = pack_kinds(3, 1, 2, 2);
                const K2222: u8 = pack_kinds(2, 2, 2, 2);
                const K1333: u8 = pack_kinds(1, 3, 3, 3);
                const K1332: u8 = pack_kinds(1, 3, 3, 2);
                const K1331: u8 = pack_kinds(1, 3, 3, 1);
                const K1323: u8 = pack_kinds(1, 3, 2, 3);
                const K1322: u8 = pack_kinds(1, 3, 2, 2);
                const K1321: u8 = pack_kinds(1, 3, 2, 1);
                const K1313: u8 = pack_kinds(1, 3, 1, 3);
                const K1312: u8 = pack_kinds(1, 3, 1, 2);
                const K1222: u8 = pack_kinds(1, 2, 2, 2);
                const K1223: u8 = pack_kinds(1, 2, 2, 3);
                const K1233: u8 = pack_kinds(1, 2, 3, 3);
                match (steps, plan.kinds_code) {
                    (3, K333) => gather_k3::<3, 3, 3>(self, state, mem1, mem2, count, bytes, out),
                    (3, K332) => gather_k3::<3, 3, 2>(self, state, mem1, mem2, count, bytes, out),
                    (3, K322) => gather_k3::<3, 2, 2>(self, state, mem1, mem2, count, bytes, out),
                    (3, K323) => gather_k3::<3, 2, 3>(self, state, mem1, mem2, count, bytes, out),
                    (3, K222) => gather_k3::<2, 2, 2>(self, state, mem1, mem2, count, bytes, out),
                    (3, K223) => gather_k3::<2, 2, 3>(self, state, mem1, mem2, count, bytes, out),
                    (3, K133) => gather_k3::<1, 3, 3>(self, state, mem1, mem2, count, bytes, out),
                    (3, K132) => gather_k3::<1, 3, 2>(self, state, mem1, mem2, count, bytes, out),
                    (3, K122) => gather_k3::<1, 2, 2>(self, state, mem1, mem2, count, bytes, out),
                    (3, K123) => gather_k3::<1, 2, 3>(self, state, mem1, mem2, count, bytes, out),
                    (4, K3333) => {
                        gather_k4::<3, 3, 3, 3>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K3332) => {
                        gather_k4::<3, 3, 3, 2>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K3331) => {
                        gather_k4::<3, 3, 3, 1>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K3323) => {
                        gather_k4::<3, 3, 2, 3>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K3322) => {
                        gather_k4::<3, 3, 2, 2>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K3313) => {
                        gather_k4::<3, 3, 1, 3>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K3312) => {
                        gather_k4::<3, 3, 1, 2>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K3233) => {
                        gather_k4::<3, 2, 3, 3>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K3232) => {
                        gather_k4::<3, 2, 3, 2>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K3223) => {
                        gather_k4::<3, 2, 2, 3>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K3222) => {
                        gather_k4::<3, 2, 2, 2>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K3213) => {
                        gather_k4::<3, 2, 1, 3>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K3212) => {
                        gather_k4::<3, 2, 1, 2>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K3133) => {
                        gather_k4::<3, 1, 3, 3>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K3132) => {
                        gather_k4::<3, 1, 3, 2>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K3122) => {
                        gather_k4::<3, 1, 2, 2>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K2222) => {
                        gather_k4::<2, 2, 2, 2>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K1333) => {
                        gather_k4::<1, 3, 3, 3>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K1332) => {
                        gather_k4::<1, 3, 3, 2>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K1331) => {
                        gather_k4::<1, 3, 3, 1>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K1323) => {
                        gather_k4::<1, 3, 2, 3>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K1322) => {
                        gather_k4::<1, 3, 2, 2>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K1321) => {
                        gather_k4::<1, 3, 2, 1>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K1313) => {
                        gather_k4::<1, 3, 1, 3>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K1312) => {
                        gather_k4::<1, 3, 1, 2>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K1222) => {
                        gather_k4::<1, 2, 2, 2>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K1223) => {
                        gather_k4::<1, 2, 2, 3>(self, state, mem1, mem2, count, bytes, out)
                    }
                    (4, K1233) => {
                        gather_k4::<1, 2, 3, 3>(self, state, mem1, mem2, count, bytes, out)
                    }
                    _ => {
                        tried_specialized = false;
                        None
                    }
                }
            } else {
                tried_specialized = false;
                None
            };
            if tried_specialized {
                specialized
            } else {
                match (steps, plan.position_kind) {
                    (3, 2) => gather_le16::<3, 2>(self, state, mem1, mem2, count, bytes, out),
                    (3, 3) => gather_le16::<3, 3>(self, state, mem1, mem2, count, bytes, out),
                    (3, _) => gather_le16::<3, 0>(self, state, mem1, mem2, count, bytes, out),
                    (4, 2) => gather_le16::<4, 2>(self, state, mem1, mem2, count, bytes, out),
                    (4, 3) => gather_le16::<4, 3>(self, state, mem1, mem2, count, bytes, out),
                    (4, _) => gather_le16::<4, 0>(self, state, mem1, mem2, count, bytes, out),
                    (5, 2) => gather_le16::<5, 2>(self, state, mem1, mem2, count, bytes, out),
                    (5, 3) => gather_le16::<5, 3>(self, state, mem1, mem2, count, bytes, out),
                    (5, _) => gather_le16::<5, 0>(self, state, mem1, mem2, count, bytes, out),
                    (2, 2) => gather_le16::<2, 2>(self, state, mem1, mem2, count, bytes, out),
                    (2, 3) => gather_le16::<2, 3>(self, state, mem1, mem2, count, bytes, out),
                    _ => None,
                }
            }
        } else {
            None
        };
        let emitted = match fast {
            Some(emitted) => emitted,
            None => {
                let mut arrays = [(mem1, 0, 0); MAX_GATHER_STEPS];
                for (step, array) in plan.steps[..steps].iter().zip(&mut arrays) {
                    if step.kind >= 2 {
                        let index = usize::from(step.array);
                        let base =
                            state.cp[0xA0 + index].wrapping_add(u32::from(step.array_offset));
                        let stride = state.cp[0xB0 + index];
                        *array = if base >= 0x1000_0000 {
                            (mem2, base - 0x1000_0000, stride)
                        } else {
                            (mem1, base, stride)
                        };
                    }
                }
                match steps {
                    1 => gather_unrolled::<1>(self, &arrays, count, bytes, out),
                    2 => gather_unrolled::<2>(self, &arrays, count, bytes, out),
                    3 => gather_unrolled::<3>(self, &arrays, count, bytes, out),
                    4 => gather_unrolled::<4>(self, &arrays, count, bytes, out),
                    5 => gather_unrolled::<5>(self, &arrays, count, bytes, out),
                    6 => gather_unrolled::<6>(self, &arrays, count, bytes, out),
                    7 => gather_unrolled::<7>(self, &arrays, count, bytes, out),
                    8 => gather_unrolled::<8>(self, &arrays, count, bytes, out),
                    _ => gather_planned(
                        &plan.steps[..steps],
                        &arrays[..steps],
                        self,
                        count,
                        bytes,
                        out,
                    ),
                }?
            }
        };
        GatherStatistics::count(steps <= UNROLLED_GATHER_STEPS, emitted);
        Some((emitted, emitted * self.direct_size))
    }

    /// Resolve indexed attributes from guest RAM at draw-issue time into compact raw
    /// direct attribute bytes for the display/worker thread to dequantize.
    fn gather_direct_into(
        &self,
        count: usize,
        mut bytes: &[u8],
        state: &State,
        read: &mut impl VertexSource,
        out: &mut Vec<u8>,
    ) -> (usize, usize) {
        let direct_size = self.direct_size;
        let needed = count * direct_size;
        if out.len() < needed {
            out.resize(needed, 0);
        }
        let pos_mode = self.modes[0];
        let pos_off = usize::from(self.offsets[0]);
        let pos_size = self.position.size();
        let pos_base = state.cp[0xA0];
        let pos_stride = state.cp[0xB0];
        let (ops_buf, op_count) = self.build_gather_ops(state);
        let ops = &ops_buf[..op_count];

        let mut emitted = 0usize;
        let mut dst = &mut out[..needed];
        let matrix_bytes = self.matrix_bytes;

        for _ in 0..count {
            let (vertex, rest) = bytes.split_at(self.size);
            bytes = rest;

            // Check position index first so dropped (all-ones) vertices emit no bytes.
            let pos_addr = if pos_mode == 2 {
                let index = u32::from(vertex[pos_off]);
                if index == 0xFF {
                    continue;
                }
                Some(pos_base.wrapping_add(index.wrapping_mul(pos_stride)))
            } else if pos_mode == 3 {
                let index = u32::from(u16::from_be_bytes([vertex[pos_off], vertex[pos_off + 1]]));
                if index == 0xFFFF {
                    continue;
                }
                Some(pos_base.wrapping_add(index.wrapping_mul(pos_stride)))
            } else {
                None
            };

            let (mut slot, next_dst) = dst.split_at_mut(direct_size);
            dst = next_dst;

            if matrix_bytes != 0 {
                let (head, tail) = slot.split_at_mut(matrix_bytes);
                copy_bytes(head, &vertex[..matrix_bytes]);
                slot = tail;
            }

            if let Some(addr) = pos_addr {
                let (head, tail) = slot.split_at_mut(pos_size);
                read.copy_into(addr, head);
                slot = tail;
            } else if pos_mode == 1 {
                let (head, tail) = slot.split_at_mut(pos_size);
                copy_bytes(head, &vertex[pos_off..pos_off + pos_size]);
                slot = tail;
            }

            for op in ops {
                let size = usize::from(op.size);
                let off = usize::from(op.src_off);
                let (head, tail) = slot.split_at_mut(size);
                slot = tail;
                match op.mode {
                    1 => copy_bytes(head, &vertex[off..off + size]),
                    2 => {
                        let idx = u32::from(vertex[off]);
                        let addr = op.base.wrapping_add(idx.wrapping_mul(op.stride));
                        read.copy_into(addr, head);
                    }
                    _ => {
                        let idx = u32::from(u16::from_be_bytes([vertex[off], vertex[off + 1]]));
                        let addr = op.base.wrapping_add(idx.wrapping_mul(op.stride));
                        read.copy_into(addr, head);
                    }
                }
            }

            emitted += 1;
        }

        (emitted, emitted * direct_size)
    }

    fn decode(
        &self,
        count: usize,
        bytes: &[u8],
        state: &State,
        read: &mut impl VertexSource,
    ) -> Vec<Vertex> {
        let mut vertices = Vec::new();
        self.decode_into(count, bytes, state, read, &mut vertices);
        vertices
    }

    fn decode_into(
        &self,
        count: usize,
        mut bytes: &[u8],
        state: &State,
        read: &mut impl VertexSource,
        vertices: &mut Vec<Vertex>,
    ) {
        vertices.clear();
        vertices.reserve(count);
        let matrices = matrix_indices(state);
        for _ in 0..count {
            let (vertex, rest) = bytes.split_at(self.size);
            self.append_vertex(vertex, matrices, state, read, vertices);
            bytes = rest;
        }
    }

    /// [`Self::decode_into`] for a direct layout, whose `count` vertices fill `bytes`: an
    /// attribute at a time across the draw's vertices, each with a loop for its format, so the
    /// formats are matched once for each draw rather than once for each vertex.
    fn decode_direct_into(
        &self,
        count: usize,
        bytes: &[u8],
        state: &State,
        vertices: &mut Vec<Vertex>,
    ) {
        debug_assert!(self.direct && self.size * count == bytes.len());
        let [position_matrix, texture_matrices @ ..] = matrix_indices(state);
        vertices.clear();
        // Attributes the layout leaves out stay zero, as `append_vertex` has them.
        vertices.resize(
            count,
            Vertex {
                position_matrix,
                texture_matrices,
                ..Vertex::default()
            },
        );
        let size = self.size;
        if size == 0 {
            return;
        }
        let vertices = vertices.as_mut_slice();
        let offset = |attribute: usize| usize::from(self.offsets[attribute]);
        if self.matrix_mask == 1 {
            for (vertex, row) in vertices.iter_mut().zip(bytes.chunks_exact(size)) {
                vertex.position_matrix = row[0] & 63;
            }
        } else if self.matrix_bytes != 0 {
            for (vertex, row) in vertices.iter_mut().zip(bytes.chunks_exact(size)) {
                let mut mask = self.matrix_mask;
                for &index in &row[..self.matrix_bytes] {
                    match (mask.trailing_zeros() as usize).checked_sub(1) {
                        None => vertex.position_matrix = index & 63,
                        Some(texture) => vertex.texture_matrices[texture] = index & 63,
                    }
                    mask &= mask - 1;
                }
            }
        }
        if self.modes[0] != 0 {
            let at = offset(0);
            if self.position.count == 2 {
                self.position
                    .column(vertices, bytes, size, at, |vertex, [x, y]| {
                        vertex.position = [x, y, 0.0];
                    });
            } else {
                self.position
                    .column(vertices, bytes, size, at, |vertex, position| {
                        vertex.position = position;
                    });
            }
        }
        if self.modes[1] != 0 {
            let at = offset(1);
            if self.normal.count == 3 {
                self.normal
                    .column(vertices, bytes, size, at, |vertex, normal| {
                        vertex.normals[0] = normal;
                    });
            } else {
                self.normal
                    .column(vertices, bytes, size, at, |vertex, values: [f32; 9]| {
                        vertex.normals = std::array::from_fn(|i| {
                            [values[i * 3], values[i * 3 + 1], values[i * 3 + 2]]
                        });
                    });
            }
        }
        for channel in 0..2 {
            if self.modes[2 + channel] != 0 {
                colour_column(
                    vertices,
                    bytes,
                    size,
                    offset(2 + channel),
                    channel,
                    self.colours[channel].0,
                );
            }
        }
        let mut mask = self.texture_mask;
        while mask != 0 {
            let texture = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let spec = self.textures[texture];
            let at = offset(4 + texture);
            if spec.count == 1 {
                spec.column(vertices, bytes, size, at, |vertex, [s]| {
                    vertex.textures[texture] = [s, 0.0];
                });
            } else {
                spec.column(vertices, bytes, size, at, |vertex, st| {
                    vertex.textures[texture] = st;
                });
            }
        }
    }

    fn append_vertex(
        &self,
        bytes: &[u8],
        mut matrices: [u8; 9],
        state: &State,
        context: &mut impl VertexSource,
        vertices: &mut Vec<Vertex>,
    ) {
        let matrix_bytes = &bytes[..self.matrix_bytes];
        let mut mask = self.matrix_mask;
        for &index in matrix_bytes {
            matrices[mask.trailing_zeros() as usize] = index & 63;
            mask &= mask - 1;
        }
        let mode = self.mode(0);
        let position_bytes = &bytes[usize::from(self.offsets[0])..];
        let position = match mode {
            0 => [0.0; 3],
            1 => self
                .position
                .decode(&position_bytes[..self.position.size()]),
            _ => {
                let index = read_index(position_bytes, mode);
                let skipped = if mode == 2 { 0xFF } else { 0xFFFF };
                if index == skipped {
                    return;
                }
                self.position
                    .read_indexed(array_address(state, 0, index), context)
            }
        };
        let mut normals = [[0.0; 3]; 3];
        let mode = self.mode(1);
        if mode != 0 {
            let normal_bytes = &bytes[usize::from(self.offsets[1])..];
            if self.split_normals {
                let triple = ComponentSpec {
                    count: 3,
                    bytes: self.normal.bytes / 3,
                    ..self.normal
                };
                let indices = normal_bytes.chunks_exact((mode - 1) as usize);
                for (offset, (normal, index)) in normals.iter_mut().zip(indices).enumerate() {
                    let address = array_address(state, 1, read_index(index, mode))
                        .wrapping_add((offset * triple.size()) as u32);
                    *normal = triple.read_indexed(address, context);
                }
            } else if self.normal.count == 3 {
                normals[0] = self.normal.read(normal_bytes, mode, 1, state, context);
            } else {
                let values: [f32; 9] = self.normal.read(normal_bytes, mode, 1, state, context);
                normals =
                    std::array::from_fn(|i| [values[i * 3], values[i * 3 + 1], values[i * 3 + 2]]);
            }
        }
        let colours = std::array::from_fn(|channel| {
            let mode = self.mode(2 + channel);
            if mode == 0 {
                [0; 4]
            } else {
                colour(
                    &bytes[usize::from(self.offsets[2 + channel])..],
                    mode,
                    (2 + channel) as u8,
                    self.colours[channel],
                    state,
                    context,
                )
            }
        });
        let mut textures = [[0.0; 2]; 8];
        let mut mask = self.texture_mask;
        while mask != 0 {
            let texture = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            textures[texture] = self.textures[texture].read(
                &bytes[usize::from(self.offsets[4 + texture])..],
                self.mode(4 + texture),
                (4 + texture) as u8,
                state,
                context,
            );
        }
        let [position_matrix, texture_matrices @ ..] = matrices;
        vertices.push(Vertex {
            position_matrix,
            texture_matrices,
            position,
            normals,
            colours,
            textures,
        });
    }
}

fn matrix_indices(state: &State) -> [u8; 9] {
    let lo = state.cp(0x30);
    let hi = state.cp(0x40);
    std::array::from_fn(|i| {
        let value = if i < 5 {
            lo >> (6 * i)
        } else {
            hi >> (6 * (i - 5))
        };
        (value & 63) as u8
    })
}

fn read_index(bytes: &[u8], mode: u32) -> u32 {
    if mode == 2 {
        u32::from(bytes[0])
    } else {
        u32::from(read_u16(bytes))
    }
}

fn colour_size(format: u32) -> usize {
    match format {
        0 | 3 => 2,
        1 | 4 => 3,
        _ => 4,
    }
}

fn array_address(state: &State, array: u8, index: u32) -> u32 {
    let array = usize::from(array);
    state.cp[0xA0 + array].wrapping_add(index.wrapping_mul(state.cp[0xB0 + array]))
}

#[derive(Clone, Copy, Debug)]
enum ComponentFormat {
    U8,
    I8,
    U16,
    I16,
    F32,
}

impl ComponentFormat {
    fn width(self) -> usize {
        match self {
            Self::U8 | Self::I8 => 1,
            Self::U16 | Self::I16 => 2,
            Self::F32 => 4,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ComponentSpec {
    count: u8,
    bytes: u8,
    format: ComponentFormat,
    scale: f32,
}

impl ComponentSpec {
    fn coordinate(fields: u32, base_count: usize, byte_dequant: bool) -> Self {
        let format = match (fields >> 1) & 7 {
            0 => ComponentFormat::U8,
            1 => ComponentFormat::I8,
            2 => ComponentFormat::U16,
            3 => ComponentFormat::I16,
            _ => ComponentFormat::F32,
        };
        let shift = if format.width() == 1 && !byte_dequant {
            0
        } else {
            (fields >> 4) & 31
        };
        let count = base_count + (fields & 1) as usize;
        Self {
            count: count as u8,
            bytes: (count * format.width()) as u8,
            format,
            scale: f32::from_bits((127 - shift) << 23),
        }
    }

    fn normal(vat: u32) -> Self {
        let (format, scale) = match (vat >> 10) & 7 {
            1 => (ComponentFormat::I8, 1.0 / 64.0),
            3 => (ComponentFormat::I16, 1.0 / 16384.0),
            _ => (ComponentFormat::F32, 1.0),
        };
        let count = if vat & 0x200 == 0 { 3 } else { 9 };
        Self {
            count: count as u8,
            bytes: (count * format.width()) as u8,
            format,
            scale,
        }
    }

    fn size(self) -> usize {
        usize::from(self.bytes)
    }

    fn read<const N: usize>(
        self,
        bytes: &[u8],
        mode: u32,
        array: u8,
        state: &State,
        context: &mut impl VertexSource,
    ) -> [f32; N] {
        if mode == 1 {
            self.decode(&bytes[..self.size()])
        } else {
            self.read_indexed(
                array_address(state, array, read_index(bytes, mode)),
                context,
            )
        }
    }

    fn read_indexed<const N: usize>(
        self,
        address: u32,
        context: &mut impl VertexSource,
    ) -> [f32; N] {
        context.decode(address, self.size(), |bytes| self.decode(bytes))
    }

    /// Decodes the component of each direct vertex of `size` bytes in `bytes` at `offset`, all
    /// `N` of its values, as [`Self::decode`] does, and gives them to `store` with the vertex.
    #[inline(always)]
    fn column<const N: usize>(
        self,
        vertices: &mut [Vertex],
        bytes: &[u8],
        size: usize,
        offset: usize,
        store: impl Fn(&mut Vertex, [f32; N]),
    ) {
        debug_assert_eq!(usize::from(self.count), N);
        let scale = self.scale;
        let rows = vertices.iter_mut().zip(bytes.chunks_exact(size));
        match self.format {
            ComponentFormat::U8 => {
                column_words(rows, offset, |[value]| f32::from(value) * scale, store)
            }
            ComponentFormat::I8 => column_words(
                rows,
                offset,
                |value| i8::from_be_bytes(value) as f32 * scale,
                store,
            ),
            ComponentFormat::U16 => column_words(
                rows,
                offset,
                |value| u16::from_be_bytes(value) as f32 * scale,
                store,
            ),
            ComponentFormat::I16 => column_words(
                rows,
                offset,
                |value| i16::from_be_bytes(value) as f32 * scale,
                store,
            ),
            ComponentFormat::F32 => column_words(rows, offset, f32::from_be_bytes, store),
        }
    }

    fn decode<const N: usize>(self, bytes: &[u8]) -> [f32; N] {
        let scale = self.scale;
        match self.format {
            ComponentFormat::U8 => decode_words(bytes, |[value]| f32::from(value) * scale),
            ComponentFormat::I8 => {
                decode_words(bytes, |value| i8::from_be_bytes(value) as f32 * scale)
            }
            ComponentFormat::U16 => {
                decode_words(bytes, |value| u16::from_be_bytes(value) as f32 * scale)
            }
            ComponentFormat::I16 => {
                decode_words(bytes, |value| i16::from_be_bytes(value) as f32 * scale)
            }
            ComponentFormat::F32 => decode_words(bytes, f32::from_be_bytes),
        }
    }
}

fn decode_words<const N: usize, const WIDTH: usize>(
    bytes: &[u8],
    decode: impl Fn([u8; WIDTH]) -> f32,
) -> [f32; N] {
    let (words, _) = bytes.as_chunks::<WIDTH>();
    if let Some(words) = words.first_chunk::<N>() {
        return words.map(decode);
    }
    let mut values = [0.0; N];
    for (value, &word) in values.iter_mut().zip(words) {
        *value = decode(word);
    }
    values
}

/// The loop of [`ComponentSpec::column`] for one format: `N` words of `WIDTH` bytes at
/// `offset` in each row.
#[inline(always)]
fn column_words<'a, const N: usize, const WIDTH: usize>(
    rows: impl Iterator<Item = (&'a mut Vertex, &'a [u8])>,
    offset: usize,
    decode: impl Fn([u8; WIDTH]) -> f32,
    store: impl Fn(&mut Vertex, [f32; N]),
) {
    for (vertex, row) in rows {
        let (words, _) = row[offset..].as_chunks::<WIDTH>();
        let words: &[[u8; WIDTH]; N] = words
            .first_chunk()
            .expect("a direct attribute lies within its vertex");
        store(vertex, words.map(&decode));
    }
}

/// [`decode_colour`] of colour `channel` of each direct vertex of `size` bytes in `bytes`, at
/// `offset`, in `format`, with a loop for the format.
fn colour_column(
    vertices: &mut [Vertex],
    bytes: &[u8],
    size: usize,
    offset: usize,
    channel: usize,
    format: u32,
) {
    /// The loop for colours of `N` bytes in format `FORMAT`.
    #[inline(always)]
    fn each<const N: usize, const FORMAT: u32>(
        vertices: &mut [Vertex],
        bytes: &[u8],
        size: usize,
        offset: usize,
        channel: usize,
    ) {
        for (vertex, row) in vertices.iter_mut().zip(bytes.chunks_exact(size)) {
            let colour: &[u8; N] = row[offset..]
                .first_chunk()
                .expect("a direct colour lies within its vertex");
            vertex.colours[channel] = decode_colour(colour, FORMAT);
        }
    }
    match format {
        0 => each::<2, 0>(vertices, bytes, size, offset, channel),
        1 => each::<3, 1>(vertices, bytes, size, offset, channel),
        2 => each::<4, 2>(vertices, bytes, size, offset, channel),
        3 => each::<2, 3>(vertices, bytes, size, offset, channel),
        4 => each::<3, 4>(vertices, bytes, size, offset, channel),
        _ => each::<4, 5>(vertices, bytes, size, offset, channel),
    }
}

fn colour(
    bytes: &[u8],
    mode: u32,
    array: u8,
    (format, size): (u32, usize),
    state: &State,
    context: &mut impl VertexSource,
) -> [u8; 4] {
    if mode == 1 {
        decode_colour(&bytes[..size], format)
    } else {
        let address = array_address(state, array, read_index(bytes, mode));
        context.decode(address, size, |bytes| decode_colour(bytes, format))
    }
}

#[inline(always)]
fn decode_colour(bytes: &[u8], format: u32) -> [u8; 4] {
    match format {
        0 => {
            let value = read_u16(bytes);
            [
                widen5((value >> 11) as u8),
                widen6((value >> 5) as u8 & 63),
                widen5(value as u8 & 31),
                255,
            ]
        }
        1 | 2 => [bytes[0], bytes[1], bytes[2], 255],
        3 => {
            let value = read_u16(bytes);
            [
                ((value >> 12) as u8) * 17,
                ((value >> 8) as u8 & 15) * 17,
                ((value >> 4) as u8 & 15) * 17,
                (value as u8 & 15) * 17,
            ]
        }
        4 => {
            let value = u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]);
            [
                widen6((value >> 18) as u8 & 63),
                widen6((value >> 12) as u8 & 63),
                widen6((value >> 6) as u8 & 63),
                widen6(value as u8 & 63),
            ]
        }
        _ => [bytes[0], bytes[1], bytes[2], bytes[3]],
    }
}

fn widen5(value: u8) -> u8 {
    (value << 3) | (value >> 2)
}

fn widen6(value: u8) -> u8 {
    (value << 2) | (value >> 4)
}

#[cfg(test)]
mod state_tests {
    use super::*;

    #[test]
    fn register_deltas_rebuild_each_state_without_copying_the_live_banks() {
        let mut state = State::new();
        let mut mirror = RegisterMirror::new(&state);
        let mut worker = state.clone();
        let statistics = Cell::new(DeltaStatistics::default());
        let mut changes = Vec::new();
        let mut step = |state: &State, worker: &mut State, mirror: &mut RegisterMirror| {
            changes.clear();
            let same = mirror.same(state);
            let mut counted = statistics.get();
            mirror.record_changes(state, &mut changes, &mut counted);
            statistics.set(counted);
            assert!(!same || changes.is_empty());
            assert!(changes.windows(2).all(|pair| pair[0].0 < pair[1].0));
            let versions = worker.bank_versions();
            assert!(worker.apply_register_delta(&changes));
            assert_eq!(*worker, *state);
            assert!(mirror.same(state));
            // Only banks with changed words take new stamps on the worker.
            let changed = worker.bank_versions();
            assert_eq!(
                versions
                    .iter()
                    .zip(changed)
                    .filter(|(a, b)| **a != *b)
                    .count(),
                (0..7)
                    .filter(|&bank| changes.iter().any(|&(at, _)| {
                        (BANK_STARTS[bank]..BANK_STARTS[bank + 1]).contains(&usize::from(at))
                    }))
                    .count()
            );
            changes.len()
        };
        // The worker's state starts shared with the live state; its first changes copy
        // the banks they touch.
        state.write_cp(0x50, 0x1234);
        state.write_xf_words(0x10, &[[0, 0, 0, 1], [0, 0, 0, 2]]);
        let before = BankStatistics::current();
        assert_eq!(step(&state, &mut worker, &mut mirror), 3);
        // Words in several quarters and banks, the XF registers, the BP mask, and words set
        // back to the value the worker already has.
        state.write_xf_words(0x530, &[[1, 2, 3, 4]; 20]);
        state.write_xf(0x1009, 2);
        state.write_bp(0xFE, 0x00_00FF);
        state.write_bp(0x41, 0x12_3456);
        state.write_cp(0x50, 7);
        state.write_cp(0x50, 0x1234);
        assert_eq!(step(&state, &mut worker, &mut mirror), 22);
        state.write_bp(0x28, 0x11);
        assert_eq!(step(&state, &mut worker, &mut mirror), 1);
        assert_eq!(step(&state, &mut worker, &mut mirror), 0);
        state.write_xf(0x0FF, 9);
        state.write_xf(0x0FF, 0);
        assert_eq!(step(&state, &mut worker, &mut mirror), 0);
        assert_eq!(statistics.get().deltas, 3);
        assert_eq!(statistics.get().words, 26);
        // Neither the live state nor the worker's copied a bank after the first changes.
        let after = BankStatistics::current();
        assert!(after.copies - before.copies <= 4);
        let copies = after.copies;
        state.write_cp(0x50, 1);
        state.write_bp(0x28, 0x12);
        step(&state, &mut worker, &mut mirror);
        assert_eq!(BankStatistics::current().copies, copies);
        // A state the mirror has never seen is compared in full.
        let other = State::from_register_words(&std::array::from_fn(|index| {
            (index as u32).wrapping_mul(0x9E37) & 0xFF_FFFF
        }))
        .unwrap();
        assert!(step(&other, &mut worker, &mut mirror) > 1000);
    }

    #[test]
    fn register_deltas_out_of_order_or_out_of_range_are_rejected() {
        let mut state = State::new();
        let before = state.clone();
        assert!(!state.apply_register_delta(&[(2, 1), (1, 1)]));
        assert!(!state.apply_register_delta(&[(1, 1), (1, 2)]));
        assert!(!state.apply_register_delta(&[(State::REGISTER_SNAPSHOT_WORDS as u16, 1)]));
        assert!(!state.apply_register_delta(&[(BANK_STARTS[6] as u16, 0x100_0000)]));
        assert_eq!(state, before);
        assert!(state.apply_register_delta(&[(0x50, 3), (BANK_STARTS[7] as u16, 0xFF)]));
        assert_eq!([state.cp(0x50), state.bp(0xFE)], [3, 0xFF]);
    }

    #[test]
    fn indexed_draw_disambiguates_a_wide_array_range() {
        let mut state = State::new();
        state.write_cp(0x50, 3 << 9);
        state.write_cp(0xa0, 0x8000);
        state.write_cp(0xb0, 32);
        let layout = Layout::new(&state, 0);
        let arrays = VertexArrays {
            layout: &layout,
            state: &state,
            bytes: &[0, 0, 0, 1, 0xff, 0xff],
            format: 0,
            bounds: None,
        };
        let overlaps = |address, start, length| start <= address && address - start < length;
        assert!(!arrays.may_overlap(|start, length| overlaps(0x9000, start, length as u32)));
        assert!(arrays.may_overlap(|start, length| overlaps(0x8021, start, length as u32)));
    }

    #[test]
    fn indexed_draws_report_every_array_read_that_meets_a_range() {
        let mut seed = 0x0f1e_2d3c_4b5a_6978u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut reads = 0;
        for case in 0..20_000 {
            let mut state = State::new();
            state.write_cp(0x50, next() as u32 & 0x1_FFFF);
            state.write_cp(0x60, next() as u32 & 0xFFFF);
            for register in [0x70, 0x80, 0x90] {
                state.write_cp(register, next() as u32);
            }
            for array in 0..12 {
                // Arrays in both banks, some near the top of the address space.
                let base = match next() % 8 {
                    0 => 0xFFFF_0000 | next() as u32 & 0xFFFF,
                    1..4 => 0x1000_0000 | next() as u32 & 0x3_FFFF,
                    _ => next() as u32 & 0x3_FFFF,
                };
                state.write_cp(0xA0 + array, base);
                state.write_cp(0xB0 + array, next() as u32 & 0xFF);
            }
            let layout = Layout::new(&state, 0);
            if layout.direct {
                continue;
            }
            let count = (next() % 12) as usize;
            let bytes: Vec<u8> = (0..count * layout.size).map(|_| next() as u8).collect();
            // The guest reads: every array of every vertex, except a dropped position index.
            let mut read = Vec::new();
            for vertex in bytes.chunks_exact(layout.size) {
                for array in 0..12 {
                    let mode = layout.modes[array];
                    if mode < 2 || array >= 4 && layout.texture_mask & 1 << (array - 4) == 0 {
                        continue;
                    }
                    let width = usize::from(mode - 1);
                    let start = usize::from(layout.offsets[array]);
                    let indices = if array == 1 && layout.split_normals {
                        3
                    } else {
                        1
                    };
                    let size = match array {
                        0 => layout.position.size(),
                        1 => layout.normal.size(),
                        2 | 3 => layout.colours[array - 2].1,
                        _ => layout.textures[array - 4].size(),
                    } as u64;
                    for slot in 0..indices {
                        let at = start + slot * width;
                        let index = read_index(&vertex[at..at + width], u32::from(mode));
                        if array == 0 && index == if mode == 2 { 0xFF } else { 0xFFFF } {
                            continue;
                        }
                        let address = u64::from(state.cp[0xA0 + array])
                            + u64::from(index) * u64::from(state.cp[0xB0 + array]);
                        read.push((address, size));
                    }
                }
            }
            let arrays = VertexArrays {
                layout: &layout,
                state: &state,
                bytes: &bytes,
                format: 0,
                bounds: None,
            };
            // A range around one read, and one probably clear of them all.
            let mut ranges = vec![(next() as u32 & 0x1003_FFFF, 1 + (next() % 0x400) as usize)];
            if let Some(&(address, size)) = read.get(case % read.len().max(1)) {
                ranges.push((
                    address.min(u64::from(u32::MAX)) as u32,
                    size.max(1) as usize,
                ));
            }
            for (first, length) in ranges {
                let meets = |address: u64, size: u64| {
                    address < u64::from(first) + length as u64 && u64::from(first) < address + size
                };
                let met = read.iter().any(|&(address, size)| meets(address, size));
                let reported =
                    arrays.may_overlap(|address, size| meets(u64::from(address), size as u64));
                assert!(
                    !met || reported,
                    "case {case}: a read meeting {first:#x}+{length:#x} was not reported"
                );
                reads += usize::from(met);
            }
        }
        assert!(reads > 1000, "only {reads} ranges met a read");
    }

    #[test]
    fn planned_gather_matches_the_generic_gather() {
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        // Any 16-bit index times a stride below 64 from a base below 0x4000 stays inside.
        let mem1: Vec<u8> = (0..0x42_0000).map(|_| next() as u8).collect();
        let mem2: Vec<u8> = (0..0x42_0000).map(|_| next() as u8).collect();
        let (mut planned_out, mut generic_out) = (Vec::new(), Vec::new());
        let (mut gathered, mut failed, mut split) = (0, 0, 0);
        for case in 0..4000 {
            let mut state = State::new();
            state.write_cp(0x50, next() as u32 & 0x1_FFFF);
            state.write_cp(0x60, next() as u32 & 0xFFFF);
            for register in [0x70, 0x80, 0x90] {
                state.write_cp(register, next() as u32);
            }
            for array in 0..12 {
                // Every 16th case can read past the end of MEM1 or MEM2, and half the arrays
                // of the others lie in MEM2.
                let bank = if next() & 1 == 0 { 0 } else { 0x1000_0000 };
                let base = if case % 16 == 0 {
                    bank | 0x41_FFF0
                } else {
                    bank | (next() as u32 & 0x3FFF)
                };
                state.write_cp(0xA0 + array, base);
                state.write_cp(0xB0 + array, next() as u32 & 0x3F);
            }
            let layout = Layout::new(&state, 0);
            if layout.direct {
                continue;
            }
            let count = (next() % 40) as usize;
            let mut bytes: Vec<u8> = (0..count * layout.size).map(|_| next() as u8).collect();
            if layout.modes[0] >= 2 {
                // Drop every fifth vertex with an all-ones position index.
                let offset = usize::from(layout.offsets[0]);
                let width = usize::from(layout.modes[0] - 1);
                for vertex in bytes.chunks_exact_mut(layout.size).step_by(5) {
                    vertex[offset..offset + width].fill(0xFF);
                }
            }
            split += usize::from(layout.split_normals);
            let planned = layout.gather_direct_banks(
                count,
                &bytes,
                &state,
                Bank::new(&mem1),
                Bank::new(&mem2),
                &mut planned_out,
            );
            let mut memory = VertexMemory::new(&mem1, &mem2);
            let generic =
                layout.gather_direct_into(count, &bytes, &state, &mut memory, &mut generic_out);
            match planned {
                Some((emitted, length)) => {
                    assert!(!memory.failed, "case {case}");
                    assert_eq!((emitted, length), generic, "case {case}");
                    assert_eq!(planned_out[..length], generic_out[..length], "case {case}");
                    gathered += 1;
                }
                None => {
                    assert!(memory.failed, "case {case}");
                    failed += 1;
                }
            }
        }
        assert!(gathered > 1000 && failed > 50 && split > 100);
    }

    #[test]
    fn bank_stamps_from_different_threads_never_match() {
        let stamps = || {
            let mut state = State::new();
            let mut stamps = state.bank_versions().to_vec();
            for value in 1..=1000 {
                state.write_cp(0x50, value);
                stamps.push(state.bank_versions()[0]);
            }
            stamps
        };
        let other = std::thread::spawn(stamps).join().unwrap();
        let mine = stamps();
        let unique: std::collections::HashSet<u64> = mine.iter().chain(&other).copied().collect();
        assert_eq!(unique.len(), mine.len() + other.len());
        assert!(!unique.contains(&0));
    }

    #[test]
    fn writes_copy_shared_banks_into_banks_recycled_snapshots_gave_back() {
        let mut state = State::new();
        state.write_cp(0x50, 1);
        // A snapshot shares every bank, so the next write copies the CP bank.
        let first = state.clone();
        state.write_cp(0x50, 2);
        assert_eq!(
            BankStatistics::current(),
            BankStatistics {
                copies: 1,
                ..BankStatistics::default()
            }
        );
        assert_eq!([first.cp(0x50), state.cp(0x50)], [1, 2]);
        // Only the first snapshot's old CP bank is unshared; the others are the live state's.
        let banks = first.shared_register_banks().map(Arc::as_ptr);
        first.recycle();
        assert_eq!(BankStatistics::current().recycled, 1);
        let second = state.clone();
        state.write_cp(0x50, 3);
        state.write_bp(0x20, 7);
        assert_eq!(
            BankStatistics::current(),
            BankStatistics {
                copies: 3,
                reuses: 1,
                recycled: 1,
                ..BankStatistics::default()
            }
        );
        assert_eq!(Arc::as_ptr(&state.cp), banks[0]);
        assert_eq!([second.cp(0x50), state.cp(0x50)], [2, 3]);
        assert_eq!([second.bp(0x20), state.bp(0x20)], [0, 7]);
        assert_eq!(*state.cp, {
            let mut words = second.cp.to_vec();
            words[0x50] = 3;
            words
        });
        // A bank another state still holds is not taken.
        let third = state.clone();
        let kept = third.clone();
        third.recycle();
        assert_eq!(BankStatistics::current().recycled, 1);
        assert!(kept.valid_state());
    }

    #[test]
    fn banks_dropped_on_another_thread_come_back_for_the_next_copies() {
        let mut state = State::new();
        state.write_cp(0x50, 1);
        let first = state.clone();
        // Copies the CP bank: the snapshot now holds the old one alone.
        state.write_cp(0x50, 2);
        let second = state.clone();
        let old_cp = Arc::as_ptr(&first.cp);
        let returned = std::thread::spawn(move || {
            let mut returned = ReturnedBanks::default();
            returned.take(first);
            returned.take(second);
            returned
        })
        .join()
        .unwrap();
        let mut returned = returned;
        returned.give_back();
        // The first snapshot alone held its CP bank; every other bank was shared with the
        // live state, as was the second snapshot's every bank.
        let statistics = BankStatistics::current();
        assert_eq!([statistics.returned, statistics.released], [1, 13]);
        let snapshot = state.clone();
        state.write_cp(0x50, 3);
        assert_eq!(Arc::as_ptr(&state.cp), old_cp);
        assert_eq!([snapshot.cp(0x50), state.cp(0x50)], [2, 3]);
        assert_eq!(*state.cp, {
            let mut words = snapshot.cp.to_vec();
            words[0x50] = 3;
            words
        });
        assert_eq!(BankStatistics::current().reuses, 1);
    }

    #[test]
    fn list_cache_runs_lists_in_place_and_promotes_previous_ones() {
        let state = State::new();
        let list = |byte| {
            let mut list = CachedList::new(&state);
            list.contents.bytes = vec![byte; 32];
            list.contents.ends = vec![32];
            list
        };
        let mut cache = ListCache::default();
        for address in 0..LIST_GENERATION_ENTRIES as u32 {
            cache.insert((address * 32, 32), list(address as u8));
        }
        // The next new list rotates the first ones into the previous generation.
        cache.insert((0xFFFF_FFE0, 32), list(0xFF));
        assert!(!cache.current.entries.contains_key(&(32, 32)));
        let total = |cache: &ListCache| cache.current.bytes + cache.previous.bytes;
        let bytes = total(&cache);
        assert!(cache.find((32, 32)).is_some());
        assert!(cache.current.entries.contains_key(&(32, 32)));
        assert_eq!(total(&cache), bytes);
        let take = |cache: &mut ListCache| {
            let contents = std::mem::take(&mut cache.find((32, 32)).unwrap().contents);
            cache.current.bytes -= contents.heap_bytes();
            contents
        };
        let contents = take(&mut cache);
        assert_eq!(contents.bytes, [1; 32]);
        assert_eq!(total(&cache), bytes - contents.heap_bytes());
        cache.put_back((32, 32), contents, Some(4));
        assert_eq!(total(&cache), bytes);
        assert_eq!(cache.find((32, 32)).unwrap().used_formats, 4);
        let contents = take(&mut cache);
        cache.forget((32, 32));
        assert!(cache.find((32, 32)).is_none());
        assert_eq!(total(&cache), bytes - contents.heap_bytes());
        let statistics = ListStatistics::current();
        assert_eq!(
            [statistics.found, statistics.promoted, statistics.inserted],
            [3, 1, LIST_GENERATION_ENTRIES as u64 + 1]
        );
    }

    #[test]
    fn direct_column_decoding_matches_the_vertex_decoder_bit_for_bit() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let bits = |vertex: &Vertex| {
            let vertex = VertexBits::from(*vertex);
            (
                vertex.position_matrix,
                vertex.texture_matrices,
                vertex.position,
                vertex.normals,
                vertex.colours,
                vertex.textures,
            )
        };
        for round in 0..4000 {
            let mut state = State::new();
            // Matrix index bytes and direct attributes (mode 0 or 1 each), or for a gathered
            // draw any modes, which gathering makes direct.
            let gathered = round % 3 == 0;
            let [modes, texture_modes] = if gathered {
                [0xFF, 0xFFFF]
            } else {
                [0x55, 0x5555]
            };
            let lo = (next() as u32 & 0x1FF) | ((next() as u32 & modes) << 9);
            let hi = next() as u32 & texture_modes;
            state.write_cp(0x50, lo);
            state.write_cp(0x60, hi);
            state.write_cp(0x30, next() as u32);
            state.write_cp(0x40, next() as u32);
            let format = (next() % 8) as u8;
            for bank in [0x70, 0x80, 0x90] {
                state.write_cp(bank + format, next() as u32);
            }
            let layout = Layout::new(&state, format);
            let layout = if gathered { layout.as_direct() } else { layout };
            assert!(layout.direct);
            let count = (next() % 40) as usize;
            let bytes: Vec<u8> = (0..layout.size * count).map(|_| next() as u8).collect();
            let mut expected = Vec::new();
            layout.decode_into(
                count,
                &bytes,
                &state,
                &mut |_, _: &mut [u8]| unreachable!(),
                &mut expected,
            );
            let mut vertices = vec![Vertex::default(); 3];
            layout.decode_direct_into(count, &bytes, &state, &mut vertices);
            assert_eq!(vertices.len(), expected.len());
            for (actual, expected) in vertices.iter().zip(&expected) {
                assert_eq!(bits(actual), bits(expected), "round {round}");
            }
        }
    }

    #[test]
    fn direct_layout_cache_keeps_layouts_across_unrelated_cp_writes() {
        let mut state = State::new();
        state.write_cp(0x50, 1 << 9);
        let size = Layout::new(&state, 0).size;
        let bytes = vec![0; size * 3];
        let mut cache = DirectLayoutCache::default();
        let mut vertices = Vec::new();
        let mut decode = |state: &State, format| {
            assert!(cache.decode_fifo(state, format, 3, &bytes, &mut vertices));
            assert_eq!(vertices.len(), 3);
            let LayoutCacheStatistics { hits, misses } = cache.statistics();
            [hits, misses]
        };
        assert_eq!(decode(&state, 0), [0, 1]);
        // Matrix indices and array bases change the CP bank but not the layout.
        state.write_cp(0x30, 5);
        state.write_cp(0xa0, 0x8000);
        assert_eq!(decode(&state, 0), [1, 1]);
        // A gathered draw of the same format has its own layout.
        assert_eq!(decode(&state, 0x80), [1, 2]);
        assert_eq!(decode(&state, 0x80), [2, 2]);
        // A VAT write changes the layout; another format's VAT does not.
        state.write_cp(0x71, 1);
        assert_eq!(decode(&state, 0), [3, 2]);
        // Any change to this format's VAT words rebuilds it, even one that keeps its size.
        state.write_cp(0x70, 1 << 4);
        assert_eq!(Layout::new(&state, 0).size, size);
        assert_eq!(decode(&state, 0), [3, 3]);
    }

    #[test]
    fn xf_word_loads_across_bank_ends_and_keep_unchanged_words() {
        let mut state = State::new();
        let words = [1u32, 2, 3, 4].map(u32::to_be_bytes);
        state.write_xf_words(0x0fe, &words);
        assert_eq!(
            [0x0fe, 0x0ff, 0x100, 0x101].map(|at| state.xf(at)),
            [1, 2, 0, 0]
        );
        state.write_xf_words(0x45f, &words);
        assert_eq!(
            [0x45f, 0x460, 0x461, 0x462].map(|at| state.xf(at)),
            [1, 0, 0, 0]
        );

        state.write_xf_words(0x008, &words);
        let snapshot = state.clone();
        state.write_xf_words(0x008, &words);
        assert!(Arc::ptr_eq(
            &state.xf_memory.banks[0],
            &snapshot.xf_memory.banks[0]
        ));
        state.write_xf_words(0x008, &[1u32, 7, 3, 4].map(u32::to_be_bytes));
        assert_eq!([8, 9, 10, 11].map(|at| state.xf(at)), [1, 7, 3, 4]);
        assert_eq!([8, 9, 10, 11].map(|at| snapshot.xf(at)), [1, 2, 3, 4]);
    }

    #[test]
    fn state_serializes_as_the_flat_register_file() {
        let mut state = State::new();
        state.write_xf(0x0005, 7);
        state.write_xf(0x0610, 9);
        state.write_xf(0x0200, 11); // Outside every bank.
        let snapshot = state.clone();
        state.write_xf(0x0005, 8);
        assert_eq!(snapshot.xf(0x0005), 7, "a snapshot keeps its banks");
        assert_eq!(state.xf(0x0200), 0);

        let json: serde_json::Value = serde_json::to_value(&state).unwrap();
        let flat = json["xf_memory"].as_array().unwrap();
        assert_eq!(flat.len(), XF_MEMORY_WORDS);
        assert_eq!((flat[5].as_u64(), flat[0x610].as_u64()), (Some(8), Some(9)));
        assert_eq!(json["cp"].as_array().unwrap().len(), 256);
        for address in 0..0x1000 {
            let expected = XF_BANKS
                .iter()
                .position(|&(base, words)| (base..base + words).contains(&address))
                .map(|bank| (bank, usize::from(address - XF_BANKS[bank].0)));
            assert_eq!(XfMemory::slot(address), expected, "{address:#x}");
        }
        let restored: State = serde_json::from_value(json).unwrap();
        assert_eq!(restored, state);
        assert!(restored.valid_state());

        let mut short = serde_json::to_value(&state).unwrap();
        short["xf_memory"] = serde_json::json!([0, 1, 2]);
        assert!(
            !serde_json::from_value::<State>(short)
                .unwrap()
                .valid_state()
        );
    }
}
