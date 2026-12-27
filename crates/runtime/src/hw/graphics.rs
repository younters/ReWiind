use super::gx_coverage::Coverage;
#[cfg(feature = "desktop")]
use super::gx_coverage::CoverageReport;
use super::{Context, ipc::Transport};
use crate::{RenderMode, gfx::Renderer};
use alchemii_render::Command;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};

mod trace;

pub const CP: u32 = 0x0c00_0000;
pub const PE: u32 = 0x0c00_1000;
pub const FIFO: u32 = 0x0c00_8000;

struct Ram<'a, 'b, 'c>(&'a RefCell<&'b mut Context<'c>>);

impl alchemii_gx::Memory for Ram<'_, '_, '_> {
    fn main_address_mask(&self) -> u32 {
        self.0.borrow().main_address_mask()
    }

    fn read_changed(&self, address: u32, out: &mut [u8], cached: &[u8]) -> Option<bool> {
        let mut context = self.0.borrow_mut();
        let bytes = context.read_gx_ram(address, out.len())?;
        let changed = !bytes_equal(bytes, cached);
        if changed {
            out.copy_from_slice(bytes);
        }
        Some(changed)
    }

    fn with_vertex_memory(
        &self,
        arrays: alchemii_gx::VertexArrays<'_>,
        decode: &mut dyn FnMut(alchemii_gx::VertexMemory<'_>),
    ) {
        let context = self.0.borrow();
        if context.render_output.as_ref().is_some_and(|output| {
            if !output.has_pending_copies() {
                return false;
            }
            let cp_version = arrays.cp_version();
            let format = arrays.format();
            if output.is_coarse_safe(cp_version, format) {
                return false;
            }
            let (overlaps, coarse_clear) = arrays.may_overlap_classified(|address, size| {
                output.copy_span_may_overlap(address, size)
            });
            if coarse_clear {
                output.mark_coarse_safe(cp_version, format);
            }
            overlaps
        }) {
            return;
        }
        decode(alchemii_gx::VertexMemory::new(context.ram, context.mem2));
    }

    fn watch(&self, ranges: &[(u32, u32)]) -> Option<u64> {
        let mut context = self.0.borrow_mut();
        let output = context.render_output.as_mut()?;
        Some(output.ram.watch_vertices(ranges))
    }

    fn unchanged(&self, ranges: &[(u32, u32)], stamp: u64) -> bool {
        let context = self.0.borrow();
        context
            .render_output
            .as_ref()
            .is_some_and(|output| output.ram.vertices_unchanged(ranges, stamp))
    }

    fn read(&self, address: u32, out: &mut [u8]) -> bool {
        if let Some(bytes) = self.0.borrow_mut().read_gx_ram(address, out.len()) {
            out.copy_from_slice(bytes);
            true
        } else {
            out.fill(0);
            false
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct GraphicsCounts {
    pub fifo_blocks: u64,
    pub commands: BTreeMap<String, u64>,
    pub draws: u64,
    pub vertices: u64,
    #[serde(default)]
    pub pixels: u64,
    #[serde(default)]
    pub fog_range_ignored: u64,
    pub copies: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub gx_copy_resolves: u64,
    pub display_lists: u64,
    pub stream_errors: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub problems_by_kind: BTreeMap<String, u64>,
    /// Texture copies left out because their format is not known, by source and format.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unknown_copy_formats: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    pub stream_problems: VecDeque<(u64, String)>,
    pub finish: u64,
    pub token: u64,
    pub bp_52: VecDeque<(u64, u32)>,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl GraphicsCounts {
    fn count_problem(&mut self, kind: &str) {
        if let Some(count) = self.problems_by_kind.get_mut(kind) {
            *count += 1;
        } else {
            self.problems_by_kind.insert(kind.to_owned(), 1);
        }
    }
}

/// The problem counted once when a read of the interrupt register misses a pending finish.
const HIDDEN_FINISH: &str = "finish_read_while_disabled";

/// Where bytes appended to the gather buffer come from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Cpu,
    Dma,
    Region,
}

#[derive(Serialize, Deserialize)]
enum Signal {
    Finish,
    Token { value: u16, interrupt: bool },
}

// Play v2 code appends to `bytes` and bumps `len` in place (`GATHER_LEN_OFFSET`), so the
// layout is fixed.
#[repr(C)]
#[derive(Default)]
struct Gather {
    bytes: [u8; 32],
    len: u8,
}

/// Offset of the pending length inside the gather buffer that translated code appends to.
pub const GATHER_LEN_OFFSET: u32 = std::mem::offset_of!(Gather, len) as u32;

impl Gather {
    #[inline(always)]
    fn try_append(&mut self, bytes: &[u8]) -> bool {
        let start = usize::from(self.len);
        let end = start + bytes.len();
        if end >= self.bytes.len() {
            return false;
        }
        self.bytes[start..end].copy_from_slice(bytes);
        self.len = end as u8;
        true
    }

    #[inline]
    fn try_append_scalar<const SIZE: usize>(&mut self, value: u64) -> bool {
        let start = usize::from(self.len);
        let end = start + SIZE;
        if end >= self.bytes.len() {
            return false;
        }
        let tail = &mut self.bytes[start..];
        match SIZE {
            1 => tail[0] = value as u8,
            2 => tail[..2].copy_from_slice(&(value as u16).to_be_bytes()),
            4 => tail[..4].copy_from_slice(&(value as u32).to_be_bytes()),
            8 => tail[..8].copy_from_slice(&value.to_be_bytes()),
            _ => return false,
        }
        self.len = end as u8;
        true
    }

    /// Append `bytes`, at most one burst worth, and give the block they complete. The port's
    /// store widths join with fixed-size copies; the bytes after the remainder are left as they
    /// fall, as nothing reads past `len`.
    #[inline]
    fn append(&mut self, bytes: &[u8]) -> Option<[u8; 32]> {
        if self.try_append(bytes) {
            return None;
        }
        let start = usize::from(self.len);
        let mut joined = [0; 64];
        joined[..32].copy_from_slice(&self.bytes);
        match bytes.len() {
            1 => joined[start] = bytes[0],
            2 => Self::place::<2>(&mut joined, start, bytes),
            4 => Self::place::<4>(&mut joined, start, bytes),
            8 => Self::place::<8>(&mut joined, start, bytes),
            32 => Self::place::<32>(&mut joined, start, bytes),
            len => joined[start..start + len].copy_from_slice(bytes),
        }
        let (block, rest) = joined.split_at(32);
        self.bytes.copy_from_slice(rest);
        self.len = (start + bytes.len() - 32) as u8;
        Some(
            *block
                .first_chunk::<32>()
                .expect("the first half is a block"),
        )
    }

    #[inline(always)]
    fn place<const SIZE: usize>(joined: &mut [u8; 64], start: usize, bytes: &[u8]) {
        let bytes = bytes.first_chunk::<SIZE>().expect("the width was matched");
        joined[start..start + SIZE].copy_from_slice(bytes);
    }
}

// Keep the snapshot format as a sequence containing only the pending bytes.
impl Serialize for Gather {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.bytes[..usize::from(self.len)].serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Gather {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let bytes = Vec::<u8>::deserialize(deserializer)?;
        let mut gather = Self::default();
        if !gather.try_append(&bytes) {
            return Err(de::Error::invalid_length(
                bytes.len(),
                &"fewer than 32 pending FIFO bytes",
            ));
        }
        Ok(gather)
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Graphics {
    pi: [u32; 3],
    cp: [u16; 32],
    pe: [u16; 5],
    pe_interrupt: u16,
    token: u16,
    gather: Gather,
    #[serde(default)]
    ram_gather: Gather,
    busy_until: u64,
    signals: VecDeque<(u64, Signal)>,
    invalid_port: bool,
    invalid_read: bool,
    #[serde(default)]
    decoder: alchemii_gx::Decoder,
    #[serde(default)]
    renderer: Renderer,
    pub counts: GraphicsCounts,
    #[serde(skip)]
    coverage: Option<Box<Coverage>>,
    // Blocks a linked burst handed straight to the decoder instead of reading them back.
    #[serde(skip)]
    written_blocks: u64,
    #[serde(skip)]
    trace: Option<Box<trace::Trace>>,
    /// `cause` as last computed, or stale. Every write of the command processor registers or
    /// of `pe_interrupt` marks it stale, and so does a restore (the default).
    #[serde(skip)]
    cause_cache: CauseCache,
}

/// `Graphics::cause` remembered: `STALE` until the next call computes it. A cause has only
/// bits 9 to 11 set, so it is never `STALE`.
struct CauseCache(std::cell::Cell<u32>);

impl CauseCache {
    const STALE: u32 = u32::MAX;

    #[inline]
    fn invalidate(&self) {
        self.0.set(Self::STALE);
    }
}

impl Default for CauseCache {
    fn default() -> Self {
        Self(std::cell::Cell::new(Self::STALE))
    }
}

impl Graphics {
    pub fn discard_gather(&mut self) {
        self.gather.len = 0;
        self.ram_gather.len = 0;
        if let Some(coverage) = &mut self.coverage {
            coverage.discard_gather();
        }
    }

    pub fn enable_coverage(&mut self) {
        self.coverage.get_or_insert_default();
        self.decoder.set_trace_commands(true);
    }

    #[cfg(feature = "desktop")]
    pub fn coverage_report(&self) -> Option<CoverageReport> {
        self.coverage.as_ref().map(|coverage| coverage.report())
    }

    pub fn valid_state(&self) -> bool {
        self.decoder.valid_state()
            && self.renderer.valid_state()
            && self.counts.bp_52.len() <= 16
            && self.counts.stream_problems.len() <= 16
            && self.signals.iter().map(|(time, _)| *time).is_sorted()
    }

    fn wrap_flag(wii: bool) -> u32 {
        1 << if wii { 29 } else { 26 }
    }

    pub fn pi_register(&self, index: usize) -> u32 {
        self.pi[index]
    }

    pub fn write_pi(&mut self, index: usize, mask: u32, bits: u32, wii: bool) {
        super::merge(&mut self.pi[index], mask, bits);
        self.pi[index] &= (Self::wrap_flag(wii) - 1) & !31;
    }

    fn advance(pointer: u32, end: u32, base: u32) -> u32 {
        if pointer == end {
            base
        } else {
            pointer.wrapping_add(32)
        }
    }

    /// Address of the gather buffer that translated code appends to in place.
    #[cfg(feature = "play-layout")]
    pub(super) fn gather_address(&self) -> usize {
        std::ptr::from_ref(&self.gather).addr()
    }

    #[inline(always)]
    pub fn try_append_no_burst(&mut self, bytes: &[u8]) -> bool {
        self.gather.try_append(bytes)
    }

    #[inline]
    pub fn try_append_scalar<const SIZE: usize>(&mut self, value: u64) -> bool {
        self.gather.try_append_scalar::<SIZE>(value)
    }

    pub fn append(&mut self, bytes: &[u8], ipc: Option<&Transport>, cx: &mut Context<'_>) -> bool {
        self.append_from(bytes, ipc, cx, Source::Cpu)
    }

    /// Append bytes from `source`. Region stores were attributed by `region_store`.
    pub fn append_from(
        &mut self,
        bytes: &[u8],
        ipc: Option<&Transport>,
        cx: &mut Context<'_>,
        source: Source,
    ) -> bool {
        if let Some(coverage) = &mut self.coverage
            && source != Source::Region
        {
            let dma = source == Source::Dma;
            coverage.store(cx, bytes.len(), dma, usize::from(self.gather.len));
        }
        if let Some(block) = self.gather.append(bytes) {
            self.burst(&block, ipc, cx)
        } else {
            true
        }
    }

    /// Attribute a store from translated code before its bytes are appended. False when its
    /// writer is not known yet, so the store must run on the interpreter instead.
    pub fn region_store(&mut self, pc: u32, time: u64, len: usize) -> bool {
        let pending = usize::from(self.gather.len);
        self.coverage
            .as_mut()
            .is_none_or(|coverage| coverage.region_store(pc, time, len, pending))
    }

    pub fn append_dma(
        &mut self,
        bytes: &[u8],
        ipc: Option<&Transport>,
        cx: &mut Context<'_>,
    ) -> bool {
        self.append_from(bytes, ipc, cx, Source::Dma)
    }

    pub fn append_ram(&mut self, address: u32, bytes: &[u8], cx: &mut Context<'_>) {
        if let Some(coverage) = &mut self.coverage {
            coverage.store_ram(cx, bytes.len(), usize::from(self.ram_gather.len));
        }
        if let Some(block) = self.ram_gather.append(bytes) {
            cx.write_fifo_block(address, &block);
            if let Some(coverage) = &mut self.coverage {
                coverage.burst_written(address, &block);
            }
        }
    }

    fn burst(&mut self, block: &[u8; 32], ipc: Option<&Transport>, cx: &mut Context<'_>) -> bool {
        let flag = Self::wrap_flag(ipc.is_some());
        let [base, end, write] = self.pi;
        let pointer = write & (flag - 1);
        if !cx.write_fifo_block(pointer, block) {
            if !self.invalid_port {
                self.invalid_port = true;
                self.counts.count_problem("unmapped_fifo_write");
                cx.host.log(&format!(
                    "graphics FIFO write outside main memory at {pointer:#010x}"
                ));
            }
            return false;
        }
        if let Some(coverage) = &mut self.coverage {
            coverage.burst_written(pointer, block);
        }
        let next = Self::advance(pointer, end, base) & (flag - 1);
        self.pi[2] = next | ((write & flag) | (u32::from(pointer == end) * flag));
        if self.cp[1] & 16 != 0 {
            let mask = cx.main_address_mask();
            let (base, end) = (self.pair(0x20), self.pair(0x24));
            self.set_pair(0x34, Self::advance(self.pair(0x34), end, base) & mask);
            self.set_pair(0x30, self.pair(0x30).wrapping_add(32));
            self.consume_written(cx, ipc, Some((pointer, block)));
        }
        true
    }

    /// FIFO blocks decoded from the bytes a linked burst had just written.
    pub fn written_blocks(&self) -> u64 {
        self.written_blocks
    }

    pub fn decoder_counts(&self) -> alchemii_gx::Counts {
        self.decoder.counts()
    }

    pub fn trace_field(&mut self, field: u64, time: u64) {
        if let Some(trace) = &mut self.trace {
            trace.field(field, time);
        }
    }

    fn pair(&self, register: usize) -> u32 {
        let index = register / 2;
        u32::from(self.cp[index] & !31) | (u32::from(self.cp[index + 1]) << 16)
    }

    fn set_pair(&mut self, register: usize, value: u32) {
        self.cause_cache.invalidate();
        let index = register / 2;
        self.cp[index] = value as u16 & !31;
        self.cp[index + 1] = (value >> 16) as u16;
    }

    fn ready(&self) -> bool {
        self.cp[1] & 1 != 0 && self.pair(0x30) != 0
    }

    /// Reached whatever the distance: programs put the breakpoint at the write pointer and wait
    /// for its interrupt with nothing left to read.
    fn at_breakpoint(&self) -> bool {
        self.cp[1] & 3 == 3 && self.pair(0x38) == self.pair(0x3c)
    }

    fn status(&self, time: u64) -> u16 {
        let distance = self.pair(0x30);
        let breakpoint = self.at_breakpoint();
        let idle = (!self.ready() || breakpoint) && time >= self.busy_until;
        u16::from(distance > self.pair(0x28))
            | (u16::from(distance < self.pair(0x2c)) << 1)
            | (u16::from(idle) * 12)
            | (u16::from(breakpoint) << 4)
    }

    /// This unit's interrupt causes in the processor interface's bits: command processor,
    /// finish and token. Remembered until the registers it reads change.
    #[inline]
    pub fn cause(&self) -> u32 {
        let cached = self.cause_cache.0.get();
        if cached != CauseCache::STALE {
            debug_assert_eq!(cached, self.compute_cause());
            return cached;
        }
        let cause = self.compute_cause();
        self.cause_cache.0.set(cause);
        cause
    }

    fn compute_cause(&self) -> u32 {
        let control = self.cp[1];
        let cp = control & 0x0c != 0 && (self.status(0) & 3) & (control >> 2) != 0
            || control & 32 != 0 && self.at_breakpoint();
        let token = self.pe_interrupt & 5 == 5;
        let finish = self.pe_interrupt & 10 == 10;
        (u32::from(cp) << 11) | (u32::from(finish) << 10) | (u32::from(token) << 9)
    }

    pub fn poll_deadline(&self, pe: bool, offset: u32, width: u8, time: u64) -> Option<u64> {
        let end = offset + u32::from(width);
        if pe {
            // Status and token change only when a queued signal is serviced.
            return (offset..end)
                .all(|byte| matches!(byte, 0..=0x0b | 0x0e..=0x0f))
                .then(|| self.deadline());
        }
        if end > 4 {
            return None;
        }
        let busy_bit = offset <= 1 && end > 1;
        Some(
            if busy_bit && time < self.busy_until && (!self.ready() || self.at_breakpoint()) {
                self.busy_until
            } else {
                u64::MAX
            },
        )
    }

    /// Whether a pixel engine read is the first to miss a finish that is pending while its
    /// interrupt is disabled. A program that polls for it here would never see it.
    #[inline]
    pub fn hides_finish(&self, offset: u32, width: u8) -> bool {
        self.pe_interrupt & 10 == 8
            && (offset..offset + u32::from(width)).contains(&0x0b)
            && !self.counts.problems_by_kind.contains_key(HIDDEN_FINISH)
    }

    pub fn report_hidden_finish(&mut self, cx: &mut Context<'_>) {
        self.counts.count_problem(HIDDEN_FINISH);
        cx.host.log(
            "pixel engine interrupt register read while a finish is pending and its interrupt \
             is disabled; a program that polls for it here waits for ever",
        );
    }

    pub fn read(&self, pe: bool, offset: u32, width: u8, time: u64) -> u32 {
        (offset..offset + u32::from(width)).fold(0, |value, byte| {
            let register = byte & !1;
            let word = if pe {
                match register {
                    0..=8 => self.pe[(register / 2) as usize],
                    // What is pending never reads back: a handler that writes back what it read
                    // must not acknowledge the other event.
                    0x0a => self.pe_interrupt & 3,
                    0x0e => self.token,
                    _ => 0,
                }
            } else {
                match register {
                    0 => self.status(time),
                    0x20..=0x3f if register & 2 == 0 => self.cp[(register / 2) as usize] & !31,
                    2 | 6..=0x3e => self.cp[(register / 2) as usize],
                    _ => 0,
                }
            };
            let byte = (word >> if byte & 1 == 0 { 8 } else { 0 }) as u8;
            (value << 8) | u32::from(byte)
        })
    }

    pub fn write(
        &mut self,
        pe: bool,
        offset: u32,
        width: u8,
        value: u32,
        cx: &mut Context<'_>,
        ipc: Option<&Transport>,
    ) {
        let bytes = &value.to_be_bytes()[4 - usize::from(width)..];
        for (byte, &value) in (offset..).zip(bytes) {
            let register = byte & !1;
            let shift = if byte & 1 == 0 { 8 } else { 0 };
            let mask = 0xff << shift;
            let bits = u16::from(value) << shift;
            if pe {
                match register {
                    0..=8 => {
                        self.pe[(register / 2) as usize] =
                            (self.pe[(register / 2) as usize] & !mask) | bits
                    }
                    0x0a if shift == 0 => {
                        self.cause_cache.invalidate();
                        self.pe_interrupt = (self.pe_interrupt & 12 & !bits) | (bits & 3);
                    }
                    _ => {}
                }
            } else if matches!(register, 2 | 6..=0x3e) {
                self.cause_cache.invalidate();
                let cell = &mut self.cp[(register / 2) as usize];
                *cell = (*cell & !mask) | bits;
                match register {
                    2 => *cell &= 0x3f,
                    0x22 | 0x26 | 0x36 | 0x3a | 0x3e => {
                        *cell &= (cx.main_address_mask() >> 16) as u16
                    }
                    _ => {}
                }
            }
        }
        if !pe {
            self.consume(cx, ipc);
        }
    }

    /// An EFB peek observes every draw consumed before it (spec 05 section 10.3 item 3:
    /// without `depth`, peeks wait).
    pub fn read_efb(&self, address: u32, cx: &mut Context<'_>) -> u32 {
        if let Some(output) = cx.render_output
            && output.mode == RenderMode::External
        {
            return output
                .sink
                .read_efb(self.decoder.state(), &self.pe, address);
        }
        self.renderer.read(self.decoder.state(), &self.pe, address)
    }

    pub fn write_efb(&mut self, address: u32, value: u32, cx: &mut Context<'_>) {
        let state = self.decoder.state();
        if let Some(output) = cx.render_output {
            if output.capture_commands {
                output.sink.submit(Command::Write {
                    state: Box::new(state.clone()),
                    pe: self.pe,
                    address,
                    value,
                });
            }
            if output.mode == RenderMode::External {
                return;
            }
        }
        self.renderer.write(state, &self.pe, address, value);
    }

    fn consume(&mut self, cx: &mut Context<'_>, ipc: Option<&Transport>) {
        self.consume_written(cx, ipc, None);
    }

    /// Decode the blocks between the read and write pointers. `written` is a block a burst
    /// has just written to RAM at its address. When the read pointer is at that address,
    /// the decoder takes the bytes in hand rather than loading them back from a line whose
    /// store may still be on its way to the cache.
    fn consume_written(
        &mut self,
        cx: &mut Context<'_>,
        ipc: Option<&Transport>,
        mut written: Option<(u32, &[u8; 32])>,
    ) {
        while self.ready() && !self.at_breakpoint() {
            let pointer = self.pair(0x38);
            self.set_pair(
                0x38,
                Self::advance(pointer, self.pair(0x24), self.pair(0x20)) & cx.main_address_mask(),
            );
            self.set_pair(0x30, self.pair(0x30) - 32);
            let pending_copy = cx
                .render_output
                .as_ref()
                .is_some_and(|out| out.may_have_pending_fifo_copy(pointer));
            if pending_copy {
                cx.resolve_gx_ram(pointer, 32);
            }
            // Only the first block can be the one just written: decoding any block before it
            // could have written RAM there.
            let in_hand = written
                .take()
                .filter(|&(address, _)| address == pointer && !pending_copy)
                .map(|(_, bytes)| *bytes);
            debug_assert!(
                in_hand.is_none_or(|bytes| { cx.read_ram(pointer, 32) == Some(bytes.as_slice()) })
            );
            self.written_blocks += u64::from(in_hand.is_some());
            let Some(block) = in_hand.or_else(|| {
                cx.read_ram(pointer, 32)
                    .and_then(|bytes| bytes.first_chunk::<32>())
                    .copied()
            }) else {
                if !self.invalid_read {
                    self.invalid_read = true;
                    self.counts.count_problem("unmapped_fifo_read");
                    cx.host.log(&format!(
                        "command processor FIFO read outside main memory at {pointer:#010x}"
                    ));
                }
                continue;
            };
            if self.counts.fifo_blocks == 0 && trace::requested() {
                self.trace = trace::Trace::create().map(Box::new);
            }
            self.counts.fifo_blocks += 1;
            self.busy_until = self.busy_until.max(cx.time).saturating_add(16);
            let time = cx.time;
            if let Some(coverage) = &mut self.coverage {
                let position = self.decoder.position() + self.decoder.pending() as u64;
                coverage.consume(pointer, &block, position);
            }
            // Decode each contiguous block at its own busy time. A BP copy can write
            // RAM that the next block or the next command's indexed reads will see.
            let context = RefCell::new(&mut *cx);
            let mut sink = BlockSink {
                time,
                busy_until: &mut self.busy_until,
                signals: &mut self.signals,
                trace: self.trace.as_deref_mut(),
                counts: &mut self.counts,
                renderer: &mut self.renderer,
                context: &context,
                ipc,
                coverage: self.coverage.as_deref_mut(),
            };
            self.decoder.feed(&block, &Ram(&context), &mut sink);
            if let Some(coverage) = &mut self.coverage {
                coverage.trim(self.decoder.position());
            }
        }
    }
    #[cfg(feature = "desktop")]
    pub fn report(&self) -> GraphicsCounts {
        let mut report = self.counts.clone();
        let gx = self.decoder_counts();
        report.commands = [
            ("nop", gx.nops),
            ("cp_load", gx.cp_loads),
            ("xf_load", gx.xf_loads),
            ("indexed_xf_load", gx.indexed_xf_loads),
            ("display_list", gx.display_lists),
            ("ignored_44", gx.ignored_44),
            ("cache_invalidate", gx.cache_invalidates),
            ("bp_load", gx.bp_loads),
            ("draw", gx.draws),
        ]
        .into_iter()
        .filter(|&(_, count)| count != 0)
        .map(|(kind, count)| (kind.into(), count))
        .collect();
        report.draws = gx.draws;
        report.vertices = gx.vertices;
        report.display_lists = gx.display_lists;
        report.stream_errors = gx.errors;
        report
    }

    pub fn deadline(&self) -> u64 {
        self.signals.front().map_or(u64::MAX, |(time, _)| *time)
    }

    pub fn service(&mut self, time: u64) {
        while self.deadline() <= time {
            let Some((_, signal)) = self.signals.pop_front() else {
                break;
            };
            match signal {
                Signal::Finish => {
                    self.cause_cache.invalidate();
                    self.pe_interrupt |= 8;
                    self.counts.finish += 1;
                }
                Signal::Token { value, interrupt } => {
                    self.token = value;
                    self.counts.token += 1;
                    if interrupt {
                        self.cause_cache.invalidate();
                        self.pe_interrupt |= 4;
                    }
                }
            };
        }
    }
}

struct BlockSink<'a, 'b, 'c> {
    time: u64,
    busy_until: &'a mut u64,
    signals: &'a mut VecDeque<(u64, Signal)>,
    trace: Option<&'a mut trace::Trace>,
    counts: &'a mut GraphicsCounts,
    renderer: &'a mut Renderer,
    context: &'a RefCell<&'b mut Context<'c>>,
    ipc: Option<&'a Transport>,
    coverage: Option<&'a mut Coverage>,
}

/// Byte equality. On wasm32 it compares eight bytes at a time: the target's `memcmp`, which
/// slice equality calls, compares one byte at a time.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn bytes_equal(a: &[u8], b: &[u8]) -> bool {
    a == b
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn bytes_equal(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let (a, a_tail) = a.as_chunks::<8>();
    let (b, b_tail) = b.as_chunks::<8>();
    let mut different = 0u64;
    for (&a, &b) in a.iter().zip(b) {
        different |= u64::from_le_bytes(a) ^ u64::from_le_bytes(b);
    }
    different == 0 && a_tail == b_tail
}

impl<'c> BlockSink<'_, '_, 'c> {
    /// Draw a run of `vertices` vertices with `draw`, and account for it if it gives a result.
    fn run_output<T>(
        &mut self,
        state: &alchemii_gx::State,
        vertices: usize,
        draw: impl FnOnce(
            &mut crate::gfx::output::Output,
            &crate::gfx::Renderer,
            &mut Context<'c>,
        ) -> Option<T>,
    ) -> Option<T> {
        let mut context = self.context.borrow_mut();
        let mut output = context
            .render_output
            .take()
            .expect("render output was attached for this command");
        let drawn = draw(&mut output, self.renderer, &mut context);
        if drawn.is_some() {
            *self.busy_until = self.busy_until.saturating_add(vertices as u64 * 4);
            if let Some(aspect) = &mut output.aspect {
                aspect.draw(state);
            }
        }
        *context.render_output = Some(output);
        drawn
    }
}

impl alchemii_gx::Sink for BlockSink<'_, '_, '_> {
    fn draw(
        &mut self,
        state: &alchemii_gx::State,
        primitive: alchemii_gx::Primitive,
        vertices: &[alchemii_gx::Vertex],
    ) {
        self.draw_batch(
            state,
            primitive,
            alchemii_gx::VertexBatch::Decoded(vertices.to_vec()),
        );
    }

    fn defer_direct_vertices(&self) -> bool {
        self.context
            .borrow()
            .render_output
            .as_ref()
            .is_some_and(|out| out.mode == RenderMode::External)
    }

    fn borrows_direct_vertices(&self) -> bool {
        self.context
            .borrow()
            .render_output
            .as_ref()
            .is_some_and(|out| out.mode == RenderMode::External && out.borrows_direct_vertices())
    }

    fn draw_direct(
        &mut self,
        state: &alchemii_gx::State,
        primitive: alchemii_gx::Primitive,
        format: u8,
        count: usize,
        bytes: &[u8],
    ) {
        *self.busy_until = self.busy_until.saturating_add(count as u64 * 4);
        let mut context = self.context.borrow_mut();
        if let Some(aspect) = context
            .render_output
            .as_mut()
            .and_then(|out| out.aspect.as_mut())
            && count != 0
        {
            aspect.draw(state);
        }
        let mut output = context
            .render_output
            .take()
            .expect("render output was attached for this command");
        if let Some(trace) = &mut self.trace {
            trace.draws(&[[
                self.counts.fifo_blocks,
                trace::direct_hash(primitive, format, bytes),
                count as u64,
            ]]);
        }
        output.draw_direct(
            self.renderer,
            state,
            primitive,
            format,
            count,
            bytes,
            &mut context,
        );
        if let Some(trace) = &mut self.trace {
            trace.slot(
                self.counts.fifo_blocks,
                &output.last_draw_images,
                &output.last_draw_copy_deps,
            );
        }
        *context.render_output = Some(output);
    }

    fn draw_direct_run(
        &mut self,
        state: &alchemii_gx::State,
        primitive: alchemii_gx::Primitive,
        format: u8,
        counts: &[u16],
        bytes: &[u8],
    ) {
        // A trace lists each draw.
        if self.trace.is_some() {
            for (count, bytes) in alchemii_gx::split_run(counts, bytes) {
                self.draw_direct(state, primitive, format, count, bytes);
            }
            return;
        }
        let vertices = counts.iter().copied().map(usize::from).sum();
        self.run_output(state, vertices, |output, renderer, context| {
            output.draw_direct_run(renderer, state, primitive, format, counts, bytes, context);
            Some(())
        });
    }

    fn keeps_runs(&self) -> bool {
        // A trace lists each draw.
        self.trace.is_none()
            && self
                .context
                .borrow()
                .render_output
                .as_ref()
                .is_some_and(|out| out.mode == RenderMode::External && out.keeps_runs())
    }

    fn draw_new_run(
        &mut self,
        state: &alchemii_gx::State,
        primitive: alchemii_gx::Primitive,
        format: u8,
        counts: &[u16],
        bytes: &[u8],
    ) -> Option<u64> {
        let vertices = counts.iter().copied().map(usize::from).sum();
        self.run_output(state, vertices, |output, renderer, context| {
            Some(output.draw_new_run(renderer, state, primitive, format, counts, bytes, context))
        })
        .flatten()
    }

    fn draw_kept_run(
        &mut self,
        state: &alchemii_gx::State,
        primitive: alchemii_gx::Primitive,
        format: u8,
        vertices: usize,
        id: u64,
    ) -> bool {
        self.run_output(state, vertices, |output, renderer, context| {
            output
                .draw_kept_run(renderer, state, primitive, format, vertices, id, context)
                .then_some(())
        })
        .is_some()
    }

    fn draw_batch(
        &mut self,
        state: &alchemii_gx::State,
        primitive: alchemii_gx::Primitive,
        vertices: alchemii_gx::VertexBatch,
    ) {
        if let Some(trace) = &mut self.trace {
            let hash = match &vertices {
                alchemii_gx::VertexBatch::Decoded(v) => trace::draw_hash(primitive, v),
                alchemii_gx::VertexBatch::Direct(v) => {
                    let (format, _, bytes) = v.fifo();
                    trace::direct_hash(primitive, format, bytes)
                }
            };
            trace.draws(&[[self.counts.fifo_blocks, hash, vertices.len() as u64]]);
        }
        *self.busy_until = self.busy_until.saturating_add(vertices.len() as u64 * 4);
        let mut context = self.context.borrow_mut();
        if let Some(aspect) = context
            .render_output
            .as_mut()
            .and_then(|out| out.aspect.as_mut())
            && !vertices.is_empty()
        {
            aspect.draw(state);
        }
        if context
            .render_output
            .as_ref()
            .is_some_and(|out| out.mode == RenderMode::External)
        {
            let mut output = context
                .render_output
                .take()
                .expect("render output was attached for this command");
            output.draw(self.renderer, state, primitive, vertices, &mut context);
            if let Some(trace) = &mut self.trace {
                trace.slot(
                    self.counts.fifo_blocks,
                    &output.last_draw_images,
                    &output.last_draw_copy_deps,
                );
            }
            *context.render_output = Some(output);
            return;
        }
        let vertices = vertices.decode(state);
        if context
            .render_output
            .as_ref()
            .is_some_and(|out| out.capture_commands)
        {
            let mut output = context
                .render_output
                .take()
                .expect("render output was attached for this command");
            output.draw(
                self.renderer,
                state,
                primitive,
                alchemii_gx::VertexBatch::Decoded(vertices.clone()),
                &mut context,
            );
            *context.render_output = Some(output);
        }
        let (pixels, fog_range) = self.renderer.draw(state, primitive, &vertices, &**context);
        self.counts.pixels += pixels;
        if fog_range {
            self.counts.fog_range_ignored += 1;
            context.host.log("graphics: fog range adjustment ignored");
        }
    }

    fn bp_write(&mut self, state: &alchemii_gx::State, register: u8, value: u32) {
        let mut context = self.context.borrow_mut();
        let external = context
            .render_output
            .as_ref()
            .is_some_and(|output| output.mode == RenderMode::External);
        if !external || register != 0x52 {
            self.renderer
                .bp_write(state, register, value, &mut **context);
        }
        if context.render_output.is_some() {
            match register {
                0x52 => {
                    let (mut copy, clear, rows) =
                        Renderer::capture_copy(state, value, context.main_address_mask());
                    let frame = value & (1 << 14) != 0;
                    if let Some(rows) = &rows {
                        if external
                            && let Some(span) = rows.span(copy.stride)
                            && context.read_ram(copy.destination, span).is_some()
                            && context.render_output.as_ref().is_some_and(|out| {
                                out.may_have_pending_copy_dyn(copy.destination, span)
                            })
                        {
                            let mut output = context
                                .render_output
                                .take()
                                .expect("render output was attached for this command");
                            output.prepare_copy(&copy, rows, &mut context);
                            *context.render_output = Some(output);
                        }
                        if external && frame {
                            let black = [16, 128, 16, 128].repeat(rows.bytes / 4);
                            let first = if copy.stride == 0 { rows.last } else { 0 };
                            for row in first..=rows.last {
                                if let Some(address) = (row as u32)
                                    .checked_mul(copy.stride)
                                    .and_then(|offset| copy.destination.checked_add(offset))
                                {
                                    context.rewrite_ram(address, &black);
                                }
                            }
                        }
                        if external && !frame && context.reservation.is_some() {
                            let first = if copy.stride == 0 { rows.last } else { 0 };
                            for row in first..=rows.last {
                                if let Some(address) = (row as u32)
                                    .checked_mul(copy.stride)
                                    .and_then(|offset| copy.destination.checked_add(offset))
                                    && context.read_ram(address, rows.bytes).is_some()
                                {
                                    crate::memory::clear_reservation(
                                        context.reservation,
                                        address,
                                        rows.bytes,
                                    );
                                }
                            }
                        }
                        if let Some(bytes) = rows.span(copy.stride)
                            && context.read_ram(copy.destination, bytes).is_some()
                        {
                            let output = context
                                .render_output
                                .as_mut()
                                .expect("render output remains installed during a BP write");
                            copy.range = Some(
                                if external && (!frame || output.sink.reads_frame_copies()) {
                                    // `track_copy` below keeps it pending.
                                    output.mark_pending_copy(
                                        copy.destination,
                                        copy.stride,
                                        rows.last,
                                        rows.bytes,
                                        frame,
                                        bytes,
                                    )
                                } else {
                                    output.ram.mark_copy(
                                        copy.destination,
                                        copy.stride,
                                        rows.last,
                                        rows.bytes,
                                        frame,
                                    );
                                    output.ram.range(copy.destination, bytes)
                                },
                            );
                        }
                    }
                    let mut output = context
                        .render_output
                        .take()
                        .expect("render output remains installed during a BP write");
                    if let Some(aspect) = &mut output.aspect {
                        aspect.copy(&copy, rows.as_ref(), clear.as_ref(), || {
                            self.ipc.and_then(Transport::widescreen_preference)
                        });
                    }
                    output.note_display_copy(&copy);
                    if external
                        && (!frame || output.sink.reads_frame_copies())
                        && let (Some(_), Some(rows)) = (copy.range, rows)
                    {
                        copy.pending_ram = true;
                        output.track_copy(&copy, rows, &mut context);
                    }
                    if output.capture_commands {
                        output.sink.submit(Command::Copy(Box::new(copy)));
                        if let Some(clear) = clear {
                            output.sink.submit(Command::Clear(clear));
                        }
                    }
                    *context.render_output = Some(output);
                }
                0x63 | 0x65 => {
                    context
                        .render_output
                        .as_mut()
                        .expect("render output remains installed during a BP write")
                        .tmem_generation += 1
                }
                _ => {}
            }
        }
        let signal = match register {
            0x45 if value & 2 != 0 => Some(Signal::Finish),
            0x47 | 0x48 => Some(Signal::Token {
                value: value as u16,
                interrupt: register == 0x48,
            }),
            0x52 => {
                self.counts.copies += 1;
                if let Some(format) = Renderer::unknown_copy_format(state, value) {
                    let count = self
                        .counts
                        .unknown_copy_formats
                        .entry(format.clone())
                        .or_default();
                    if *count == 0 {
                        context.host.log(&format!(
                            "graphics: texture copy left out, unknown format: {format}"
                        ));
                    }
                    *count += 1;
                }
                if self.counts.bp_52.len() == 16 {
                    self.counts.bp_52.pop_front();
                }
                self.counts.bp_52.push_back((self.time, value));
                None
            }
            _ => None,
        };
        if let Some(signal) = signal {
            self.signals.push_back((*self.busy_until, signal));
        }
    }

    fn display_list(&mut self, address: u32, length: u32) {
        if let Some(coverage) = &mut self.coverage {
            let context = self.context.borrow();
            coverage.display_list(address, length, |block| {
                context.read_ram(block, 32).map(Coverage::block_hash)
            });
        }
    }

    fn command(&mut self, command: &[u8], position: u64, in_list: bool) {
        if let Some(coverage) = &mut self.coverage {
            coverage.command(command, position, in_list);
        }
    }

    fn problem(&mut self, problem: alchemii_gx::Problem) {
        use alchemii_gx::Problem;
        self.counts.count_problem(match problem {
            Problem::UnknownCommand { .. } => "unknown_command",
            Problem::NestedDisplayList { .. } => "nested_display_list",
            Problem::TruncatedDisplayList { .. } => "truncated_display_list",
            Problem::UnreadableMemory { .. } => "unreadable_memory",
        });
        let message = format!("graphics stream: {problem:?}");
        self.context.borrow_mut().host.log(&message);
        if self.counts.stream_problems.len() == 16 {
            self.counts.stream_problems.pop_front();
        }
        self.counts.stream_problems.push_back((self.time, message));
    }
}

#[cfg(test)]
mod tests {
    use super::{CauseCache, Graphics};
    use crate::hw::{CP, FIFO, PE, PI};
    use crate::ppc::{Access, State as _, Store};
    use crate::{Config, HardwareConfig, Machine, NullBus, Profile, Stop};

    struct Silent;
    impl crate::Host for Silent {}

    // A token with its interrupt, then a finish and a second token (as `tests/graphics.rs`).
    const FIRST: [u32; 8] = [0xb800_0361, 0x4700_1234, 0, 0, 0, 0, 0, 0x61];
    const SECOND: [u32; 8] = [0x4500_0002, 0xb800_0261, 0x4800_cafe, 0, 0, 0, 0, 0];

    fn machine(profile: Profile) -> Machine {
        let mut m = Machine::new(Config::new(profile), NullBus);
        m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, Silent);
        m.cpu.pc = 0x4000;
        m.write_physical(0x4000, &0x4800_0000u32.to_be_bytes())
            .unwrap();
        m
    }

    fn graphics(m: &Machine) -> &Graphics {
        &m.hardware.as_ref().unwrap().graphics
    }

    /// The remembered cause is stale or what the registers give, and `cause` gives theirs.
    fn check(m: &Machine) -> u32 {
        let g = graphics(m);
        let cached = g.cause_cache.0.get();
        let cause = g.compute_cause();
        assert!(
            cached == CauseCache::STALE || cached == cause,
            "{cached:#x} {cause:#x}"
        );
        assert_eq!(g.cause(), cause);
        assert_eq!(g.cause_cache.0.get(), cause);
        cause
    }

    fn put(m: &mut Machine, address: u32, width: u8, value: u64) {
        m.store(Store {
            access: Access { address, width },
            value,
        })
        .unwrap();
        check(m);
    }

    fn get(m: &mut Machine, address: u32, width: u8) -> u64 {
        let value = m.load(Access { address, width }).unwrap();
        check(m);
        value
    }

    fn cp(m: &mut Machine, offset: u32, value: u32) {
        put(m, CP + offset, 4, u64::from(value.rotate_left(16)));
    }

    fn at(m: &mut Machine, cycle: u64) {
        assert_eq!(m.run(cycle - m.time), Stop::Budget);
        check(m);
    }

    fn restore(m: Machine, profile: Profile) -> Machine {
        let mut m = m;
        let snapshot = m.save_state().unwrap();
        drop(m);
        let mut m = machine(profile);
        m.restore_state(&snapshot).unwrap();
        assert_eq!(graphics(&m).cause_cache.0.get(), CauseCache::STALE);
        check(&m);
        m
    }

    /// Watermark, breakpoint, token and finish interrupts, restores and interrupt
    /// acknowledgement: the remembered cause follows each.
    #[test]
    fn remembered_cause_follows_every_register_change_and_restore() {
        for profile in [Profile::GameCube, Profile::Wii] {
            let mut causes = Vec::new();
            let mut m = machine(profile);
            causes.push(check(&m));
            for (offset, value) in [(12, 0x8000), (16, 0x8020), (20, 0x8020)] {
                put(&mut m, PI + offset, 4, value);
            }
            for (offset, value) in [
                (0x20, 0x8000),
                (0x24, 0x8020),
                (0x28, 32),
                (0x2c, 32),
                (0x34, 0x8020),
                (0x38, 0x8020),
                (0x3c, 0x8000),
            ] {
                cp(&mut m, offset, value);
            }
            put(&mut m, PE + 0xa, 2, 3);
            // Underflow and overflow interrupts, linked, with no breakpoint.
            put(&mut m, CP + 2, 2, 0x1c);
            causes.push(check(&m));
            for block in [FIRST, SECOND] {
                for word in block {
                    put(&mut m, FIFO, 4, word.into());
                    causes.push(check(&m));
                }
            }
            // Breakpoint enabled with its interrupt.
            put(&mut m, CP + 2, 2, 0x3f);
            causes.push(check(&m));
            at(&mut m, 28);
            causes.push(check(&m));
            cp(&mut m, 0x3c, 0x9000);
            causes.push(check(&m));
            m = restore(m, profile);
            for cycle in [43, 44, 51, 52, 2000] {
                at(&mut m, cycle);
                causes.push(check(&m));
                get(&mut m, PE + 0xa, 2);
                get(&mut m, PI, 4);
            }
            m = restore(m, profile);
            for value in [7, 11, 3, 0] {
                put(&mut m, PE + 0xa, 2, value);
                causes.push(check(&m));
            }
            put(&mut m, CP + 2, 2, 0);
            causes.push(check(&m));
            // Every cause shows up, then is acknowledged.
            let seen = causes.iter().fold(0, |seen, cause| seen | cause);
            assert_eq!(seen, 0xe00, "{profile:?}");
            assert_eq!(causes.last(), Some(&0));
        }
    }
}
