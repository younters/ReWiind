//! Machine-side capture. Cache entries own their bytes and survive later RAM writes.

use std::{
    borrow::Cow,
    cell::Cell,
    collections::{HashMap, VecDeque},
    rc::Rc,
    sync::Arc,
};

use alchemii_gx::{Primitive, State, VertexBatch};
use alchemii_render::{Band, Command, Range, Sink};

mod provenance;

use provenance::Provenance;

use super::{
    Memory, Renderer,
    copy::{CopyRows, encode_retained},
    indirect::{Indirect, Lookup},
    sampler::Image,
};
use crate::hw::Context;

// Pending copies are indexed by 1 KiB lines so that loads near, but outside,
// a copy's bytes rarely need the exact range scan. Translated code reads this
// map and leaves the few loads that cross a line boundary to the slow path.
pub(crate) const COPY_LINE_SHIFT: u32 = 10;
pub(crate) const MEM1_COPY_LINES: usize = 0x0180_0000 >> COPY_LINE_SHIFT;
pub(crate) const COPY_LINES: usize = MEM1_COPY_LINES + (0x0400_0000 >> COPY_LINE_SHIFT);

// 4 KiB page summary table for Play codegen: bit 0 = any watched texture
// block in this page; bit 1 = any pending EFB copy overlapping this page.
// Matches HoistGroup's 4096-byte span limit so lo/hi checks still need at most two loads.
// MEM1 (24 MiB) is 6 KiB; MEM2 (64 MiB) is 16 KiB.
#[cfg(feature = "play-layout")]
pub(crate) const WATCH_PAGE_SHIFT: u32 = 12;
#[cfg(feature = "play-layout")]
pub(crate) const MEM1_WATCH_PAGES: usize = 0x0180_0000 >> WATCH_PAGE_SHIFT;
#[cfg(feature = "play-layout")]
pub(crate) const WATCH_PAGES: usize = MEM1_WATCH_PAGES + (0x0400_0000 >> WATCH_PAGE_SHIFT);

/// One byte per line, nonzero while a pending copy covers part of the line. One more byte,
/// always zero, follows the last line: Play v2 loads read a line and the next one together.
pub(crate) type CopyLines = Rc<[Cell<u8>; COPY_LINES + 1]>;

/// One byte per 64 KiB page, combining texture-watch (bit 0) and pending-copy (bit 1) flags.
#[cfg(feature = "play-layout")]
pub(crate) type WatchedPages = Rc<[Cell<u8>; WATCH_PAGES]>;

pub(crate) fn no_copy_lines() -> CopyLines {
    let lines: Rc<[Cell<u8>]> = vec![Cell::new(0); COPY_LINES + 1].into();
    lines
        .try_into()
        .expect("copy line map has the requested length")
}

#[cfg(feature = "play-layout")]
pub(crate) fn no_watched_pages() -> WatchedPages {
    let pages: Rc<[Cell<u8>]> = vec![Cell::new(0); WATCH_PAGES].into();
    pages
        .try_into()
        .expect("watched page table has the requested length")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderMode {
    /// Keep the software renderer as the guest's source of copies and EFB reads.
    Mirror,
    /// Use the second renderer's completed EFB readbacks and retained copies.
    External,
}

/// Display copies remembered to find where a field's lines come from.
const DISPLAY_COPIES: usize = 16;
/// A field in more parts than this is shown from RAM.
const MAX_BANDS: usize = 8;

struct DisplayCopy {
    range: Range,
    stride: u32,
    width: usize,
    rows: u32,
}

impl DisplayCopy {
    /// The copy's row at `address`, for a line of the copy's width.
    fn row(&self, address: u32, width: usize) -> Option<u32> {
        let offset = address.checked_sub(self.range.address)?;
        (width == self.width
            && self.stride as usize >= width * 2
            && offset.is_multiple_of(self.stride)
            && offset / self.stride < self.rows)
            .then(|| offset / self.stride)
    }
}

pub(crate) struct Output {
    pub sink: Box<dyn Sink>,
    pub mode: RenderMode,
    capture_texture_keys: bool,
    images: Images,
    next_image: u64,
    copies: VecDeque<(alchemii_render::Copy, CopyRows)>,
    /// The latest display copies, newest last, whether or not RAM has their pixels.
    display_copies: VecDeque<DisplayCopy>,
    pending_copy_pixels: usize,
    copy_pixel_budget: Option<usize>,
    pub gx_copy_resolves: u64,
    copy_lines: CopyLines,
    /// One span per pending generation, sorted by address, then length.
    /// Keep their union separately for the much more frequent overlap tests.
    ordered_copy_spans: Vec<(usize, usize)>,
    copy_spans: Vec<std::ops::Range<usize>>,
    copy_extent: std::ops::Range<usize>,
    /// Blocks proven empty inside marked lines. Tags are aligned physical
    /// addresses, so u32::MAX cannot be a hit.
    clear_copy_blocks: [Cell<u32>; 128],
    /// Per-VAT-format CP bank version whose vertex-independent coarse array span
    /// did not overlap `copy_spans`. Cleared whenever `copy_spans` changes.
    safe_draw_cp: [Cell<u64>; 8],
    skipped_writes: HashMap<Range, Vec<std::ops::Range<usize>>>,
    pub tmem_generation: u64,
    pub ram: Generations,
    pub aspect: Option<Box<super::aspect::Detection>>,
    pub capture_commands: bool,
    last_draw_bp_version: u64,
    last_draw_ram_epoch: u64,
    last_draw_tmem_generation: u64,
    pub(crate) last_draw_images: [Option<Arc<alchemii_render::Image>>; 8],
    /// The RAM each of `last_draw_images` came from: its base, its bytes with every level, and
    /// their generation when it was captured or last confirmed. A rebuild of the watched blocks
    /// keeps these watched, and a draw whose texture registers did not change reuses the images
    /// while their bytes are unchanged.
    last_draw_ranges: [Option<(u32, usize, u64)>; 8],
    pub(crate) last_draw_copy_deps: Vec<u64>,
    /// Scratch for `mark_pending_copy`: the cached textures RAM still held before the mark.
    held_textures: Vec<usize>,
    /// `--stats`: rebuilds of the watched blocks after texture evictions, and draws whose
    /// textures were confirmed unchanged instead of captured again.
    pub watch_rebuilds: u64,
    pub draw_revalidations: u64,
    /// Fields ended since the image cache was last checked for stale entries still watched.
    stale_check_fields: u32,
}

/// `--stats` counters of the blocks watched for texture and copy changes.
#[derive(Clone, Copy, Debug, Default)]
pub struct WatchStatistics {
    pub rebuilds: u64,
    pub mem1_blocks: u64,
    pub mem2_blocks: u64,
    pub revalidations: u64,
    /// Blocks whose bits were cleared after a store stamped them, and the times such
    /// blocks were armed again.
    pub disarms: u64,
    pub rearms: u64,
    /// In-order fills whose page was stamped and disarmed ahead of the stores, and its
    /// blocks.
    pub runs: u64,
    pub run_blocks: u64,
}

#[derive(Default, Clone)]
struct FastImageHasher(u64);

impl std::hash::Hasher for FastImageHasher {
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
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = (self.0.rotate_left(5) ^ (i as u64)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

#[derive(Default, Clone)]
struct FastImageBuildHasher;

impl std::hash::BuildHasher for FastImageBuildHasher {
    type Hasher = FastImageHasher;

    #[inline]
    fn build_hasher(&self) -> FastImageHasher {
        FastImageHasher(0)
    }
}

#[derive(Default)]
struct Images {
    indices: HashMap<Image, usize, FastImageBuildHasher>,
    entries: Vec<Option<CapturedImage>>,
    /// Each entry's RAM bytes as start and end addresses, for a scan that reads only these
    /// (`Output::mark_pending_copy`): `0..0` for a vacant entry or one not captured from RAM.
    spans: Vec<(u32, u64)>,
    vacant: Vec<usize>,
    recent: [Option<(Image, usize)>; 8],
    bytes: usize,
    /// An entry was dropped since the watched blocks were last rebuilt, so blocks only it
    /// watched may still make stores take the slow path.
    evicted: bool,
}

impl Images {
    fn clear(&mut self) {
        self.evicted |= !self.indices.is_empty();
        self.indices.clear();
        self.entries.clear();
        self.spans.clear();
        self.vacant.clear();
        self.recent.fill(None);
        self.bytes = 0;
    }

    fn find(&mut self, map: usize, image: Image) -> Option<usize> {
        if let Some((recent, index)) = self.recent[map]
            && recent == image
        {
            return Some(index);
        }
        let index = self.indices.get(&image).copied()?;
        self.recent[map] = Some((image, index));
        Some(index)
    }

    fn retain(&mut self, mut retain: impl FnMut(&CapturedImage) -> bool) {
        self.indices.retain(|_, &mut index| {
            let entry = &mut self.entries[index];
            if entry.as_ref().is_some_and(&mut retain) {
                return true;
            }
            self.bytes -= entry.as_ref().map_or(0, |entry| entry.total);
            *entry = None;
            self.spans[index] = (0, 0);
            self.vacant.push(index);
            self.evicted = true;
            false
        });
        for recent in &mut self.recent {
            if recent.is_some_and(|(_, index)| self.entries[index].is_none()) {
                *recent = None;
            }
        }
    }

    const MAX_ENTRIES: usize = 2048;

    fn insert(
        &mut self,
        map: usize,
        image: Image,
        mut index: Option<usize>,
        captured: CapturedImage,
    ) {
        // Keep capture IDs on their existing lifetime. The worker also uses them
        // for retained EFB views, and draw packets own references across eviction.
        if let Some(replaced) = index.and_then(|index| self.entries[index].as_ref()) {
            self.bytes -= replaced.total;
        }
        if self.indices.len() >= Self::MAX_ENTRIES || self.bytes + captured.total > 32 * 1024 * 1024
        {
            self.clear();
            index = None;
        }
        self.bytes += captured.total;
        let index = index.unwrap_or_else(|| {
            let index = self.vacant.pop().unwrap_or_else(|| {
                let index = self.entries.len();
                self.entries.push(None);
                self.spans.push((0, 0));
                index
            });
            self.indices.insert(image, index);
            index
        });
        self.spans[index] = captured.base.map_or((0, 0), |base| {
            (base, u64::from(base) + captured.total as u64)
        });
        self.entries[index] = Some(captured);
        self.recent[map] = Some((image, index));
    }
}

struct CapturedImage {
    packet: Arc<alchemii_render::Image>,
    copy_dependencies: Vec<u64>,
    /// The RAM address of an image captured from RAM, whose `total` bytes stay watched.
    base: Option<u32>,
    total: usize,
    ram: u64,
    /// A generation of the `total` bytes at `base` for which RAM still held `packet`'s level
    /// bytes: `ram`, or a later one when only marks of pending copies stamped them since
    /// (`mark_pending_copy`).
    content: u64,
    /// Left out of the watched blocks when they were last rebuilt, being stale
    /// (`Output::stale`).
    unwatched: bool,
    checked_epoch: u64,
    tmem: u64,
}

/// The fields between checks for cached textures gone stale while watched, whose blocks a
/// rebuild then stops watching (`Output::end_field`).
const STALE_CHECK_FIELDS: u32 = 32;

/// Stores keep at most this many skipped spans in a pending copy before it is read back,
/// bounding span storage and the cost of each test of its pending bytes.
const MAX_SKIPPED_SPANS: usize = 32;

impl Output {
    pub fn new(mode: RenderMode, sink: impl Sink + 'static, mem1: usize, mem2: usize) -> Self {
        let provenance = sink.tracks_copy_dependencies().then(Box::default);
        let copy_pixel_budget = sink.pending_copy_pixel_budget();
        Self {
            capture_texture_keys: sink.captures_texture_keys(),
            sink: Box::new(sink),
            mode,
            images: Images::default(),
            next_image: 0,
            copies: VecDeque::new(),
            display_copies: VecDeque::new(),
            pending_copy_pixels: 0,
            copy_pixel_budget,
            gx_copy_resolves: 0,
            copy_lines: no_copy_lines(),
            ordered_copy_spans: Vec::new(),
            copy_spans: Vec::new(),
            copy_extent: 0..0,
            clear_copy_blocks: [const { Cell::new(u32::MAX) }; 128],
            safe_draw_cp: [const { Cell::new(0) }; 8],
            skipped_writes: HashMap::new(),
            tmem_generation: 0,
            ram: Generations {
                provenance,
                ..Generations::new(mem1, mem2)
            },
            aspect: None,
            capture_commands: true,
            last_draw_bp_version: 0,
            last_draw_ram_epoch: 0,
            last_draw_tmem_generation: 0,
            last_draw_images: Default::default(),
            last_draw_ranges: [None; 8],
            last_draw_copy_deps: Vec::new(),
            held_textures: Vec::new(),
            watch_rebuilds: 0,
            draw_revalidations: 0,
            stale_check_fields: 0,
        }
    }

    pub fn restore(&mut self) {
        self.images.clear();
        self.last_draw_bp_version = 0;
        self.last_draw_images = Default::default();
        self.last_draw_ranges = [None; 8];
        self.last_draw_copy_deps.clear();
        self.images.evicted = false;
        for (copy, _) in self.copies.drain(..) {
            self.sink
                .release_copy(copy.range.expect("tracked copy has a destination range"));
        }
        self.pending_copy_pixels = 0;
        self.skipped_writes.clear();
        self.index_copy_pages();
        self.tmem_generation += 1;
        self.ram.invalidate();
        if let Some(aspect) = &mut self.aspect {
            aspect.reset();
        }
    }

    pub fn publish_copy_provenance(&mut self) {
        if let Some(provenance) = &self.ram.provenance {
            self.sink
                .submit(Command::LiveCopyGenerations(provenance.live_generations()));
        }
    }

    #[cold]
    pub fn prepare_copy(
        &mut self,
        new: &alchemii_render::Copy,
        rows: &CopyRows,
        memory: &mut Context<'_>,
    ) {
        let Some(span) = rows.span(new.stride) else {
            return;
        };
        let defer = self.sink.retains_overlapping_copies(new.retained_size());
        let contiguous = new.stride as usize <= rows.bytes;
        // Replacing a tight copy in full is common for successive frames.
        // Until it loses any bytes it owns this whole interval. Older
        // generations already exclude it, and no newer one overlaps it.
        if contiguous
            && let Some(index) = self.copies.iter().rposition(|(old, old_rows)| {
                old.destination == new.destination
                    && old.stride as usize <= old_rows.bytes
                    && old.range.is_some_and(|range| range.bytes == span)
            })
            && let Some(range) = self.copies[index].0.range
            && !self.skipped_writes.contains_key(&range)
        {
            self.discard_copy(index, range);
            return;
        }
        let mut index = 0;
        while index < self.copies.len() {
            let (old, old_rows) = &self.copies[index];
            if self.pending_copy_touches(old, old_rows, new.destination, span)
                && (contiguous
                    || (0..=rows.last).any(|row| {
                        self.pending_copy_touches(
                            old,
                            old_rows,
                            new.destination + row as u32 * new.stride,
                            rows.bytes,
                        )
                    }))
            {
                let old_range = old.range.expect("tracked copies have a RAM range");
                let (old_last, old_bytes) = if old.stride as usize <= old_rows.bytes {
                    (0, old_range.bytes)
                } else {
                    (old_rows.last, old_rows.bytes)
                };
                let covered = (0..=old_last).all(|row| {
                    let start = old.destination + row as u32 * old.stride;
                    let Some(offset) = start.checked_sub(new.destination).map(|n| n as usize)
                    else {
                        return false;
                    };
                    let stride = new.stride as usize;
                    if stride <= rows.bytes {
                        offset + old_bytes <= span
                    } else {
                        offset / stride <= rows.last && offset % stride + old_bytes <= rows.bytes
                    }
                });
                if covered {
                    self.discard_copy(index, old_range);
                    continue;
                }
                if !defer
                    && self.materialize_copy(index, |address, bytes| {
                        memory.write_retained_copy(address, bytes)
                    })
                {
                    continue;
                }
                // If both generations stay resident, the old copy needs only
                // its surviving bytes. This also handles a declined readback.
                if contiguous {
                    self.skip_old_bytes(old_range, new.destination, span);
                } else {
                    for row in 0..=rows.last {
                        let address = new.destination + row as u32 * new.stride;
                        self.skip_old_bytes(old_range, address, rows.bytes);
                    }
                }
                let (old, old_rows) = &self.copies[index];
                if !self.pending_copy_touches(old, old_rows, old_range.address, old_range.bytes) {
                    self.discard_copy(index, old_range);
                    continue;
                }
            }
            index += 1;
        }
    }

    pub fn track_copy(
        &mut self,
        copy: &alchemii_render::Copy,
        rows: CopyRows,
        memory: &mut Context<'_>,
    ) {
        let pixels = Self::copy_pixels(copy);
        let record_limit = if self.copy_pixel_budget.is_some() {
            1024
        } else {
            64
        };
        let mut index = 0;
        while index < self.copies.len()
            && (self.copies.len() >= record_limit
                || self
                    .copy_pixel_budget
                    .is_some_and(|budget| self.pending_copy_pixels + pixels > budget))
        {
            if !self.materialize_copy(index, |address, bytes| {
                memory.write_retained_copy(address, bytes)
            }) {
                index += 1;
            }
        }
        self.pending_copy_pixels += pixels;
        self.copies.push_back((copy.clone(), rows));
        self.index_added_copy(
            copy.range
                .expect("only copies with a RAM range are tracked"),
        );
    }

    fn copy_pixels(copy: &alchemii_render::Copy) -> usize {
        let [width, height] = copy.retained_size();
        width as usize * height as usize
    }

    fn remove_copy(&mut self, index: usize) -> alchemii_render::Copy {
        let (copy, _) = self.copies.remove(index).expect("copy index is valid");
        self.pending_copy_pixels -= Self::copy_pixels(&copy);
        self.index_removed_copy(
            copy.range
                .expect("only copies with a RAM range are tracked"),
        );
        copy
    }

    fn discard_copy(&mut self, index: usize, range: Range) {
        self.remove_copy(index);
        self.skipped_writes.remove(&range);
        self.sink.release_copy(range);
    }

    // A quick negative test for ordinary CPU loads. Each bit covers one line of RAM.
    #[inline(always)]
    fn copy_line(address: u32) -> usize {
        if address >= 0x1000_0000 {
            (address.saturating_sub(0x1000_0000) >> COPY_LINE_SHIFT) as usize + MEM1_COPY_LINES
        } else {
            (address >> COPY_LINE_SHIFT) as usize
        }
    }

    fn copy_lines(address: u32, width: usize) -> std::ops::RangeInclusive<usize> {
        let start = Self::copy_line(address);
        let end = Self::copy_line(
            address.saturating_add(width.saturating_sub(1).min(u32::MAX as usize) as u32),
        );
        start..=end.min(COPY_LINES - 1)
    }

    #[inline(always)]
    #[cfg(feature = "play-layout")]
    fn watch_page(address: u32) -> usize {
        if address >= 0x1000_0000 {
            (address.saturating_sub(0x1000_0000) >> WATCH_PAGE_SHIFT) as usize + MEM1_WATCH_PAGES
        } else {
            (address >> WATCH_PAGE_SHIFT) as usize
        }
    }

    #[cfg(feature = "play-layout")]
    fn watch_pages(address: u32, width: usize) -> std::ops::RangeInclusive<usize> {
        let start = Self::watch_page(address);
        let end = Self::watch_page(
            address.saturating_add(width.saturating_sub(1).min(u32::MAX as usize) as u32),
        );
        start..=end.min(WATCH_PAGES - 1)
    }

    #[inline(always)]
    fn line_marked(&self, line: usize) -> bool {
        self.copy_lines[line.min(COPY_LINES - 1)].get() != 0
    }

    fn index_copy_pages(&mut self) {
        self.last_draw_bp_version = 0;
        // A store to a block a new copy line covers must reach `may_have_copy_line` again.
        self.ram.rearm();
        #[cfg(feature = "play-layout")]
        let pages = &self.ram.watched_pages;
        self.ordered_copy_spans.clear();
        for span in self.copy_spans.drain(..) {
            for line in Self::copy_lines(span.start as u32, span.len()) {
                self.copy_lines[line].set(0);
            }
            #[cfg(feature = "play-layout")]
            for page in Self::watch_pages(span.start as u32, span.len()) {
                pages[page].set(pages[page].get() & !2);
            }
        }
        for (copy, _) in &self.copies {
            let range = copy
                .range
                .expect("only copies with a RAM range are tracked");
            for line in Self::copy_lines(range.address, range.bytes) {
                self.copy_lines[line].set(1);
            }
            #[cfg(feature = "play-layout")]
            for page in Self::watch_pages(range.address, range.bytes) {
                pages[page].set(pages[page].get() | 2);
            }
            self.ordered_copy_spans
                .push((range.address as usize, range.bytes));
        }
        self.ordered_copy_spans.sort_unstable();
        self.merge_copy_spans();
    }

    /// `index_copy_pages` after `range` became a tracked copy's: only its lines and pages
    /// change. A copy can be retained for a long time beside up to a thousand others, and a
    /// whole rebuild walks every line of every one.
    fn index_added_copy(&mut self, range: Range) {
        self.last_draw_bp_version = 0;
        self.ram.rearm();
        self.mark_copy_range(range.address, range.bytes, true);
        let span = (range.address as usize, range.bytes);
        let index = self.ordered_copy_spans.partition_point(|&s| s < span);
        self.ordered_copy_spans.insert(index, span);
        self.merge_copy_spans();
    }

    /// `index_copy_pages` after the tracked copy of `range` was removed: its lines and pages
    /// are cleared, then set again for every copy left that shares a page with it.
    fn index_removed_copy(&mut self, range: Range) {
        self.last_draw_bp_version = 0;
        self.ram.rearm();
        self.mark_copy_range(range.address, range.bytes, false);
        let span = (range.address as usize, range.bytes);
        let index = self
            .ordered_copy_spans
            .binary_search(&span)
            .expect("indexed copy");
        self.ordered_copy_spans.remove(index);
        self.merge_copy_spans();

        // Restore only the part of the union in the lines/pages just cleared.
        // A neighbouring copy can share a page without sharing any bytes.
        #[cfg(feature = "play-layout")]
        let shift = WATCH_PAGE_SHIFT;
        #[cfg(not(feature = "play-layout"))]
        let shift = COPY_LINE_SHIFT;
        let size = 1usize << shift;
        let start = span.0 & !(size - 1);
        let end = (span.0 + span.1).next_multiple_of(size);
        let first = self.copy_spans.partition_point(|s| s.end <= start);
        for index in first..self.copy_spans.len() {
            let other = &self.copy_spans[index];
            if other.start >= end {
                break;
            }
            let from = start.max(other.start);
            self.mark_copy_range(from as u32, end.min(other.end) - from, true);
        }
    }

    /// Set or clear the copy lines and the copy bit of the watched pages of `bytes` at
    /// `address`.
    fn mark_copy_range(&mut self, address: u32, bytes: usize, set: bool) {
        for line in Self::copy_lines(address, bytes) {
            self.copy_lines[line].set(u8::from(set));
        }
        #[cfg(feature = "play-layout")]
        {
            let pages = &self.ram.watched_pages;
            for page in Self::watch_pages(address, bytes) {
                let bits = pages[page].get();
                pages[page].set(if set { bits | 2 } else { bits & !2 });
            }
        }
    }

    /// Merge the address-ordered spans and set `copy_extent` from their union.
    fn merge_copy_spans(&mut self) {
        // Adding, removing or rebuilding copies changes the coverage. Between
        // these operations, skipped writes can only remove pending bytes.
        self.clear_copy_blocks.fill(Cell::new(u32::MAX));
        self.safe_draw_cp.fill(Cell::new(0));
        // Indexed draws can reference multi-megabyte arrays. Keep their range query
        // independent of the number of covered lines and cheap on a miss.
        self.copy_spans.clear();
        for &(start, bytes) in &self.ordered_copy_spans {
            if let Some(last) = self.copy_spans.last_mut()
                && start <= last.end
            {
                last.end = last.end.max(start + bytes);
            } else {
                self.copy_spans.push(start..start + bytes);
            }
        }
        self.copy_extent = self
            .copy_spans
            .first()
            .zip(self.copy_spans.last())
            .map_or(0..0, |(first, last)| first.start..last.end);
    }

    /// Whether `(cp_version, format)` was already proven coarse-clear of `copy_spans`.
    #[inline(always)]
    pub fn is_coarse_safe(&self, cp_version: u64, format: u8) -> bool {
        cp_version != 0 && self.safe_draw_cp[usize::from(format & 7)].get() == cp_version
    }

    #[inline(always)]
    pub fn mark_coarse_safe(&self, cp_version: u64, format: u8) {
        self.safe_draw_cp[usize::from(format & 7)].set(cp_version);
    }

    /// A cheap negative test before inspecting the pending copies or line map.
    #[inline(always)]
    pub fn within_copy_extent(&self, address: u32, size: usize) -> bool {
        let start = address as usize;
        start < self.copy_extent.end && start.saturating_add(size) > self.copy_extent.start
    }

    #[inline]
    pub fn copy_span_may_overlap(&self, address: u32, size: usize) -> bool {
        let start = address as usize;
        let end = start.saturating_add(size);
        let spans = &self.copy_spans;
        let Some(first) = spans.first() else {
            return false;
        };
        if start < first.end {
            return first.start < end;
        }
        if spans.last().is_none_or(|last| start >= last.end) {
            return false;
        }
        let index = spans.partition_point(|span| span.end <= start);
        spans.get(index).is_some_and(|span| span.start < end)
    }

    pub fn copy_line_map(&self) -> CopyLines {
        Rc::clone(&self.copy_lines)
    }

    #[cfg(feature = "play-layout")]
    pub fn watched_pages(&self) -> WatchedPages {
        self.ram.watched_pages()
    }

    fn touches(copy: &alchemii_render::Copy, rows: &CopyRows, address: u32, width: usize) -> bool {
        let base = copy.destination as usize;
        let start = address as usize;
        let end = start.saturating_add(width);
        let stride = copy.stride as usize;
        if width == 0 || end <= base || start >= base + rows.last * stride + rows.bytes {
            return false;
        }
        if stride <= rows.bytes {
            return true;
        }
        // The last row beginning before the end of the read is also the row that
        // reaches furthest into the read.
        let row = ((end - 1 - base) / stride).min(rows.last);
        start < base + row * stride + rows.bytes
    }

    fn pending_copy_touches(
        &self,
        copy: &alchemii_render::Copy,
        rows: &CopyRows,
        address: u32,
        width: usize,
    ) -> bool {
        if !Self::touches(copy, rows, address, width) {
            return false;
        }
        if self.skipped_writes.is_empty() {
            return true;
        }
        let range = copy.range.expect("tracked copy has a destination range");
        let Some(skipped) = self.skipped_writes.get(&range) else {
            return true;
        };
        let mut start = (address as usize).max(range.address as usize);
        let end = (address as usize)
            .saturating_add(width)
            .min(range.address as usize + range.bytes);
        let first = skipped.partition_point(|span| span.end <= start);
        for span in &skipped[first..] {
            if span.start >= end {
                break;
            }
            if start < span.start && Self::touches(copy, rows, start as u32, span.start - start) {
                return true;
            }
            start = start.max(span.end);
        }
        start < end && Self::touches(copy, rows, start as u32, end - start)
    }

    #[cold]
    #[inline(never)]
    fn overlaps_gx_copy(&self, address: u32, width: usize) -> bool {
        // A translated load near a retained copy can hit the same marked 1 KiB
        // line thousands of times. Prove a whole 32-byte block clear once,
        // including gaps between rows and bytes overwritten by later writes.
        // Partial blocks with pending bytes still need the precise query.
        let offset = address as usize % BLOCK;
        if width <= BLOCK - offset {
            let base = address - offset as u32;
            let tag = &self.clear_copy_blocks[base as usize / BLOCK % self.clear_copy_blocks.len()];
            if tag.get() == base {
                return false;
            }
            if !self.copy_span_may_overlap(base, BLOCK) || !self.pending_bytes_in(base, BLOCK) {
                tag.set(base);
                return false;
            }
            if width == BLOCK {
                return true;
            }
        }
        self.pending_bytes_in(address, width)
    }

    fn pending_bytes_in(&self, address: u32, width: usize) -> bool {
        self.copies
            .iter()
            .rev()
            .any(|(copy, rows)| self.pending_copy_touches(copy, rows, address, width))
    }

    #[inline(always)]
    pub fn may_have_pending_fifo_copy(&self, address: u32) -> bool {
        // The CP read pointer is 32-byte aligned, so a block lies in one copy line.
        self.has_pending_copies()
            && self.line_marked(Self::copy_line(address))
            && self.overlaps_gx_copy(address, 32)
    }

    // For CPU and FIFO accesses the first and last line cover the entire range.
    // Wide DMA or GX reads use the merged spans instead of visiting each line.
    #[inline(always)]
    pub fn may_have_copy_line(&self, address: u32, width: usize) -> bool {
        if !self.within_copy_extent(address, width) {
            return false;
        }
        if width > 1 << COPY_LINE_SHIFT {
            return self.copy_span_may_overlap(address, width);
        }
        let first = Self::copy_line(address);
        let last = Self::copy_line(address.saturating_add(width.saturating_sub(1) as u32));
        self.line_marked(first) || first != last && self.line_marked(last)
    }

    /// After a scalar store of `SIZE` bytes at bank offset `off` stamped its watched blocks,
    /// and found no copy line, let further stores to them skip the hooks until the epoch
    /// changes. Not while provenance records each write, nor next to a copy line, whose
    /// stores must still materialize the copy.
    #[inline]
    pub fn disarm_stamped<const SIZE: usize>(&mut self, mem2: bool, off: usize) {
        if self.ram.provenance.is_some() {
            return;
        }
        let first = off / BLOCK;
        let last = if SIZE > 1 && off % BLOCK > BLOCK - SIZE {
            first + 1
        } else {
            first
        };
        // The blocks and their neighbours, which a transfer that also touches them may write.
        let start = first.saturating_sub(DISARM_REACH) * BLOCK;
        let bytes = (last + 1 + DISARM_REACH) * BLOCK - start;
        let base = if mem2 { 0x1000_0000 } else { 0 };
        if self.may_have_copy_line(base + start as u32, bytes) {
            return;
        }
        self.disarm_blocks(mem2, first, last);
    }

    /// `disarm_stamped` past its checks: disarm the stamped blocks `first..=last`.
    #[inline]
    fn disarm_blocks(&mut self, mem2: bool, first: usize, last: usize) {
        for block in first..=last {
            self.ram.disarm(mem2, block);
        }
        // A guest filling memory in order, as a video decoder converting a frame into a
        // texture does: stamp and disarm the rest of the page now, so that its stores skip the
        // hooks from the first. The span and its reach must hold no copy line either.
        if let Some(run) = self.ram.run_after(mem2, last) {
            let base = if mem2 { 0x1000_0000 } else { 0 };
            let start = run.start.saturating_sub(DISARM_REACH) * BLOCK;
            let bytes = (run.end + DISARM_REACH) * BLOCK - start;
            if !self.may_have_copy_line(base + start as u32, bytes) {
                self.ram.stamp_run(mem2, run);
            }
        }
    }

    /// Spec 05b §2.1/§2.2: the watch hooks of a host copy or fill whose stores visit the
    /// bytes of a bank one block after another (high to low with `descending`), each
    /// block's stores together, no store crossing into the next block, every byte written.
    /// Returns false without making changes when the stores must be replayed individually.
    /// With provenance enabled, watches stay armed. See `write_watched_runs` below.
    /// Otherwise the hooks may disarm blocks as follows.
    ///
    /// The result equals the per-store replay, counters and `disarmed_words` order included.
    /// No store here meets a copy line, so each hooked store is `Generations::stamp_mem*`
    /// then `disarm_stamped`, which passes its copy line check (its blocks and their reach lie
    /// in the span checked here) and so is `disarm_blocks` of the one block the store wrote.
    /// The first store of a block hooks exactly when the block is armed then: no hook sets a
    /// bit, so it stays unarmed for the rest of its stores when it is not. After that first
    /// hook the block's other stores change nothing. Each would stamp the epoch the block
    /// holds and set the pending flag already set. Then it skips the hooks if the block was
    /// disarmed; if not, `may_disarm` is false again, as its inputs are unchanged: stores to
    /// this block stamp no other block, and a run stamped ahead only disarms watched blocks,
    /// which pass its neighbour test before and after. `run_after` returns nothing again: it fails the
    /// settled test of blocks the run did not change, which turns it down again. So one hook
    /// per armed block, in store order, is the whole effect: the stores of other blocks come
    /// before or after, and a run stamped ahead clears the bits of the blocks it reaches for
    /// the later blocks here as for the later stores.
    pub fn watch_in_block_order(
        &mut self,
        mem2: bool,
        bytes: std::ops::Range<usize>,
        descending: bool,
    ) -> bool {
        if !self.ram.bulk || bytes.is_empty() {
            return false;
        }
        let first = bytes.start / BLOCK;
        let last = (bytes.end - 1) / BLOCK;
        let Some(mut block) = self.ram.armed_from(mem2, first, last, descending) else {
            // No store hooks.
            return true;
        };
        let base = if mem2 { 0x1000_0000 } else { 0 };
        let start = first.saturating_sub(DISARM_REACH) * BLOCK;
        let end = (last + 1 + DISARM_REACH) * BLOCK;
        if self.copy_line_within(base + start as u32, end - start) {
            return false;
        }
        #[cfg(test)]
        {
            self.ram.bulk_taken += 1;
        }
        if self.ram.provenance.is_some() {
            self.ram.write_watched_runs(mem2, bytes);
            return true;
        }
        loop {
            // A store of any width within the block stamps it as a byte store would.
            if mem2 {
                self.ram.stamp_mem2::<1>(block * BLOCK);
            } else {
                self.ram.stamp_mem1::<1>(block * BLOCK);
            }
            self.disarm_blocks(mem2, block, block);
            let rest = if descending {
                (block > first).then(|| (first, block - 1))
            } else {
                (block < last).then(|| (block + 1, last))
            };
            let Some((from, to)) = rest else {
                break;
            };
            let Some(next) = self.ram.armed_from(mem2, from, to, descending) else {
                break;
            };
            block = next;
        }
        true
    }

    /// Whether a copy line marks any part of `bytes` at `address`: when not, neither does
    /// one mark any part of a range within it, so `may_have_copy_line` is false for that range
    /// (outside the copy extent, or with its first and last lines clear).
    fn copy_line_within(&self, address: u32, bytes: usize) -> bool {
        self.within_copy_extent(address, bytes)
            && Self::copy_lines(address, bytes).any(|line| self.line_marked(line))
    }

    #[inline]
    pub fn may_have_pending_gx_copy(&self, address: u32, width: usize) -> bool {
        self.may_have_copy_line(address, width) && self.overlaps_gx_copy(address, width)
    }

    pub fn presents_retained_field(
        &self,
        address: u32,
        width: usize,
        height: usize,
        stride: usize,
    ) -> bool {
        if !self.sink.presents_retained_frames() {
            return false;
        }
        let bytes = (height - 1) * stride + width * 2;
        let Some((copy, rows)) = self.copies.iter().find(|(copy, rows)| {
            copy.control & (1 << 14) != 0 && self.pending_copy_touches(copy, rows, address, bytes)
        }) else {
            return false;
        };
        let step = copy.stride as usize;
        let Some(offset) = address
            .checked_sub(copy.destination)
            .map(|offset| offset as usize)
        else {
            return false;
        };
        let copied_width = if copy.control & (1 << 9) != 0 {
            copy.rect.width.div_ceil(2)
        } else {
            copy.rect.width
        };
        step >= rows.bytes
            && stride >= step
            && copied_width as usize == width
            && offset.is_multiple_of(step)
            && stride.is_multiple_of(step)
            && (offset + (height - 1) * stride) / step <= rows.last
            && copy
                .range
                .expect("tracked copy has a destination range")
                .generation
                == self.ram.generation(address, bytes)
    }

    pub fn note_display_copy(&mut self, copy: &alchemii_render::Copy) {
        let Some(range) = copy.range.filter(|_| copy.control & (1 << 14) != 0) else {
            return;
        };
        let [width, rows] = copy.retained_size();
        if self.display_copies.len() == DISPLAY_COPIES {
            self.display_copies.pop_front();
        }
        self.display_copies.push_back(DisplayCopy {
            range,
            stride: copy.stride,
            width: width as usize,
            rows,
        });
    }

    /// The display copies a field's lines come from, or nothing when a line has been written
    /// since its copy or never was in one. Copies can supply a field in parts, and a copy can
    /// reach into the next buffer.
    pub fn field_bands(
        &self,
        address: u32,
        width: usize,
        height: usize,
        stride: usize,
    ) -> Vec<Band> {
        let mut bands: Vec<Band> = Vec::new();
        if !self.sink.presents_retained_frames() {
            return bands;
        }
        for line in 0..height {
            let at = address + (line * stride) as u32;
            let generation = self.ram.generation(at, width * 2);
            let Some((copy, row)) = self.display_copies.iter().rev().find_map(|copy| {
                (copy.range.generation == generation)
                    .then(|| copy.row(at, width))
                    .flatten()
                    .map(|row| (copy.range, row))
            }) else {
                return Vec::new();
            };
            if let Some(band) = bands.last_mut().filter(|band| band.copy == copy) {
                if band.lines == 1 {
                    band.step = row.saturating_sub(band.first);
                }
                if row == band.first + band.lines * band.step {
                    band.lines += 1;
                    continue;
                }
            }
            if bands.len() == MAX_BANDS {
                return Vec::new();
            }
            bands.push(Band {
                copy,
                first: row,
                step: 1,
                lines: 1,
            });
        }
        bands
    }

    /// Whether the sink surely still holds the copies of `bands`: it keeps a copy at least
    /// until RAM has its pixels.
    pub fn holds_bands(&self, bands: &[Band]) -> bool {
        !bands.is_empty()
            && bands.iter().all(|band| {
                self.copies
                    .iter()
                    .any(|(copy, _)| copy.range == Some(band.copy))
            })
    }

    #[inline(always)]
    pub fn has_pending_copies(&self) -> bool {
        !self.copies.is_empty()
    }

    #[inline(always)]
    pub fn may_have_pending_copy_dyn(&self, phys: u32, size: usize) -> bool {
        self.may_have_pending_gx_copy(phys, size)
    }

    fn read_copy_at(
        &mut self,
        index: usize,
    ) -> Option<(alchemii_render::Copy, alchemii_render::CopyPixels)> {
        let range = self.copies[index]
            .0
            .range
            .expect("only copies with a RAM range are tracked");
        let pixels = self.sink.read_copy(range)?;
        self.sink.release_copy(range);
        self.images.retain(|image| {
            !image.packet.source.is_some_and(|source| {
                u64::from(source.address) < u64::from(range.address) + range.bytes as u64
                    && u64::from(range.address) < u64::from(source.address) + image.total as u64
            })
        });
        Some((self.remove_copy(index), pixels))
    }

    /// Stores that replace bytes of pending copies: keep each copy's other bytes pending and
    /// record the replaced ones as skipped, instead of reading the copy back now. A later
    /// access to bytes a copy still owns resolves it, writing only the bytes not skipped, so
    /// RAM is as if the copy had been resolved before the stores. Every touched generation
    /// records the write, clipped to its range: an older one can still own bytes beside a
    /// newer one. A copy the write covers entirely, or left with no pending bytes, is dropped.
    /// Returns false, changing nothing, if a touched copy cannot be kept so: its sink may not
    /// keep a partly replaced image, or scattered writes would make too many spans. The
    /// ordinary resolver then reads it back.
    pub fn overwrite_copies(&mut self, address: u32, width: usize) -> bool {
        // The per-store hooks of a fill this already took find its span skipped. A clear
        // block stays clear while writes only skip more bytes.
        if !self.overlaps_gx_copy(address, width) {
            return true;
        }
        let start = address as usize;
        let end = start.saturating_add(width);
        for (copy, rows) in &self.copies {
            if !self.pending_copy_touches(copy, rows, address, width) {
                continue;
            }
            let range = copy.range.expect("tracked copy has a destination range");
            if start <= range.address as usize && end >= range.address as usize + range.bytes {
                continue;
            }
            match self.skipped_writes.get(&range) {
                None if !self.sink.retains_overlapping_copies(copy.retained_size()) => {
                    return false;
                }
                Some(spans) => {
                    let from = start.max(range.address as usize);
                    let to = end.min(range.address as usize + range.bytes);
                    let first = spans.partition_point(|span| span.end < from);
                    let last = spans.partition_point(|span| span.start <= to);
                    if spans.len() - (last - first) + 1 > MAX_SKIPPED_SPANS {
                        return false;
                    }
                }
                None => {}
            }
        }
        let mut index = self.copies.len();
        while index > 0 {
            index -= 1;
            let (copy, rows) = &self.copies[index];
            if !self.pending_copy_touches(copy, rows, address, width) {
                continue;
            }
            let range = copy.range.expect("tracked copy has a destination range");
            if start <= range.address as usize && end >= range.address as usize + range.bytes {
                self.discard_copy(index, range);
                continue;
            }
            self.skip_old_bytes(range, address, width);
            let (copy, rows) = &self.copies[index];
            if !self.pending_copy_touches(copy, rows, range.address, range.bytes) {
                self.discard_copy(index, range);
            }
        }
        true
    }

    #[cold]
    pub fn resolve_copies(
        &mut self,
        range: Option<(u32, usize)>,
        overwrite: bool,
        mut write: impl FnMut(u32, &[u8]),
    ) -> bool {
        let mut resolved = false;
        let mut index = 0;
        while index < self.copies.len() {
            let (copy, rows) = &self.copies[index];
            if range.is_none_or(|(address, width)| {
                self.pending_copy_touches(copy, rows, address, width)
            }) {
                if overwrite && let Some((address, width)) = range {
                    let old = copy.range.expect("tracked copy has a destination range");
                    if address <= old.address
                        && (address as usize).saturating_add(width)
                            >= old.address as usize + old.bytes
                    {
                        self.discard_copy(index, old);
                        resolved = true;
                        continue;
                    }
                    self.skip_old_bytes(old, address, width);
                }
                if self.materialize_copy(index, &mut write) {
                    resolved = true;
                    continue;
                }
            }
            index += 1;
        }
        resolved
    }

    #[cold]
    pub fn resolve_gx_copies(&mut self, address: u32, width: usize, memory: &mut Context<'_>) {
        let resolved = self.resolve_copies(Some((address, width)), false, |address, bytes| {
            memory.write_retained_copy(address, bytes);
        });
        self.gx_copy_resolves += u64::from(resolved);
    }

    fn skip_old_bytes(&mut self, copy: Range, address: u32, size: usize) {
        self.last_draw_bp_version = 0;
        let start = (address as usize).max(copy.address as usize);
        let end = (address as usize + size).min(copy.address as usize + copy.bytes);
        if start >= end {
            return;
        }
        let spans = self.skipped_writes.entry(copy).or_default();
        let first = spans.partition_point(|span| span.end < start);
        let last = spans.partition_point(|span| span.start <= end);
        let merged = if first == last {
            start..end
        } else {
            spans[first].start.min(start)..spans[last - 1].end.max(end)
        };
        spans.splice(first..last, [merged]);
    }

    fn materialize_copy(&mut self, index: usize, mut write: impl FnMut(u32, &[u8])) -> bool {
        let Some((copy, pixels)) = self.read_copy_at(index) else {
            return false;
        };
        if let Some(spans) = self
            .skipped_writes
            .remove(&copy.range.expect("tracked copy has a destination range"))
        {
            encode_retained(&copy, &pixels, |address, bytes| {
                let start = address as usize;
                let end = start + bytes.len();
                let mut current = start;
                let first = spans.partition_point(|span| span.end <= start);
                for span in &spans[first..] {
                    if span.start >= end {
                        break;
                    }
                    if current < span.start {
                        write(current as u32, &bytes[current - start..span.start - start]);
                    }
                    current = current.max(span.end);
                }
                if current < end {
                    write(current as u32, &bytes[current - start..]);
                }
            });
        } else {
            encode_retained(&copy, &pixels, write);
        }
        true
    }

    #[cold]
    /// Every level must still belong to its exact, tight colour copy. A write
    /// in a lower level can leave the base generation unchanged.
    fn retained_mips(&self, image: Image) -> Option<Box<[Range]>> {
        if image.highest == 0 || image.code != 5 || !self.sink.samples_retained_mips() {
            return None;
        }
        let mut ranges = Vec::with_capacity(image.highest as usize + 1);
        let mut address = image.base;
        for level in 0..=image.highest {
            let (w, h) = image.dimensions(level);
            let size = [w, h];
            let bytes = image.level_size(level);
            let mut matches = self
                .copies
                .iter()
                .filter(|(copy, rows)| self.pending_copy_touches(copy, rows, address, bytes));
            let (copy, _) = matches.next()?;
            let range = copy.range?;
            if matches.next().is_some()
                || range.address != address
                || range.bytes != bytes
                || range.generation != self.ram.generation(address, bytes)
                || self.skipped_writes.contains_key(&range)
                || copy.state.bp(0x43) & 7 == 3
                || copy.texture_view() != Some((image.code, size))
                || copy.stride != w.div_ceil(4) * 32
                || !self.sink.retains_overlapping_copies(size)
            {
                return None;
            }
            ranges.push(range);
            address = address.checked_add(bytes as u32)?;
        }
        Some(ranges.into_boxed_slice())
    }

    fn can_sample_retained_texture(&self, image: Image, bytes: usize) -> bool {
        if image.highest != 0 || !self.sink.samples_retained_textures() {
            return false;
        }
        let mut copies = self
            .copies
            .iter()
            .filter(|(copy, rows)| self.pending_copy_touches(copy, rows, image.base, bytes));
        let Some((copy, _)) = copies.next() else {
            return false;
        };
        let Some((format, size)) = copy.texture_view() else {
            return false;
        };
        let (tw, _, tile_bytes) = image.format().tile();
        format == image.code
            && (size == image.size
                || image.format().can_crop_copy(size, image.size)
                    && self.sink.samples_cropped_retained_textures(size))
            && copy.stride == image.size[0].div_ceil(tw) * tile_bytes
            && copy.range.is_some_and(|range| {
                range.address == image.base
                    && range.bytes == bytes
                    && range.generation == self.ram.generation(image.base, bytes)
            })
            && copies.next().is_none()
    }

    pub fn borrows_direct_vertices(&self) -> bool {
        self.sink.borrows_direct_vertices()
    }

    fn ensure_draw_resources(
        &mut self,
        renderer: &Renderer,
        state: &State,
        memory: &mut Context<'_>,
    ) {
        let bp_version = state.bank_versions()[6];
        if self.last_draw_bp_version == bp_version && self.revalidate_draw_resources() {
            return;
        }
        let epoch = self.ram.observe();
        // An image the draw before also used moves over instead of taking another reference.
        let mut previous = std::mem::take(&mut self.last_draw_images);
        let mut ranges = [None; 8];
        let (images, copy_deps, cacheable) =
            self.capture_draw_resources(renderer, state, epoch, memory, &mut previous, &mut ranges);
        self.last_draw_images = images;
        self.last_draw_ranges = ranges;
        self.last_draw_copy_deps = copy_deps;
        if cacheable {
            self.last_draw_bp_version = bp_version;
            self.last_draw_ram_epoch = self.ram.observe();
            self.last_draw_tmem_generation = self.tmem_generation;
        } else {
            self.last_draw_bp_version = 0;
        }
    }

    /// Whether the resources of the last draw still hold for a draw whose texture registers
    /// are the same: the capture they came from is still valid apart from RAM writes, TMEM
    /// is as it was, and the RAM each texture came from is unchanged since. Confirms them for
    /// the current RAM generation when they do.
    fn revalidate_draw_resources(&mut self) -> bool {
        if self.last_draw_bp_version == 0 || self.last_draw_tmem_generation != self.tmem_generation
        {
            return false;
        }
        let epoch = self.ram.observe();
        if self.last_draw_ram_epoch == epoch {
            return true;
        }
        if !self
            .last_draw_ranges
            .iter()
            .flatten()
            .all(|&(base, total, generation)| self.ram.unchanged(base, total, generation))
        {
            return false;
        }
        self.last_draw_ram_epoch = epoch;
        self.draw_revalidations += 1;
        true
    }

    /// The blocks watched for texture changes, the copy line bits left alone, again from the
    /// textures still cached or in use and the pending copies, once a texture was evicted
    /// since the last rebuild, or a cached one went stale while watched (checked every
    /// `STALE_CHECK_FIELDS` fields). Runs once per field.
    pub fn end_field(&mut self) {
        self.stale_check_fields += 1;
        let stale = self.stale_check_fields >= STALE_CHECK_FIELDS && {
            self.stale_check_fields = 0;
            self.images
                .entries
                .iter()
                .flatten()
                .any(|entry| !entry.unwatched && Self::stale(&self.ram, entry))
        };
        if !self.images.evicted && !stale {
            return;
        }
        self.images.evicted = false;
        self.rebuild_watches();
    }

    /// `Generations::mark_copy` and then `Generations::range` of the `span` bytes at `address`,
    /// for a copy that stays pending (`track_copy`). Its bytes reach RAM only when it is
    /// materialized, which drops the cached textures it overlaps, so a cached texture whose
    /// bytes RAM held before the mark still holds them after it.
    pub fn mark_pending_copy(
        &mut self,
        address: u32,
        stride: u32,
        last: usize,
        bytes: usize,
        frame: bool,
        span: usize,
    ) -> Range {
        let end = u64::from(address) + span as u64;
        let mut held = std::mem::take(&mut self.held_textures);
        // Only the entries the copy overlaps, found from their spans, read their stamps.
        held.extend(
            self.images
                .spans
                .iter()
                .enumerate()
                .filter(|&(_, &(start, stop))| u64::from(start) < end && u64::from(address) < stop)
                .filter_map(|(index, _)| {
                    let entry = self.images.entries[index].as_ref()?;
                    let base = entry.base?;
                    self.ram
                        .unchanged(base, entry.total, entry.content)
                        .then_some(index)
                }),
        );
        self.ram.mark_copy(address, stride, last, bytes, frame);
        // This observes, so that later writes stamp generations after the ones taken below.
        let range = self.ram.range(address, span);
        for &index in &held {
            if let Some(entry) = &mut self.images.entries[index]
                && let Some(base) = entry.base
            {
                entry.content = self.ram.generation(base, entry.total);
            }
        }
        held.clear();
        self.held_textures = held;
        range
    }

    /// Whether RAM no longer holds the bytes cached `entry` was captured from: stores stamped
    /// its blocks after both generations it is used at. Stamps only grow, so it stays stale:
    /// a lookup captures it again instead of using it (`checked_epoch` is older than every
    /// epoch after the stamp), and neither a mark of a pending copy nor a capture of the same
    /// image takes anything from it. Its blocks need no watching for it.
    fn stale(ram: &Generations, entry: &CapturedImage) -> bool {
        entry.base.is_some_and(|base| {
            !ram.unchanged(base, entry.total, entry.content)
                && !ram.unchanged(base, entry.total, entry.ram)
        })
    }

    fn rebuild_watches(&mut self) {
        for entry in self.images.entries.iter_mut().flatten() {
            entry.unwatched = Self::stale(&self.ram, entry);
        }
        let cached = self
            .images
            .entries
            .iter()
            .flatten()
            .filter(|entry| !entry.unwatched)
            .filter_map(|entry| Some((entry.base?, entry.total)));
        let drawn = self
            .last_draw_ranges
            .iter()
            .flatten()
            .map(|&(base, total, _)| (base, total));
        let copies = self
            .copies
            .iter()
            .filter_map(|(copy, _)| copy.range)
            .map(|range| (range.address, range.bytes));
        self.ram.rebuild_watches(cached.chain(drawn).chain(copies));
        self.watch_rebuilds += 1;
    }

    pub fn watch_statistics(&self) -> WatchStatistics {
        let (mem1_blocks, mem2_blocks) = self.ram.watched_blocks();
        WatchStatistics {
            rebuilds: self.watch_rebuilds,
            mem1_blocks,
            mem2_blocks,
            revalidations: self.draw_revalidations,
            disarms: self.ram.disarms,
            rearms: self.ram.rearms,
            runs: self.ram.runs_stamped,
            run_blocks: self.ram.run_blocks,
        }
    }

    /// A number that changes when guest writes may have changed memory a captured texture came
    /// from, so that captured textures may need capturing again.
    #[cfg(test)]
    pub fn ram_version(&self) -> u64 {
        self.ram.version()
    }

    pub fn draw(
        &mut self,
        renderer: &Renderer,
        state: &State,
        primitive: Primitive,
        vertices: VertexBatch,
        memory: &mut Context<'_>,
    ) {
        self.ensure_draw_resources(renderer, state, memory);
        let images = self.last_draw_images.clone();
        let copy_dependencies = self.last_draw_copy_deps.clone();
        self.sink.submit_draw(
            state,
            primitive,
            vertices,
            std::array::from_fn(|i| renderer.combiner.colour(i)),
            std::array::from_fn(|i| renderer.combiner.constant(i)),
            images,
            copy_dependencies,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_direct(
        &mut self,
        renderer: &Renderer,
        state: &State,
        primitive: Primitive,
        format: u8,
        count: usize,
        bytes: &[u8],
        memory: &mut Context<'_>,
    ) {
        self.ensure_draw_resources(renderer, state, memory);
        self.sink.submit_direct_draw(
            state,
            primitive,
            format,
            count,
            bytes,
            std::array::from_fn(|i| renderer.combiner.colour(i)),
            std::array::from_fn(|i| renderer.combiner.constant(i)),
            &self.last_draw_images,
            &self.last_draw_copy_deps,
        );
    }

    pub fn keeps_runs(&self) -> bool {
        self.sink.keeps_runs()
    }

    /// Draw a run and have the sink keep its vertices, as [`alchemii_gx::Sink`] describes.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_new_run(
        &mut self,
        renderer: &Renderer,
        state: &State,
        primitive: Primitive,
        format: u8,
        counts: &[u16],
        bytes: &[u8],
        memory: &mut Context<'_>,
    ) -> Option<u64> {
        self.ensure_draw_resources(renderer, state, memory);
        self.sink.submit_new_run(
            state,
            primitive,
            format,
            counts,
            bytes,
            std::array::from_fn(|i| renderer.combiner.colour(i)),
            std::array::from_fn(|i| renderer.combiner.constant(i)),
            &self.last_draw_images,
            &self.last_draw_copy_deps,
        )
    }

    /// Draw a kept run again. Returns false, having drawn nothing, if the sink let it go.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_kept_run(
        &mut self,
        renderer: &Renderer,
        state: &State,
        primitive: Primitive,
        format: u8,
        vertices: usize,
        id: u64,
        memory: &mut Context<'_>,
    ) -> bool {
        self.ensure_draw_resources(renderer, state, memory);
        self.sink.submit_kept_run(
            state,
            primitive,
            format,
            vertices,
            id,
            std::array::from_fn(|i| renderer.combiner.colour(i)),
            std::array::from_fn(|i| renderer.combiner.constant(i)),
            &self.last_draw_images,
            &self.last_draw_copy_deps,
        )
    }

    /// Draws that share everything but their vertices, as [`alchemii_gx::Sink`] describes.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_direct_run(
        &mut self,
        renderer: &Renderer,
        state: &State,
        primitive: Primitive,
        format: u8,
        counts: &[u16],
        bytes: &[u8],
        memory: &mut Context<'_>,
    ) {
        // Nothing runs between these draws, so what the first needs serves them all.
        self.ensure_draw_resources(renderer, state, memory);
        self.sink.submit_direct_run(
            state,
            primitive,
            format,
            counts,
            bytes,
            std::array::from_fn(|i| renderer.combiner.colour(i)),
            std::array::from_fn(|i| renderer.combiner.constant(i)),
            &self.last_draw_images,
            &self.last_draw_copy_deps,
        );
    }

    fn capture_draw_resources(
        &mut self,
        renderer: &Renderer,
        state: &State,
        epoch: u64,
        memory: &mut Context<'_>,
        previous: &mut [Option<Arc<alchemii_render::Image>>; 8],
        ranges: &mut [Option<(u32, usize, u64)>; 8],
    ) -> ([Option<Arc<alchemii_render::Image>>; 8], Vec<u64>, bool) {
        // Capture only the images the TEV stages reference. The renderer prepares the
        // colour and alpha operations when it consumes the draw.
        let mask = texture_maps(state);
        let lookup_count = lookup_count(state);
        let keyed_levels = |map: usize, image: Image| {
            let unit = (map / 4 * 32 + map % 4) as u8;
            alchemii_render::keyed_levels(state.bp(0x80 + unit), state.bp(0x84 + unit), image.size)
        };
        let mut copy_dependencies = Vec::new();
        let mut cacheable = true;
        if let Some(provenance) = &self.ram.provenance {
            // Track active indirect stages even when no combiner stage consumes
            // their result. These observations must not resolve guest copies.
            for index in 0..lookup_count {
                let map = Lookup::new(state, index).map;
                if mask & (1 << map) != 0 {
                    continue;
                }
                cacheable = false;
                let Some(image) = Image::new(state, map, memory.main_address_mask()) else {
                    continue;
                };
                let Some(count) = keyed_levels(map, image) else {
                    continue;
                };
                let mut bytes = Vec::new();
                let palette_bytes = image.palette(&renderer.texture).map_or(0, |palette| {
                    let mut offset = 0;
                    for level in 0..count {
                        let length = image.level_size(level as u32);
                        let pending = image.banks.is_none()
                            && self.may_have_pending_gx_copy(image.base + offset as u32, length);
                        bytes.push(if pending {
                            Vec::new()
                        } else {
                            image
                                .bytes(offset, length, &renderer.texture, memory)
                                .map_or_else(Vec::new, Cow::into_owned)
                        });
                        offset += length;
                    }
                    palette.bytes.len()
                });
                copy_dependencies.extend(provenance.image_dependencies(
                    image,
                    count,
                    &bytes,
                    None,
                    palette_bytes,
                ));
            }
        }
        let capture_keys = self.capture_texture_keys;
        let images = std::array::from_fn(|map| {
            if mask & (1 << map) == 0 {
                return None;
            }
            let mut image = Image::new(state, map, memory.main_address_mask())?;
            let keyed = if capture_keys || self.ram.provenance.is_some() {
                keyed_levels(map, image)
            } else {
                None
            };
            image.key_extra = keyed.is_some_and(|count| count > image.highest as usize + 1);
            image.dependency_levels = if self.ram.provenance.is_some() {
                keyed.unwrap_or(0) as u8
            } else {
                0
            };
            let from_ram = image.banks.is_none();
            let tmem = if !from_ram || image.format().uses_palette() {
                self.tmem_generation
            } else {
                0
            };
            let mut index = self.images.find(map, image);
            if let Some(cached) = index.and_then(|index| self.images.entries[index].as_mut())
                && (!from_ram
                    || cached.checked_epoch == epoch
                    || self.ram.unchanged(image.base, cached.total, cached.ram))
            {
                let tmem_ok = tmem == cached.tmem
                    || (from_ram
                        && image.format().uses_palette()
                        && self
                            .ram
                            .provenance
                            .as_ref()
                            .is_none_or(|p| p.tmem_is_empty())
                        && match (&cached.packet.palette, image.palette(&renderer.texture)) {
                            (None, None) => true,
                            (Some(prev), Some(cur)) => {
                                let count = match image.code {
                                    8 => 16,
                                    9 => 256,
                                    _ => 16384,
                                };
                                let bytes = &cur.bytes[..cur.bytes.len().min(count * 2)];
                                prev.format == ((image.tlut >> 10) & 3)
                                    && prev.bytes.as_slice() == bytes
                            }
                            _ => false,
                        });
                if tmem_ok {
                    cached.tmem = tmem;
                    cached.checked_epoch = epoch;
                    ranges[map] = cached.base.map(|base| (base, cached.total, cached.ram));
                    if keyed.is_some() {
                        copy_dependencies.extend(&cached.copy_dependencies);
                    }
                    return Some(
                        previous[map]
                            .take_if(|last| Arc::ptr_eq(last, &cached.packet))
                            .unwrap_or_else(|| Arc::clone(&cached.packet)),
                    );
                }
            }
            let base_bytes = image.level_size(0);
            let mut retained_mips = None;
            if from_ram && self.has_pending_copies() {
                let span = base_bytes
                    + (1..=image.highest)
                        .map(|level| image.level_size(level))
                        .sum::<usize>();
                if self.may_have_pending_gx_copy(image.base, span)
                    && !self.can_sample_retained_texture(image, span)
                {
                    retained_mips = self.retained_mips(image);
                    if retained_mips.is_none() {
                        self.resolve_gx_copies(image.base, span, memory);
                        index = self.images.find(map, image);
                    }
                }
            }
            let lengths = std::iter::once(base_bytes)
                .chain((1..=image.highest).map(|level| image.level_size(level)));
            // The levels of this image's last capture, when RAM still holds them (only marks
            // of copies still pending stamped them since): the same bytes, without reading
            // them again. Levels are immutable once captured, so the new packet shares them
            // with the old one and with any draw or stream record still referring to it.
            let reused = match index.and_then(|index| self.images.entries[index].as_ref()) {
                Some(cached)
                    if from_ram
                        && !image.key_extra
                        && self.ram.unchanged(image.base, cached.total, cached.content) =>
                {
                    Some(Arc::clone(&cached.packet.levels))
                }
                _ => None,
            };
            let mut total = 0;
            let levels: Arc<[Vec<u8>]> = match reused {
                Some(levels) => {
                    total = lengths.sum();
                    levels
                }
                None => lengths
                    .map(|length| {
                        let bytes = image.bytes(total, length, &renderer.texture, memory);
                        total += length;
                        bytes.map_or_else(Vec::new, |data| data.into_owned())
                    })
                    .collect(),
            };
            let mut key_mip = None;
            if image.key_extra {
                let length = image.level_size(image.highest + 1);
                // Keying a level the ordinary renderer cannot sample must not cause a
                // new copy read or materialize bytes into guest memory.
                if !from_ram || !self.may_have_pending_gx_copy(image.base + total as u32, length) {
                    key_mip = image
                        .bytes(total, length, &renderer.texture, memory)
                        .map(Cow::into_owned);
                }
                total += length;
            }
            let key_unavailable = capture_keys
                && (!image.key_bytes_available(total, &renderer.texture)
                    || (from_ram && self.may_have_pending_gx_copy(image.base, total)));
            let (source, ram) = if from_ram {
                let ram = self.ram.texture_range(image.base, total).generation;
                let generation = if base_bytes == total {
                    ram
                } else {
                    self.ram.generation(image.base, base_bytes)
                };
                (
                    Some(Range {
                        address: image.base,
                        bytes: base_bytes,
                        generation,
                    }),
                    ram,
                )
            } else {
                (None, 0)
            };
            let palette = image.palette(&renderer.texture).map(|palette| {
                // A palette cannot reference entries outside the image format's index width.
                let count = match image.code {
                    8 => 16,
                    9 => 256,
                    _ => 16384,
                };
                alchemii_render::Palette {
                    format: (image.tlut >> 10) & 3,
                    bytes: palette.bytes[..palette.bytes.len().min(count * 2)].to_vec(),
                }
            });
            let dependencies = if let Some(provenance) = &self.ram.provenance
                && let Some(count) = keyed
            {
                provenance.image_dependencies(
                    image,
                    count,
                    &levels,
                    key_mip.as_deref(),
                    palette.as_ref().map_or(0, |palette| palette.bytes.len()),
                )
            } else {
                Vec::new()
            };
            copy_dependencies.extend(&dependencies);
            self.next_image += 1;
            let packet = Arc::new(alchemii_render::Image {
                key_mip,
                key_unavailable,
                retained_mips,
                id: self.next_image,
                size: image.size,
                format: image.code,
                source,
                levels,
                palette,
            });
            self.images.insert(
                map,
                image,
                index,
                CapturedImage {
                    packet: Arc::clone(&packet),
                    copy_dependencies: dependencies,
                    base: from_ram.then_some(image.base),
                    total,
                    ram,
                    content: ram,
                    unwatched: false,
                    checked_epoch: epoch,
                    tmem,
                },
            );
            if from_ram {
                ranges[map] = Some((image.base, total, ram));
            }
            Some(packet)
        });
        if copy_dependencies.len() > 1 {
            copy_dependencies.sort_unstable();
            copy_dependencies.dedup();
        }
        (images, copy_dependencies, cacheable)
    }
}

// GP texture and copy addresses are 32-byte aligned, as are their tile sizes and strides.
const BLOCK: usize = 32;
const PAGE_BLOCKS: usize = 4096 / BLOCK;
/// The blocks either side of a disarmed block that one translated transfer which tests the
/// watched bits of its span may also write: a hoisted `stmw` of up to 128 bytes spans five
/// blocks, and on its slow path `Generations::write` stamps all of them.
const DISARM_REACH: usize = 4;

struct BlockGenerations {
    blocks: Vec<u64>,
    pages: Vec<u64>,
}

impl BlockGenerations {
    fn new(bytes: usize) -> Self {
        // Stamps exist only for blocks the guest writes; the browser pays only for those pages.
        let _pages = crate::browser_heap::untouched();
        Self {
            blocks: vec![0; bytes.div_ceil(BLOCK)],
            pages: vec![0; bytes.div_ceil(4096)],
        }
    }

    fn stamp(&mut self, blocks: std::ops::Range<usize>, epoch: u64) {
        let pages = blocks.start / PAGE_BLOCKS..blocks.end.div_ceil(PAGE_BLOCKS);
        self.blocks[blocks].fill(epoch);
        self.pages[pages].fill(epoch);
    }

    // A block already stamped with `epoch` was stamped since the last observation, so the
    // caller's pending write flag is already set; storing the same stamps again is harmless
    // and cheaper than testing for them.
    #[inline]
    fn stamp_scalar<const SIZE: usize>(&mut self, off: usize, epoch: u64) {
        let first = off / BLOCK;
        if SIZE > 1 && off % BLOCK > BLOCK - SIZE {
            self.stamp(first..first + 2, epoch);
            return;
        }
        self.blocks[first] = epoch;
        self.pages[first / PAGE_BLOCKS] = epoch;
    }

    fn generation(&self, range: std::ops::Range<usize>) -> u64 {
        let Some(blocks) = self.blocks.get(range.clone()) else {
            return 0;
        };
        let first_page = range.start.div_ceil(PAGE_BLOCKS);
        let last_page = range.end / PAGE_BLOCKS;
        if first_page >= last_page {
            return latest_stamp(blocks, 0);
        }
        // Full pages need only one load. Partial pages still use exact block stamps.
        let head = latest_stamp(&self.blocks[range.start..first_page * PAGE_BLOCKS], 0);
        let pages = latest_stamp(&self.pages[first_page..last_page], head);
        latest_stamp(&self.blocks[last_page * PAGE_BLOCKS..range.end], pages)
    }
}

/// The largest of `stamps` and `latest`. A plain loop over each slice, where a chained
/// iterator would test which slice it is in for every stamp.
#[inline]
fn latest_stamp(stamps: &[u64], latest: u64) -> u64 {
    stamps
        .iter()
        .fold(latest, |latest, &stamp| latest.max(stamp))
}
/// How many times the watched blocks are rebuilt, after textures went, before the blocks watched
/// for vertices go too.
const VERTEX_REBUILDS: u32 = 64;

// Watch the same 32-byte blocks used by the generation counters.
const WATCH_MEM1_WORDS: usize = 0x0180_0000 / (BLOCK * 64);
const WATCH_MEM2_WORDS: usize = 0x0400_0000 / (BLOCK * 64);

/// Bitsets shared between capture registration and the machine's store fast path. One more
/// word, always zero, follows the last block: Play v2 stores read a block's bit and the next
/// block's bit with one unaligned two-byte load.
pub(crate) type Watched1 = Rc<[Cell<u64>; WATCH_MEM1_WORDS + 1]>;
pub(crate) type Watched2 = Rc<[Cell<u64>; WATCH_MEM2_WORDS + 1]>;

pub(crate) fn unwatched<const N: usize>() -> Rc<[Cell<u64>; N]> {
    // Construct large watch bitmaps on the heap, including in debug builds.
    let words: Rc<[Cell<u64>]> = vec![Cell::new(0); N].into();
    words
        .try_into()
        .expect("watch bitmap has the requested length")
}

#[inline(always)]
pub(crate) fn watched_scalar<const SIZE: usize>(watched: &[Cell<u64>], off: usize) -> bool {
    #[inline(always)]
    fn contains(watched: &[Cell<u64>], block: usize) -> bool {
        watched[block >> 6].get() & (1 << (block & 63)) != 0
    }

    let first = off / BLOCK;
    contains(watched, first)
        || (SIZE > 1 && off % BLOCK > BLOCK - SIZE && contains(watched, first + 1))
}

pub(crate) struct Generations {
    // All writes between observations can share a generation. Once observed,
    // later writes use the next generation, even if they touch the same block.
    epoch: u64,
    pending_writes: bool,
    watched1: Watched1,
    watched2: Watched2,
    /// The blocks watched for something other than a cached texture: copy destinations and
    /// presented fields, whose generations the sink compares with those of retained copies
    /// for as long as it keeps them. Rebuilding the watched blocks starts from these.
    sticky1: Box<[u64]>,
    sticky2: Box<[u64]>,
    /// The blocks watched for vertices the sink keeps, which rebuilding the watched blocks
    /// leaves watched [`VERTEX_REBUILDS`] times. A stamp older than `vertices_from` is from
    /// before they were last let go, so it says nothing about the writes since.
    vertices1: Box<[u64]>,
    vertices2: Box<[u64]>,
    vertices_from: u64,
    vertex_rebuilds: u32,
    #[cfg(feature = "play-layout")]
    watched_pages: WatchedPages,
    mem1: BlockGenerations,
    mem2: BlockGenerations,
    provenance: Option<Box<Provenance>>,
    /// Watched blocks whose bits are cleared until the epoch changes, one bitset over the
    /// MEM1 words then the MEM2 words. A store to one of them would only stamp the epoch it
    /// already holds again, so clearing its bit lets translated stores skip the hooks. The
    /// bits stay watched for every other purpose.
    disarmed: Box<[u64]>,
    /// The words of `disarmed` that are nonzero, each once.
    disarmed_words: Vec<u32>,
    /// `--stats`: blocks disarmed, and the times disarmed blocks were armed again.
    pub disarms: u64,
    pub rearms: u64,
    /// Whether a store that continues an in-order fill stamps and disarms the rest of its
    /// page ahead of the stores (`run_after`); off only in tests.
    runs: bool,
    /// Whether host copies and fills take their watch hooks a block at a time
    /// (`Output::watch_in_block_order`); off only in tests, to compare with the stores.
    pub(crate) bulk: bool,
    /// Tests: the times `Output::watch_in_block_order` took the hooks itself.
    #[cfg(test)]
    pub(crate) bulk_taken: u64,
    /// `--stats`: runs stamped ahead, and their blocks (counted in `disarms` too).
    pub runs_stamped: u64,
    pub run_blocks: u64,
}

impl Generations {
    pub(super) fn new(mem1: usize, mem2: usize) -> Self {
        Self {
            epoch: 1,
            pending_writes: false,
            watched1: unwatched(),
            watched2: unwatched(),
            sticky1: vec![0; WATCH_MEM1_WORDS].into_boxed_slice(),
            sticky2: vec![0; WATCH_MEM2_WORDS].into_boxed_slice(),
            vertices1: vec![0; WATCH_MEM1_WORDS].into_boxed_slice(),
            vertices2: vec![0; WATCH_MEM2_WORDS].into_boxed_slice(),
            vertices_from: 0,
            vertex_rebuilds: 0,
            #[cfg(feature = "play-layout")]
            watched_pages: no_watched_pages(),
            mem1: BlockGenerations::new(mem1),
            mem2: BlockGenerations::new(mem2),
            provenance: None,
            disarmed: vec![0; WATCH_MEM1_WORDS + WATCH_MEM2_WORDS].into_boxed_slice(),
            disarmed_words: Vec::new(),
            disarms: 0,
            rearms: 0,
            runs: true,
            bulk: true,
            #[cfg(test)]
            bulk_taken: 0,
            runs_stamped: 0,
            run_blocks: 0,
        }
    }

    /// Changes with each write after an observation; an observation leaves it unchanged.
    #[cfg(test)]
    fn version(&self) -> u64 {
        self.epoch + u64::from(self.pending_writes)
    }

    fn observe(&mut self) -> u64 {
        if self.pending_writes {
            // A later store to a disarmed block stamps a new generation again.
            self.rearm();
            self.epoch += 1;
            self.pending_writes = false;
        }
        self.epoch - 1
    }

    pub fn watched1(&self) -> Watched1 {
        Rc::clone(&self.watched1)
    }

    pub fn watched2(&self) -> Watched2 {
        Rc::clone(&self.watched2)
    }

    #[cfg(feature = "play-layout")]
    pub fn watched_pages(&self) -> WatchedPages {
        Rc::clone(&self.watched_pages)
    }

    fn indices(address: u32, bytes: usize) -> (bool, std::ops::Range<usize>) {
        let mem2 = address >= 0x1000_0000;
        let start = (address as usize).saturating_sub(usize::from(mem2) * 0x1000_0000);
        (
            mem2,
            start / BLOCK..start.saturating_add(bytes).div_ceil(BLOCK),
        )
    }

    fn is_range_watched(&self, mem2: bool, blocks: std::ops::Range<usize>) -> bool {
        let watched = self.watched(mem2);
        let disarmed = self.disarmed_bank(mem2);
        let first = blocks.start >> 6;
        let last = (blocks.end - 1) >> 6;
        // A disarmed block is still watched: a range write stamps every block it covers.
        (first..=last)
            .zip(watched.iter().zip(disarmed).skip(first))
            .any(|(i, (word, &disarmed))| {
                (word.get() | disarmed) & Self::range_mask(i, &blocks) != 0
            })
    }

    /// The disarmed blocks of one bank, word for word with `watched`.
    fn disarmed_bank(&self, mem2: bool) -> &[u64] {
        if mem2 {
            &self.disarmed[WATCH_MEM1_WORDS..]
        } else {
            &self.disarmed[..WATCH_MEM1_WORDS]
        }
    }

    /// Clear the bit of watched `block`, just stamped with the current epoch, until the epoch
    /// changes or the watches change. Until then a store to it would stamp the same epoch
    /// again and set the pending write flag, which the stamp already set. A transfer that
    /// also touches a nearby block stamps that block too (a store crossing into a neighbour,
    /// or a hoisted `stmw` whose span test skips the hooks and whose slow path stamps its
    /// whole span), so each block within `DISARM_REACH` must have its bit set (it then still
    /// takes the hooks, or holds this epoch once disarmed) or already hold this epoch; an
    /// unwatched block can only gain a bit through `watch_range`, which observes. The
    /// caller rules out provenance and pending copy lines.
    fn disarm(&mut self, mem2: bool, block: usize) {
        if !self.may_disarm(mem2, block) {
            return;
        }
        let watched = self.watched(mem2);
        let bit = 1u64 << (block & 63);
        let word = &watched[block >> 6];
        word.set(word.get() & !bit);
        let index = (block >> 6) + if mem2 { WATCH_MEM1_WORDS } else { 0 };
        if self.disarmed[index] == 0 {
            self.disarmed_words.push(index as u32);
        }
        self.disarmed[index] |= bit;
        self.disarms += 1;
    }

    /// Whether watched `block` holds this epoch, and so does each block within
    /// `DISARM_REACH` of it that is not watched (see `disarm`).
    #[inline]
    fn may_disarm(&self, mem2: bool, block: usize) -> bool {
        let watched = self.watched(mem2);
        let stamps = if mem2 {
            &self.mem2.blocks
        } else {
            &self.mem1.blocks
        };
        if watched[block >> 6].get() & 1 << (block & 63) == 0
            || stamps.get(block) != Some(&self.epoch)
        {
            return false;
        }
        // The window's bits from the one or two words it lies in: usually every neighbour is
        // watched, and only the stamps of those that are not need reading. Blocks past the
        // last stamp are written by no transfer.
        let start = block.saturating_sub(DISARM_REACH);
        let end = (block + DISARM_REACH + 1).min(stamps.len());
        let word = start >> 6;
        let pair = u128::from(watched[word].get())
            | u128::from(watched.get(word + 1).map_or(0, Cell::get)) << 64;
        let window = (1u64 << (end - start)) - 1;
        let mut unwatched = !((pair >> (start & 63)) as u64) & window;
        while unwatched != 0 {
            if stamps[start + unwatched.trailing_zeros() as usize] != self.epoch {
                return false;
            }
            unwatched &= unwatched - 1;
        }
        true
    }

    /// After a store stamped and disarmed `block` right after the block before it was
    /// disarmed in this epoch, as when a guest fills memory in order: the blocks after it to
    /// the end of its 4 KiB page that it can stamp and disarm ahead of the stores
    /// (`stamp_run`). They stop at the first block that is not armed, or is watched as a copy
    /// destination or presented field (sticky), whose generation the sink matches exactly
    /// against a retained copy.
    #[inline]
    fn run_after(&self, mem2: bool, block: usize) -> Option<std::ops::Range<usize>> {
        let bank = if mem2 { WATCH_MEM1_WORDS } else { 0 };
        let disarmed = |block: usize| self.disarmed[bank + (block >> 6)] & 1 << (block & 63) != 0;
        if !self.runs || block == 0 || !disarmed(block) || !disarmed(block - 1) {
            return None;
        }
        let stamps = if mem2 {
            self.mem2.blocks.len()
        } else {
            self.mem1.blocks.len()
        };
        let start = block + 1;
        let end = ((block / PAGE_BLOCKS + 1) * PAGE_BLOCKS)
            .min(stamps)
            .min(self.watched(mem2).len() * 64);
        let sticky = if mem2 { &self.sticky2 } else { &self.sticky1 };
        let watched = self.watched(mem2);
        let mut run = start;
        while run < end {
            let word = run >> 6;
            let eligible = watched[word].get() & !sticky[word];
            // The eligible blocks from `run` on, within this word.
            let ones = (!(eligible >> (run & 63))).trailing_zeros() as usize;
            let next = (run + ones).min(end).min((word + 1) << 6);
            let full = next == (word + 1) << 6;
            run = next;
            if !full {
                break;
            }
        }
        (run > start).then_some(start..run)
    }

    /// Stamp `run` (from `run_after`, with no copy line within reach) with this epoch and
    /// disarm it, as stores to each of its blocks would. Stamping a block before the guest
    /// writes it can only make it look changed since an earlier generation, which every user
    /// of these blocks' stamps confirms or captures again from RAM; an observation before
    /// the stores arms them again, so that the stores stamp the next epoch. Each block of the
    /// run passes `may_disarm` once stamped: its neighbours within reach are in the run, or
    /// are checked here. A run whose last blocks have such a neighbour that is not, as at the
    /// end of a texture, leaves those blocks armed, as `disarm` would.
    fn stamp_run(&mut self, mem2: bool, mut run: std::ops::Range<usize>) {
        debug_assert!(self.pending_writes && !run.is_empty());
        let epoch = self.epoch;
        let watched = self.watched(mem2);
        let stamps = if mem2 {
            &self.mem2.blocks
        } else {
            &self.mem1.blocks
        };
        let settled = |block: usize| {
            stamps.get(block).is_none_or(|&stamp| stamp == epoch)
                || watched
                    .get(block >> 6)
                    .is_some_and(|word| word.get() & 1 << (block & 63) != 0)
        };
        if !(run.start.saturating_sub(DISARM_REACH)..run.start).all(settled) {
            return;
        }
        // The run's blocks are watched, so its last `DISARM_REACH` settle the blocks before.
        if !(run.end..run.end + DISARM_REACH).all(settled) {
            if run.len() <= DISARM_REACH {
                return;
            }
            run.end -= DISARM_REACH;
        }
        let epochs = if mem2 { &mut self.mem2 } else { &mut self.mem1 };
        epochs.stamp(run.clone(), epoch);
        let bank = if mem2 { WATCH_MEM1_WORDS } else { 0 };
        for word in run.start >> 6..=(run.end - 1) >> 6 {
            let bits = Self::range_mask(word, &run);
            let watched = &self.watched(mem2)[word];
            watched.set(watched.get() & !bits);
            let index = bank + word;
            if self.disarmed[index] == 0 {
                self.disarmed_words.push(index as u32);
            }
            self.disarmed[index] |= bits;
        }
        let blocks = run.len() as u64;
        self.disarms += blocks;
        self.run_blocks += blocks;
        self.runs_stamped += 1;
    }

    /// With provenance enabled a hooked store never disarms a block. No pending
    /// copy line intersects the span and no observation separates these stores.
    /// They all stamp the same epoch and remove exactly the bytes they write
    /// from the surviving copy runs, in either direction. Coalesce adjacent armed
    /// blocks, clipping the end blocks to the actual stores. Writing across a gap
    /// would both stamp unwatched blocks and erase their copy dependencies.
    fn write_watched_runs(&mut self, mem2: bool, bytes: std::ops::Range<usize>) {
        let base = if mem2 { 0x1000_0000 } else { 0 };
        let last = (bytes.end - 1) / BLOCK;
        let mut next = bytes.start / BLOCK;
        while next <= last {
            let Some(first) = self.armed_from(mem2, next, last, false) else {
                break;
            };
            next = first + 1;
            let watched = self.watched(mem2);
            while next <= last && watched[next >> 6].get() & (1 << (next & 63)) != 0 {
                next += 1;
            }
            let start = bytes.start.max(first * BLOCK);
            let end = bytes.end.min(next * BLOCK);
            self.write(base + start as u32, end - start);
        }
    }

    /// The first block of `first..=last` in store order (from `last` down with `descending`)
    /// whose bit is set.
    fn armed_from(&self, mem2: bool, first: usize, last: usize, descending: bool) -> Option<usize> {
        let watched = self.watched(mem2);
        if descending {
            let mut word = last >> 6;
            let mut bits = watched.get(word)?.get() & (u64::MAX >> (63 - (last & 63)));
            loop {
                if bits != 0 {
                    let block = (word << 6) + 63 - bits.leading_zeros() as usize;
                    return (block >= first).then_some(block);
                }
                if word <= first >> 6 {
                    return None;
                }
                word -= 1;
                bits = watched[word].get();
            }
        } else {
            let mut word = first >> 6;
            let mut bits = watched.get(word)?.get() & (u64::MAX << (first & 63));
            loop {
                if bits != 0 {
                    let block = (word << 6) + bits.trailing_zeros() as usize;
                    return (block <= last).then_some(block);
                }
                word += 1;
                if word > last >> 6 {
                    return None;
                }
                bits = watched.get(word)?.get();
            }
        }
    }

    /// `may_disarm` as first written, block by block.
    #[cfg(test)]
    fn may_disarm_reference(&self, mem2: bool, block: usize) -> bool {
        let watched = self.watched(mem2);
        if watched[block >> 6].get() & 1 << (block & 63) == 0 {
            return false;
        }
        let stamps = if mem2 { &self.mem2 } else { &self.mem1 };
        let settled = |neighbour: usize| {
            stamps
                .blocks
                .get(neighbour)
                .is_none_or(|&stamp| stamp == self.epoch)
                || watched[neighbour >> 6].get() & 1 << (neighbour & 63) != 0
        };
        stamps.blocks.get(block) == Some(&self.epoch)
            && (block.saturating_sub(DISARM_REACH)..block).all(settled)
            && (block + 1..=block + DISARM_REACH).all(settled)
    }

    /// Set the bits of the disarmed blocks again.
    #[inline]
    fn rearm(&mut self) {
        if self.disarmed_words.is_empty() {
            return;
        }
        self.rearms += 1;
        for index in self.disarmed_words.drain(..) {
            let index = index as usize;
            let bits = std::mem::take(&mut self.disarmed[index]);
            let word = if index >= WATCH_MEM1_WORDS {
                &self.watched2[index - WATCH_MEM1_WORDS]
            } else {
                &self.watched1[index]
            };
            word.set(word.get() | bits);
        }
    }

    /// Drop the disarmed blocks without setting their bits: the watches are being replaced.
    fn forget_disarmed(&mut self) {
        for index in self.disarmed_words.drain(..) {
            self.disarmed[index as usize] = 0;
        }
    }

    /// The bitset of one bank, without its trailing zero word.
    fn watched(&self, mem2: bool) -> &[Cell<u64>] {
        if mem2 {
            &self.watched2[..WATCH_MEM2_WORDS]
        } else {
            &self.watched1[..WATCH_MEM1_WORDS]
        }
    }

    // Retain the subset of a bitset word covered by the half-open block range.
    fn range_mask(word: usize, blocks: &std::ops::Range<usize>) -> u64 {
        let first = word << 6;
        let lo = blocks.start.saturating_sub(first);
        let hi = (blocks.end - 1 - first).min(63);
        (u64::MAX << lo) & (u64::MAX >> (63 - hi))
    }

    /// Watch `ranges` (addresses and bytes), which vertices the sink keeps came from. Returns a
    /// stamp for [`Self::vertices_unchanged`].
    pub fn watch_vertices(&mut self, ranges: &[(u32, u32)]) -> u64 {
        for &(address, bytes) in ranges {
            let (mem2, blocks) = Self::indices(address, bytes as usize);
            if blocks.is_empty() {
                continue;
            }
            self.watch_range(mem2, blocks.clone(), false);
            let words = if mem2 {
                &mut self.vertices2
            } else {
                &mut self.vertices1
            };
            let (first, last) = (blocks.start >> 6, (blocks.end - 1) >> 6);
            for (i, word) in (first..=last).zip(words.iter_mut().skip(first)) {
                *word |= Self::range_mask(i, &blocks);
            }
        }
        self.observe()
    }

    /// Whether nothing wrote to `ranges` since [`Self::watch_vertices`] gave `stamp` for them.
    pub fn vertices_unchanged(&self, ranges: &[(u32, u32)], stamp: u64) -> bool {
        stamp >= self.vertices_from
            && ranges
                .iter()
                .all(|&(address, bytes)| self.written_by(address, bytes as usize, stamp))
    }

    /// Whether every write to the watched `bytes` at `address` has a stamp up to `stamp`.
    fn written_by(&self, address: u32, bytes: usize, stamp: u64) -> bool {
        let (mem2, blocks) = Self::indices(address, bytes);
        let stamps = if mem2 { &self.mem2 } else { &self.mem1 };
        let pages = blocks.start / PAGE_BLOCKS..blocks.end.div_ceil(PAGE_BLOCKS);
        stamps.pages.get(pages).is_some_and(|pages| {
            pages.iter().all(|&page| page <= stamp) || stamps.generation(blocks) <= stamp
        })
    }

    /// Stop watching for vertices, or those that were watched already when `rebuilds` reaches
    /// its limit: their arrays may be long gone.
    fn release_vertices(&mut self) {
        self.vertex_rebuilds += 1;
        if self.vertex_rebuilds >= VERTEX_REBUILDS {
            self.forget_vertices();
        }
    }

    fn forget_vertices(&mut self) {
        self.vertex_rebuilds = 0;
        self.vertices1.fill(0);
        self.vertices2.fill(0);
        // The caller sets `pending_writes`, so a later `observe` gives at least this epoch.
        self.vertices_from = self.epoch;
    }

    fn watch_range(&mut self, mem2: bool, blocks: std::ops::Range<usize>, sticky: bool) {
        if blocks.is_empty() {
            return;
        }
        let first = blocks.start >> 6;
        let last = (blocks.end - 1) >> 6;
        for (i, word) in (first..=last).zip(self.watched(mem2).iter().skip(first)) {
            word.set(word.get() | Self::range_mask(i, &blocks));
        }
        if sticky {
            let words = if mem2 {
                &mut self.sticky2
            } else {
                &mut self.sticky1
            };
            for (i, word) in (first..=last).zip(words.iter_mut().skip(first)) {
                *word |= Self::range_mask(i, &blocks);
            }
        }
        #[cfg(feature = "play-layout")]
        {
            // Each block is 32 bytes (1 << 5); each watched page is 64 KiB (1 << 16 = 2048 blocks).
            let base_page = if mem2 { MEM1_WATCH_PAGES } else { 0 };
            let first_page = base_page + (blocks.start >> (WATCH_PAGE_SHIFT - 5));
            let last_page =
                (base_page + ((blocks.end - 1) >> (WATCH_PAGE_SHIFT - 5))).min(WATCH_PAGES - 1);
            for page in first_page..=last_page {
                self.watched_pages[page].set(self.watched_pages[page].get() | 1);
            }
        }
    }

    /// A pending copy always watches the RAM blocks it could write.
    pub fn write(&mut self, address: u32, bytes: usize) -> bool {
        if bytes == 0 {
            return false;
        }
        if let Some(provenance) = &mut self.provenance {
            provenance.write(address, bytes, None);
        }
        let (mem2, indices) = Self::indices(address, bytes);
        if indices.is_empty() || !self.is_range_watched(mem2, indices.clone()) {
            return false;
        }
        let epochs = if mem2 { &mut self.mem2 } else { &mut self.mem1 };
        if indices.end <= epochs.blocks.len() {
            epochs.stamp(indices, self.epoch);
            self.pending_writes = true;
            return true;
        }
        false
    }

    #[inline]
    pub fn stamp_mem1<const SIZE: usize>(&mut self, off: usize) {
        if let Some(provenance) = &mut self.provenance {
            provenance.write(off as u32, SIZE, None);
        }
        self.mem1.stamp_scalar::<SIZE>(off, self.epoch);
        self.pending_writes = true;
    }

    #[inline]
    pub fn stamp_mem2<const SIZE: usize>(&mut self, off: usize) {
        if let Some(provenance) = &mut self.provenance {
            provenance.write(0x1000_0000 + off as u32, SIZE, None);
        }
        self.mem2.stamp_scalar::<SIZE>(off, self.epoch);
        self.pending_writes = true;
    }

    #[inline(always)]
    pub fn write_scalar<const SIZE: usize>(&mut self, phys: u32) -> bool {
        let (mem2, off) = if phys >= 0x1000_0000 {
            (true, (phys - 0x1000_0000) as usize)
        } else {
            (false, phys as usize)
        };
        if !watched_scalar::<SIZE>(self.watched(mem2), off) {
            return false;
        }
        if mem2 {
            self.stamp_mem2::<SIZE>(off);
        } else {
            self.stamp_mem1::<SIZE>(off);
        }
        true
    }

    pub fn load_tmem(&mut self, address: u32, offset: usize, length: usize) {
        if let Some(provenance) = &mut self.provenance {
            provenance.load_tmem(address, offset, length);
        }
    }

    pub fn mark_copy(&mut self, address: u32, stride: u32, last: usize, bytes: usize, frame: bool) {
        self.observe();
        self.pending_writes = true;
        let (mem2, _) = Self::indices(address, bytes);
        let epochs = if mem2 { &mut self.mem2 } else { &mut self.mem1 };
        // Rows that meet or overlap cover one range: a frame or texture copy writes its rows
        // back to back, and marking them one at a time records a provenance run per row.
        let (stride, last, bytes) = if stride as usize <= bytes {
            (0, 0, bytes + last * stride as usize)
        } else {
            (stride, last, bytes)
        };
        let first = if stride == 0 { last } else { 0 };
        for row in first..=last {
            let start = address + row as u32 * stride;
            if let Some(provenance) = &mut self.provenance {
                provenance.write(start, bytes, (!frame).then_some(self.epoch));
            }
            let (_, blocks) = Self::indices(start, bytes);
            if blocks.end <= epochs.blocks.len() && !blocks.is_empty() {
                epochs.stamp(blocks, self.epoch);
            }
        }
    }

    pub(super) fn generation(&self, address: u32, bytes: usize) -> u64 {
        let (mem2, indices) = Self::indices(address, bytes);
        let epochs = if mem2 { &self.mem2 } else { &self.mem1 };
        epochs.generation(indices)
    }

    fn unchanged(&self, address: u32, bytes: usize, generation: u64) -> bool {
        let (mem2, indices) = Self::indices(address, bytes);
        let epochs = if mem2 { &self.mem2 } else { &self.mem1 };
        let pages = indices.start / PAGE_BLOCKS..indices.end.div_ceil(PAGE_BLOCKS);
        // An unrelated watched write can advance the global epoch every draw. A page
        // older than the capture proves all its blocks are unchanged, including edge pages.
        epochs
            .pages
            .get(pages)
            .is_some_and(|stamps| stamps.iter().all(|&stamp| stamp <= generation))
            || epochs.generation(indices) == generation
    }

    /// The generation of `bytes` at `address`, which stay watched from now on: a copy's
    /// destination or a presented field, which the sink may match against a retained copy.
    pub fn range(&mut self, address: u32, bytes: usize) -> Range {
        self.watched_range(address, bytes, true)
    }

    /// The generation of the bytes a cached texture came from, which stay watched until the
    /// watched blocks are rebuilt without it.
    fn texture_range(&mut self, address: u32, bytes: usize) -> Range {
        self.watched_range(address, bytes, false)
    }

    fn watched_range(&mut self, address: u32, bytes: usize, sticky: bool) -> Range {
        if bytes != 0 {
            let (mem2, blocks) = Self::indices(address, bytes);
            self.watch_range(mem2, blocks, sticky);
        }
        self.observe();
        Range {
            address,
            bytes,
            generation: self.generation(address, bytes),
        }
    }

    /// Watch only the sticky blocks and `ranges` (address and bytes). Blocks
    /// only an evicted texture watched stop making stores stamp generations; the copy bits of
    /// the page table stay as they are. Advances the version, so that the next resource slot
    /// checks its textures again.
    fn rebuild_watches(&mut self, ranges: impl Iterator<Item = (u32, usize)>) {
        // Every block still watched gets its bit back below.
        self.forget_disarmed();
        self.release_vertices();
        for (watched, sticky, vertices) in [
            (
                &self.watched1[..WATCH_MEM1_WORDS],
                &self.sticky1,
                &self.vertices1,
            ),
            (
                &self.watched2[..WATCH_MEM2_WORDS],
                &self.sticky2,
                &self.vertices2,
            ),
        ] {
            for ((word, &sticky), &vertices) in
                watched.iter().zip(sticky.iter()).zip(vertices.iter())
            {
                word.set(sticky | vertices);
            }
        }
        for (address, bytes) in ranges {
            if bytes != 0 {
                let (mem2, blocks) = Self::indices(address, bytes);
                self.watch_range(mem2, blocks, false);
            }
        }
        #[cfg(feature = "play-layout")]
        {
            // Each page bit summarises whole words of the block bitset.
            const WORDS: usize = (1 << (WATCH_PAGE_SHIFT - 5)) / 64;
            const _: () = assert!(WORDS >= 1 && (1 << (WATCH_PAGE_SHIFT - 5)) % 64 == 0);
            let pages = &self.watched_pages;
            for (words, first) in [
                (&self.watched1[..WATCH_MEM1_WORDS], 0),
                (&self.watched2[..WATCH_MEM2_WORDS], MEM1_WATCH_PAGES),
            ] {
                for (index, chunk) in words.chunks(WORDS).enumerate() {
                    let Some(page) = pages.get(first + index) else {
                        break;
                    };
                    let watched = chunk.iter().any(|word| word.get() != 0);
                    page.set(page.get() & !1 | u8::from(watched));
                }
            }
        }
        self.pending_writes = true;
    }

    /// The blocks of MEM1 and MEM2 watched now, disarmed or not.
    fn watched_blocks(&self) -> (u64, u64) {
        let count = |mem2: bool| {
            self.watched(mem2)
                .iter()
                .zip(self.disarmed_bank(mem2))
                .map(|(word, &disarmed)| u64::from((word.get() | disarmed).count_ones()))
                .sum()
        };
        (count(false), count(true))
    }

    fn invalidate(&mut self) {
        self.observe();
        self.pending_writes = true;
        if let Some(provenance) = &mut self.provenance {
            **provenance = Provenance::default();
        }
        self.forget_disarmed();
        self.watched1.iter().for_each(|word| word.set(0));
        self.watched2.iter().for_each(|word| word.set(0));
        self.sticky1.fill(0);
        self.sticky2.fill(0);
        self.forget_vertices();
        #[cfg(feature = "play-layout")]
        self.watched_pages
            .iter()
            .for_each(|page| page.set(page.get() & !1));
        for memory in [&mut self.mem1, &mut self.mem2] {
            memory.blocks.fill(self.epoch);
            memory.pages.fill(self.epoch);
        }
    }
}

/// The indirect texture lookups a draw with `state` has.
pub(crate) fn lookup_count(state: &State) -> usize {
    ((state.bp(0) >> 16) & 7).min(4) as usize
}

/// The texture maps a draw with `state` samples: those its TEV stages reference, and those its
/// indirect stages look up.
pub(crate) fn texture_maps(state: &State) -> u8 {
    let stages = ((state.bp(0) >> 10) & 15) + 1;
    let lookup_count = lookup_count(state);
    let mut mask = 0u8;
    for i in 0..stages as usize {
        // RAS1_TREF packs two stage references in each BP register.
        let reference = state.bp(0x28 + (i / 2) as u8) >> (12 * (i % 2));
        if reference & (1 << 6) != 0 {
            mask |= 1 << (reference & 7);
        }
        if lookup_count != 0
            && let Some(index) = Indirect::new(state, i, lookup_count).lookup
        {
            mask |= 1 << Lookup::new(state, index).map;
        }
    }
    mask
}

/// Hooks for tests of other modules.
#[cfg(test)]
impl Output {
    /// Track a pending copy of `bytes` bytes to `destination`, with no pixels to read.
    pub(crate) fn add_pending_copy_for_test(&mut self, destination: u32, bytes: usize) {
        let generation = self.ram.generation(destination, bytes);
        let copy = alchemii_render::Copy {
            pending_ram: true,
            state: alchemii_gx::Decoder::new().state().clone(),
            control: 0,
            rect: alchemii_render::Rect {
                x: 0,
                y: 0,
                width: 8,
                height: 8,
            },
            destination,
            stride: bytes as u32,
            range: Some(Range {
                address: destination,
                bytes,
                generation,
            }),
        };
        self.pending_copy_pixels += Self::copy_pixels(&copy);
        self.copies.push_back((copy, CopyRows { last: 0, bytes }));
        self.index_copy_pages();
    }

    /// Watch `bytes` at `address` as a cached texture's source, and observe.
    pub(crate) fn watch_texture_for_test(&mut self, address: u32, bytes: usize) {
        self.ram.texture_range(address, bytes);
    }

    /// Record the provenance of each write, as a sink tracking copy dependencies has it.
    pub(crate) fn record_provenance_for_test(&mut self) {
        self.ram.provenance = Some(Box::default());
    }

    pub(crate) fn pending_copy_count_for_test(&self) -> usize {
        self.copies.len()
    }

    pub(crate) fn clear_pending_copies_for_test(&mut self) {
        self.copies.clear();
        self.index_copy_pages();
    }
}

#[cfg(test)]
impl Generations {
    /// Everything stores change in the watch state: the epoch, watched and disarmed bits,
    /// block and page stamps, and the counters.
    pub(crate) fn fingerprint_for_test(&self) -> Vec<u64> {
        let mut state = vec![
            self.epoch,
            u64::from(self.pending_writes),
            self.disarms,
            self.rearms,
            self.runs_stamped,
            self.run_blocks,
        ];
        state.extend(self.watched1.iter().map(Cell::get));
        state.extend(self.watched2.iter().map(Cell::get));
        for bank in [&self.mem1, &self.mem2] {
            state.extend(&bank.blocks);
            state.extend(&bank.pages);
        }
        state.extend(self.disarmed.iter());
        let mut words = self.disarmed_words.clone();
        words.sort_unstable();
        state.extend(words.into_iter().map(u64::from));
        state
    }

    /// The nonzero words of `disarmed`, in the order they became nonzero.
    pub(crate) fn disarmed_words_for_test(&self) -> &[u32] {
        &self.disarmed_words
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_invalidation_drops_recent_image_slots_before_reuse() {
        let image = Image {
            code: 0,
            size: [8, 8],
            highest: 0,
            key_extra: false,
            dependency_levels: 0,
            base: 32,
            banks: None,
            tlut: 0,
        };
        let capture = |id| CapturedImage {
            copy_dependencies: Vec::new(),
            base: None,
            packet: Arc::new(alchemii_render::Image {
                key_mip: None,
                key_unavailable: false,
                retained_mips: None,
                id,
                size: image.size,
                format: image.code,
                source: None,
                levels: Vec::new().into(),
                palette: None,
            }),
            total: 0,
            ram: 0,
            content: 0,
            unwatched: false,
            checked_epoch: 0,
            tmem: 0,
        };

        let mut images = Images::default();
        images.insert(0, image, None, capture(1));
        assert_eq!(images.find(1, image), Some(0));
        images.retain(|_| false);
        images.insert(2, Image { base: 64, ..image }, None, capture(2));
        assert_eq!(images.find(0, image), None);
        assert_eq!(images.find(1, image), None);
        assert_eq!(images.find(2, Image { base: 64, ..image }), Some(0));
    }

    #[test]
    fn replacing_and_clearing_images_keeps_recent_units_in_sync() {
        let image = Image {
            code: 0,
            size: [8, 8],
            highest: 0,
            key_extra: false,
            dependency_levels: 0,
            base: 32,
            banks: None,
            tlut: 0,
        };
        let capture = |id, total, ram| CapturedImage {
            copy_dependencies: Vec::new(),
            base: None,
            packet: Arc::new(alchemii_render::Image {
                key_mip: None,
                key_unavailable: false,
                retained_mips: None,
                id,
                size: image.size,
                format: image.code,
                source: None,
                levels: Vec::new().into(),
                palette: None,
            }),
            total,
            ram,
            content: 0,
            unwatched: false,
            checked_epoch: 0,
            tmem: 0,
        };

        for hit_byte_limit in [false, true] {
            let mut images = Images::default();
            images.insert(0, image, None, capture(1, 32, 0));
            let index = images.find(1, image).unwrap();
            assert_ne!(images.entries[index].as_ref().unwrap().ram, 1);
            let total = if hit_byte_limit {
                16 * 1024 * 1024 + 1
            } else {
                32
            };
            let replacement = capture(2, total, 1);
            images.insert(0, image, Some(index), replacement);
            assert_eq!(images.indices.len(), 1);
            for map in [0, 1] {
                assert_eq!(images.find(map, image), Some(index));
                assert_eq!(images.entries[index].as_ref().unwrap().packet.id, 2);
            }

            if !hit_byte_limit {
                for base in 2..=Images::MAX_ENTRIES as u32 {
                    images.insert(
                        2,
                        Image {
                            base: base * 32,
                            ..image
                        },
                        None,
                        capture(3, 32, 0),
                    );
                }
            }
            let next = Image {
                base: (Images::MAX_ENTRIES as u32 + 1) * 32,
                ..image
            };
            images.insert(2, next, None, capture(4, total, 0));
            assert_eq!(images.indices.len(), 1);
            assert_eq!(images.find(0, image), None);
            assert_eq!(images.find(1, image), None);
            assert_eq!(images.find(2, next), Some(0));
            assert_eq!(images.entries[0].as_ref().unwrap().packet.id, 4);
        }
    }

    #[test]
    fn texture_ranges_match_block_generations_across_write_paths() {
        const PAGE: usize = PAGE_BLOCKS * BLOCK;
        const SIZE: usize = PAGE * 4 + BLOCK;
        let mut ram = Generations::new(SIZE, SIZE);
        for physical in [0, 0x1000_0000] {
            let start = physical as usize;
            ram.range(physical, SIZE);
            ram.write_scalar::<4>(physical + PAGE as u32 - 2);
            ram.write(physical + PAGE as u32 * 2, PAGE + BLOCK);
            ram.mark_copy(physical + PAGE as u32, PAGE as u32 * 3, 1, BLOCK, false);
            ram.mark_copy(physical + PAGE as u32 * 3 + 32, 0, 2, BLOCK, false);
            let mem2 = physical != 0;
            let memory = if mem2 { &ram.mem2 } else { &ram.mem1 };
            for lo in [0, 16, PAGE - BLOCK, PAGE, PAGE + BLOCK, PAGE * 2, PAGE * 4] {
                for hi in [PAGE - 2, PAGE, PAGE + BLOCK, PAGE * 3, SIZE, SIZE + BLOCK] {
                    if hi <= lo {
                        continue;
                    }
                    let address = (start + lo) as u32;
                    let (_, blocks) = Generations::indices(address, hi - lo);
                    let expected = memory
                        .blocks
                        .get(blocks)
                        .and_then(|stamps| stamps.iter().copied().max())
                        .unwrap_or(0);
                    assert_eq!(ram.generation(address, hi - lo), expected, "{lo}..{hi}");
                }
            }
        }
        ram.invalidate();
        let epoch = ram.observe();
        assert_eq!(ram.range(0, SIZE).generation, epoch);
        assert_eq!(ram.range(0x1000_0000, SIZE).generation, epoch);
    }

    #[test]
    fn only_captured_blocks_make_a_store_advance_the_generation() {
        const PAGE: usize = PAGE_BLOCKS * BLOCK;
        let mut ram = Generations::new(PAGE, 0);
        // This span crosses a bitset word inside the same page.
        let watched = 64 * BLOCK;
        let before = ram.range(watched as u32, BLOCK + 1);
        ram.write_scalar::<8>((watched - 8) as u32);
        ram.write((watched + 2 * BLOCK) as u32, BLOCK);
        assert_eq!(ram.observe(), before.generation);
        ram.write_scalar::<8>((watched - 7) as u32);
        let after = ram.range(watched as u32, BLOCK + 1);
        assert!(after.generation > before.generation);
        ram.write((watched + 2 * BLOCK - 1) as u32, 2);
        assert!(!ram.unchanged(after.address, after.bytes, after.generation));
    }

    #[test]
    fn scalar_stamps_coalesce_until_a_range_is_observed() {
        const PAGE: usize = PAGE_BLOCKS * BLOCK;
        let mut ram = Generations::new(PAGE * 2, 0);
        let first = ram.range(PAGE as u32, BLOCK);
        // Marking the page's first block must catch a store from its predecessor.
        ram.write_scalar::<4>(PAGE as u32 - 2);
        let second = ram.range(PAGE as u32, BLOCK);
        assert_ne!(first, second);
        ram.write_scalar::<4>(PAGE as u32 + 4);
        ram.write_scalar::<4>(PAGE as u32 + 8);
        let third = ram.range(PAGE as u32, BLOCK);
        assert_eq!(third.generation, second.generation + 1);
        assert!(!ram.unchanged(third.address, third.bytes, second.generation));
        assert!(ram.unchanged(third.address, third.bytes, third.generation));
    }

    #[test]
    fn rows_that_meet_or_overlap_are_marked_as_one_range() {
        for (stride, bytes) in [(64, 64), (32, 64), (160, 64)] {
            let mut ram = Generations::new(8192, 0);
            let start = 1024;
            let before = ram.range(start, 4096);
            ram.mark_copy(start, stride, 3, bytes, false);
            let end = start + 3 * stride + bytes as u32;
            let copy = ram.range(start, (end - start) as usize);
            for row in 0..4 {
                let row = ram.range(start + row * stride, bytes);
                assert_eq!(row.generation, copy.generation, "stride {stride}");
            }
            // Only the gap after a row shorter than the stride, and nothing past the end.
            let past = end.next_multiple_of(BLOCK as u32);
            assert!(
                ram.unchanged(past, 1024, before.generation),
                "stride {stride}"
            );
            if stride as usize > bytes {
                let gap = (start + bytes as u32).next_multiple_of(BLOCK as u32);
                assert!(
                    ram.unchanged(gap, BLOCK, before.generation),
                    "stride {stride}"
                );
            }
        }
    }

    #[test]
    fn mip_write_keeps_the_base_level_copy_generation() {
        let mut ram = Generations::new(8192, 0);
        let start = 4096 - BLOCK as u32;
        ram.mark_copy(start, 0, 0, BLOCK, false);
        let base = ram.range(start, BLOCK);
        ram.range(start, BLOCK * 2);
        ram.write_scalar::<4>(start + BLOCK as u32);
        assert!(ram.unchanged(start, BLOCK, base.generation));
        assert!(!ram.unchanged(start, BLOCK * 2, base.generation));
        ram.write_scalar::<1>(start - 1);
        assert!(ram.unchanged(start, BLOCK, base.generation));
        ram.write_scalar::<1>(start + 1);
        assert!(!ram.unchanged(start, BLOCK, base.generation));
    }

    #[test]
    #[cfg(feature = "play-layout")]
    fn watched_pages_tracks_texture_watches_and_invalidates_cleanly() {
        let mut ram = Generations::new(0x0004_0000, 0x0004_0000);
        let pages = ram.watched_pages();
        assert_eq!(pages[0].get(), 0);
        assert_eq!(pages[1].get(), 0);
        assert_eq!(pages[MEM1_WATCH_PAGES].get(), 0);

        ram.range(1u32 << WATCH_PAGE_SHIFT, 64);
        assert_eq!(pages[0].get() & 1, 0);
        assert_eq!(pages[1].get() & 1, 1);

        ram.range(0x1000_0000, 64);
        assert_eq!(pages[MEM1_WATCH_PAGES].get() & 1, 1);

        ram.invalidate();
        assert_eq!(pages[1].get() & 1, 0);
        assert_eq!(pages[MEM1_WATCH_PAGES].get() & 1, 0);
    }

    struct Discard;

    impl Sink for Discard {
        fn submit(&mut self, _command: Command) {}
    }

    const RAM: usize = 0x0004_0000;

    fn output() -> Output {
        Output::new(RenderMode::External, Discard, RAM, RAM)
    }

    fn texture(base: u32) -> Image {
        Image {
            code: 0,
            size: [8, 8],
            highest: 0,
            key_extra: false,
            dependency_levels: 0,
            base,
            banks: None,
            tlut: 0,
        }
    }

    /// Cache an image captured from `bytes` at `base`, as `capture_draw_resources` does.
    fn cache(output: &mut Output, base: u32, bytes: usize) -> (Arc<alchemii_render::Image>, u64) {
        let ram = output.ram.texture_range(base, bytes).generation;
        let packet = Arc::new(alchemii_render::Image {
            key_mip: None,
            key_unavailable: false,
            retained_mips: None,
            id: u64::from(base),
            size: [8, 8],
            format: 0,
            source: None,
            levels: Vec::new().into(),
            palette: None,
        });
        output.images.insert(
            0,
            texture(base),
            None,
            CapturedImage {
                packet: Arc::clone(&packet),
                copy_dependencies: Vec::new(),
                base: Some(base),
                total: bytes,
                ram,
                content: ram,
                unwatched: false,
                checked_epoch: 0,
                tmem: 0,
            },
        );
        (packet, ram)
    }

    #[test]
    fn pending_copy_marks_keep_the_contents_of_textures_ram_still_holds() {
        let mut output = output();
        let (_, captured) = cache(&mut output, 0x1000, 64);
        cache(&mut output, 0x2000, 64);
        cache(&mut output, 0x8000, 64);
        let holds = |output: &Output, base| {
            let index = output.images.indices[&texture(base)];
            let entry = output.images.entries[index].as_ref().unwrap();
            output.ram.unchanged(base, entry.total, entry.content)
        };
        // Written before the mark: its bytes are not the ones captured.
        output.ram.write_scalar::<4>(0x2000);
        let range = output.mark_pending_copy(0x1000, 0, 0, 0x2000, false, 0x2000);
        assert_eq!(range.generation, output.ram.generation(0x1000, 0x2000));
        // The mark stamps the texture under the copy, so it is captured again...
        assert!(!output.ram.unchanged(0x1000, 64, captured));
        // ...but RAM still holds the bytes it was captured from.
        assert!(holds(&output, 0x1000));
        assert!(!holds(&output, 0x2000));
        assert!(holds(&output, 0x8000));
        // A store after the mark is seen.
        output.ram.write_scalar::<4>(0x1000 + 32);
        assert!(!holds(&output, 0x1000));
        assert!(holds(&output, 0x8000));
    }

    #[test]
    fn stale_textures_stop_being_watched_and_stay_cached() {
        let mut output = output();
        cache(&mut output, 0x1000, 64);
        cache(&mut output, 0x8000, 64);
        let (_, marked) = cache(&mut output, 0x1_0000, 64);
        // A pending copy's mark keeps this one matching RAM, so it is not stale.
        output.mark_pending_copy(0x1_0000, 0, 0, 64, false, 64);
        assert!(!output.ram.unchanged(0x1_0000, 64, marked));
        output.ram.observe();
        // The game reuses the second texture's memory.
        assert!(watched(&mut output, 0x8000 + 32));
        output.ram.observe();
        for _ in 1..STALE_CHECK_FIELDS {
            output.end_field();
        }
        assert_eq!(output.watch_rebuilds, 0);
        assert!(watched(&mut output, 0x8000));
        output.ram.observe();
        output.end_field();
        assert_eq!(output.watch_rebuilds, 1);
        // Still cached, but its stores no longer stamp anything.
        let index = output.images.find(0, texture(0x8000)).unwrap();
        let stale = output.images.entries[index].as_ref().unwrap();
        assert!(stale.unwatched && Output::stale(&output.ram, stale));
        assert!(!watched(&mut output, 0x8000));
        assert!(!watched(&mut output, 0x8000 + 60));
        assert!(watched(&mut output, 0x1000 + 60));
        let index = output.images.find(0, texture(0x1_0000)).unwrap();
        assert!(!output.images.entries[index].as_ref().unwrap().unwatched);
        assert!(watched(&mut output, 0x1_0000));
        output.ram.observe();
        let index = output.images.find(0, texture(0x8000)).unwrap();
        assert!(Output::stale(
            &output.ram,
            output.images.entries[index].as_ref().unwrap()
        ));
        // The marked texture was just written too: the next check rebuilds once for it, and
        // the one after finds nothing new.
        for _ in 0..2 * STALE_CHECK_FIELDS {
            output.end_field();
        }
        assert_eq!(output.watch_rebuilds, 2);
        let index = output.images.find(0, texture(0x1_0000)).unwrap();
        assert!(output.images.entries[index].as_ref().unwrap().unwatched);
        // Captured again, it is watched again.
        let index = output.images.find(0, texture(0x8000));
        let ram = output.ram.texture_range(0x8000, 64).generation;
        let mut again = output.images.entries[index.unwrap()].take().unwrap();
        again.ram = ram;
        again.content = ram;
        again.unwatched = false;
        output.images.insert(0, texture(0x8000), index, again);
        assert!(watched(&mut output, 0x8000 + 32));
    }

    #[test]
    fn image_spans_follow_the_entries() {
        let mut images = Images::default();
        let capture = |base: Option<u32>, total| CapturedImage {
            copy_dependencies: Vec::new(),
            base,
            packet: Arc::new(alchemii_render::Image {
                key_mip: None,
                key_unavailable: false,
                retained_mips: None,
                id: 1,
                size: [8, 8],
                format: 0,
                source: None,
                levels: Vec::new().into(),
                palette: None,
            }),
            total,
            ram: 0,
            content: 0,
            unwatched: false,
            checked_epoch: 0,
            tmem: 0,
        };
        let check = |images: &Images| {
            assert_eq!(images.spans.len(), images.entries.len());
            for (entry, &span) in images.entries.iter().zip(&images.spans) {
                let expected = entry
                    .as_ref()
                    .and_then(|entry| Some((entry.base?, entry.total)))
                    .map_or((0, 0), |(base, total)| {
                        (base, u64::from(base) + total as u64)
                    });
                assert_eq!(span, expected);
            }
        };
        let mut seed = 0x2545_f491_u32;
        for step in 0..4000 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let base = (seed >> 8) % 64 * 0x100 + 0xffff_c000 * (seed & 1);
            let total = (seed as usize >> 4) % 0x400;
            match seed % 7 {
                0 => images.retain(|image| image.base.is_none_or(|b| b % 0x300 != base % 0x300)),
                1 if step % 500 == 0 => images.clear(),
                2 => {
                    let image = texture(base);
                    let index = images.find(0, image);
                    images.insert(0, image, index, capture(None, total));
                }
                _ => {
                    let image = texture(base);
                    let index = images.find(0, image);
                    images.insert(0, image, index, capture(Some(base), total));
                }
            }
            check(&images);
        }
    }

    #[test]
    fn replaced_and_evicted_images_give_back_their_bytes() {
        let mut images = Images::default();
        let capture = |total| CapturedImage {
            copy_dependencies: Vec::new(),
            base: None,
            packet: Arc::new(alchemii_render::Image {
                key_mip: None,
                key_unavailable: false,
                retained_mips: None,
                id: 1,
                size: [8, 8],
                format: 0,
                source: None,
                levels: Arc::new([]),
                palette: None,
            }),
            total,
            ram: 0,
            content: 0,
            unwatched: false,
            checked_epoch: 0,
            tmem: 0,
        };
        images.insert(0, texture(0x1000), None, capture(64));
        images.insert(0, texture(0x2000), None, capture(128));
        for _ in 0..4 {
            let index = images.find(0, texture(0x1000));
            images.insert(0, texture(0x1000), index, capture(256));
        }
        assert_eq!(images.bytes, 384);
        images.retain(|image| image.total != 128);
        assert_eq!(images.bytes, 256);
        assert_eq!(images.indices.len(), 1);
    }

    fn watched(output: &mut Output, address: u32) -> bool {
        output.ram.write_scalar::<4>(address)
    }

    #[test]
    fn kept_vertices_are_unchanged_until_written_or_let_go() {
        let mut ram = Generations::new(0x10_0000, 0x10_0000);
        let ranges = [(0x1004, 0x50), (0x1000_2000, 4), (0x8000, 0x3000)];
        let stamp = ram.watch_vertices(&ranges);
        assert!(ram.vertices_unchanged(&ranges, stamp));
        // Beside them, and in the same page.
        ram.write(0x1060, 0x40);
        ram.write(0x1000_2020, 4);
        ram.observe();
        ram.write(0x7000, 0x1000);
        assert!(ram.vertices_unchanged(&ranges, stamp));
        for address in [0x1053, 0x1000_2000, 0x9000, 0xafff] {
            let stamp = ram.watch_vertices(&ranges);
            assert!(ram.vertices_unchanged(&ranges, stamp));
            assert!(ram.write(address, 1), "{address:x} is watched");
            assert!(!ram.vertices_unchanged(&ranges, stamp), "{address:x}");
            ram.observe();
            assert!(!ram.vertices_unchanged(&ranges, stamp), "{address:x}");
        }
        // A pending copy over them.
        let stamp = ram.watch_vertices(&ranges);
        ram.mark_copy(0x8fe0, 0x40, 1, 0x40, false);
        assert!(!ram.vertices_unchanged(&ranges, stamp));

        // They stay watched when the textures' blocks are, for a while.
        let stamp = ram.watch_vertices(&ranges);
        for _ in 1..VERTEX_REBUILDS {
            ram.rebuild_watches([(0x4_0000, 0x20)].into_iter());
            assert!(ram.vertices_unchanged(&ranges, stamp));
        }
        assert!(ram.is_range_watched(false, 0x9000 / BLOCK..0x9020 / BLOCK));
        ram.rebuild_watches([(0x4_0000, 0x20)].into_iter());
        assert!(!ram.vertices_unchanged(&ranges, stamp));
        assert!(!ram.is_range_watched(false, 0x9000 / BLOCK..0x9020 / BLOCK));
        let stamp = ram.watch_vertices(&ranges);
        assert!(ram.vertices_unchanged(&ranges, stamp));
        ram.invalidate();
        assert!(!ram.vertices_unchanged(&ranges, stamp));
    }

    #[test]
    fn evicted_textures_stop_being_watched_and_live_ones_stay_watched() {
        let mut output = output();
        let (live, _) = cache(&mut output, 0x1000, 64);
        cache(&mut output, 0x8000, 64);
        // A texture the last draw used, but which the cache already dropped.
        let drawn = output.ram.texture_range(0x2_0000, 256).generation;
        output.last_draw_ranges[1] = Some((0x2_0000, 256, drawn));
        // A copy destination, which stays watched for the sink's retained copies.
        output.ram.range(0x1_0000, 64);
        // A pending copy, watched here only through the copy itself.
        let pending = output.ram.texture_range(0x1000_8000, 128);
        output.copies.push_back((
            alchemii_render::Copy {
                pending_ram: true,
                state: alchemii_gx::Decoder::new().state().clone(),
                control: 0,
                rect: alchemii_render::Rect {
                    x: 0,
                    y: 0,
                    width: 8,
                    height: 8,
                },
                destination: 0x1000_8000,
                stride: 128,
                range: Some(pending),
            },
            CopyRows {
                last: 0,
                bytes: 128,
            },
        ));
        output.index_copy_pages();
        #[cfg(feature = "play-layout")]
        let pages = output.watched_pages();
        #[cfg(feature = "play-layout")]
        {
            // A pending copy line inside the evicted texture's page.
            let page = Output::watch_page(0x8000);
            pages[page].set(pages[page].get() | 2);
            assert_eq!(pages[page].get(), 3);
        }

        // Nothing was evicted yet: the end of a field leaves the watches alone.
        output.end_field();
        assert_eq!(output.watch_rebuilds, 0);
        assert!(watched(&mut output, 0x8000));

        output
            .images
            .retain(|image| image.base != Some(0x8000) && image.base != Some(0x2_0000));
        output.ram.observe();
        let version = output.ram_version();
        output.end_field();
        assert_eq!(output.watch_rebuilds, 1);
        // The next resource slot looks at its textures again.
        assert_ne!(output.ram_version(), version);
        assert!(!watched(&mut output, 0x8000));
        assert!(!watched(&mut output, 0x8000 + 60));
        assert!(watched(&mut output, 0x1000 + 60));
        assert!(watched(&mut output, 0x1_0000));
        assert!(watched(&mut output, 0x2_0000 + 252));
        assert!(watched(&mut output, 0x1000_8000 + 124));
        assert!(!watched(&mut output, 0x1000_8000 + 128));
        #[cfg(feature = "play-layout")]
        {
            assert_eq!(pages[Output::watch_page(0x8000)].get(), 2);
            assert_eq!(pages[Output::watch_page(0x1000)].get() & 1, 1);
            assert_eq!(pages[Output::watch_page(0x1_0000)].get() & 1, 1);
            assert_eq!(pages[Output::watch_page(0x1000_8000)].get(), 3);
        }
        let stats = output.watch_statistics();
        assert_eq!(stats.rebuilds, 1);
        assert_eq!(stats.mem1_blocks, 2 + 8 + 2);
        assert_eq!(stats.mem2_blocks, 4);
        // A rebuild runs once per eviction, not once per field.
        output.end_field();
        assert_eq!(output.watch_rebuilds, 1);
        drop(live);
    }

    #[test]
    fn a_live_texture_written_after_a_rebuild_is_captured_again() {
        let mut output = output();
        let (_, generation) = cache(&mut output, 0x1000, 64);
        cache(&mut output, 0x8000, 64);
        output.images.retain(|image| image.base != Some(0x8000));
        output.end_field();
        assert_eq!(output.watch_rebuilds, 1);
        let index = output.images.find(0, texture(0x1000)).unwrap();
        assert!(output.ram.unchanged(0x1000, 64, generation));
        output.ram.write_scalar::<4>(0x1000 + 32);
        assert!(!output.ram.unchanged(0x1000, 64, generation));
        assert_eq!(
            output.images.entries[index].as_ref().unwrap().ram,
            generation
        );
        // A wide write over it is seen as well.
        let (_, again) = cache(&mut output, 0x1000, 64);
        output.ram.write(0x0fe0, 64);
        assert!(!output.ram.unchanged(0x1000, 64, again));
        // So is a texture captured again where an evicted one used to be.
        let (_, fresh) = cache(&mut output, 0x8000, 64);
        output.ram.write_scalar::<1>(0x8000 + 63);
        assert!(!output.ram.unchanged(0x8000, 64, fresh));
    }

    #[test]
    fn unchanged_textures_are_revalidated_and_changed_ones_are_not() {
        let mut output = output();
        let (image, generation) = cache(&mut output, 0x1000, 64);
        let copy = output.ram.range(0x1_0000, 64);
        output.last_draw_images[0] = Some(Arc::clone(&image));
        output.last_draw_ranges[0] = Some((0x1000, 64, generation));
        output.last_draw_bp_version = 7;
        output.last_draw_tmem_generation = output.tmem_generation;
        output.last_draw_ram_epoch = output.ram.observe();

        assert!(output.revalidate_draw_resources());
        assert_eq!(output.draw_revalidations, 0);

        // A write elsewhere advances the RAM version, but leaves the texture as it was.
        output.ram.write_scalar::<4>(copy.address);
        assert!(output.revalidate_draw_resources());
        assert_eq!(output.draw_revalidations, 1);

        output.ram.write_scalar::<4>(copy.address);
        assert!(output.revalidate_draw_resources());
        assert_eq!(output.draw_revalidations, 2);

        // A TMEM load or a change to the pending copies makes the next slot capture again.
        output.tmem_generation += 1;
        assert!(!output.revalidate_draw_resources());
        output.last_draw_tmem_generation = output.tmem_generation;
        assert!(output.revalidate_draw_resources());

        // So does a write to the texture's RAM.
        output.ram.write_scalar::<2>(0x1000 + 62);
        assert!(!output.revalidate_draw_resources());
        assert_eq!(output.draw_revalidations, 2);
        assert_eq!(output.watch_statistics().revalidations, 2);
    }

    /// A store as `Machine::stamp_mem1`/`stamp_mem2` see it after the hooks' exact block test:
    /// whether it stamped, and whether it would materialize a pending copy.
    fn hooked_store<const SIZE: usize>(output: &mut Output, physical: u32) -> (bool, bool) {
        let (mem2, off) = match physical.checked_sub(0x1000_0000) {
            Some(off) => (true, off as usize),
            None => (false, physical as usize),
        };
        if !watched_scalar::<SIZE>(output.ram.watched(mem2), off) {
            return (false, false);
        }
        if mem2 {
            output.ram.stamp_mem2::<SIZE>(off);
        } else {
            output.ram.stamp_mem1::<SIZE>(off);
        }
        if output.may_have_copy_line(physical, SIZE) {
            return (true, true);
        }
        output.disarm_stamped::<SIZE>(mem2, off);
        (true, false)
    }

    /// The same store before disarming: stamps whenever a block it touches is watched.
    fn reference_store<const SIZE: usize>(output: &mut Output, physical: u32) -> (bool, bool) {
        let stamped = output.ram.write_scalar::<SIZE>(physical);
        (
            stamped,
            stamped && output.may_have_copy_line(physical, SIZE),
        )
    }

    fn pending_copy(destination: u32, bytes: usize, generation: u64) -> alchemii_render::Copy {
        alchemii_render::Copy {
            pending_ram: true,
            state: alchemii_gx::Decoder::new().state().clone(),
            control: 0,
            rect: alchemii_render::Rect {
                x: 0,
                y: 0,
                width: 8,
                height: 8,
            },
            destination,
            stride: bytes as u32,
            range: Some(Range {
                address: destination,
                bytes,
                generation,
            }),
        }
    }

    fn disarmed(output: &Output, physical: u32) -> bool {
        let (mem2, blocks) = Generations::indices(physical, 1);
        let block = blocks.start;
        output.ram.disarmed_bank(mem2)[block >> 6] & 1 << (block & 63) != 0
    }

    #[test]
    fn stamped_blocks_skip_the_hooks_until_the_epoch_changes() {
        let mut output = output();
        // Nine blocks, so that the middle one has watched blocks within reach either side.
        let texture = output.ram.texture_range(0x1000, 288);
        assert_eq!(hooked_store::<4>(&mut output, 0x1080), (true, false));
        assert!(disarmed(&output, 0x1080));
        assert_eq!(output.ram.disarms, 1);
        // The bit is clear for the store fast path, but the block is still watched.
        assert!(!watched_scalar::<4>(output.ram.watched(false), 0x1084));
        assert_eq!(output.watch_statistics().mem1_blocks, 9);
        assert_eq!(hooked_store::<4>(&mut output, 0x1084), (false, false));
        assert!(!output.ram.unchanged(0x1000, 288, texture.generation));
        // A range write over it still finds it watched.
        assert!(output.ram.write(0x1080, 4));

        let epoch = output.ram.observe();
        assert_eq!(output.ram.rearms, 1);
        assert!(!disarmed(&output, 0x1080));
        assert!(watched_scalar::<4>(output.ram.watched(false), 0x1084));
        let version = output.ram_version();
        assert_eq!(hooked_store::<4>(&mut output, 0x1084), (true, false));
        assert!(output.ram.generation(0x1080, 32) > epoch);
        assert_ne!(output.ram_version(), version);
    }

    #[test]
    fn edge_blocks_stay_armed_while_an_unstamped_block_within_reach_is_unwatched() {
        let mut output = output();
        output.ram.texture_range(0x1000, 64);
        // A word crossing from 0x0fe0 into the texture would stamp 0x0fe0 as well, and a
        // hoisted `stmw` over the texture's start, which takes no hook while the span's bits
        // are clear, would stamp every block back to 0x0f80 on its slow path.
        hooked_store::<4>(&mut output, 0x1000);
        hooked_store::<4>(&mut output, 0x1020);
        assert!(!disarmed(&output, 0x1000));
        assert!(!disarmed(&output, 0x1020));
        let before = output.ram.generation(0x0fe0, 32);
        assert_eq!(hooked_store::<4>(&mut output, 0x0ffe), (true, false));
        assert!(output.ram.generation(0x0fe0, 32) > before);
        // 0x0fe0 holds this epoch, but 0x0f80 is still within reach.
        hooked_store::<4>(&mut output, 0x1000);
        assert!(!disarmed(&output, 0x1000));
        // Range writes over the texture's edges stamp the blocks either side of it as well.
        output.ram.write(0x0f80, 0xa0);
        output.ram.write(0x1020, 0x80);
        hooked_store::<4>(&mut output, 0x1000);
        assert!(disarmed(&output, 0x1000));
        assert_eq!(hooked_store::<4>(&mut output, 0x0ffe), (false, false));
        hooked_store::<4>(&mut output, 0x1020);
        assert!(!disarmed(&output, 0x1020));
        output.ram.write(0x1030, 0x80);
        hooked_store::<4>(&mut output, 0x1020);
        assert!(disarmed(&output, 0x1020));
    }

    #[test]
    fn incremental_copy_indexing_matches_a_rebuild() {
        let (mut incremental, mut rebuilt) = (output(), output());
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % bound
        };
        for step in 0..4000 {
            if incremental.copies.is_empty() || next(3) != 0 {
                // Copies in a few pages of each bank, so that they share lines and pages
                // without overlapping and also overlap.
                let bank = if next(2) == 0 { 0 } else { 0x1000_0000 };
                let address = bank + 0x8000 + next(0x6000) as u32;
                let bytes = 1 + next(0x1800) as usize;
                let copy = pending_copy(address, bytes, 0);
                incremental
                    .copies
                    .push_back((copy.clone(), CopyRows { last: 0, bytes }));
                incremental.index_added_copy(copy.range.unwrap());
                rebuilt
                    .copies
                    .push_back((copy, CopyRows { last: 0, bytes }));
                rebuilt.index_copy_pages();
            } else {
                let index = next(incremental.copies.len() as u64) as usize;
                let (copy, _) = incremental.copies.remove(index).unwrap();
                incremental.index_removed_copy(copy.range.unwrap());
                rebuilt.copies.remove(index);
                rebuilt.index_copy_pages();
            }
            assert_eq!(
                incremental.ordered_copy_spans, rebuilt.ordered_copy_spans,
                "step {step}"
            );
            assert_eq!(incremental.copy_spans, rebuilt.copy_spans, "step {step}");
            assert_eq!(incremental.copy_extent, rebuilt.copy_extent, "step {step}");
            let lines =
                |output: &Output| -> Vec<u8> { output.copy_lines.iter().map(Cell::get).collect() };
            assert!(
                lines(&incremental) == lines(&rebuilt),
                "copy lines differ at step {step}"
            );
            #[cfg(feature = "play-layout")]
            {
                let pages = |output: &Output| -> Vec<u8> {
                    output
                        .ram
                        .watched_pages
                        .iter()
                        .map(|page| page.get() & 2)
                        .collect()
                };
                assert!(
                    pages(&incremental) == pages(&rebuilt),
                    "pages differ at step {step}"
                );
            }
        }
    }

    #[test]
    fn pending_copy_misses_stay_exact_across_partial_blocks_and_new_copies() {
        let mut out = output();
        let check = |out: &Output, address: u32, width: usize| {
            let expected = out.pending_bytes_in(address, width);
            for _ in 0..2 {
                assert_eq!(
                    out.may_have_pending_gx_copy(address, width),
                    expected,
                    "{address:#x} + {width}"
                );
            }
        };
        for base in [0x4000, 0x1000_4000] {
            // Row padding, a partially covered block, and a full block
            // superseded without retiring the rest of the copy.
            let mut copy = pending_copy(base, 128 + 36, 1);
            copy.stride = 128;
            let range = copy.range.unwrap();
            out.copies
                .push_back((copy, CopyRows { last: 1, bytes: 36 }));
            out.index_added_copy(range);
            out.skip_old_bytes(range, base + 128, 32);
            for offset in 0..192 {
                for width in [1, 2, 4, 8, 32, 33, 1025] {
                    check(&out, base + offset, width);
                }
            }
            // Cache a miss in the gap. Adding a pending copy in it must
            // invalidate that proof even if no line flags change.
            check(&out, base + 64, 4);
            let copy = pending_copy(base + 64, 32, 2);
            let range = copy.range.unwrap();
            out.copies
                .push_back((copy, CopyRows { last: 0, bytes: 32 }));
            out.index_added_copy(range);
            check(&out, base + 64, 4);
            check(&out, base + 62, 4);
            check(&out, base + 96, 4);
        }
    }

    #[test]
    fn watched_runs_clip_partial_blocks_and_preserve_holes() {
        for mem2 in [false, true] {
            let mut out = output();
            let base = if mem2 { 0x1000_0000 } else { 0 };
            let start = 0x1000 - 32;
            out.record_provenance_for_test();
            out.ram.texture_range(base + start, 32);
            out.ram.texture_range(base + start + 64, 64);
            let copies = out.ram.provenance.as_mut().unwrap();
            for (i, (offset, size)) in [(0, 3), (3, 29), (32, 32), (64, 57), (121, 7)]
                .into_iter()
                .enumerate()
            {
                copies.write(base + start + offset, size, Some(i as u64));
            }
            let span = start as usize + 3..start as usize + 121;
            assert!(out.watch_in_block_order(mem2, span, true));
            let copies = out.ram.provenance.as_ref().unwrap();
            assert_eq!(copies.live_generations(), [0, 2, 4]);
        }
    }

    #[test]
    fn copy_lines_and_provenance_keep_blocks_armed() {
        let mut output = output();
        output.ram.texture_range(0x2000, 288);
        output.ram.texture_range(0x1360, 0x120);
        hooked_store::<4>(&mut output, 0x2080);
        assert!(disarmed(&output, 0x2080));
        // A copy becoming pending arms every block again, though the epoch did not change.
        let range = output.ram.range(0x1400, 32);
        hooked_store::<4>(&mut output, 0x2080);
        assert!(disarmed(&output, 0x2080));
        let version = output.ram_version();
        output.copies.push_back((
            pending_copy(0x1400, 32, range.generation),
            CopyRows { last: 0, bytes: 32 },
        ));
        output.index_copy_pages();
        assert_eq!(output.ram_version(), version);
        assert!(!disarmed(&output, 0x2080));
        assert!(watched_scalar::<4>(output.ram.watched(false), 0x2080));
        // A store to the copy keeps taking the hooks to materialize it.
        assert_eq!(hooked_store::<4>(&mut output, 0x1400), (true, true));
        assert!(!disarmed(&output, 0x1400));
        // So does a block next to it, in another line: a store may cross into the copy.
        assert_eq!(hooked_store::<4>(&mut output, 0x13e0), (true, false));
        assert!(!disarmed(&output, 0x13e0));

        output.copies.clear();
        output.index_copy_pages();
        hooked_store::<4>(&mut output, 0x13e0);
        assert!(disarmed(&output, 0x13e0));
        output.ram.provenance = Some(Box::default());
        hooked_store::<4>(&mut output, 0x2080);
        assert!(!disarmed(&output, 0x2080));
        output.ram.provenance = None;
        hooked_store::<4>(&mut output, 0x2080);
        assert!(disarmed(&output, 0x2080));
    }

    #[test]
    fn a_store_crossing_into_a_copy_line_keeps_its_block_armed() {
        let mut output = output();
        output.ram.texture_range(0x13c0, 64);
        // A pending copy in the next line whose destination is not watched.
        let generation = output.ram.generation(0x1400, 32);
        output.copies.push_back((
            pending_copy(0x1400, 32, generation),
            CopyRows { last: 0, bytes: 32 },
        ));
        output.index_copy_pages();
        assert_eq!(hooked_store::<4>(&mut output, 0x13fe), (true, true));
        // 0x1400 now holds this epoch, but a store crossing into it must still see the copy.
        assert_eq!(hooked_store::<4>(&mut output, 0x13e0), (true, false));
        assert!(!disarmed(&output, 0x13e0));
        assert_eq!(hooked_store::<4>(&mut output, 0x13fe), (true, true));
    }

    #[test]
    fn rebuilds_and_invalidation_drop_disarmed_blocks() {
        let mut output = output();
        cache(&mut output, 0x1000, 288);
        cache(&mut output, 0x8000, 288);
        hooked_store::<4>(&mut output, 0x1080);
        hooked_store::<4>(&mut output, 0x8080);
        assert!(disarmed(&output, 0x1080) && disarmed(&output, 0x8080));
        // The first texture is captured again from what was stored, as its next draw does, so
        // it is not stale.
        let index = output.images.find(0, texture(0x1000)).unwrap();
        let generation = output.ram.generation(0x1000, 288);
        let entry = output.images.entries[index].as_mut().unwrap();
        (entry.ram, entry.content) = (generation, generation);
        output.images.retain(|image| image.base != Some(0x8000));
        output.end_field();
        assert_eq!(output.watch_rebuilds, 1);
        // The live texture is armed again; the evicted one is not resurrected.
        assert!(!disarmed(&output, 0x1080) && !disarmed(&output, 0x8080));
        assert!(watched_scalar::<4>(output.ram.watched(false), 0x1080));
        assert!(!watched_scalar::<4>(output.ram.watched(false), 0x8080));
        output.ram.observe();
        assert!(!watched_scalar::<4>(output.ram.watched(false), 0x8080));
        assert_eq!(output.watch_statistics().mem1_blocks, 9);

        hooked_store::<4>(&mut output, 0x1080);
        assert!(disarmed(&output, 0x1080));
        output.restore();
        assert!(!disarmed(&output, 0x1080));
        assert!(!watched_scalar::<4>(output.ram.watched(false), 0x1080));
        assert_eq!(output.watch_statistics().mem1_blocks, 0);
    }

    /// A transfer that tests the watched bits of its whole span and stamps the span only when
    /// one is set, as a hoisted `stmw` does, and the same transfer before disarming.
    fn span_store(output: &mut Output, physical: u32, bytes: usize, hooked: bool) -> (bool, bool) {
        let (mem2, blocks) = Generations::indices(physical, bytes);
        let watched = output.ram.watched(mem2);
        if hooked
            && !blocks
                .clone()
                .any(|block| watched[block >> 6].get() & 1 << (block & 63) != 0)
        {
            return (false, false);
        }
        let stamped = output.ram.write(physical, bytes);
        (
            stamped,
            stamped && output.may_have_copy_line(physical, bytes),
        )
    }

    /// Random stores, range writes, watches, observations, copies and rebuilds give the same
    /// generations, versions and pending copy tests with and without disarming.
    #[test]
    fn disarming_matches_stamping_every_store() {
        disarming_against_stamping_every_store(false, 200_000);
    }

    /// With in-order fills stamped ahead (`Generations::stamp_run`), the same steps give the
    /// same versions, watched blocks and pending copy tests, and generations that are never
    /// older: a texture that looks unchanged was unchanged, and a copy destination or
    /// presented field shows a change exactly when stamping every store shows one.
    #[test]
    fn stamping_runs_ahead_only_adds_stamps_where_inexact_matches_allow() {
        disarming_against_stamping_every_store(true, 60_000);
    }

    /// `old` stamps every store; `new` disarms, and with `runs` stamps in-order fills ahead.
    /// (Each step compares every stamp and watched word, so `steps` sets the time.)
    fn disarming_against_stamping_every_store(runs: bool, steps: u32) {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move |bound: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % bound
        };
        let (mut new, mut old) = (output(), output());
        new.ram.runs = runs;
        // The ranges a cached texture or a copy took (`sticky`): address, bytes, and the
        // generation each side gave.
        let mut ranges: Vec<(u32, usize, bool, u64, u64)> = Vec::new();
        let mut disarms = 0;
        let store = |new: &mut Output, old: &mut Output, size: u64, address: u32| match size {
            0 => (
                hooked_store::<1>(new, address),
                reference_store::<1>(old, address),
            ),
            1 => (
                hooked_store::<2>(new, address),
                reference_store::<2>(old, address),
            ),
            2 => (
                hooked_store::<4>(new, address),
                reference_store::<4>(old, address),
            ),
            _ => (
                hooked_store::<8>(new, address),
                reference_store::<8>(old, address),
            ),
        };
        for step in 0..steps {
            let bank = if next(4) == 0 { 0x1000_0000 } else { 0 };
            // Three KiB lines of 32 blocks each, so that stores often meet watched blocks.
            let address = bank + next(0xc00) as u32;
            let choice = next(1000);
            match choice {
                0..60 => {
                    let bytes = 4 * (1 + next(32) as usize);
                    let address = (address & !3).min(bank + 0xc00 - bytes as u32);
                    let a = span_store(&mut new, address, bytes, true);
                    let b = span_store(&mut old, address, bytes, false);
                    assert!(
                        a == b || a == (false, false) && b == (true, false),
                        "step {step}"
                    );
                }
                60..680 => {
                    let address = address.min(bank + 0xbf8);
                    let (a, b) = store(&mut new, &mut old, next(4), address);
                    // A store the disarmed bits skip would only have stamped again.
                    assert!(
                        a == b || a == (false, false) && b == (true, false),
                        "step {step}"
                    );
                }
                680..700 => {
                    // An in-order fill of one width, as a guest converting a frame makes.
                    let size = next(4);
                    let width = 1 << size;
                    let bytes = 32 + next(0x400) as u32;
                    let start = (address & !(width - 1)).min(bank + 0xc00 - bytes);
                    for address in (start..start + bytes).step_by(width as usize) {
                        let (a, b) = store(&mut new, &mut old, size, address);
                        assert!(
                            a == b || a == (false, false) && b == (true, false),
                            "step {step}"
                        );
                    }
                }
                700..760 => {
                    let bytes = 1 + next(96) as usize;
                    assert_eq!(
                        new.ram.write(address, bytes),
                        old.ram.write(address, bytes),
                        "step {step}"
                    );
                }
                760..800 => {
                    let bytes = 32 * (1 + next(16) as usize);
                    let address = address & !31;
                    let (a, b) = (
                        new.ram.texture_range(address, bytes),
                        old.ram.texture_range(address, bytes),
                    );
                    if runs {
                        assert!(a.generation >= b.generation, "step {step}");
                        ranges.push((address, bytes, false, a.generation, b.generation));
                    } else {
                        assert_eq!(a, b);
                    }
                }
                800..810 => {
                    let address = address & !31;
                    let (a, b) = (new.ram.range(address, 64), old.ram.range(address, 64));
                    if runs {
                        assert!(a.generation >= b.generation, "step {step}");
                        ranges.push((address, 64, true, a.generation, b.generation));
                    } else {
                        assert_eq!(a, b);
                    }
                }
                810..900 => assert_eq!(new.ram.observe(), old.ram.observe()),
                900..910 => {
                    let address = address & !31;
                    new.ram.mark_copy(address, 64, 1, 32, false);
                    old.ram.mark_copy(address, 64, 1, 32, false);
                }
                910..930 => {
                    // Some copies become pending without an observation, as the DSP's do.
                    let observed = next(2) == 0;
                    // Half of them at the edge of a copy line, which a store may cross.
                    let address = match next(6) {
                        0 => bank + 0x3e0,
                        1 => bank + 0x400,
                        2 => bank + 0x7e0,
                        _ => address & !31,
                    };
                    for output in [&mut new, &mut old] {
                        if output.copies.len() < 2 {
                            let range = if observed {
                                output.ram.range(address, 32)
                            } else {
                                Range {
                                    address,
                                    bytes: 32,
                                    generation: output.ram.generation(address, 32),
                                }
                            };
                            output.copies.push_back((
                                pending_copy(range.address, 32, range.generation),
                                CopyRows { last: 0, bytes: 32 },
                            ));
                        } else {
                            output.copies.clear();
                        }
                        output.index_copy_pages();
                    }
                }
                930..950 => {
                    let keep = next(1 << 8);
                    let ranges = (0..8)
                        .filter(|bit| keep & 1 << bit != 0)
                        .map(|bit| (bank + bit * 0x180, 64 + bit as usize * 32))
                        .collect::<Vec<_>>();
                    new.ram.rebuild_watches(ranges.iter().copied());
                    old.ram.rebuild_watches(ranges.iter().copied());
                }
                950..952 => {
                    new.restore();
                    old.restore();
                    ranges.clear();
                }
                _ => {
                    let bytes = 1 + next(0x400) as usize;
                    let (a, b) = (
                        new.ram.generation(address, bytes),
                        old.ram.generation(address, bytes),
                    );
                    if runs {
                        assert!(a >= b, "step {step}");
                    } else {
                        assert_eq!(a, b);
                    }
                }
            }
            disarms = disarms.max(new.ram.disarmed_words.len());
            let (new_ram, old_ram) = (&new.ram, &old.ram);
            assert_eq!(new_ram.version(), old_ram.version(), "step {step}");
            for (new_stamps, old_stamps) in [
                (&new_ram.mem1, &old_ram.mem1),
                (&new_ram.mem2, &old_ram.mem2),
            ] {
                if runs {
                    let newer = |new: &[u64], old: &[u64]| new.iter().zip(old).all(|(a, b)| a >= b);
                    assert!(newer(&new_stamps.blocks, &old_stamps.blocks), "step {step}");
                    assert!(newer(&new_stamps.pages, &old_stamps.pages), "step {step}");
                } else {
                    assert_eq!(new_stamps.blocks, old_stamps.blocks, "step {step}");
                    assert_eq!(new_stamps.pages, old_stamps.pages, "step {step}");
                }
            }
            // The latest few, which keep the check per step short.
            if ranges.len() > 16 {
                ranges.remove(0);
            }
            for &(address, bytes, sticky, a, b) in &ranges {
                if sticky {
                    // The sink matches these generations exactly against retained copies.
                    assert_eq!(
                        new_ram.generation(address, bytes) == a,
                        old_ram.generation(address, bytes) == b,
                        "step {step}"
                    );
                } else if new_ram.unchanged(address, bytes, a) {
                    assert!(old_ram.unchanged(address, bytes, b), "step {step}");
                }
            }
            for mem2 in [false, true] {
                // Only the first words, which the addresses above reach.
                let watched = new_ram.watched(mem2)[..2]
                    .iter()
                    .zip(new_ram.disarmed_bank(mem2))
                    .map(|(word, &disarmed)| {
                        assert_eq!(word.get() & disarmed, 0);
                        word.get() | disarmed
                    });
                assert!(
                    watched.eq(old_ram.watched(mem2)[..2].iter().map(Cell::get)),
                    "step {step}"
                );
            }
            assert_eq!(new_ram.watched_blocks(), old_ram.watched_blocks());
            #[cfg(feature = "play-layout")]
            assert!(
                new_ram
                    .watched_pages
                    .iter()
                    .map(Cell::get)
                    .eq(old_ram.watched_pages.iter().map(Cell::get))
            );
        }
        assert!(new.ram.disarms > 1000 && new.ram.rearms > 100 && disarms > 0);
        if runs {
            assert!(new.ram.runs_stamped > 100, "{}", new.ram.runs_stamped);
        } else {
            assert_eq!(new.ram.run_blocks, 0);
        }
    }

    #[test]
    fn disarm_decisions_match_the_block_by_block_test() {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move |bound: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % bound
        };
        // MEM2 shorter than its bitset, so that windows meet the last stamp.
        let mut ram = Generations::new(RAM, 0x2000 + 3 * BLOCK);
        let mut agreed = [0; 2];
        for _ in 0..2000 {
            ram.epoch = 2 + next(3);
            for mem2 in [false, true] {
                // Mostly watched words, with runs of unwatched blocks.
                for word in &ram.watched(mem2)[..6] {
                    let holes = next(u64::MAX) & next(u64::MAX) & next(u64::MAX);
                    word.set(if next(4) == 0 { next(u64::MAX) } else { !holes });
                }
                let stamps = if mem2 {
                    &mut ram.mem2.blocks
                } else {
                    &mut ram.mem1.blocks
                };
                for stamp in stamps.iter_mut().take(6 * 64) {
                    *stamp = 1 + next(3);
                }
                let blocks = stamps.len().min(6 * 64 - DISARM_REACH - 1);
                for block in 0..blocks {
                    let may = ram.may_disarm(mem2, block);
                    assert_eq!(may, ram.may_disarm_reference(mem2, block), "{mem2} {block}");
                    agreed[usize::from(may)] += 1;
                }
            }
        }
        assert!(agreed[0] > 10_000 && agreed[1] > 10_000, "{agreed:?}");
    }

    /// The hooks of a store as `Machine::stamp_mem1` runs them, out of line as from
    /// translated code.
    #[inline(never)]
    fn store_hooks(output: &mut Output, off: usize) {
        output.ram.stamp_mem1::<4>(off);
        if !output.may_have_copy_line(off as u32, 4) {
            output.disarm_stamped::<4>(false, off);
        }
    }

    /// The intro video's pattern: each frame, a guest loop rewrites a 330 KB texture with
    /// four-byte stores in order, then the texture is observed. Time per frame with and
    /// without runs stamped ahead. Run with `cargo test --release -p alchemii-runtime
    /// --features play-v2 --lib -- --ignored --nocapture video_fill`.
    #[test]
    #[ignore = "micro-benchmark"]
    fn video_fill_micro_benchmark() {
        const BYTES: usize = 330 * 1024;
        const BASE: usize = 0x0040_0000;
        const FRAMES: usize = 300;
        for runs in [false, true, false, true] {
            let mut output = Output::new(RenderMode::External, Discard, 0x0180_0000, 0);
            output.ram.runs = runs;
            let mut ram = vec![0u8; 0x0180_0000];
            let mut hooks = 0u64;
            let mut best = u128::MAX;
            for frame in 0..FRAMES {
                output.ram.texture_range(BASE as u32, BYTES);
                let started = std::time::Instant::now();
                for off in (BASE..BASE + BYTES).step_by(4) {
                    ram[off..off + 4].copy_from_slice(&((off ^ frame) as u32).to_be_bytes());
                    if watched_scalar::<4>(&output.ram.watched1[..], off) {
                        hooks += 1;
                        store_hooks(&mut output, off);
                    }
                }
                best = best.min(started.elapsed().as_nanos());
                std::hint::black_box(&ram);
            }
            eprintln!(
                "runs={runs} best_us_per_frame={:.1} hooked_stores_per_frame={} runs_stamped={} run_blocks={}",
                best as f64 / 1000.0,
                hooks / FRAMES as u64,
                output.ram.runs_stamped,
                output.ram.run_blocks,
            );
        }
    }

    /// Hooked four-byte stores filling `start..end` in order: how many took the hooks.
    fn fill(output: &mut Output, start: u32, end: u32) -> usize {
        (start..end)
            .step_by(4)
            .filter(|&address| hooked_store::<4>(output, address).0)
            .count()
    }

    #[test]
    fn in_order_fills_stamp_the_rest_of_the_page_ahead() {
        let mut output = output();
        // A texture over two pages and a bit, as a video frame's. It starts four blocks before
        // the fill, so that the fill's first block has watched blocks within reach.
        let texture = output.ram.texture_range(0x1f80, 0x2180);
        // The first block disarms alone; the second continues a fill, which stamps and
        // disarms the rest of the page.
        assert_eq!(fill(&mut output, 0x2000, 0x3000), 2);
        assert_eq!((output.ram.runs_stamped, output.ram.run_blocks), (1, 126));
        // Each later page takes the hooks once.
        assert_eq!(fill(&mut output, 0x3000, 0x4000), 1);
        assert_eq!((output.ram.runs_stamped, output.ram.run_blocks), (2, 253));
        // Where the texture ends, the blocks within reach of the unwatched ones after it stay
        // armed, as without runs.
        assert_eq!(fill(&mut output, 0x4000, 0x4100), 1 + 4 * 8);
        assert_eq!((output.ram.runs_stamped, output.ram.run_blocks), (3, 256));
        assert_eq!(output.ram.disarms, 2 + 253 + 2 + 3);
        assert!(!output.ram.unchanged(0x1f80, 0x2180, texture.generation));
        assert_eq!(output.watch_statistics().mem1_blocks, 0x2180 / 32);

        // An observation arms the blocks stamped ahead again: a store the guest makes to one
        // only now stamps the new epoch.
        let epoch = output.ram.observe();
        let texture = output.ram.texture_range(0x1f80, 0x2180);
        assert!(output.ram.unchanged(0x1f80, 0x2180, texture.generation));
        assert_eq!(hooked_store::<4>(&mut output, 0x2f00), (true, false));
        assert!(output.ram.generation(0x2f00, 32) > epoch);
        assert!(!output.ram.unchanged(0x1f80, 0x2180, texture.generation));

        // A fill stops short of a copy destination, whose generation the sink matches
        // exactly; the copy's own store takes the hooks.
        output.ram.observe();
        let copy = output.ram.range(0x3400, 32);
        assert_eq!(fill(&mut output, 0x3000, 0x3400), 2);
        assert_eq!(output.ram.generation(0x3400, 32), copy.generation);
        assert_eq!(hooked_store::<4>(&mut output, 0x3400), (true, false));
        assert_ne!(output.ram.generation(0x3400, 32), copy.generation);
        // It continues after it.
        assert_eq!(fill(&mut output, 0x3404, 0x4000), 0);

        // No run reaches a pending copy's line.
        output.ram.texture_range(0x7f80, 0x880);
        let generation = output.ram.generation(0x8400, 32);
        output.copies.push_back((
            pending_copy(0x8400, 32, generation),
            CopyRows { last: 0, bytes: 32 },
        ));
        output.index_copy_pages();
        let runs = output.ram.runs_stamped;
        assert_eq!(fill(&mut output, 0x8000, 0x8100), 8);
        assert_eq!(output.ram.runs_stamped, runs);
        output.copies.clear();
        output.index_copy_pages();
        // Clearing it arms every block again, so the fill starts over.
        assert_eq!(fill(&mut output, 0x8100, 0x8200), 2);
        assert_eq!(output.ram.runs_stamped, runs + 1);

        // MEM2 fills run too; with runs off, every block takes the hooks once.
        output.ram.texture_range(0x1000_0f80, 0x1100);
        assert_eq!(fill(&mut output, 0x1000_1000, 0x1000_2000), 2);
        output.ram.observe();
        output.ram.runs = false;
        assert_eq!(fill(&mut output, 0x1000_1000, 0x1000_2000), 128);
    }

    /// Holds the display copies it was sent.
    struct Display;

    impl Sink for Display {
        fn submit(&mut self, _: Command) {}

        fn presents_retained_frames(&self) -> bool {
            true
        }
    }

    #[test]
    fn a_field_names_the_copies_its_lines_come_from() {
        const WIDTH: usize = 32;
        const STRIDE: usize = 64;
        const BASE: u32 = 0x4000;
        let line = |row: usize| BASE + (row * STRIDE) as u32;
        let mut output = Output::new(RenderMode::External, Display, RAM, 0);
        let copy = |output: &mut Output, row: usize, height: u32| {
            let span = height as usize * STRIDE;
            let range = output.mark_pending_copy(
                line(row),
                STRIDE as u32,
                height as usize - 1,
                STRIDE,
                true,
                span,
            );
            let copy = alchemii_render::Copy {
                pending_ram: true,
                state: alchemii_gx::Decoder::new().state().clone(),
                control: 1 << 14,
                rect: alchemii_render::Rect {
                    x: 0,
                    y: 0,
                    width: WIDTH as u32,
                    height,
                },
                destination: line(row),
                stride: STRIDE as u32,
                range: Some(range),
            };
            output.note_display_copy(&copy);
            range
        };
        let band = |copy, first, step, lines| Band {
            copy,
            first,
            step,
            lines,
        };

        // Two strips, as a field and as every other line of one.
        let [upper, lower] = [copy(&mut output, 0, 6), copy(&mut output, 6, 4)];
        assert_eq!(
            output.field_bands(line(0), WIDTH, 10, STRIDE),
            [band(upper, 0, 1, 6), band(lower, 0, 1, 4)]
        );
        assert_eq!(
            output.field_bands(line(1), WIDTH, 5, 2 * STRIDE),
            [band(upper, 1, 2, 3), band(lower, 1, 2, 2)]
        );
        // RAM below the copies, and lines of another width.
        assert!(output.field_bands(line(0), WIDTH, 11, STRIDE).is_empty());
        assert!(output.field_bands(line(0), 16, 10, STRIDE).is_empty());

        // A later copy into the buffer before reaches two lines into this one.
        let before = copy(&mut output, 20, 6);
        let own = copy(&mut output, 24, 6);
        assert_eq!(
            output.field_bands(line(24), WIDTH, 6, STRIDE),
            [band(own, 0, 1, 6)]
        );
        let again = copy(&mut output, 20, 6);
        assert_ne!(before, again);
        assert_eq!(
            output.field_bands(line(24), WIDTH, 6, STRIDE),
            [band(again, 4, 1, 2), band(own, 2, 1, 4)]
        );
        // None of these copies is pending, so nothing says the sink still has them.
        assert!(!output.holds_bands(&[band(own, 0, 1, 6)]));

        // One store to a line takes the whole field back to RAM.
        output.ram.write(line(26) + 8, 4);
        assert!(output.field_bands(line(24), WIDTH, 6, STRIDE).is_empty());
    }
}
