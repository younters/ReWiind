use crate::{Machine, Profile, ReadRequest, Stop, gfx::output::watched_scalar, ppc::*};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BusRead {
    Unclaimed,
    Value(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BusWrite {
    Unclaimed,
    Handled,
    Read(ReadRequest),
    Halt(u32),
    Interrupt(bool),
}

pub trait Bus {
    fn read(&mut self, physical: u32, width: u8) -> BusRead;
    fn write(&mut self, physical: u32, width: u8, value: u32) -> BusWrite;
}

pub struct NullBus;

impl Bus for NullBus {
    fn read(&mut self, _: u32, _: u8) -> BusRead {
        BusRead::Unclaimed
    }
    fn write(&mut self, _: u32, _: u8, _: u32) -> BusWrite {
        BusWrite::Unclaimed
    }
}

/// Result of a store issued from a compiled region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionStore {
    /// The store completed and the region can keep running.
    Continue,
    /// The store has not run and must be evaluated at the boundary.
    Fallback,
    /// The store completed and the region must exit at the following instruction.
    FifoExit,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct DbatKey {
    pr: bool,
    lce: bool,
    wpe: bool,
    wpar: u32,
    sbe: bool,
    dbat: [u32; 16],
}

/// Everything a built DBAT table depends on: the mapping key and the sizes of the two RAM
/// banks. Two builds with equal inputs produce identical tables and derived fields.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct DbatBuild {
    key: DbatKey,
    mem1_len: usize,
    mem2_len: usize,
}

/// A complete DBAT build kept aside after the guest moved to another mapping, so that
/// returning to it swaps buffers instead of rebuilding.
pub(crate) struct DbatSpare {
    build: DbatBuild,
    read: Box<[u32; 32768]>,
    write: Box<[u32; 32768]>,
    cache: Box<[u8; 32768]>,
    mem_mask: u8,
    mmio_fast: bool,
}

/// HID2: the write gather pipe is enabled.
const HID2_WPE: u32 = 1 << 30;

/// How many earlier DBAT builds are kept. Each holds about 288 KiB.
const DBAT_SPARES: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct IbatKey {
    pr: bool,
    sbe: bool,
    ibat: [u32; 16],
}

/// # Safety
/// The caller guarantees that the span of SIZE bytes at ptr + off is readable
/// in the same allocation. No natural alignment is required.
#[inline(always)]
unsafe fn read_be_unchecked<const SIZE: usize>(ptr: *const u8, off: usize) -> u64 {
    const { assert!(matches!(SIZE, 1 | 2 | 4 | 8)) };
    // SAFETY: The caller checked the entire span and each multibyte
    // operation is unaligned. The width assertion excludes the default arm.
    unsafe {
        let p = ptr.add(off);
        match SIZE {
            1 => u64::from(*p),
            2 => u64::from(u16::from_be((p as *const u16).read_unaligned())),
            4 => u64::from(u32::from_be((p as *const u32).read_unaligned())),
            8 => u64::from_be((p as *const u64).read_unaligned()),
            _ => std::hint::unreachable_unchecked(),
        }
    }
}

/// # Safety
/// The caller guarantees that the span of SIZE bytes at ptr + off is writable
/// in the same allocation. No natural alignment is required.
#[inline(always)]
unsafe fn write_be_unchecked<const SIZE: usize>(ptr: *mut u8, off: usize, value: u64) {
    const { assert!(matches!(SIZE, 1 | 2 | 4 | 8)) };
    // SAFETY: The caller checked the entire span and each multibyte
    // operation is unaligned. The width assertion excludes the default arm.
    unsafe {
        let p = ptr.add(off);
        match SIZE {
            1 => *p = value as u8,
            2 => (p as *mut u16).write_unaligned((value as u16).to_be()),
            4 => (p as *mut u32).write_unaligned((value as u32).to_be()),
            8 => (p as *mut u64).write_unaligned(value.to_be()),
            _ => std::hint::unreachable_unchecked(),
        }
    }
}

#[inline(always)]
fn read_be<const SIZE: usize>(ram: &[u8], off: usize) -> u64 {
    match SIZE {
        1 => u64::from(ram[off]),
        2 => u64::from(u16::from_be_bytes([ram[off], ram[off + 1]])),
        4 => u64::from(u32::from_be_bytes([
            ram[off],
            ram[off + 1],
            ram[off + 2],
            ram[off + 3],
        ])),
        8 => u64::from_be_bytes([
            ram[off],
            ram[off + 1],
            ram[off + 2],
            ram[off + 3],
            ram[off + 4],
            ram[off + 5],
            ram[off + 6],
            ram[off + 7],
        ]),
        _ => unreachable!(),
    }
}

#[inline(always)]
fn write_be<const SIZE: usize>(ram: &mut [u8], off: usize, value: u64) {
    match SIZE {
        1 => ram[off] = value as u8,
        2 => ram[off..off + 2].copy_from_slice(&(value as u16).to_be_bytes()),
        4 => ram[off..off + 4].copy_from_slice(&(value as u32).to_be_bytes()),
        8 => ram[off..off + 8].copy_from_slice(&value.to_be_bytes()),
        _ => unreachable!(),
    }
}

#[inline(always)]
fn read_be_dyn(ram: &[u8], off: usize, size: usize) -> u64 {
    match size {
        1 => u64::from(ram[off]),
        2 => u64::from(u16::from_be_bytes([ram[off], ram[off + 1]])),
        4 => u64::from(u32::from_be_bytes([
            ram[off],
            ram[off + 1],
            ram[off + 2],
            ram[off + 3],
        ])),
        8 => u64::from_be_bytes([
            ram[off],
            ram[off + 1],
            ram[off + 2],
            ram[off + 3],
            ram[off + 4],
            ram[off + 5],
            ram[off + 6],
            ram[off + 7],
        ]),
        _ => unreachable!(),
    }
}

#[inline(always)]
fn write_be_dyn(ram: &mut [u8], off: usize, size: usize, value: u64) {
    match size {
        1 => ram[off] = value as u8,
        2 => ram[off..off + 2].copy_from_slice(&(value as u16).to_be_bytes()),
        4 => ram[off..off + 4].copy_from_slice(&(value as u32).to_be_bytes()),
        8 => ram[off..off + 8].copy_from_slice(&value.to_be_bytes()),
        _ => unreachable!(),
    }
}

#[inline]
fn quantization_factor(control: u32, store: bool) -> f64 {
    // GQR scale is a signed six-bit exponent of two.
    let scale = ((control << 18) as i32) >> 26;
    let exponent = if store { 1023 + scale } else { 1023 - scale };
    f64::from_bits((exponent as u64) << 52)
}

#[inline]
fn quantized_integer(kind: u32) -> Option<(usize, i32, i32)> {
    match kind {
        4 => Some((1, 0, 255)),
        5 => Some((2, 0, 65535)),
        6 => Some((1, -128, 127)),
        7 => Some((2, -32768, 32767)),
        _ => None,
    }
}

#[inline]
fn quantize_integer(bits: u64, factor: f64, min: i32, max: i32) -> u32 {
    let f = f64::from_bits(bits);
    let value = if f.is_nan() {
        if f.is_sign_negative() { min } else { max }
    } else {
        ((f * factor) as i32).max(min).min(max)
    };
    value as u32
}

/// The locked cache's effective base and its 128 KiB BAT page.
const LOCKED_BASE: u32 = 0xe000_0000;
const LOCKED_PAGE: usize = (LOCKED_BASE >> 17) as usize;

/// `quantize_integer` with the clamp bounds known. A zero store scale is a factor of one,
/// and multiplying a number that is not NaN by one gives it back exactly, so the multiply
/// is skipped then.
#[inline(always)]
fn quantize_lane<const MIN: i32, const MAX: i32>(bits: u64, factor: f64, unscaled: bool) -> u32 {
    let f = f64::from_bits(bits);
    let value = if f.is_nan() {
        if f.is_sign_negative() { MIN } else { MAX }
    } else {
        let scaled = if unscaled { f } else { f * factor };
        (scaled as i32).max(MIN).min(MAX)
    };
    value as u32
}

/// Writes the quantized lanes of a `psq_st` at `dst`, which holds exactly the lanes: each
/// lane is the low `W` bytes of its value, big-endian, as `write_be_dyn` stores them.
#[inline(always)]
fn store_quantized_lanes<const W: usize, const MIN: i32, const MAX: i32>(
    dst: &mut [u8],
    lanes: [u64; 2],
    control: u32,
) {
    let factor = quantization_factor(control, true);
    let unscaled = control & 0x3f00 == 0;
    for (chunk, bits) in dst.as_chunks_mut::<W>().0.iter_mut().zip(lanes) {
        let value = quantize_lane::<MIN, MAX>(bits, factor, unscaled);
        chunk.copy_from_slice(&value.to_be_bytes()[4 - W..]);
    }
}

#[derive(Clone, Copy)]
enum Location {
    Mem1(usize),
    Mem2(usize),
    Locked(usize),
    Bus(u32),
    Discontiguous([u32; 8]),
}

// The remaining bits are the MEM1 and MEM2 read/write BAT fast paths.
pub(crate) const FIFO_MAPPED: u8 = 1 << 4;
/// Translated loads may read MEM1 or MEM2 directly after checking the pending-copy line
/// map. Unlike bits 1 and 4, these stay set while copies are pending.
pub(crate) const CHECKED_READ1: u8 = 1 << 5;
pub(crate) const CHECKED_READ2: u8 = 1 << 6;
/// MEM2 bytes the bits 4 and 8 and `CHECKED_READ2` fast paths cover from 0x9000_0000. The
/// first 52 MiB are common to both direct-boot layouts (03a §5). Accesses above that,
/// including the additional 2 MiB under IOS55, stay on the exact BAT path.
pub(crate) const MEM2_FAST_LEN: usize = 0x0340_0000;

// Successful cache operations by effective BAT page. A miss uses the evaluator
// so it can distinguish protection, backing-memory faults, and locked cache.
pub(crate) const CACHE_PROBE: u8 = 1;
pub(crate) const CACHE_INVALIDATE: u8 = 2;
pub(crate) const CACHE_ZERO: u8 = 4;

macro_rules! region_store_width {
    ($name:ident, $size:literal) => {
        #[inline(never)]
        fn $name(&mut self, address: u32, value: u64, time: u64) -> RegionStore {
            self.store_region_memory::<$size>(address, value, time)
        }
    };
}

impl Machine {
    #[inline(always)]
    pub(crate) fn mark_dsp_ram(&mut self, address: u32, len: usize) {
        if let Some(dirty) = &mut self.dsp_dirty {
            // Keep the worker's page bitmap update out of each translated RAM store.
            #[inline(never)]
            fn mark(dirty: &mut crate::hw::quantum::Dirty, address: u32, len: usize) {
                let (bank, start) = crate::hw::quantum::Bank::main(address);
                dirty.mark(bank, start, len);
            }
            mark(dirty, address, len);
        }
    }

    /// Read guest RAM, including earlier EFB copies.
    pub fn ram(&mut self, physical: u32, size: usize) -> Option<&[u8]> {
        if self
            .render_output
            .as_ref()
            .is_some_and(|out| out.may_have_copy_line(physical, size))
        {
            self.ram_backing(physical, size)?;
            self.materialize_copy_range(physical, size, false);
        }
        self.ram_backing(physical, size)
    }

    pub(crate) fn ram_backing(&self, physical: u32, size: usize) -> Option<&[u8]> {
        if physical >= 0x1000_0000 {
            let index = (physical - 0x1000_0000) as usize;
            self.mem2.get(index..index.checked_add(size)?)
        } else {
            let index = physical as usize;
            self.mem1.get(index..index.checked_add(size)?)
        }
    }

    #[inline]
    fn resolve_copies(&mut self, physical: u32, size: usize) {
        if self
            .render_output
            .as_ref()
            .is_some_and(|output| output.may_have_copy_line(physical, size))
        {
            self.materialize_copy_range(physical, size, false);
        }
    }

    pub(crate) fn resolve_all_copies(&mut self) {
        if self
            .render_output
            .as_ref()
            .is_some_and(|output| output.has_pending_copies())
        {
            self.materialize_copies(None, false);
        }
    }

    // A pending copy's span is watched. Most bulk writes can stop at the same
    // watch test used for texture generations.
    #[inline]
    fn record_ram_write(&mut self, physical: u32, size: usize) {
        if let Some(output) = &mut self.render_output
            && output.ram.write(physical, size)
            && output.may_have_copy_line(physical, size)
        {
            self.materialize_copy_range(physical, size, true);
        }
    }

    #[cold]
    #[inline(never)]
    fn materialize_copy_range(&mut self, address: u32, size: usize, overwrite: bool) {
        if overwrite
            && let Some(output) = &mut self.render_output
            && output.overwrite_copies(address, size)
        {
            if !output.has_pending_copies() {
                self.update_fast_mem_mask();
            }
            return;
        }
        self.materialize_copies(Some((address, size)), overwrite);
    }

    #[cold]
    #[inline(never)]
    fn materialize_copies(&mut self, range: Option<(u32, usize)>, overwrite: bool) {
        let Some(mut output) = self.render_output.take() else {
            return;
        };
        let resolved = output.resolve_copies(range, overwrite, |address, data| {
            let (bank, start) = crate::hw::quantum::Bank::main(address);
            let memory = if bank == crate::hw::quantum::Bank::Mem1 {
                &mut self.mem1
            } else {
                &mut self.mem2
            };
            if let Some(bytes) = memory.get_mut(start..start + data.len()) {
                bytes.copy_from_slice(data);
                self.mark_dsp_ram(address, data.len());
            }
        });
        self.render_output = Some(output);
        if resolved {
            self.update_fast_mem_mask();
        }
    }

    pub fn write_physical(
        &mut self,
        physical: u32,
        bytes: &[u8],
    ) -> std::result::Result<(), String> {
        let limit = if physical >= 0x1000_0000 {
            self.mem2.len()
        } else {
            self.mem1.len()
        };
        let index = (physical & 0x0fff_ffff) as usize;
        if physical >= 0x1400_0000 || index.checked_add(bytes.len()).is_none_or(|end| end > limit) {
            return Err(format!(
                "physical write at {physical:#010x}, size {:#x} outside RAM",
                bytes.len()
            ));
        }
        let memory = if physical >= 0x1000_0000 {
            &mut self.mem2
        } else {
            &mut self.mem1
        };
        memory[index..index + bytes.len()].copy_from_slice(bytes);
        self.code.last_icbi = None;
        self.mark_dsp_ram(physical, bytes.len());
        self.record_ram_write(physical, bytes.len());
        self.clear_reservation(physical, bytes.len());
        Ok(())
    }

    /// The state the Wii Menu starts in: no address translation, with the upper four pairs of
    /// block registers there for it to set up (spec 03h section 3.3).
    pub fn start_untranslated(&mut self, entry: u32) {
        self.cpu.spr[1011] = 0x8200_0000;
        self.cpu.msr = 0;
        self.cpu.pc = entry;
        self.dbat_valid = false;
        self.ibat_valid = false;
        self.sync_dbat_table();
        self.sync_ibat_table();
    }

    pub fn map_boot_memory(&mut self) {
        for pair in 0..if self.config.profile == Profile::Wii {
            8
        } else {
            4
        } {
            for instruction in [false, true] {
                let (upper, lower) = match (pair, instruction) {
                    (0, _) => (0x8000_1fff, 0x0000_0002),
                    (1, false) => (0xc000_1fff, 0x0000_002a),
                    (4, _) => (0x9000_1fff, 0x1000_0002),
                    (5, false) => (0xd000_1fff, 0x1000_002a),
                    _ => (0, 0),
                };
                let index = bat_index(pair, instruction);
                self.cpu.spr[index] = upper;
                self.cpu.spr[index + 1] = lower;
            }
        }
        if self.config.profile == Profile::Wii {
            self.cpu.spr[1011] = 0x8200_0000;
        }
        self.dbat_valid = false;
        self.ibat_valid = false;
        self.sync_dbat_table();
        self.sync_ibat_table();
    }

    fn current_ibat_key(&self) -> IbatKey {
        let mut ibat = [0u32; 16];
        ibat[..8].copy_from_slice(&self.cpu.spr[528..536]);
        if self.config.profile == Profile::Wii {
            ibat[8..].copy_from_slice(&self.cpu.spr[560..568]);
        }
        IbatKey {
            pr: self.cpu.msr & MSR_PR != 0,
            sbe: self.config.profile == Profile::Wii && self.cpu.spr[1011] & 0x0200_0000 != 0,
            ibat,
        }
    }

    pub(crate) fn sync_ibat_table(&mut self) {
        let key = self.current_ibat_key();
        if self.ibat_valid && key == self.ibat_key {
            return;
        }
        self.ibat_generation = self.ibat_generation.wrapping_add(1);
        self.ibat_read.fill(u32::MAX);
        let valid = if key.pr { 1 } else { 2 };
        let count = if key.sbe { 8 } else { 4 };
        for pair in (0..count).rev() {
            let upper = key.ibat[pair * 2];
            if upper & valid == 0 {
                continue;
            }
            let length = (upper >> 2) & 0x7ff;
            if !(length + 1).is_power_of_two() {
                continue;
            }
            let offset_mask = (length << 17) | 0x1ffff;
            let lower = key.ibat[pair * 2 + 1];
            let pp = lower & 3;
            let guarded = lower & 8 != 0;
            let start_page = ((upper & !offset_mask) >> 17) as usize;
            let phys_base = lower & !offset_mask;
            for i in 0..=(length as usize) {
                let page = start_page + i;
                if pp == 0 || guarded {
                    self.ibat_read[page] = u32::MAX;
                } else {
                    self.ibat_read[page] = phys_base | ((i as u32) << 17);
                }
            }
        }
        self.ibat_key = key;
        self.ibat_valid = true;
        (self.ibat_contiguous, self.ibat_mem2_cut) = self.uses_contiguous_instruction_aliases();
        self.update_ibat_canonical();
        self.bump_mapping_epoch();
        self.update_entry_check();
    }

    // Each complete RAM alias preserves the offsets within any translated section bound
    // in that bank. Partial aliases can cut through a region and still need the entry check.
    // A MEM2 alias may stop at the start of the IOS reservation. It preserves offsets for
    // every region it fully covers. `update_ibat_canonical` checks the bound regions.
    fn uses_contiguous_instruction_aliases(&self) -> (bool, Option<u32>) {
        const PAGE: u32 = 0x20000;
        const MEM2: u32 = 0x1000_0000;
        let banks = [(0, self.mem1.len()), (MEM2, self.mem2.len())];
        if banks
            .iter()
            .any(|&(_, len)| !len.is_multiple_of(PAGE as usize))
        {
            return (false, None);
        }
        let mut cut = None;
        let mut pages = self.ibat_read.as_slice();
        while let Some((&physical, tail)) = pages.split_first() {
            let bank = banks
                .iter()
                .copied()
                .find(|&(base, len)| (physical.wrapping_sub(base) as usize) < len);
            let Some((base, len)) = bank else {
                pages = tail;
                continue;
            };
            let count = len / PAGE as usize;
            let run = pages
                .iter()
                .take(count)
                .copied()
                .zip((0..count as u32).map(|i| base + i * PAGE))
                .take_while(|(page, expected)| page == expected)
                .count();
            if run == 0 {
                return (false, None);
            }
            if run < count {
                // Only a MEM2 prefix with nothing mapped right after it.
                let end = base + run as u32 * PAGE;
                let next = pages.get(run).copied().unwrap_or(u32::MAX);
                let unmapped_after = banks
                    .iter()
                    .all(|&(base, len)| (next.wrapping_sub(base) as usize) >= len);
                if base != MEM2 || !unmapped_after || cut.is_some_and(|cut| cut != end) {
                    return (false, None);
                }
                cut = Some(end);
            }
            pages = &pages[run..];
        }
        (true, cut)
    }

    pub(crate) fn update_ibat_canonical(&mut self) {
        self.ibat_canonical = self.ibat_contiguous
            && !self
                .ibat_mem2_cut
                .is_some_and(|end| self.code.binding_spans(end));
    }

    #[inline]
    pub fn can_link(&self, from_pc: u32, to_pc: u32) -> bool {
        if self.cpu.msr & MSR_IR == 0 {
            return true;
        }
        if (from_pc ^ to_pc) < 0x20000 {
            // A page-table mapping (01 §4) is per 4 KiB page; a BAT keeps the whole 128 KiB.
            return (from_pc ^ to_pc) < 0x1000
                || !self.page_table_active()
                || self.ibat_read[(from_pc >> 17) as usize] != u32::MAX;
        }
        let from_base = self.ibat_read[(from_pc >> 17) as usize];
        let to_base = self.ibat_read[(to_pc >> 17) as usize];
        from_base != u32::MAX
            && to_base != u32::MAX
            && to_base.wrapping_sub(to_pc & !0x1ffff) == from_base.wrapping_sub(from_pc & !0x1ffff)
    }

    #[inline]
    pub(crate) fn instruction_address_fast(&self, ea: u32) -> Option<u32> {
        if ea & 3 != 0 {
            return None;
        }
        if self.cpu.msr & MSR_IR == 0 {
            return Some(ea);
        }
        let base = self.ibat_read[(ea >> 17) as usize];
        (base != u32::MAX).then_some(base | (ea & 0x1ffff))
    }

    fn current_dbat_key(&self) -> DbatKey {
        let mut dbat = [0u32; 16];
        dbat[..8].copy_from_slice(&self.cpu.spr[536..544]);
        if self.config.profile == Profile::Wii {
            dbat[8..].copy_from_slice(&self.cpu.spr[568..576]);
        }
        DbatKey {
            pr: self.cpu.msr & MSR_PR != 0,
            lce: self.cpu.spr[920] & HID2_LCE != 0,
            wpe: self.cpu.spr[920] & (1 << 30) != 0,
            wpar: self.cpu.spr[921],
            sbe: self.config.profile == Profile::Wii && self.cpu.spr[1011] & 0x0200_0000 != 0,
            dbat,
        }
    }

    /// Brings `dbat_read`, `dbat_write`, `dbat_cache`, `dbat_mem_mask` and `dbat_mmio_fast`
    /// in line with the current mapping. Only this function writes them, so `dbat_built`
    /// names exactly what they hold, and each spare holds exactly what a build of its inputs
    /// produces. Invalidation (`dbat_valid = false`) only forces the inputs to be read again.
    pub(crate) fn sync_dbat_table(&mut self) {
        let key = self.current_dbat_key();
        if self.dbat_valid && key == self.dbat_key {
            return;
        }
        self.tlb.clear_direct();
        let build = DbatBuild {
            key,
            mem1_len: self.mem1.len(),
            mem2_len: self.mem2.len(),
        };
        if self.dbat_built != Some(build) {
            if let Some(index) = self.dbat_spares.iter().position(|s| s.build == build) {
                let mut spare = self.dbat_spares.remove(index);
                self.exchange_dbat_spare(&mut spare);
                if let Some(previous) = self.dbat_built.replace(build) {
                    spare.build = previous;
                    self.dbat_spares.insert(0, spare);
                }
            } else {
                self.stash_dbat_build();
                self.build_dbat_table(build);
                self.dbat_built = Some(build);
            }
        }
        self.dbat_key = key;
        self.dbat_valid = true;
        self.update_fast_mem_mask();
    }

    /// Swaps the live tables and derived fields with a spare's. Translated code holds the
    /// address of `dbat_cache`, so that buffer stays in place and only its contents move.
    fn exchange_dbat_spare(&mut self, spare: &mut DbatSpare) {
        std::mem::swap(&mut self.dbat_read, &mut spare.read);
        std::mem::swap(&mut self.dbat_write, &mut spare.write);
        self.dbat_cache.swap_with_slice(&mut spare.cache[..]);
        std::mem::swap(&mut self.dbat_mem_mask, &mut spare.mem_mask);
        std::mem::swap(&mut self.dbat_mmio_fast, &mut spare.mmio_fast);
    }

    /// Keeps the live build as the most recent spare before the live tables are rebuilt,
    /// reusing the least recently used spare's buffers once all are taken.
    fn stash_dbat_build(&mut self) {
        let Some(previous) = self.dbat_built.take() else {
            return;
        };
        let mut spare = if self.dbat_spares.len() < DBAT_SPARES {
            // Address-translation tables count with the code tables in browser heap accounting.
            DbatSpare {
                build: previous,
                read: vec![u32::MAX; 32768]
                    .into_boxed_slice()
                    .try_into()
                    .expect("fixed-width slice"),
                write: vec![u32::MAX; 32768]
                    .into_boxed_slice()
                    .try_into()
                    .expect("fixed-width slice"),
                cache: vec![0; 32768]
                    .into_boxed_slice()
                    .try_into()
                    .expect("fixed-width slice"),
                mem_mask: 0,
                mmio_fast: false,
            }
        } else {
            self.dbat_spares.pop().expect("nonempty DBAT spare list")
        };
        self.exchange_dbat_spare(&mut spare);
        spare.build = previous;
        self.dbat_spares.insert(0, spare);
    }

    fn build_dbat_table(&mut self, build: DbatBuild) {
        let DbatBuild {
            key,
            mem1_len,
            mem2_len,
        } = build;
        self.dbat_read.fill(u32::MAX);
        self.dbat_write.fill(u32::MAX);
        self.dbat_cache.fill(CACHE_PROBE | CACHE_INVALIDATE);
        let valid = if key.pr { 1 } else { 2 };
        let count = if key.sbe { 8 } else { 4 };
        let mut fifo_fast = false;
        let mut mmio_fast = false;
        for pair in (0..count).rev() {
            let upper = key.dbat[pair * 2];
            if upper & valid == 0 {
                continue;
            }
            let length = (upper >> 2) & 0x7ff;
            if !(length + 1).is_power_of_two() {
                continue;
            }
            let offset_mask = (length << 17) | 0x1ffff;
            let lower = key.dbat[pair * 2 + 1];
            let pp = lower & 3;
            let start_page = ((upper & !offset_mask) >> 17) as usize;
            let phys_base = lower & !offset_mask;
            let ci = lower & 0x20 != 0;
            for i in 0..=(length as usize) {
                let page = start_page + i;
                let phys = phys_base | ((i as u32) << 17);
                if page == (0xcc00_8000u32 >> 17) as usize {
                    fifo_fast = pp == 2 && phys == 0x0c00_0000;
                    mmio_fast = pp != 0 && phys == 0x0c00_0000;
                }
                let in_mem1 = (phys as usize) + 0x20000 <= mem1_len;
                let in_mem2 =
                    phys >= 0x1000_0000 && ((phys - 0x1000_0000) as usize) + 0x20000 <= mem2_len;
                let ram = in_mem1 || in_mem2;
                self.dbat_cache[page] = (u8::from(ram && pp != 0) * CACHE_PROBE)
                    | (u8::from(pp == 2) * CACHE_INVALIDATE)
                    | (u8::from(ram && pp == 2 && lower & 0x60 == 0) * CACHE_ZERO);
                if pp == 0 || !ram {
                    self.dbat_read[page] = u32::MAX;
                    self.dbat_write[page] = u32::MAX;
                } else {
                    self.dbat_read[page] = phys;
                    let gather = key.wpe && ci && (key.wpar & !0x1ffff) == phys;
                    self.dbat_write[page] = if pp == 2 && !gather { phys } else { u32::MAX };
                }
            }
        }
        if key.lce {
            let locked_page = (0xe000_0000u32 >> 17) as usize;
            self.dbat_read[locked_page] = u32::MAX;
            self.dbat_write[locked_page] = u32::MAX;
            self.dbat_cache[locked_page] = 0;
        }
        let mem1_r = mem1_len == 0x0180_0000
            && (0..192).all(|i| {
                let p = (i as u32) << 17;
                self.dbat_read[0x4000 + i] == p && self.dbat_read[0x6000 + i] == p
            });
        let mem1_w = mem1_len == 0x0180_0000
            && (0..192).all(|i| {
                let p = (i as u32) << 17;
                self.dbat_write[0x4000 + i] == p && self.dbat_write[0x6000 + i] == p
            });
        let mem2_pages = MEM2_FAST_LEN >> 17;
        let mem2_r = mem2_len == 0x0400_0000
            && (0..mem2_pages).all(|i| {
                let p = 0x1000_0000 | ((i as u32) << 17);
                self.dbat_read[0x4800 + i] == p && self.dbat_read[0x6800 + i] == p
            });
        let mem2_w = mem2_len == 0x0400_0000
            && (0..mem2_pages).all(|i| {
                let p = 0x1000_0000 | ((i as u32) << 17);
                self.dbat_write[0x4800 + i] == p && self.dbat_write[0x6800 + i] == p
            });
        self.dbat_mem_mask = u8::from(mem1_r)
            | (u8::from(mem1_w) << 1)
            | (u8::from(mem2_r) << 2)
            | (u8::from(mem2_w) << 3)
            | (if fifo_fast { FIFO_MAPPED } else { 0 });
        self.dbat_mmio_fast = mmio_fast;
    }

    pub(crate) fn translate(
        &self,
        effective: u32,
        instruction: bool,
        store: bool,
    ) -> Result<(u32, u32)> {
        self.translate_through(effective, instruction, store, Self::page_translate)
    }

    /// `translate` for shortcuts that move memory without the access paths: a page-table
    /// translation succeeds only when the access would not change the PTE's R or C bit.
    pub(crate) fn translate_settled(
        &self,
        effective: u32,
        instruction: bool,
        store: bool,
    ) -> Result<(u32, u32)> {
        self.translate_through(effective, instruction, store, Self::page_translate_settled)
    }

    #[inline]
    fn translate_through(
        &self,
        effective: u32,
        instruction: bool,
        store: bool,
        page: impl Fn(&Self, u32, bool, bool) -> std::result::Result<(u32, u32), u32>,
    ) -> Result<(u32, u32)> {
        match Self::bat_translate(
            &self.cpu,
            self.config.profile,
            effective,
            instruction,
            store,
        ) {
            Some(result) => result,
            None => page(self, effective, instruction, store).map_err(|cause| {
                Fault::Storage {
                    address: effective,
                    cause: cause | if store { 0x0200_0000 } else { 0 },
                    instruction,
                }
                .into()
            }),
        }
    }

    /// Whether a BAT (or real mode) decides an access at `effective`.
    pub(crate) fn bat_covers(&self, effective: u32, instruction: bool) -> bool {
        Self::bat_translate(
            &self.cpu,
            self.config.profile,
            effective,
            instruction,
            false,
        )
        .is_some()
    }

    /// BAT translation only: an access no BAT covers raises the page-fault DSI or ISI. Used
    /// where only the CPU registers are at hand (diagnostics).
    pub(crate) fn translate_cpu(
        cpu: &Cpu,
        profile: Profile,
        effective: u32,
        instruction: bool,
        store: bool,
    ) -> Result<(u32, u32)> {
        Self::bat_translate(cpu, profile, effective, instruction, store).unwrap_or_else(|| {
            Err(Fault::Storage {
                address: effective,
                cause: crate::page_table::CAUSE_NO_TRANSLATION
                    | if store { 0x0200_0000 } else { 0 },
                instruction,
            }
            .into())
        })
    }

    /// Real mode and BAT translation. `None` when translation is on and no BAT covers the
    /// access, which then goes to the page table.
    fn bat_translate(
        cpu: &Cpu,
        profile: Profile,
        effective: u32,
        instruction: bool,
        store: bool,
    ) -> Option<Result<(u32, u32)>> {
        if cpu.msr & if instruction { MSR_IR } else { MSR_DR } == 0 {
            return Some(Ok((effective, 0)));
        }
        let failed = |bits: u32| Fault::Storage {
            address: effective,
            cause: bits | if store { 0x0200_0000 } else { 0 },
            instruction,
        };
        let valid = if cpu.msr & MSR_PR == 0 { 2 } else { 1 };
        let count = if profile == Profile::Wii && cpu.spr[1011] & 0x0200_0000 != 0 {
            8
        } else {
            4
        };
        for pair in 0..count {
            let index = bat_index(pair, instruction);
            let upper = cpu.spr[index];
            if upper & valid == 0 {
                continue;
            }
            let length = (upper >> 2) & 0x7ff;
            if !(length + 1).is_power_of_two() {
                continue;
            }
            let offset_mask = (length << 17) | 0x1ffff;
            let lower = cpu.spr[index + 1];
            if (effective ^ upper) & !offset_mask != 0 {
                continue;
            }
            let pp = lower & 3;
            if pp == 0 || store && pp != 2 {
                return Some(Err(failed(0x0800_0000).into()));
            }
            if instruction && lower & 8 != 0 {
                return Some(Err(failed(0x1000_0000).into()));
            }
            return Some(Ok((
                (lower & !offset_mask) | (effective & offset_mask),
                lower & 0x78,
            )));
        }
        None
    }

    #[inline]
    fn fast_ram_phys<const SIZE: usize>(&self, table: &[u32; 32768], address: u32) -> Option<u32> {
        if self.cpu.msr & MSR_DR != 0 {
            let base = table[(address >> 17) as usize];
            let page_off = address & 0x1ffff;
            if base == u32::MAX || (SIZE > 1 && page_off > (0x20000 - SIZE as u32)) {
                return None;
            }
            Some(base | page_off)
        } else if (address as usize).checked_add(SIZE)? <= self.mem1.len()
            || (address >= 0x1000_0000
                && ((address - 0x1000_0000) as usize).checked_add(SIZE)? <= self.mem2.len())
        {
            Some(address)
        } else {
            None
        }
    }

    #[inline]
    fn fast_ram_phys_dyn(&self, table: &[u32; 32768], address: u32, size: usize) -> Option<u32> {
        if self.cpu.msr & MSR_DR != 0 {
            let base = table[(address >> 17) as usize];
            let page_off = (address & 0x1ffff) as usize;
            if base == u32::MAX || page_off + size > 0x20000 {
                return None;
            }
            Some(base | page_off as u32)
        } else if (address as usize).checked_add(size)? <= self.mem1.len()
            || (address >= 0x1000_0000
                && ((address - 0x1000_0000) as usize).checked_add(size)? <= self.mem2.len())
        {
            Some(address)
        } else {
            None
        }
    }

    #[inline]
    fn locked_offset(&self, address: u32, size: usize) -> Option<usize> {
        if self.cpu.spr[920] & HID2_LCE != 0 {
            let off = address.wrapping_sub(0xe000_0000) as usize;
            if off
                .checked_add(size)
                .is_some_and(|end| end <= self.locked.len())
            {
                return Some(off);
            }
        }
        None
    }

    #[cold]
    #[inline(never)]
    fn compiled_locked_load<const SIZE: usize>(&self, address: u32) -> Option<u64> {
        let off = self.locked_offset(address, SIZE)?;
        Some(read_be::<SIZE>(self.locked.as_ref(), off))
    }

    #[cold]
    #[inline(never)]
    fn compiled_locked_store<const SIZE: usize>(&mut self, address: u32, value: u64) -> bool {
        let Some(off) = self.locked_offset(address, SIZE) else {
            return false;
        };
        write_be::<SIZE>(self.locked.as_mut(), off, value);
        if self.reservation.is_some() {
            self.clear_reservation(address, SIZE);
        }
        true
    }

    #[inline]
    pub(crate) fn update_fast_mem_mask(&mut self) {
        self.disarm_inline_gather();
        self.disarm_locked_stores();
        if self.cpu.msr & MSR_DR == 0 || !self.dbat_valid {
            self.set_fast_mem_mask(0);
            return;
        }
        let mut mask = self.dbat_mem_mask;
        if mask & 1 != 0 {
            mask |= CHECKED_READ1;
        }
        if mask & 4 != 0 {
            mask |= CHECKED_READ2;
        }
        #[cfg(test)]
        let pending = self.test_pending_copies;
        #[cfg(not(test))]
        let pending = false;
        if pending
            || self
                .render_output
                .as_deref()
                .is_some_and(crate::gfx::output::Output::has_pending_copies)
        {
            mask &= !(1 | 4);
        }
        if self.reservation.is_some() {
            mask &= !(2 | 8);
        }
        self.set_fast_mem_mask(mask);
    }

    /// Set the mask, and with it the view of guest memory that Play loads read: the one that
    /// shows RAM while both banks are directly mapped, else the one that shows none. A GameCube
    /// has no views.
    #[inline]
    pub(crate) fn set_fast_mem_mask(&mut self, mask: u8) {
        self.fast_mem_mask = mask;
        #[cfg(feature = "play-layout")]
        {
            let all = CHECKED_READ1 | CHECKED_READ2;
            self.play_state.load_view = self.load_views[usize::from(mask & all != all)];
        }
    }

    /// Attribute graphics FIFO traffic to the guest code that writes it (spec 05 §10.6.4).
    /// Exact results are unchanged. The first port store from each instruction address runs
    /// on the interpreter, which finds its function.
    pub fn enable_gx_coverage(&mut self) {
        self.gx_coverage = true;
        self.disarm_inline_gather();
        if let Some(hw) = &mut self.hardware {
            hw.enable_gx_coverage();
        }
    }

    #[inline(always)]
    pub fn region_mem_mask(&self) -> u8 {
        self.fast_mem_mask & !(FIFO_MAPPED | CHECKED_READ1 | CHECKED_READ2)
    }

    #[inline(never)]
    fn stamp_mem1<const SIZE: usize>(&mut self, off: usize) {
        if let Some(output) = &mut self.render_output {
            output.ram.stamp_mem1::<SIZE>(off);
            if output.may_have_copy_line(off as u32, SIZE) {
                self.materialize_copy_range(off as u32, SIZE, true);
            } else {
                output.disarm_stamped::<SIZE>(false, off);
            }
        }
    }

    #[inline(never)]
    fn stamp_mem2<const SIZE: usize>(&mut self, off: usize) {
        if let Some(output) = &mut self.render_output {
            output.ram.stamp_mem2::<SIZE>(off);
            let physical = 0x1000_0000 + off as u32;
            if output.may_have_copy_line(physical, SIZE) {
                self.materialize_copy_range(physical, SIZE, true);
            } else {
                output.disarm_stamped::<SIZE>(true, off);
            }
        }
    }

    #[inline]
    fn region_mmio_address(address: u32, size: usize) -> bool {
        matches!(size, 1 | 2 | 4) && (0xcc00_0000..=0xcc01_0000 - size as u32).contains(&address)
    }

    #[inline]
    fn region_mmio_mapped(&self) -> bool {
        self.dbat_mmio_fast
            && self.cpu.msr & MSR_DR != 0
            && self.dbat_valid
            && !self.report_samples()
            && !self.hardware_schedule_dirty
    }

    #[cold]
    #[inline(never)]
    fn fast_load_other<const SIZE: usize>(&self, address: u32) -> Option<u64> {
        if Self::region_mmio_address(address, SIZE)
            && self.region_mmio_mapped()
            && let Some(hw) = &self.hardware
        {
            return hw
                .fast_pure_mmio_read(address - 0xc000_0000, SIZE as u8, self.dsp_dirty.is_some())
                .map(u64::from);
        }
        self.compiled_ram_load::<SIZE>(address)
    }

    /// Retry a scalar load that missed the RAM and immutable MMIO paths. The boolean
    /// indicates that the completed load must exit the region at the following instruction.
    #[inline(never)]
    pub fn region_mmio_load(&mut self, address: u32, width: u8, time: u64) -> Option<(u32, bool)> {
        if !Self::region_mmio_address(address, usize::from(width)) || !self.region_mmio_mapped() {
            return None;
        }
        let address = address - 0xc000_0000;
        let hw = self.hardware.as_ref()?;
        if !crate::hw::Chipset::is_dsp_poll(address, width) {
            let value = hw.region_timed_read(address, width, time, self.config.core_hz)?;
            return Some((value, false));
        }
        let exit = hw.dsp_poll_step_due(time) && self.region_sync_dsp_poll(time);
        self.disarm_inline_gather();
        let value = self
            .hardware
            .as_mut()
            .expect("DSP poll checked for hardware")
            .read_compiled_dsp_poll(address, width);
        Some((value, exit))
    }

    #[inline]
    fn region_fifo_address(&self, address: u32, size: usize) -> bool {
        address.wrapping_sub(0xcc00_8000) <= 32 - size as u32
            && self.fast_mem_mask & FIFO_MAPPED != 0
            && !self.hardware_schedule_dirty
    }

    #[inline]
    fn region_fifo_port(&self, address: u32, size: usize) -> bool {
        self.region_fifo_address(address, size)
            && self
                .hardware
                .as_ref()
                .is_some_and(|hw| self.dsp_dirty.is_none() || !hw.fast_dsp_ready())
    }

    /// Let Play v2 code append a port store that does not complete a block in place, when
    /// every condition `store_region_memory` checks before its own append holds now: FIFO
    /// mapped, no pending schedule rebuild, hardware present, the DSP fast mode not waiting
    /// to launch, no coverage, and no reservation. Every place that can change one of them
    /// calls `disarm_inline_gather`; the next port store through the runtime arms it again.
    #[inline]
    pub(crate) fn arm_inline_gather(&mut self) {
        #[cfg(feature = "play-layout")]
        {
            let base = std::ptr::from_ref(self).addr();
            let addresses = (self.fast_mem_mask & FIFO_MAPPED != 0
                && !self.hardware_schedule_dirty
                && !self.gx_coverage
                && self.reservation.is_none())
            .then_some(())
            .and(self.hardware.as_ref())
            .filter(|hw| self.dsp_dirty.is_none() || !hw.fast_dsp_ready())
            .map(crate::hw::Chipset::inline_gather_addresses);
            match addresses {
                Some((gather, bytes)) => {
                    self.play_state.gather = (gather - base) as u64;
                    self.play_state.gather_bytes = (bytes - base) as u64;
                }
                None => self.play_state.gather = 0,
            }
        }
    }

    /// After an access by JIT code at `address`: if that was the locked cache, let code go
    /// there in place (`PlayState::locked_stores`), loads and stores of every kind, as long as
    /// no BAT maps RAM over it and no reservation is held.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[inline]
    pub(crate) fn arm_locked_cache(&mut self, address: u32) {
        #[cfg(feature = "play-layout")]
        if address.wrapping_sub(LOCKED_BASE) < 0x4000
            && self.reservation.is_none()
            && self.dbat_valid
            && self.psq_locked_unshadowed(false)
            && self.psq_locked_unshadowed(true)
        {
            self.play_state.locked_stores = crate::region_abi::address(self.locked.as_ptr());
        }
        #[cfg(not(feature = "play-layout"))]
        let _ = address;
    }

    /// Stop Play v2 code from storing integer lanes to the locked cache in place until such a
    /// store through the runtime has checked the conditions of `locked_psq_store` again:
    /// translation, HID2 and the BATs, and no reservation. Called where one of them changes.
    #[inline(always)]
    pub(crate) fn disarm_locked_stores(&mut self) {
        #[cfg(feature = "play-layout")]
        {
            self.play_state.locked_stores = 0;
        }
    }

    /// Stop Play v2 code from appending to the gather buffer in place until a port store
    /// through the runtime has checked the conditions again.
    ///
    /// Every hardware access comes here first, so this also stops Play v2 code from enabling
    /// interrupts in place until the next slice checks again (`Machine::play_mtmsr_due`).
    #[inline(always)]
    pub(crate) fn disarm_inline_gather(&mut self) {
        #[cfg(feature = "play-layout")]
        {
            self.play_state.gather = 0;
        }
        self.play_forget_mtmsr_due();
    }

    // Monomorphize these out-of-line entry points in the runtime crate, where the
    // FIFO append and RAM fallback are optimized together.
    region_store_width!(fast_store_byte, 1);
    region_store_width!(fast_store_half, 2);
    region_store_width!(fast_store_word, 4);
    region_store_width!(fast_store_double, 8);

    #[inline(always)]
    fn fast_store_other<const SIZE: usize>(
        &mut self,
        address: u32,
        value: u64,
        time: u64,
    ) -> RegionStore {
        match SIZE {
            1 => self.fast_store_byte(address, value, time),
            2 => self.fast_store_half(address, value, time),
            4 => self.fast_store_word(address, value, time),
            8 => self.fast_store_double(address, value, time),
            _ => self.store_region_memory::<SIZE>(address, value, time),
        }
    }

    #[inline]
    fn store_region_memory<const SIZE: usize>(
        &mut self,
        address: u32,
        value: u64,
        time: u64,
    ) -> RegionStore {
        if self.region_fifo_address(address, SIZE)
            && let Some(hw) = &mut self.hardware
            && (self.dsp_dirty.is_none() || !hw.fast_dsp_ready())
        {
            if self.gx_coverage {
                return self.covered_region_fifo_scalar::<SIZE>(address, value, time);
            }
            let appended = hw.try_fifo_append_scalar::<SIZE>(value);
            return self.finish_region_fifo_scalar::<SIZE>(address, value, time, appended);
        }
        self.store_region_ram::<SIZE>(address, value)
    }

    // Coverage needs to preserve the store arguments across a call. Leave that
    // bookkeeping out of the ordinary gather append.
    #[cold]
    #[inline(never)]
    fn covered_region_fifo_scalar<const SIZE: usize>(
        &mut self,
        address: u32,
        value: u64,
        time: u64,
    ) -> RegionStore {
        let hw = self
            .hardware
            .as_mut()
            .expect("FIFO port checked for hardware");
        if !hw.gx_region_store(self.region_store_pc, time, SIZE) {
            return RegionStore::Fallback;
        }
        let appended = hw.try_fifo_append_scalar::<SIZE>(value);
        self.finish_region_fifo_scalar::<SIZE>(address, value, time, appended)
    }

    #[inline(always)]
    fn finish_region_fifo_scalar<const SIZE: usize>(
        &mut self,
        address: u32,
        value: u64,
        time: u64,
        appended: bool,
    ) -> RegionStore {
        if !appended {
            return self.append_region_fifo_scalar_burst::<SIZE>(address, value, time);
        }
        if self.reservation.is_some() {
            return self.clear_region_fifo_reservation(address, SIZE);
        }
        self.arm_inline_gather();
        RegionStore::Continue
    }

    // Keep the bank translation and store slow path out of the gather append.
    #[cold]
    #[inline(never)]
    fn store_region_ram<const SIZE: usize>(&mut self, address: u32, value: u64) -> RegionStore {
        if self.compiled_ram_store::<SIZE>(address, value) {
            RegionStore::Continue
        } else {
            RegionStore::Fallback
        }
    }

    #[inline]
    fn append_region_fifo(&mut self, address: u32, bytes: &[u8], time: u64) -> RegionStore {
        let hw = self
            .hardware
            .as_mut()
            .expect("FIFO port checked for hardware");
        if self.gx_coverage && !hw.gx_region_store(self.region_store_pc, time, bytes.len()) {
            return RegionStore::Fallback;
        }
        if hw.try_fifo_append_no_burst(bytes) {
            if self.reservation.is_some() {
                return self.clear_region_fifo_reservation(address, bytes.len());
            }
            return RegionStore::Continue;
        }
        self.append_region_fifo_burst(address, bytes, time)
    }

    #[cold]
    #[inline(never)]
    fn clear_region_fifo_reservation(&mut self, address: u32, size: usize) -> RegionStore {
        self.clear_reservation(0x0c00_8000 | (address & 31), size);
        RegionStore::Continue
    }

    #[cold]
    #[inline(never)]
    fn append_region_fifo_scalar_burst<const SIZE: usize>(
        &mut self,
        address: u32,
        value: u64,
        time: u64,
    ) -> RegionStore {
        self.append_region_fifo_burst(address, &value.to_be_bytes()[8 - SIZE..], time)
    }

    #[cold]
    #[inline(never)]
    fn append_region_fifo_burst(&mut self, address: u32, bytes: &[u8], time: u64) -> RegionStore {
        let mask = self.fast_mem_mask;
        let changed = self.region_fifo_burst(bytes, time);
        if self.reservation.is_some() {
            self.clear_region_fifo_reservation(address, bytes.len());
        }
        if changed || self.fast_mem_mask != mask {
            RegionStore::FifoExit
        } else {
            self.arm_inline_gather();
            RegionStore::Continue
        }
    }

    /// Probe a data-cache address as dcbst/dcbf do (spec 01, cache instructions).
    #[inline]
    pub fn compiled_cache_probe(&self, address: u32) -> Result<()> {
        match self.location(Access { address, width: 1 }, false) {
            Ok(_)
            | Err(Error::Fault(Fault::Storage {
                cause: 0x4000_0000,
                instruction: false,
                ..
            })) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// The load a Play function makes in directly mapped RAM. Like the inline path it does not
    /// wait for display copies.
    #[inline(always)]
    pub(crate) fn view_ram_load(&self, address: u32, size: usize) -> Option<u64> {
        let folded = address & 0xbfff_ffff;
        let off = folded.wrapping_sub(0x8000_0000) as usize;
        if self.fast_mem_mask & CHECKED_READ1 != 0 && off <= 0x0180_0000 - size {
            return Some(read_be_dyn(&self.mem1, off, size));
        }
        let off = folded.wrapping_sub(0x9000_0000) as usize;
        if self.fast_mem_mask & CHECKED_READ2 != 0 && off <= MEM2_FAST_LEN - size {
            return Some(read_be_dyn(&self.mem2, off, size));
        }
        None
    }

    #[inline(always)]
    pub fn fast_load<const SIZE: usize>(&self, mem_mask: u8, address: u32) -> Option<u64> {
        let off = (address & 0xbfff_ffff).wrapping_sub(0x8000_0000) as usize;
        if (mem_mask & 1) != 0 && off <= 0x0180_0000 - SIZE {
            // SAFETY: The mapping bit and offset check cover SIZE bytes of MEM1.
            return Some(unsafe { read_be_unchecked::<SIZE>(self.mem1.as_ptr(), off) });
        }
        self.fast_load_other::<SIZE>(address)
    }

    #[inline(always)]
    pub fn fast_load_wii<const SIZE: usize>(&self, mem_mask: u8, address: u32) -> Option<u64> {
        let folded = address & 0xbfff_ffff;
        let off = folded.wrapping_sub(0x8000_0000) as usize;
        if (mem_mask & 1) != 0 && off <= 0x0180_0000 - SIZE {
            // SAFETY: The mapping bit and offset check cover SIZE bytes of MEM1.
            return Some(unsafe { read_be_unchecked::<SIZE>(self.mem1.as_ptr(), off) });
        }
        if (mem_mask & 4) != 0 {
            let off2 = folded.wrapping_sub(0x9000_0000) as usize;
            if off2 <= MEM2_FAST_LEN - SIZE {
                // SAFETY: Bit 4 guarantees the fast MEM2 span, checked above.
                return Some(unsafe { read_be_unchecked::<SIZE>(self.mem2.as_ptr(), off2) });
            }
        }
        self.fast_load_other::<SIZE>(address)
    }

    #[inline(always)]
    fn direct_store_mem1<const SIZE: usize>(&mut self, off: usize, value: u64) {
        // SAFETY: The callers bound off and SIZE to a valid MEM1 range, and SIZE
        // is a supported scalar width. The pointer is unique for this call.
        unsafe { write_be_unchecked::<SIZE>(self.mem1.as_mut_ptr(), off, value) };
        self.after_store_mem1::<SIZE>(off);
    }

    #[inline(always)]
    fn after_store_mem1<const SIZE: usize>(&mut self, off: usize) {
        self.mark_dsp_ram(off as u32, SIZE);
        if watched_scalar::<SIZE>(&self.watched1[..], off) {
            self.stamp_mem1::<SIZE>(off);
        }
    }

    #[inline(always)]
    fn direct_store_mem2<const SIZE: usize>(&mut self, off: usize, value: u64) {
        // SAFETY: The callers bound off and SIZE to a valid MEM2 range, and SIZE
        // is a supported scalar width. The pointer is unique for this call.
        unsafe { write_be_unchecked::<SIZE>(self.mem2.as_mut_ptr(), off, value) };
        self.after_store_mem2::<SIZE>(off);
    }

    #[inline(always)]
    fn after_store_mem2<const SIZE: usize>(&mut self, off: usize) {
        self.mark_dsp_ram(0x1000_0000 + off as u32, SIZE);
        if watched_scalar::<SIZE>(&self.watched2[..], off) {
            self.stamp_mem2::<SIZE>(off);
        }
    }

    /// The bookkeeping of a direct RAM store whose bytes the caller has already written
    /// (regions emitted as LLVM IR write the bytes inline).
    pub(crate) fn region_store_hooks(&mut self, off: usize, size: u32, mem2: bool) {
        match (mem2, size) {
            (false, 1) => self.after_store_mem1::<1>(off),
            (false, 2) => self.after_store_mem1::<2>(off),
            (false, 4) => self.after_store_mem1::<4>(off),
            (false, 32) => self.after_store_mem1::<32>(off),
            (false, _) => self.after_store_mem1::<8>(off),
            (true, 1) => self.after_store_mem2::<1>(off),
            (true, 2) => self.after_store_mem2::<2>(off),
            (true, 4) => self.after_store_mem2::<4>(off),
            (true, 32) => self.after_store_mem2::<32>(off),
            (true, _) => self.after_store_mem2::<8>(off),
        }
    }

    /// Store at the given instruction start cycle in a compiled region.
    #[inline(always)]
    pub fn fast_store<const SIZE: usize>(
        &mut self,
        mem_mask: u8,
        address: u32,
        value: u64,
        time: u64,
    ) -> RegionStore {
        let off = (address & 0xbfff_ffff).wrapping_sub(0x8000_0000) as usize;
        if (mem_mask & 2) != 0 && off <= 0x0180_0000 - SIZE {
            self.direct_store_mem1::<SIZE>(off, value);
            return RegionStore::Continue;
        }
        self.fast_store_other::<SIZE>(address, value, time)
    }

    /// Store at the given instruction start cycle with direct MEM2 access enabled.
    #[inline(always)]
    pub fn fast_store_wii<const SIZE: usize>(
        &mut self,
        mem_mask: u8,
        address: u32,
        value: u64,
        time: u64,
    ) -> RegionStore {
        let folded = address & 0xbfff_ffff;
        let off = folded.wrapping_sub(0x8000_0000) as usize;
        if (mem_mask & 2) != 0 && off <= 0x0180_0000 - SIZE {
            self.direct_store_mem1::<SIZE>(off, value);
            return RegionStore::Continue;
        }
        if (mem_mask & 8) != 0 {
            let off2 = folded.wrapping_sub(0x9000_0000) as usize;
            if off2 <= MEM2_FAST_LEN - SIZE {
                self.direct_store_mem2::<SIZE>(off2, value);
                return RegionStore::Continue;
            }
        }
        self.fast_store_other::<SIZE>(address, value, time)
    }

    #[inline]
    pub fn compiled_ram_load<const SIZE: usize>(&self, address: u32) -> Option<u64> {
        let Some(phys) = self.fast_ram_phys::<SIZE>(&self.dbat_read, address) else {
            return self.compiled_locked_load::<SIZE>(address);
        };
        if let Some(output) = &self.render_output
            && output.may_have_pending_copy_dyn(phys, SIZE)
        {
            return None;
        }
        let value = if phys < 0x1000_0000 {
            read_be::<SIZE>(&self.mem1, phys as usize)
        } else {
            read_be::<SIZE>(&self.mem2, (phys - 0x1000_0000) as usize)
        };
        Some(value)
    }

    /// The RAM address of a data access at `address` that no BAT covers and the page table
    /// maps to MEM1 or MEM2, within one 4 KiB page, after the access path's preparation (R,
    /// and C for a store, in the PTE). `None` for anything else, which the full access path
    /// takes, faults included; the preparation changes nothing for a fault, and a repeat of
    /// it for an access the full path then takes changes nothing either.
    #[cold]
    #[inline(never)]
    fn paged_ram_phys(&mut self, address: u32, size: usize, store: bool) -> Option<u32> {
        // Set only with data translation on and the BAT table current.
        if self.fast_mem_mask & CHECKED_READ1 != 0
            && let Some(offset) = self.tlb.direct_offset(address, size, store)
        {
            return Some(offset);
        }
        if self.cpu.msr & MSR_DR == 0
            || !self.page_table_active()
            || (address & 0xfff) as usize + size > 0x1000
            || self.bat_covers(address, false)
            || self.locked_offset(address, size).is_some()
        {
            return None;
        }
        self.page_touch(address, false, store);
        let (phys, _) = self.page_translate(address, false, store).ok()?;
        let in_ram = if phys < 0x1000_0000 {
            (phys as usize) < self.mem1.len()
        } else {
            true
        };
        if !in_ram || self.ram_backing(phys, size).is_none() {
            return None;
        }
        // Not a page near the write gather address: `gather_ram_store` may take stores there.
        // That address is part of the BAT table's key, so moving it empties these pages.
        let gathers = self.cpu.spr[920] & HID2_WPE != 0 && (phys ^ self.cpu.spr[921]) >> 17 == 0;
        if (phys | 0xfff) < self.mem1.len().min(0x0180_0000) as u32 && !gathers {
            self.tlb.set_direct(address, phys & !0xfff, store);
        }
        Some(phys)
    }

    /// Whether a store in the 32-byte block at `physical` may go to the write gather pipe
    /// instead of RAM, if its mapping is cache-inhibited (see `gather_ram_store`).
    fn gathers_ram(&self, physical: u32) -> bool {
        self.cpu.spr[920] & HID2_WPE != 0 && physical & !31 == self.cpu.spr[921] & !31
    }

    /// A load through the page table as `load` makes it, for RAM.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    fn paged_ram_load<const SIZE: usize>(&mut self, address: u32) -> Option<u64> {
        let phys = self.paged_ram_phys(address, SIZE, false)?;
        self.resolve_copies(phys, SIZE);
        Some(if phys < 0x1000_0000 {
            read_be::<SIZE>(&self.mem1, phys as usize)
        } else {
            read_be::<SIZE>(&self.mem2, (phys - 0x1000_0000) as usize)
        })
    }

    /// A load of a built region through the page table, for RAM in one page. `None` leaves the
    /// load to the evaluator and changes nothing, not even R in the PTE: the evaluator may
    /// take an interrupt first.
    #[cold]
    #[inline(never)]
    pub(crate) fn region_paged_load(&mut self, address: u32, size: usize) -> Option<u64> {
        if self.cpu.msr & MSR_DR == 0 || !self.page_table_active() {
            return None;
        }
        let direct = if self.fast_mem_mask & CHECKED_READ1 != 0 {
            self.tlb.direct_offset(address, size, false)
        } else {
            None
        };
        let phys = match direct {
            Some(offset) => offset,
            None => {
                let (phys, _) = self.page_translate(address, false, false).ok()?;
                self.ram_backing(phys, size)?;
                phys
            }
        };
        if let Some(output) = &self.render_output
            && output.may_have_pending_copy_dyn(phys, size)
        {
            return None;
        }
        // The same translation again, now with the preparation the access makes.
        if direct.is_none() && self.paged_ram_phys(address, size, false)? != phys {
            return None;
        }
        Some(if phys < 0x1000_0000 {
            read_be_dyn(&self.mem1, phys as usize, size)
        } else {
            read_be_dyn(&self.mem2, (phys - 0x1000_0000) as usize, size)
        })
    }

    /// A store through the page table as `store` makes it, for RAM.
    fn paged_ram_store<const SIZE: usize>(&mut self, address: u32, value: u64) -> bool {
        let Some(phys) = self.paged_ram_phys(address, SIZE, true) else {
            return false;
        };
        let bytes = &value.to_be_bytes()[8 - SIZE..];
        if self.gather_ram_store(address, phys, bytes) {
            return true;
        }
        if phys < 0x1000_0000 {
            self.mem1[phys as usize..phys as usize + SIZE].copy_from_slice(bytes);
        } else {
            let off = (phys - 0x1000_0000) as usize;
            self.mem2[off..off + SIZE].copy_from_slice(bytes);
        }
        self.mark_dsp_ram(phys, SIZE);
        self.record_ram_write(phys, SIZE);
        self.clear_reservation(phys, SIZE);
        true
    }

    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[inline]
    pub(crate) fn jit_ram_load<const SIZE: usize>(&mut self, address: u32) -> Option<u64> {
        if !self.dbat_valid {
            self.sync_dbat_table();
        }
        let Some(phys) = self.fast_ram_phys::<SIZE>(&self.dbat_read, address) else {
            return self
                .compiled_locked_load::<SIZE>(address)
                .or_else(|| self.paged_ram_load::<SIZE>(address));
        };
        self.resolve_copies(phys, SIZE);
        let value = if phys < 0x1000_0000 {
            read_be::<SIZE>(&self.mem1, phys as usize)
        } else {
            read_be::<SIZE>(&self.mem2, (phys - 0x1000_0000) as usize)
        };
        Some(value)
    }

    /// A store by JIT code to the graphics port at its start cycle `time`, under the conditions
    /// `store_region_memory` appends in. `None`, having done nothing, for any other.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[inline]
    fn jit_port_store<const SIZE: usize>(
        &mut self,
        address: u32,
        value: u64,
        time: u64,
    ) -> Option<RegionStore> {
        if !self.region_fifo_address(address, SIZE)
            || self.gx_coverage
            || self.reservation.is_some()
        {
            return None;
        }
        let dsp_waits = self.dsp_dirty.is_some();
        let hw = self.hardware.as_mut()?;
        if dsp_waits && hw.fast_dsp_ready() {
            return None;
        }
        let appended = hw.try_fifo_append_scalar::<SIZE>(value);
        if let Some(jit) = self.jit.as_deref_mut() {
            jit.stats.mem_store_port += 1;
        }
        Some(self.finish_region_fifo_scalar::<SIZE>(address, value, time, appended))
    }

    /// A store by JIT code to RAM or to the graphics port, where `time` is its start cycle.
    /// `Fallback` leaves it to the evaluator; after `FifoExit` the chain ends
    /// (`finish_jit_port_store`).
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[inline]
    pub(crate) fn jit_store<const SIZE: usize>(
        &mut self,
        address: u32,
        value: u64,
        time: u64,
    ) -> RegionStore {
        if let Some(result) = self.jit_port_store::<SIZE>(address, value, time) {
            result
        } else {
            self.store_region_ram::<SIZE>(address, value)
        }
    }

    /// A `psq_st` by JIT code, with FP and paired singles enabled, as `jit_store`. A pair joins
    /// the gather buffer in one piece.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn jit_psq_store(
        &mut self,
        address: u32,
        reg: usize,
        gqr: u8,
        single: bool,
        time: u64,
    ) -> RegionStore {
        if address.wrapping_sub(0xcc00_8000) < 32 {
            let control = self.cpu.spr[912 + gqr as usize];
            let kind = control & 7;
            let lanes = self.cpu.fpr[reg];
            let stored = if kind == 0 {
                if address & 3 != 0 {
                    return RegionStore::Fallback;
                }
                let first = u64::from(quantized_single(lanes[0]));
                if single {
                    self.jit_port_store::<4>(address, first, time)
                } else {
                    let second = u64::from(quantized_single(lanes[1]));
                    self.jit_port_store::<8>(address, first << 32 | second, time)
                }
            } else {
                let Some((width, min, max)) = quantized_integer(kind) else {
                    return RegionStore::Fallback;
                };
                let factor = quantization_factor(control, true);
                let lane = |bits| u64::from(quantize_integer(bits, factor, min, max));
                let first = lane(lanes[0]);
                match (width, single) {
                    (1, true) => self.jit_port_store::<1>(address, first, time),
                    (2, true) => self.jit_port_store::<2>(address, first, time),
                    (1, false) => {
                        let pair = first << 8 | lane(lanes[1]) & 0xff;
                        self.jit_port_store::<2>(address, pair, time)
                    }
                    _ => {
                        let pair = first << 16 | lane(lanes[1]) & 0xffff;
                        self.jit_port_store::<4>(address, pair, time)
                    }
                }
            };
            return stored.unwrap_or(RegionStore::Fallback);
        }
        if self.compiled_psq_store_checked(address, reg, gqr, single) {
            RegionStore::Continue
        } else {
            RegionStore::Fallback
        }
    }

    #[inline]
    pub fn compiled_ram_store<const SIZE: usize>(&mut self, address: u32, value: u64) -> bool {
        let Some(phys) = self.fast_ram_phys::<SIZE>(&self.dbat_write, address) else {
            return self.compiled_locked_store::<SIZE>(address, value)
                || self.paged_ram_store::<SIZE>(address, value);
        };
        if phys < 0x1000_0000 {
            self.direct_store_mem1::<SIZE>(phys as usize, value);
        } else {
            self.direct_store_mem2::<SIZE>((phys - 0x1000_0000) as usize, value);
        }
        if self.reservation.is_some() {
            self.clear_reservation(phys, SIZE);
        }
        true
    }

    #[inline]
    pub fn compiled_load<const SIZE: usize>(&mut self, address: u32) -> Result<u64> {
        if let Some(value) = self.compiled_ram_load::<SIZE>(address) {
            return Ok(value);
        }
        self.load(Access {
            address,
            width: SIZE as u8,
        })
    }

    #[inline]
    pub fn compiled_store<const SIZE: usize>(&mut self, address: u32, value: u64) -> Result<()> {
        if self.compiled_ram_store::<SIZE>(address, value) {
            return Ok(());
        }
        self.store(Store {
            access: Access {
                address,
                width: SIZE as u8,
            },
            value,
        })
    }

    pub fn skip_ram_poll<const SIZE: usize>(&mut self, deadline: u64, address: u32, loaded: u32) {
        if self.compiled_ram_load::<SIZE>(address) == Some(u64::from(loaded)) {
            self.skip_idle(deadline, 3);
        }
    }

    pub(crate) fn idle_poll_deadline(&self, address: u32, width: u8, time: u64) -> Option<u64> {
        if !matches!(width, 1 | 2 | 4) {
            return None;
        }
        let physical = match self.location(Access { address, width }, false).ok()? {
            Location::Bus(physical) => {
                return self.hardware.as_ref()?.poll_deadline(
                    physical,
                    width,
                    time,
                    self.config.core_hz,
                );
            }
            Location::Mem1(offset) => offset as u32,
            Location::Mem2(offset) => 0x1000_0000 + offset as u32,
            Location::Locked(_) | Location::Discontiguous(_) => return None,
        };
        if self
            .render_output
            .as_ref()
            .is_some_and(|output| output.may_have_pending_copy_dyn(physical, usize::from(width)))
        {
            return None;
        }
        Some(u64::MAX)
    }

    /// The value of a device register whose read has no effect, and the time before which only
    /// the CPU can change it (`period_idle`). The read is the one compiled code makes, through
    /// a shared reference.
    #[cfg_attr(not(feature = "play-layout"), allow(dead_code))]
    pub(crate) fn steady_device_load(&self, access: Access) -> Option<(u64, u64)> {
        let physical = access.address.wrapping_sub(0xc000_0000);
        if !crate::hw::Chipset::is_steady(physical, access.width) {
            return None;
        }
        let until = self.hardware.as_ref()?.steady_until()?;
        let value = match access.width {
            2 => self.fast_load_other::<2>(access.address),
            4 => self.fast_load_other::<4>(access.address),
            _ => None,
        }?;
        Some((value, until))
    }

    /// The physical address of RAM that a periodic-wait proof may read, or write when
    /// `store` is set, without any effect besides the bytes (`period_idle`): not a device,
    /// the locked cache, the write-gather address, a reserved granule or a pending copy.
    #[cfg_attr(not(feature = "play-layout"), allow(dead_code))]
    pub(crate) fn period_ram(&self, access: Access, store: bool) -> Option<u32> {
        let physical = match self.location(access, store).ok()? {
            Location::Mem1(offset) => offset as u32,
            Location::Mem2(offset) => 0x1000_0000 + offset as u32,
            _ => return None,
        };
        let width = usize::from(access.width);
        let mut reservation = self.reservation;
        clear_reservation(&mut reservation, physical, width);
        if store
            && (reservation != self.reservation
                || (self.cpu.spr[920] & (1 << 30) != 0 && self.cpu.spr[921] == physical))
            || self
                .render_output
                .as_ref()
                .is_some_and(|output| output.may_have_pending_copy_dyn(physical, width))
        {
            return None;
        }
        self.ram_backing(physical, width)?;
        Some(physical)
    }

    #[inline]
    fn multiple_ram_phys(&self, address: u32, size: usize, store: bool) -> Option<u32> {
        let mask = self.fast_mem_mask;
        let offset = (address & 0xbfff_ffff).wrapping_sub(0x8000_0000);
        let direct_mem1 = if store {
            mask & 2
        } else {
            mask & CHECKED_READ1
        };
        if direct_mem1 != 0 && offset as usize <= 0x0180_0000 - size {
            return Some(offset);
        }
        let table = if store {
            &self.dbat_write
        } else {
            &self.dbat_read
        };
        self.fast_ram_phys_dyn(table, address, size)
    }

    #[inline(never)]
    pub fn compiled_ram_load_multiple(&mut self, address: u32, start: usize) -> bool {
        if address & 3 != 0 || self.cpu.msr & 1 != 0 {
            return false;
        }
        let bytes = (32 - start) * 4;
        let Some(phys) = self.multiple_ram_phys(address, bytes, false) else {
            return false;
        };
        if let Some(output) = &self.render_output
            && output.may_have_pending_copy_dyn(phys, bytes)
        {
            return false;
        }
        let ram = if phys < 0x1000_0000 {
            &self.mem1[phys as usize..phys as usize + bytes]
        } else {
            let off = (phys - 0x1000_0000) as usize;
            &self.mem2[off..off + bytes]
        };
        for (word, register) in ram
            .as_chunks::<4>()
            .0
            .iter()
            .zip(&mut self.cpu.gpr[start..])
        {
            *register = u32::from_be_bytes(*word);
        }
        true
    }

    #[inline(never)]
    pub fn compiled_ram_store_multiple(&mut self, address: u32, start: usize) -> bool {
        if address & 3 != 0 || self.cpu.msr & 1 != 0 {
            return false;
        }
        let bytes = (32 - start) * 4;
        let Some(phys) = self.multiple_ram_phys(address, bytes, true) else {
            return false;
        };
        let ram = if phys < 0x1000_0000 {
            &mut self.mem1[phys as usize..phys as usize + bytes]
        } else {
            let off = (phys - 0x1000_0000) as usize;
            &mut self.mem2[off..off + bytes]
        };
        for (word, register) in ram
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(&self.cpu.gpr[start..])
        {
            *word = register.to_be_bytes();
        }
        self.mark_dsp_ram(phys, bytes);
        self.record_ram_write(phys, bytes);
        if self.reservation.is_some() {
            self.clear_reservation(phys, bytes);
        }
        true
    }

    // Validate the entire pair before touching either lane. The direct mask covers
    // both aliases of each RAM bank and excludes writes that can hit the gather pipe.
    #[inline]
    fn psq_ram_phys(&self, address: u32, size: usize, store: bool) -> Option<(u32, bool)> {
        let mask = self.fast_mem_mask >> u8::from(store);
        let folded = address & 0xbfff_ffff;
        let off = folded.wrapping_sub(0x8000_0000);
        if mask & 1 != 0 && off as usize <= 0x0180_0000 - size {
            return Some((off, true));
        }
        let off = folded.wrapping_sub(0x9000_0000);
        if mask & 4 != 0 && off as usize <= MEM2_FAST_LEN - size {
            return Some((0x1000_0000 + off, true));
        }
        if !self.dbat_valid && self.cpu.msr & MSR_DR != 0 {
            return None;
        }
        let table = if store {
            &self.dbat_write
        } else {
            &self.dbat_read
        };
        self.fast_ram_phys_dyn(table, address, size)
            .map(|phys| (phys, false))
    }

    /// Whether `psq_ram_phys` misses every address of the locked cache and `locked_offset`
    /// can take it, decided without the lookup: with translation on, the direct RAM masks
    /// never reach `0xe000_0000` (folded, it is `0xa000_0000`), and the BAT lookup misses
    /// exactly when the table is invalid or its locked-cache page is unmapped, which
    /// `sync_dbat_table` makes it whenever `HID2[LCE]` is set. With translation off this
    /// answers false and the caller takes its general path.
    #[inline(always)]
    fn psq_locked_unshadowed(&self, store: bool) -> bool {
        let table = if store {
            &self.dbat_write
        } else {
            &self.dbat_read
        };
        self.cpu.spr[920] & HID2_LCE != 0
            && self.cpu.msr & MSR_DR != 0
            && (!self.dbat_valid || table[LOCKED_PAGE] == u32::MAX)
    }

    /// A `psq_st` of integer lanes to the locked cache, where nearly all of them go: the
    /// path of `region_psq_store` and `compiled_psq_store_inner` there, without the BAT
    /// lookup. False, having done nothing, when it does not apply.
    #[inline(always)]
    fn locked_psq_store(&mut self, address: u32, reg: usize, control: u32, single: bool) -> bool {
        let kind = control & 7;
        if kind < 4 {
            return false;
        }
        let width = 1 + (kind & 1);
        let total = width << u32::from(!single);
        let off = address.wrapping_sub(LOCKED_BASE);
        if off > 0x4000 - total || self.reservation.is_some() || !self.psq_locked_unshadowed(true) {
            return false;
        }
        let lanes = self.cpu.fpr[reg];
        let off = off as usize;
        let dst = &mut self.locked[off..off + total as usize];
        match kind {
            4 => store_quantized_lanes::<1, 0, 255>(dst, lanes, control),
            5 => store_quantized_lanes::<2, 0, 65535>(dst, lanes, control),
            6 => store_quantized_lanes::<1, -128, 127>(dst, lanes, control),
            _ => store_quantized_lanes::<2, -32768, 32767>(dst, lanes, control),
        }
        true
    }

    #[inline(never)]
    pub fn compiled_psq_load(&mut self, address: u32, reg: usize, gqr: u8, single: bool) -> bool {
        self.cpu.msr & MSR_FP != 0
            && self.cpu.spr[920] & HID2_PSE != 0
            && self.compiled_psq_load_checked(address, reg, gqr, single)
    }

    #[inline(never)]
    pub fn compiled_psq_load_checked(
        &mut self,
        address: u32,
        reg: usize,
        gqr: u8,
        single: bool,
    ) -> bool {
        let control = self.cpu.spr[912 + gqr as usize] >> 16;
        let kind = control & 7;
        if kind == 0 {
            let total = if single { 4 } else { 8 };
            let span = if address & 3 != 0 {
                None
            } else if let Some(off) = self.psq_mem1(address, total, false) {
                Some((self.mem1.as_ptr(), off))
            } else {
                self.locked_pair(address, total, false)
                    .map(|off| (self.locked.as_ptr(), off))
            };
            if let Some((ram, off)) = span {
                // SAFETY: psq_mem1 or locked_pair validated all four or eight bytes.
                let (first, second) = unsafe {
                    if single {
                        (read_be_unchecked::<4>(ram, off) as u32, 0)
                    } else {
                        let pair = read_be_unchecked::<8>(ram, off);
                        ((pair >> 32) as u32, pair as u32)
                    }
                };
                self.cpu.fpr[reg] = [
                    widen_single(first),
                    if single {
                        1f64.to_bits()
                    } else {
                        widen_single(second)
                    },
                ];
                return true;
            }
        } else if kind >= 4 {
            let half = kind & 1 != 0;
            let width = if half { 2 } else { 1 };
            let total = if single { width } else { 2 * width };
            // Directly mapped MEM1, else the locked cache when no BAT RAM shadows it
            // (`compiled_psq_load_inner` reads it there after the same checks).
            let span = if let Some(off) = self.psq_mem1(address, total, false) {
                Some((self.mem1.as_ptr(), off))
            } else {
                self.locked_pair(address, total, false)
                    .map(|off| (self.locked.as_ptr(), off))
            };
            if let Some((ram, off)) = span {
                // SAFETY: One load covers the validated span. Normalize each lane
                // before sign extension, including the low lane of a pair.
                let (first, second, sign) = unsafe {
                    match (half, single) {
                        (false, true) => (read_be_unchecked::<1>(ram, off) as i32, 0, 0x80),
                        (true, true) => (read_be_unchecked::<2>(ram, off) as i32, 0, 0x8000),
                        (false, false) => {
                            let pair = read_be_unchecked::<2>(ram, off) as i32;
                            (pair >> 8, pair & 0xff, 0x80)
                        }
                        (true, false) => {
                            let pair = read_be_unchecked::<4>(ram, off) as u32;
                            ((pair >> 16) as i32, (pair & 0xffff) as i32, 0x8000)
                        }
                    }
                };
                let sign = if kind & 2 != 0 { sign } else { 0 };
                let factor = quantization_factor(control, false);
                let convert = |raw| (f64::from((raw ^ sign) - sign) * factor).to_bits();
                self.cpu.fpr[reg] = [
                    convert(first),
                    if single {
                        1f64.to_bits()
                    } else {
                        convert(second)
                    },
                ];
                return true;
            }
        }
        self.compiled_psq_load_inner(address, reg, gqr, single)
    }

    #[inline(always)]
    fn psq_store_ram_fast(&self, address: u32, size: usize) -> Option<(bool, usize)> {
        let folded = address & 0xbfff_ffff;
        let off = folded.wrapping_sub(0x8000_0000) as usize;
        let mask = self.fast_mem_mask;
        if off <= 0x0180_0000 - size {
            return (mask & 2 != 0).then_some((false, off));
        }
        let off2 = folded.wrapping_sub(0x9000_0000) as usize;
        if off2 <= MEM2_FAST_LEN - size {
            return (mask & 8 != 0).then_some((true, off2));
        }
        self.direct_page(address, size, true)
            .map(|off| (false, off))
    }

    #[inline]
    fn psq_mem1(&self, address: u32, size: usize, store: bool) -> Option<usize> {
        let off = (address & 0xbfff_ffff).wrapping_sub(0x8000_0000) as usize;
        if off > 0x0180_0000 - size {
            return self.direct_page(address, size, store);
        }
        let mask = self.fast_mem_mask;
        let direct = if store {
            mask & 2 != 0
        } else {
            mask & CHECKED_READ1 != 0 && self.no_copy_at(off, size)
        };
        direct.then_some(off)
    }

    /// Whether MEM1 holds the bytes at `off`, with no display copy still on its way there.
    #[inline(always)]
    fn no_copy_at(&self, off: usize, size: usize) -> bool {
        self.fast_mem_mask & 1 != 0
            || self
                .render_output
                .as_ref()
                .is_none_or(|out| !out.may_have_copy_line(off as u32, size))
    }

    /// The MEM1 offset of a built region's access to a page that the page table maps and an
    /// earlier access has prepared (`DirectPage`), as JIT code finds it. `None` also for what
    /// the longer paths must see: a load a display copy may still change, and a store while a
    /// reservation is held.
    #[inline(always)]
    pub(crate) fn direct_page(&self, address: u32, size: usize, store: bool) -> Option<usize> {
        // Set only with data translation on and the BAT table current.
        if self.fast_mem_mask & CHECKED_READ1 == 0 {
            return None;
        }
        let off = self.tlb.direct_offset(address, size, store)? as usize;
        let ready = if store {
            self.reservation.is_none()
        } else {
            self.no_copy_at(off, size)
        };
        ready.then_some(off)
    }

    /// A built region's scalar load through a `DirectPage`.
    #[inline(always)]
    pub(crate) fn direct_page_load<const SIZE: usize>(&self, address: u32) -> Option<u64> {
        let off = self.direct_page(address, SIZE, false)?;
        // SAFETY: a direct page lies in MEM1 and the access within the page.
        Some(unsafe { read_be_unchecked::<SIZE>(self.mem1.as_ptr(), off) })
    }

    /// A built region's scalar store through a `DirectPage`. False, having done nothing, when
    /// there is none.
    #[inline(always)]
    pub(crate) fn direct_page_store<const SIZE: usize>(
        &mut self,
        address: u32,
        value: u64,
    ) -> bool {
        let Some(off) = self.direct_page(address, SIZE, true) else {
            return false;
        };
        self.direct_store_mem1::<SIZE>(off, value);
        true
    }

    /// The locked cache offset of a paired access when no BAT maps RAM over it.
    #[inline(always)]
    fn locked_pair(&self, address: u32, total: usize, store: bool) -> Option<usize> {
        let off = address.wrapping_sub(LOCKED_BASE) as usize;
        (off <= 0x4000 - total && self.psq_locked_unshadowed(store)).then_some(off)
    }

    #[cold]
    #[inline(never)]
    fn compiled_psq_load_inner(&mut self, address: u32, reg: usize, gqr: u8, single: bool) -> bool {
        let control = self.cpu.spr[912 + gqr as usize] >> 16;
        let kind = control & 7;
        let width: usize = match kind {
            0 => 4,
            4 | 6 => 1,
            5 | 7 => 2,
            _ => return false,
        };
        if kind == 0 && address & 3 != 0 {
            return false;
        }
        let count = if single { 1 } else { 2 };
        let total = count * width;
        let ram = if let Some((phys, direct)) = self.psq_ram_phys(address, total, false) {
            if !direct
                && let Some(output) = &self.render_output
                && output.may_have_pending_copy_dyn(phys, total)
            {
                return false;
            }
            if phys < 0x1000_0000 {
                &self.mem1[phys as usize..phys as usize + total]
            } else {
                let off = (phys - 0x1000_0000) as usize;
                &self.mem2[off..off + total]
            }
        } else if let Some(off) = self.locked_offset(address, total) {
            &self.locked[off..off + total]
        } else if let Some(phys) = self.paged_ram_phys(address, total, false) {
            self.resolve_copies(phys, total);
            if phys < 0x1000_0000 {
                &self.mem1[phys as usize..phys as usize + total]
            } else {
                let off = (phys - 0x1000_0000) as usize;
                &self.mem2[off..off + total]
            }
        } else {
            return false;
        };
        let mut lanes = self.cpu.fpr[reg];
        if kind == 0 {
            lanes[0] = widen_single(u32::from_be_bytes([ram[0], ram[1], ram[2], ram[3]]));
            lanes[1] = if single {
                1f64.to_bits()
            } else {
                widen_single(u32::from_be_bytes([ram[4], ram[5], ram[6], ram[7]]))
            };
        } else {
            let factor = quantization_factor(control, false);
            for (lane, bits) in lanes.iter_mut().take(count).enumerate() {
                let raw = read_be_dyn(ram, lane * width, width);
                let f = match kind {
                    6 => raw as i8 as f64,
                    7 => raw as i16 as f64,
                    _ => raw as f64,
                };
                *bits = (f * factor).to_bits();
            }
            if single {
                lanes[1] = 1f64.to_bits();
            }
        }
        self.cpu.fpr[reg] = lanes;
        true
    }

    #[inline(never)]
    pub fn compiled_psq_store(&mut self, address: u32, reg: usize, gqr: u8, single: bool) -> bool {
        if self.cpu.msr & MSR_FP == 0 || self.cpu.spr[920] & HID2_PSE == 0 {
            return false;
        }
        self.compiled_psq_store_inner(address, reg, gqr, single, None) == RegionStore::Continue
    }

    #[inline(never)]
    pub fn compiled_psq_store_checked(
        &mut self,
        address: u32,
        reg: usize,
        gqr: u8,
        single: bool,
    ) -> bool {
        self.compiled_psq_store_inner(address, reg, gqr, single, None) == RegionStore::Continue
    }

    /// Store a quantized value after checking FP and paired-single availability.
    #[inline(never)]
    pub fn region_psq_store(
        &mut self,
        address: u32,
        reg: usize,
        gqr: u8,
        single: bool,
        time: u64,
    ) -> RegionStore {
        let control = self.cpu.spr[912 + gqr as usize];
        let kind = control & 7;
        // Fast path for float PSQ stores directly to mapped MEM1 or MEM2, avoiding
        // locked-cache, gather-pipe, and `region_psq_store_slow` dispatch.
        if kind == 0 {
            let total = if single { 4 } else { 8 };
            if address & 3 == 0
                && let Some((mem2, off)) = self.psq_store_ram_fast(address, total)
            {
                let lanes = self.cpu.fpr[reg];
                let first = u64::from(quantized_single(lanes[0]));
                if single {
                    if mem2 {
                        self.direct_store_mem2::<4>(off, first);
                    } else {
                        self.direct_store_mem1::<4>(off, first);
                    }
                } else {
                    let second = u64::from(quantized_single(lanes[1]));
                    let pair = (first << 32) | second;
                    if mem2 {
                        self.direct_store_mem2::<8>(off, pair);
                    } else {
                        self.direct_store_mem1::<8>(off, pair);
                    }
                }
                return RegionStore::Continue;
            }
            if address & 3 == 0
                && self.reservation.is_none()
                && let Some(off) = self.locked_pair(address, total, true)
            {
                let lanes = self.cpu.fpr[reg];
                let ram = self.locked.as_mut();
                let first = u64::from(quantized_single(lanes[0]));
                if single {
                    write_be::<4>(ram, off, first);
                } else {
                    let second = u64::from(quantized_single(lanes[1]));
                    write_be::<8>(ram, off, first << 32 | second);
                }
                return RegionStore::Continue;
            }
        } else if self.locked_psq_store(address, reg, control, single) {
            #[cfg(feature = "play-layout")]
            {
                self.play_state.locked_stores = crate::region_abi::address(self.locked.as_ptr());
            }
            return RegionStore::Continue;
        }
        if address.wrapping_sub(0xcc00_8000) < 32 && !self.gx_coverage && self.reservation.is_none()
        {
            if kind == 0 {
                let total = if single { 4 } else { 8 };
                if address & 3 == 0
                    && self.region_fifo_address(address, total)
                    && let Some(hw) = &mut self.hardware
                    && (self.dsp_dirty.is_none() || !hw.fast_dsp_ready())
                {
                    let lanes = self.cpu.fpr[reg];
                    let first = u64::from(quantized_single(lanes[0]));
                    if single {
                        let appended = hw.try_fifo_append_scalar::<4>(first);
                        return self.finish_region_fifo_scalar::<4>(address, first, time, appended);
                    }
                    let second = u64::from(quantized_single(lanes[1]));
                    let pair = (first << 32) | second;
                    let appended = hw.try_fifo_append_scalar::<8>(pair);
                    return self.finish_region_fifo_scalar::<8>(address, pair, time, appended);
                }
            } else if let Some((width, min, max)) = quantized_integer(kind) {
                let total = if single { width } else { width * 2 };
                if self.region_fifo_address(address, total)
                    && let Some(hw) = &mut self.hardware
                    && (self.dsp_dirty.is_none() || !hw.fast_dsp_ready())
                {
                    let lanes = self.cpu.fpr[reg];
                    let factor = quantization_factor(control, true);
                    let convert = |bits| u64::from(quantize_integer(bits, factor, min, max));
                    let first = convert(lanes[0]);
                    return match (width, single) {
                        (1, true) => {
                            let appended = hw.try_fifo_append_scalar::<1>(first);
                            self.finish_region_fifo_scalar::<1>(address, first, time, appended)
                        }
                        (2, true) => {
                            let appended = hw.try_fifo_append_scalar::<2>(first);
                            self.finish_region_fifo_scalar::<2>(address, first, time, appended)
                        }
                        (1, false) => {
                            let pair = (first << 8) | (convert(lanes[1]) & 255);
                            let appended = hw.try_fifo_append_scalar::<2>(pair);
                            self.finish_region_fifo_scalar::<2>(address, pair, time, appended)
                        }
                        _ => {
                            let pair = (first << 16) | (convert(lanes[1]) & 65535);
                            let appended = hw.try_fifo_append_scalar::<4>(pair);
                            self.finish_region_fifo_scalar::<4>(address, pair, time, appended)
                        }
                    };
                }
            }
        }
        if let Some((width, min, max)) = quantized_integer(kind) {
            let total = if single { width } else { width * 2 };
            // BAT RAM takes precedence. A checked locked-cache pair needs no RAM hooks.
            if let Some(off) = self.locked_offset(address, total)
                && self.reservation.is_none()
                && self.psq_ram_phys(address, total, true).is_none()
            {
                let lanes = self.cpu.fpr[reg];
                let factor = quantization_factor(control, true);
                let convert = |bits| u64::from(quantize_integer(bits, factor, min, max));
                let first = convert(lanes[0]);
                let ram = self.locked.as_mut();
                match (width, single) {
                    (1, true) => write_be::<1>(ram, off, first),
                    (2, true) => write_be::<2>(ram, off, first),
                    (1, false) => {
                        write_be::<2>(ram, off, first << 8 | (convert(lanes[1]) & 255));
                    }
                    _ => {
                        write_be::<4>(ram, off, first << 16 | (convert(lanes[1]) & 65535));
                    }
                }
                return RegionStore::Continue;
            }
        }
        self.region_psq_store_slow(address, reg, gqr, single, time)
    }

    #[inline(never)]
    fn region_psq_store_slow(
        &mut self,
        address: u32,
        reg: usize,
        gqr: u8,
        single: bool,
        time: u64,
    ) -> RegionStore {
        // Keep this check small. Integer lanes already use the direct BAT
        // mapping in the general transfer path.
        let total = if single { 4 } else { 8 };
        if self.cpu.spr[912 + gqr as usize] & 7 == 0
            && address & 3 == 0
            && let Some(off) = self.psq_mem1(address, total, true)
        {
            let lanes = self.cpu.fpr[reg];
            let first = u64::from(quantized_single(lanes[0]));
            if single {
                self.direct_store_mem1::<4>(off, first);
            } else {
                let second = u64::from(quantized_single(lanes[1]));
                self.direct_store_mem1::<8>(off, first << 32 | second);
            }
            return RegionStore::Continue;
        }
        self.compiled_psq_store_inner(address, reg, gqr, single, Some(time))
    }

    #[inline(always)]
    fn compiled_psq_store_inner(
        &mut self,
        address: u32,
        reg: usize,
        gqr: u8,
        single: bool,
        time: Option<u64>,
    ) -> RegionStore {
        let control = self.cpu.spr[912 + gqr as usize];
        let kind = control & 7;
        let (width, min, max) = if kind == 0 {
            (4, 0, 0)
        } else if let Some(properties) = quantized_integer(kind) {
            properties
        } else {
            return RegionStore::Fallback;
        };
        if kind == 0 && address & 3 != 0 {
            return RegionStore::Fallback;
        }
        let count = if single { 1 } else { 2 };
        let total = count * width;
        let lanes = self.cpu.fpr[reg];
        let mut fifo = [0; 8];
        let mut fifo_time = None;
        // Each RAM lane in the reference uses the mapping mask current at that store.
        let ram_allowed = self.reservation.is_none();
        let mapping = if ram_allowed {
            self.psq_ram_phys(address, total, true).or_else(|| {
                self.paged_ram_phys(address, total, true)
                    .filter(|&phys| !self.gathers_ram(phys))
                    .map(|phys| (phys, false))
            })
        } else {
            None
        };
        let ram = if let Some((phys, _)) = mapping {
            if phys < 0x1000_0000 {
                &mut self.mem1[phys as usize..phys as usize + total]
            } else {
                let off = (phys - 0x1000_0000) as usize;
                &mut self.mem2[off..off + total]
            }
        } else if ram_allowed && let Some(off) = self.locked_offset(address, total) {
            &mut self.locked[off..off + total]
        } else if let Some(time) = time
            && self.region_fifo_port(address, total)
        {
            fifo_time = Some(time);
            &mut fifo[..total]
        } else {
            return RegionStore::Fallback;
        };
        if kind == 0 {
            ram[0..4].copy_from_slice(&quantized_single(lanes[0]).to_be_bytes());
            if !single {
                ram[4..8].copy_from_slice(&quantized_single(lanes[1]).to_be_bytes());
            }
        } else {
            let factor = quantization_factor(control, true);
            for (lane, &bits) in lanes.iter().take(count).enumerate() {
                let value = quantize_integer(bits, factor, min, max);
                write_be_dyn(ram, lane * width, width, u64::from(value));
            }
        }
        if let Some(time) = fifo_time {
            let mut result = RegionStore::Continue;
            for (lane, bytes) in fifo[..total].chunks_exact(width).enumerate() {
                // Both lanes are checked before either writes. Process them at
                // the same cycle, with separate reservation checks in lane order.
                let appended =
                    self.append_region_fifo(address + (lane * width) as u32, bytes, time);
                if appended != RegionStore::Continue {
                    result = appended;
                }
            }
            return result;
        }
        if let Some((phys, _)) = mapping {
            self.mark_dsp_ram(phys, total);
            if let Some(output) = &mut self.render_output {
                // Track the writes in lane order, just like the reference scalar stores.
                let mut watched = false;
                for lane in 0..count {
                    watched |= output.ram.write(phys + (lane * width) as u32, width);
                }
                if watched && output.may_have_copy_line(phys, total) {
                    self.materialize_copy_range(phys, total, true);
                }
            }
        }
        RegionStore::Continue
    }

    fn location(&self, access: Access, store: bool) -> Result<Location> {
        let ea = access.address;
        let size = access.width as usize;
        if !matches!(size, 1 | 2 | 4 | 8) {
            return Err(Error::Fatal(format!(
                "invalid memory width {size} at {ea:#x}"
            )));
        }
        if self.dbat_valid {
            let table = if store {
                &self.dbat_write
            } else {
                &self.dbat_read
            };
            if let Some(phys) = self.fast_ram_phys_dyn(table, ea, size) {
                return Ok(if phys < 0x1000_0000 {
                    Location::Mem1(phys as usize)
                } else {
                    Location::Mem2((phys - 0x1000_0000) as usize)
                });
            }
        }
        let locked = ea.wrapping_sub(0xe000_0000) as usize;
        if self.cpu.spr[920] & HID2_LCE != 0
            && locked
                .checked_add(size)
                .is_some_and(|end| end <= self.locked.len())
        {
            return Ok(Location::Locked(locked));
        }
        let (physical, _) = self.translate(ea, false, store)?;
        let last = ea.wrapping_add(u32::from(access.width) - 1);
        if ea ^ last >= 0x20000 || last < ea || (ea ^ last >= 0x1000 && self.page_table_active()) {
            let (next, _) = self
                .translate(last, false, store)
                .map_err(|error| match error {
                    Error::Fault(Fault::Storage { cause, .. }) => Fault::Storage {
                        address: ea,
                        cause,
                        instruction: false,
                    }
                    .into(),
                    other => other,
                })?;
            if physical.checked_add(u32::from(access.width) - 1) != Some(next) {
                let mut bytes = [0; 8];
                for (offset, byte) in bytes.iter_mut().take(size).enumerate() {
                    let effective = ea.wrapping_add(offset as u32);
                    let (physical, _) = self.translate(effective, false, store)?;
                    if self.bus_contains(physical, physical) {
                        return Err(Fault::Alignment(ea).into());
                    }
                    *byte = physical;
                }
                for &physical in &bytes[..size] {
                    if self.ram_backing(physical, 1).is_none() {
                        return Err(self.unmapped(physical, ea));
                    }
                }
                return Ok(Location::Discontiguous(bytes));
            }
        }
        if (physical as usize) < self.mem1.len() && self.ram_backing(physical, size).is_some() {
            return Ok(Location::Mem1(physical as usize));
        }
        if physical >= 0x1000_0000 && self.ram_backing(physical, size).is_some() {
            return Ok(Location::Mem2((physical - 0x1000_0000) as usize));
        }
        let last = physical.saturating_add(u32::from(access.width) - 1);
        if self.bus_contains(physical, last) {
            return Ok(Location::Bus(physical));
        }
        if self.bus_contains(physical, physical) || self.bus_contains(last, last) {
            return Err(Fault::Alignment(ea).into());
        }
        Err(self.unmapped(physical, ea))
    }

    fn bus_contains(&self, first: u32, last: u32) -> bool {
        [
            crate::gfx::EFB..=crate::gfx::EFB_END,
            0x0c00_0000..=0x0c00_ffff,
            0x0d00_0000..=0x0d00_ffff,
            0x0d80_0000..=0x0d80_ffff,
        ]
        .iter()
        .take(if self.config.profile == Profile::Wii {
            4
        } else {
            2
        })
        .any(|window| window.contains(&first) && window.contains(&last))
    }

    pub(crate) fn unmapped(&self, physical: u32, effective: u32) -> Error {
        if self.cpu.msr & MSR_ME != 0 {
            Fault::MachineCheck(0).into()
        } else {
            Error::Fatal(format!(
                "unmapped physical address {physical:#010x} (effective {effective:#010x}) with MSR[ME] clear"
            ))
        }
    }

    /// `instruction_address` for a fetch that executes: a page-table translation enters the
    /// TLB and sets the PTE's R bit.
    #[inline]
    pub(crate) fn instruction_address_mut(&mut self, ea: u32) -> Result<u32> {
        if ea.is_multiple_of(4) {
            self.page_touch(ea, true, false);
        }
        self.instruction_address(ea)
    }

    #[inline]
    pub(crate) fn instruction_address(&self, ea: u32) -> Result<u32> {
        if !ea.is_multiple_of(4) {
            return Err(Fault::Alignment(ea).into());
        }
        self.translate(ea, true, false)
            .map(|(physical, _)| physical)
    }

    #[inline]
    pub(crate) fn fetch_word(&mut self, ea: u32, physical: u32) -> Result<u32> {
        let base = physical & !31;
        let idx = ((base >> 5) as usize) & crate::LINE_CACHE_MASK;
        if let Some(cached) = &self.line_cache[idx]
            && cached.line == base
        {
            return Ok(cached.words[((physical & 31) >> 2) as usize]);
        }
        let offset = (physical & 28) as usize;
        if let Some(line) = self.instructions.get(&base) {
            return Ok(u32::from_be_bytes(
                line[offset..offset + 4]
                    .try_into()
                    .expect("fixed-width slice"),
            ));
        }
        self.resolve_copies(base, 32);
        let line = self
            .ram_backing(base, 32)
            .ok_or_else(|| self.unmapped(physical, ea))?;
        let line: [u8; 32] = line.try_into().expect("fixed-width slice");
        let word = u32::from_be_bytes(
            line[offset..offset + 4]
                .try_into()
                .expect("fixed-width slice"),
        );
        self.instructions.insert(base, line);
        Ok(word)
    }

    pub(crate) fn fetch(&mut self, ea: u32) -> Result<(u32, u32)> {
        let physical = if self.ibat_valid
            && let Some(physical) = self.instruction_address_fast(ea)
        {
            physical
        } else {
            self.instruction_address_mut(ea)?
        };
        Ok((physical, self.fetch_word(ea, physical)?))
    }

    /// Drop the remembered instructions of the physical 32-byte `line` and all that was made
    /// from them.
    fn forget_code_line(&mut self, line: u32) {
        self.invalidate_visibility();
        if let Some(library) = &mut self.library {
            library.invalidate(Some(line));
        }
        self.bump_line_version(line);
        self.instructions.remove(&line);
        let idx = ((line >> 5) as usize) & crate::LINE_CACHE_MASK;
        if self.line_cache[idx]
            .as_ref()
            .is_some_and(|c| c.line == line)
        {
            self.line_cache[idx] = None;
        }
        if self.invalidate_code(line) {
            self.sync_call_table();
        }
        self.jit_invalidate_range(line, line.saturating_add(32));
        let forgotten = self.code.take_forgotten_misses();
        if !forgotten.is_empty() {
            for &physical in &forgotten {
                self.bump_line_version(physical);
            }
            self.jit_retire_bindable_at(&forgotten);
        }
    }

    /// Whether an `icbi` in the same page was the last instruction but a few that cannot write
    /// memory, so that `forget_changed_lines` would find what it found then. That is so in the
    /// loop that invalidates a range: `icbi`, one to three additions or comparisons, and the
    /// branch back to the `icbi`. A round of exactly its length ran nothing else, not even a
    /// handler; device writes come with hardware events, and those of the host forget the last
    /// `icbi`.
    fn no_write_since_last_icbi(&mut self, line: u32) -> bool {
        let (pc, page, time) = (self.cpu.pc, line >> 12, self.time);
        let last = self.code.last_icbi.take();
        let mut round = 0;
        if let Some(last) = last
            && last.pc == pc
            && time > last.time
            && time < last.due
        {
            let passed = time - last.time;
            if passed == last.round || self.is_icbi_loop(pc, passed) {
                round = passed;
            }
        }
        self.code.last_icbi = Some(crate::code::LastIcbi {
            pc,
            page,
            time,
            due: if self.hardware_schedule_dirty {
                time
            } else {
                self.hardware_due
            },
            round,
        });
        round != 0 && last.is_some_and(|last| last.page == page)
    }

    /// Whether the `icbi` at `pc` begins a loop of `cycles` that writes nothing.
    fn is_icbi_loop(&self, pc: u32, cycles: u64) -> bool {
        let cost = u64::from(self.config.cycles_per_instruction);
        let words = cycles.checked_div(cost).unwrap_or(0) as u32;
        if !(3..=5).contains(&words) || words as u64 * cost != cycles {
            return false;
        }
        let word = |at: u32| {
            let physical = self.instruction_address(pc + 4 * at).ok()?;
            self.visible_word(physical)
        };
        // Additions of a constant, comparisons, and additions of two registers.
        let harmless = |word: u32| {
            matches!(word >> 26, 10 | 11 | 14)
                || word >> 26 == 31 && matches!(word >> 1 & 0x3ff, 0 | 32 | 266)
        };
        let back = (4 * (words - 1)).wrapping_neg() & 0xfffc;
        (1..words - 1).all(|at| word(at).is_some_and(harmless))
            // A conditional branch, relative and without a link.
            && word(words - 1)
                .is_some_and(|word| word >> 26 == 16 && word & 0xffff == back)
    }

    /// After an `icbi` of `line`: drop the remembered lines near it that no longer match memory.
    /// Games load a module over an old one and invalidate only the lines they patch; on the
    /// console, whose cache is small, the rest of the old module was replaced long before (spec
    /// 01 section 7). Goes on from page to page as long as it finds changed lines.
    fn forget_changed_lines(&mut self, line: u32) {
        let page = line >> 12;
        if !self.forget_changed_lines_of(page) {
            return;
        }
        for up in [true, false] {
            let mut at = page;
            let mut unchanged = 0;
            while unchanged < UNCHANGED_PAGES {
                let next = if up {
                    at.checked_add(1)
                } else {
                    at.checked_sub(1)
                };
                let Some(next) =
                    next.filter(|&next| self.ram_backing(next << 12, 0x1000).is_some())
                else {
                    break;
                };
                at = next;
                if self.forget_changed_lines_of(at) {
                    unchanged = 0;
                } else {
                    unchanged += 1;
                }
            }
        }
    }

    /// Report the section bound at the changed `line`, which is about to lose its binding.
    #[cold]
    fn report_unbound(&mut self, line: u32) {
        let Some((region, offset)) = self.code.at(line).or_else(|| self.code.at(line + 28)) else {
            return;
        };
        let Some(new) = self.ram_backing(line, 32) else {
            return;
        };
        let words = |bytes: &[u8]| -> Vec<u32> {
            let words = bytes.as_chunks::<4>().0.iter();
            words.map(|&word| u32::from_be_bytes(word)).collect()
        };
        let changed = (line..)
            .step_by(4)
            .zip(words(&self.instructions[&line]).into_iter().zip(words(new)))
            .filter(|(_, (old, new))| old != new)
            .map(|(address, (old, new))| crate::report::ChangedWord { address, old, new })
            .collect();
        let at = if self.code.at(line).is_some() {
            line
        } else {
            line + 28
        };
        let section = crate::report::UnboundSection {
            cycle: self.time,
            pc: self.cpu.pc,
            module: region.module,
            section: region.section,
            start: at - offset,
            words: changed,
        };
        if let Some(report) = &mut self.report {
            report.record_unbound(section);
        }
    }

    /// Drop the remembered lines of the physical 4 KiB `page` that no longer match memory.
    /// Returns whether there were any.
    fn forget_changed_lines_of(&mut self, page: u32) -> bool {
        let start = page << 12;
        let mut changed = self
            .ram_backing(start, 0x1000)
            .map_or(0, |memory| self.instructions.changed(page, memory));
        let any = changed != 0;
        while changed != 0 {
            let line = start + 32 * changed.trailing_zeros();
            if self.report.is_some() {
                self.report_unbound(line);
            }
            self.forget_code_line(line);
            changed &= changed - 1;
        }
        any
    }

    pub(crate) fn invalidate_all(&mut self) {
        self.invalidate_visibility();
        self.bump_mapping_epoch();
        if let Some(library) = &mut self.library {
            library.invalidate(None);
        }
        self.instructions.clear();
        self.line_cache.fill(None);
        if self.code.clear() {
            self.sync_call_table();
        }
        self.jit_invalidate_all();
    }

    pub(crate) fn clear_reservation(&mut self, start: u32, size: usize) {
        let was_some = self.reservation.is_some();
        clear_reservation(&mut self.reservation, start, size);
        if was_some && self.reservation.is_none() {
            self.update_fast_mem_mask();
        }
    }

    fn unclaimed(&mut self, address: u32) {
        if let Some(report) = &mut self.report {
            report.record_unclaimed(address, self.cpu.pc);
        }
        if self.unclaimed.insert(address) {
            self.diagnostics
                .push(format!("unclaimed hardware register at {address:#010x}"));
        }
    }

    fn gather_ram_store(&mut self, effective: u32, physical: u32, bytes: &[u8]) -> bool {
        const CACHE_INHIBITED: u32 = 0x20;
        if (self.cpu.spr[920] & HID2_WPE) == 0
            || physical != self.cpu.spr[921]
            || !self
                .translate(effective, false, true)
                .is_ok_and(|(_, attributes)| attributes & CACHE_INHIBITED != 0)
        {
            return false;
        }
        if self
            .with_hardware(|hw, cx| hw.gather_ram(physical, bytes, cx))
            .is_none()
        {
            return false;
        }
        self.clear_reservation(physical, bytes.len());
        true
    }

    fn read_bus(&mut self, address: u32, width: u8) -> u32 {
        let hardware_read = {
            self.hardware_operation(self.time, |hw, cx| hw.read(address, width, cx))
                .map(|(read, changed)| {
                    if changed || self.hardware_schedule_dirty {
                        self.start_fast_dsp();
                        self.refresh_hardware_schedule();
                    }
                    read
                })
        };
        let read = hardware_read
            .filter(|read| *read != BusRead::Unclaimed)
            .unwrap_or_else(|| self.bus.read(address, width));
        match read {
            BusRead::Value(value) => {
                let value = match width {
                    1 => value & 0xff,
                    2 => value & 0xffff,
                    _ => value,
                };
                if let Some(report) = &mut self.report {
                    report.record_device_read(address, self.time, self.cpu.pc, value);
                }
                value
            }
            BusRead::Unclaimed => {
                self.unclaimed(address);
                0
            }
        }
    }

    fn write_bus(&mut self, address: u32, width: u8, value: u32) {
        let value = match width {
            1 => value & 0xff,
            2 => value & 0xffff,
            _ => value,
        };
        let write = self
            .with_hardware(|hw, cx| hw.write(address, width, value, cx))
            .filter(|write| *write != BusWrite::Unclaimed)
            .unwrap_or_else(|| self.bus.write(address, width, value));
        match write {
            BusWrite::Unclaimed => self.unclaimed(address),
            BusWrite::Handled => {}
            BusWrite::Read(request) => self.set_stop(Stop::Waiting(request)),
            BusWrite::Halt(code) => self.set_stop(Stop::Halted(code)),
            BusWrite::Interrupt(asserted) => {
                self.external = asserted;
                self.reclamp_dsp();
            }
        }
    }
}

/// How many pages in a row without a changed line end the search of `forget_changed_lines`.
const UNCHANGED_PAGES: u32 = 4;

pub(crate) fn clear_reservation(reservation: &mut Option<u32>, start: u32, size: usize) {
    if size != 0
        && reservation.is_some_and(|r| {
            u64::from(start) < u64::from(r) + 32 && u64::from(r) < u64::from(start) + size as u64
        })
    {
        *reservation = None;
    }
}

fn bat_index(index: usize, instruction: bool) -> usize {
    528 + (index / 4) * 32 + (index % 4) * 2 + if instruction { 0 } else { 8 }
}

impl State for Machine {
    fn check_cache_store_translation(&self, address: u32) -> Result<()> {
        if self.locked_offset(address, 1).is_some() {
            return Ok(());
        }
        // dcbi checks write permission, but discards the cache line without a backing-memory access.
        self.translate(address, false, true).map(|_| ())
    }

    fn check_cache_zero(&self, address: u32) -> Result<()> {
        let target = self.location(Access { address, width: 1 }, true)?;
        if matches!(target, Location::Locked(_)) {
            return Ok(());
        }
        let (_, attributes) = self.translate(address, false, true)?;
        if attributes & 0x60 != 0 || matches!(target, Location::Bus(_)) {
            return Err(Fault::Alignment(address).into());
        }
        Ok(())
    }

    fn cpu(&mut self) -> &mut Cpu {
        &mut self.cpu
    }

    fn load(&mut self, access: Access) -> Result<u64> {
        let width = access.width as usize;
        let mask = self.fast_mem_mask;
        if mask & (CHECKED_READ1 | CHECKED_READ2) != 0 && matches!(width, 1 | 2 | 4 | 8) {
            let folded = access.address & 0xbfff_ffff;
            if mask & CHECKED_READ1 != 0 {
                let off = folded.wrapping_sub(0x8000_0000) as usize;
                if off <= 0x0180_0000 - width {
                    if mask & 1 == 0 {
                        self.resolve_copies(off as u32, width);
                    }
                    let ptr = self.mem1.as_ptr();
                    // SAFETY: The bank check covers the full scalar, and
                    // the outer width check limits the last arm to eight bytes.
                    return Ok(unsafe {
                        match width {
                            4 => read_be_unchecked::<4>(ptr, off),
                            1 => read_be_unchecked::<1>(ptr, off),
                            2 => read_be_unchecked::<2>(ptr, off),
                            _ => read_be_unchecked::<8>(ptr, off),
                        }
                    });
                }
            }
            if (mask & 4) != 0 {
                let off2 = folded.wrapping_sub(0x9000_0000) as usize;
                if off2 <= MEM2_FAST_LEN - width {
                    let ptr = self.mem2.as_ptr();
                    // SAFETY: The bank check covers the full scalar, and
                    // the outer width check limits the last arm to eight bytes.
                    return Ok(unsafe {
                        match width {
                            4 => read_be_unchecked::<4>(ptr, off2),
                            1 => read_be_unchecked::<1>(ptr, off2),
                            2 => read_be_unchecked::<2>(ptr, off2),
                            _ => read_be_unchecked::<8>(ptr, off2),
                        }
                    });
                }
            }
        }
        if matches!(width, 1 | 2 | 4 | 8)
            && self.dbat_valid
            && let Some(phys) = self.fast_ram_phys_dyn(&self.dbat_read, access.address, width)
        {
            self.resolve_copies(phys, width);
            return Ok(if phys < 0x1000_0000 {
                read_be_dyn(&self.mem1, phys as usize, width)
            } else {
                read_be_dyn(&self.mem2, (phys - 0x1000_0000) as usize, width)
            });
        }
        self.page_touch_span(access.address, u32::from(access.width), false);
        match self.location(access, false)? {
            Location::Mem1(i) => {
                self.resolve_copies(i as u32, width);
                Ok(read_be_dyn(&self.mem1, i, width))
            }
            Location::Mem2(i) => {
                self.resolve_copies(0x1000_0000 + i as u32, width);
                Ok(read_be_dyn(&self.mem2, i, width))
            }
            Location::Locked(i) => Ok(read_be_dyn(self.locked.as_ref(), i, width)),
            Location::Discontiguous(addresses) => {
                for &address in &addresses[..width] {
                    self.resolve_copies(address, 1);
                }
                Ok(addresses[..width].iter().fold(0, |value, &address| {
                    (value << 8)
                        | u64::from(self.ram_backing(address, 1).expect("validated RAM span")[0])
                }))
            }
            Location::Bus(address)
                if width == 8 && self.hardware.is_some() && crate::hw::fifo_port(address) =>
            {
                Ok(u64::from(self.read_bus(address, 8)))
            }
            Location::Bus(address) if width == 8 => {
                let high = self.read_bus(address, 4);
                let low = self.read_bus(address + 4, 4);
                Ok(u64::from(high) << 32 | u64::from(low))
            }
            Location::Bus(address) => Ok(u64::from(self.read_bus(address, access.width))),
        }
    }

    fn store(&mut self, store: Store) -> Result<()> {
        let width = store.access.width as usize;
        let mask = self.fast_mem_mask;
        if mask & (2 | 8) != 0 && matches!(width, 1 | 2 | 4 | 8) {
            let folded = store.access.address & 0xbfff_ffff;
            if (mask & 2) != 0 {
                let off = folded.wrapping_sub(0x8000_0000) as usize;
                if off <= 0x0180_0000 - width {
                    match width {
                        4 => self.direct_store_mem1::<4>(off, store.value),
                        1 => self.direct_store_mem1::<1>(off, store.value),
                        2 => self.direct_store_mem1::<2>(off, store.value),
                        _ => self.direct_store_mem1::<8>(off, store.value),
                    }
                    return Ok(());
                }
            }
            if (mask & 8) != 0 {
                let off2 = folded.wrapping_sub(0x9000_0000) as usize;
                if off2 <= MEM2_FAST_LEN - width {
                    match width {
                        4 => self.direct_store_mem2::<4>(off2, store.value),
                        1 => self.direct_store_mem2::<1>(off2, store.value),
                        2 => self.direct_store_mem2::<2>(off2, store.value),
                        _ => self.direct_store_mem2::<8>(off2, store.value),
                    }
                    return Ok(());
                }
            }
        }
        if matches!(width, 1 | 2 | 4 | 8)
            && self.dbat_valid
            && let Some(phys) =
                self.fast_ram_phys_dyn(&self.dbat_write, store.access.address, width)
        {
            if phys < 0x1000_0000 {
                write_be_dyn(&mut self.mem1, phys as usize, width, store.value);
            } else {
                write_be_dyn(
                    &mut self.mem2,
                    (phys - 0x1000_0000) as usize,
                    width,
                    store.value,
                );
            }
            self.mark_dsp_ram(phys, width);
            self.record_ram_write(phys, width);
            if self.reservation.is_some() {
                self.clear_reservation(phys, width);
            }
            return Ok(());
        }
        let bytes = &store.value.to_be_bytes()[8 - width..];
        self.page_touch_span(store.access.address, u32::from(store.access.width), true);
        match self.location(store.access, true)? {
            Location::Mem1(i) => {
                if self.gather_ram_store(store.access.address, i as u32, bytes) {
                    return Ok(());
                }
                self.mem1[i..i + width].copy_from_slice(bytes);
                self.mark_dsp_ram(i as u32, width);
                self.record_ram_write(i as u32, width);
                self.clear_reservation(i as u32, width);
            }
            Location::Mem2(i) => {
                if self.gather_ram_store(store.access.address, i as u32 + 0x1000_0000, bytes) {
                    return Ok(());
                }
                self.mem2[i..i + width].copy_from_slice(bytes);
                self.mark_dsp_ram(i as u32 + 0x1000_0000, width);
                self.record_ram_write(i as u32 + 0x1000_0000, width);
                self.clear_reservation(i as u32 + 0x1000_0000, width);
            }
            Location::Locked(i) => {
                self.locked[i..i + width].copy_from_slice(bytes);
                self.clear_reservation(i as u32 + 0xe000_0000, width);
            }
            Location::Discontiguous(addresses) => {
                for (&address, byte) in addresses.iter().zip(bytes) {
                    let memory = if address < 0x1000_0000 {
                        &mut self.mem1
                    } else {
                        &mut self.mem2
                    };
                    memory[(address & 0x0fff_ffff) as usize] = *byte;
                    self.mark_dsp_ram(address, 1);
                    self.record_ram_write(address, 1);
                    self.clear_reservation(address, 1);
                }
            }
            Location::Bus(address) => {
                if width == 8 && self.hardware.is_some() && crate::hw::fifo_port(address) {
                    self.with_hardware(|hw, cx| hw.fifo_append(bytes, cx));
                } else if width == 8 {
                    self.write_bus(address, 4, (store.value >> 32) as u32);
                    self.write_bus(address + 4, 4, store.value as u32);
                } else {
                    self.write_bus(address, store.access.width, store.value as u32);
                }
                self.clear_reservation(address, width);
            }
        }
        Ok(())
    }

    fn check(&mut self, access: Access, write: bool) -> Result<()> {
        self.page_touch_span(access.address, u32::from(access.width), write);
        self.location(access, write)?;
        Ok(())
    }

    fn reserve(&mut self, address: u32) -> Result<()> {
        self.page_touch(address, false, false);
        let physical = match self.location(Access { address, width: 4 }, false)? {
            Location::Mem1(i) => i as u32,
            Location::Mem2(i) => 0x1000_0000 + i as u32,
            Location::Locked(i) => 0xe000_0000 + i as u32,
            Location::Bus(address) => address,
            Location::Discontiguous(_) => return Err(Fault::Alignment(address).into()),
        };
        self.disarm_inline_gather();
        self.disarm_locked_stores();
        self.reservation = Some(physical & !31);
        self.fast_mem_mask &= !(2 | 8);
        Ok(())
    }

    fn conditional_store(&mut self, store: Store) -> Result<bool> {
        self.page_touch(store.access.address, false, true);
        let physical = match self.location(store.access, true)? {
            Location::Mem1(i) => i as u32,
            Location::Mem2(i) => 0x1000_0000 + i as u32,
            Location::Locked(i) => 0xe000_0000 + i as u32,
            Location::Bus(address) => address,
            Location::Discontiguous(_) => return Err(Fault::Alignment(store.access.address).into()),
        };
        let matched = self.reservation.take() == Some(physical & !31);
        self.update_fast_mem_mask();
        if matched {
            self.store(store)?;
        }
        Ok(matched)
    }

    fn read_spr(&mut self, register: u16) -> Result<u32> {
        if matches!(register, 22 | 268 | 269) {
            self.sync_clock();
        }
        self.read_register(register)
    }
    fn write_spr(&mut self, register: u16, value: u32) -> Result<()> {
        if matches!(register, 22 | 284 | 285) {
            self.sync_clock();
        }
        self.write_register(register, value)
    }

    fn translation_changed(&mut self) {
        self.flush_page_translations();
    }

    fn invalidate(&mut self, address: u32) -> Result<()> {
        self.location(Access { address, width: 1 }, false)?;
        let (physical, _) = self.translate(address, false, false)?;
        let line = physical & !31;
        self.forget_code_line(line);
        let quiet = self.no_write_since_last_icbi(line);
        if !quiet {
            self.forget_changed_lines(line);
        }
        Ok(())
    }
}

impl Machine {
    /// Within this chunk the set of matching BATs cannot change, including
    /// cases where an earlier BAT takes priority over a wider one.
    fn library_mapping_chunk(&self, at: u32, end: u32) -> u32 {
        let mut size = end - at;
        let paged = self.page_table_active();
        if self.cpu.msr & MSR_DR == 0 || (!paged && size <= 0x20000 - (at & 0x1ffff)) {
            return size;
        }
        let valid = if self.cpu.msr & MSR_PR == 0 { 2 } else { 1 };
        let count = if self.config.profile == Profile::Wii && self.cpu.spr[1011] & 0x0200_0000 != 0
        {
            8
        } else {
            4
        };
        let mut covered = false;
        for pair in 0..count {
            let upper = self.cpu.spr[bat_index(pair, false)];
            let pages = ((upper >> 2) & 0x7ff) + 1;
            if upper & valid == 0 || !pages.is_power_of_two() {
                continue;
            }
            let bytes = pages << 17;
            let base = upper & !(bytes - 1);
            if let Some(distance) = base.checked_sub(at).filter(|&distance| distance != 0) {
                size = size.min(distance);
            } else if at - base < bytes {
                covered = true;
                size = size.min(bytes - (at - base));
            }
        }
        if paged && !covered {
            // The page table maps 4 KiB pages.
            size = size.min(0x1000 - (at & 0xfff));
        }
        size
    }

    fn library_locked_intersects(&self, start: u32, end: u32) -> bool {
        const BASE: u32 = 0xe000_0000;
        self.cpu.spr[920] & HID2_LCE != 0 && end > BASE && start < BASE + self.locked.len() as u32
    }

    pub(crate) fn library_span(
        &self,
        context: &mut Vec<(u32, u32, u32)>,
        effective: u32,
        size: u32,
        store: bool,
    ) -> std::result::Result<u32, crate::library::Reason> {
        use crate::library::Reason;
        let physical = self.library_ram_span(context, effective, size, store)?;
        if self
            .render_output
            .as_ref()
            .is_some_and(|o| o.copy_span_may_overlap(physical, size as usize))
        {
            return Err(Reason::PendingCopy);
        }
        Ok(physical)
    }

    /// `library_span` without its pending-copy test.
    pub(crate) fn library_ram_span(
        &self,
        context: &mut Vec<(u32, u32, u32)>,
        effective: u32,
        size: u32,
        store: bool,
    ) -> std::result::Result<u32, crate::library::Reason> {
        use crate::library::Reason;
        let end = effective.checked_add(size).ok_or(Reason::Access)?;
        if size == 0 || self.library_locked_intersects(effective, end) {
            return Err(Reason::Access);
        }
        let mut at = effective;
        let mut first = None;
        while at < end {
            let step = self.library_mapping_chunk(at, end);
            let (physical, attributes) = self
                .translate_settled(at, false, store)
                .map_err(|_| Reason::Access)?;
            // The write gather pipe is a separate location for stores.
            if store
                && self.cpu.spr[920] & (1 << 30) != 0
                && attributes & 0x20 != 0
                && self.cpu.spr[921].wrapping_sub(physical) < step
            {
                return Err(Reason::Access);
            }
            let base = *first.get_or_insert(physical);
            if base.checked_add(at - effective) != Some(physical) {
                return Err(Reason::Access);
            }
            let key = (
                at.wrapping_sub(physical),
                u32::from(physical >= 0x1000_0000),
                attributes,
            );
            if context.last() != Some(&key) {
                context.push(key);
            }
            at += step;
        }
        let physical = first.ok_or(Reason::Access)?;
        self.ram_backing(physical, size as usize)
            .ok_or(Reason::Access)?;
        Ok(physical)
    }

    fn library_ram_written(&mut self, physical: u32, size: usize) {
        self.mark_dsp_ram(physical, size);
        if let Some(output) = &mut self.render_output {
            output.ram.write(physical, size);
        }
        self.clear_reservation(physical, size);
    }

    pub(crate) fn library_fill(&mut self, physical: u32, size: u32, byte: u8) {
        let (memory, start) = if physical < 0x1000_0000 {
            (&mut self.mem1, physical as usize)
        } else {
            (&mut self.mem2, (physical - 0x1000_0000) as usize)
        };
        memory[start..start + size as usize].fill(byte);
        self.library_ram_written(physical, size as usize);
    }

    pub(crate) fn library_copy(&mut self, source: u32, destination: u32, size: u32) {
        let size = size as usize;
        let mem2_start = 0x1000_0000;
        match (source < mem2_start, destination < mem2_start) {
            (true, true) => self.mem1.copy_within(
                source as usize..source as usize + size,
                destination as usize,
            ),
            (false, false) => {
                let source = (source - mem2_start) as usize;
                self.mem2
                    .copy_within(source..source + size, (destination - mem2_start) as usize);
            }
            (true, false) => {
                let dest = (destination - mem2_start) as usize;
                self.mem2[dest..dest + size]
                    .copy_from_slice(&self.mem1[source as usize..source as usize + size]);
            }
            (false, true) => {
                let source = (source - mem2_start) as usize;
                self.mem1[destination as usize..destination as usize + size]
                    .copy_from_slice(&self.mem2[source..source + size]);
            }
        }
        self.library_ram_written(destination, size);
    }
}

impl Machine {
    /// Spec 05b §2.1: the stores of a byte-copy loop over `size` bytes of RAM from the
    /// physically contiguous `source` to `destination`, laid out so that the loop never reads
    /// a byte it has already written. The bytes are those of an overlap-safe copy of the
    /// original source, and the other store
    /// effects end as the loop's byte stores, in store order (`descending` for a loop that
    /// walks down), leave them: DSP marks, watched-block stamps and disarms, and the
    /// reservation. Neither span overlaps a pending copy.
    pub(crate) fn copy_loop_store(
        &mut self,
        source: u32,
        destination: u32,
        size: u32,
        descending: bool,
    ) {
        let size = size as usize;
        let mem2_start = 0x1000_0000;
        match (source < mem2_start, destination < mem2_start) {
            (true, true) => self.mem1.copy_within(
                source as usize..source as usize + size,
                destination as usize,
            ),
            (false, false) => {
                let source = (source - mem2_start) as usize;
                self.mem2
                    .copy_within(source..source + size, (destination - mem2_start) as usize);
            }
            (true, false) => {
                let dest = (destination - mem2_start) as usize;
                self.mem2[dest..dest + size]
                    .copy_from_slice(&self.mem1[source as usize..source as usize + size]);
            }
            (false, true) => {
                let source = (source - mem2_start) as usize;
                self.mem1[destination as usize..destination as usize + size]
                    .copy_from_slice(&self.mem2[source..source + size]);
            }
        }
        self.mark_dsp_ram(destination, size);
        if self.render_output.is_some() {
            let mem2 = destination >= mem2_start;
            let start = (destination & !mem2_start) as usize;
            self.copy_loop_watch(mem2, start, start + size, descending);
        }
        self.clear_reservation(destination, size);
    }

    /// The watch hooks of byte stores to bank offsets `start..end` in store order. A store's
    /// hook can clear watch bits but not set them (no pending copy overlaps), so the bytes
    /// of a block found unwatched are skipped.
    fn copy_loop_watch(&mut self, mem2: bool, start: usize, end: usize, descending: bool) {
        const BLOCK: usize = 32;
        // Byte stores in address order visit the blocks in order and write each.
        if end > start
            && let Some(output) = &mut self.render_output
            && output.watch_in_block_order(mem2, start..end, descending)
        {
            return;
        }
        let watched = |machine: &Self, off: usize| {
            let words = if mem2 {
                &machine.watched2[..]
            } else {
                &machine.watched1[..]
            };
            watched_scalar::<1>(words, off)
        };
        let stamp = |machine: &mut Self, off: usize| {
            if mem2 {
                machine.stamp_mem2::<1>(off);
            } else {
                machine.stamp_mem1::<1>(off);
            }
        };
        // The bytes of 64 blocks share one word of watch bits: skip a clear word at once.
        const WORD: usize = 64 * BLOCK;
        let unwatched_word = |machine: &Self, off: usize| {
            let words = if mem2 {
                &machine.watched2[..]
            } else {
                &machine.watched1[..]
            };
            words[off / WORD].get() == 0
        };
        if descending {
            let mut next = end;
            while next > start {
                let off = next - 1;
                if watched(self, off) {
                    stamp(self, off);
                    next = off;
                } else if unwatched_word(self, off) {
                    next = (off - off % WORD).max(start);
                } else {
                    next = (off - off % BLOCK).max(start);
                }
            }
        } else {
            let mut off = start;
            while off < end {
                if watched(self, off) {
                    stamp(self, off);
                    off += 1;
                } else if unwatched_word(self, off) {
                    off = off - off % WORD + WORD;
                } else {
                    off = off - off % BLOCK + BLOCK;
                }
            }
        }
    }

    /// Spec 05b §2.2: the stores of a fill loop over `size` bytes of RAM from the physically
    /// contiguous `destination`. Each iteration writes `pattern` from its lowest byte with the
    /// stores `pieces` (offset in the pattern and width, in store order), walking down with
    /// `descending`. The bytes are those the stores leave, and so are the other store
    /// effects: pending GX copies under the span resolve as the stores resolve them, except
    /// that a copy the fill covers entirely is dropped (05 §10.3 item 3); then DSP marks,
    /// watched-block stamps and disarms in store order, and the reservation.
    pub(crate) fn fill_loop_store(
        &mut self,
        destination: u32,
        size: u32,
        pattern: &[u8],
        pieces: &[(u16, u8)],
        descending: bool,
    ) {
        let size = size as usize;
        let mem2_start = 0x1000_0000;
        let mem2 = destination >= mem2_start;
        let start = (destination & !mem2_start) as usize;
        let memory = if mem2 {
            &mut self.mem2[..]
        } else {
            &mut self.mem1[..]
        };
        let bytes = &mut memory[start..start + size];
        if pattern.iter().all(|&byte| byte == pattern[0]) {
            bytes.fill(pattern[0]);
        } else {
            let first = pattern.len().min(size);
            bytes[..first].copy_from_slice(&pattern[..first]);
            // The bytes so far are whole repeats of the pattern: repeat them.
            let mut filled = first;
            while filled < size {
                let more = filled.min(size - filled);
                bytes.copy_within(..more, filled);
                filled += more;
            }
        }
        self.mark_dsp_ram(destination, size);
        if self
            .render_output
            .as_ref()
            .is_some_and(|output| output.copy_span_may_overlap(destination, size))
        {
            self.materialize_copy_range(destination, size, true);
        }
        if self.render_output.is_some() {
            if pieces.iter().all(|&(_, width)| width == 1) {
                self.copy_loop_watch(mem2, start, start + size, descending);
            } else {
                self.fill_loop_watch(mem2, start, start + size, pattern.len(), pieces, descending);
            }
        }
        self.clear_reservation(destination, size);
    }

    /// The watch hooks of a fill loop's stores to bank offsets `start..end`, in store order:
    /// iterations of `period` bytes, each made of the stores `pieces`. As for
    /// `copy_loop_watch`, a hook can clear watch bits but not set them, so stores that lie in
    /// blocks found unwatched are skipped.
    fn fill_loop_watch(
        &mut self,
        mem2: bool,
        start: usize,
        end: usize,
        period: usize,
        pieces: &[(u16, u8)],
        descending: bool,
    ) {
        const BLOCK: usize = 32;
        const WORD: usize = 64 * BLOCK;
        if Self::fill_visits_blocks_in_order(start, end, period, pieces, descending)
            && let Some(output) = &mut self.render_output
            && output.watch_in_block_order(mem2, start..end, descending)
        {
            return;
        }
        fn bits(machine: &Machine, mem2: bool) -> &[std::cell::Cell<u64>] {
            if mem2 {
                &machine.watched2[..]
            } else {
                &machine.watched1[..]
            }
        }
        let watched = |machine: &Self, off: usize, width: u8| match width {
            1 => watched_scalar::<1>(bits(machine, mem2), off),
            2 => watched_scalar::<2>(bits(machine, mem2), off),
            _ => watched_scalar::<4>(bits(machine, mem2), off),
        };
        let stamp = |machine: &mut Self, off: usize, width: u8| match (mem2, width) {
            (false, 1) => machine.stamp_mem1::<1>(off),
            (false, 2) => machine.stamp_mem1::<2>(off),
            (false, _) => machine.stamp_mem1::<4>(off),
            (true, 1) => machine.stamp_mem2::<1>(off),
            (true, 2) => machine.stamp_mem2::<2>(off),
            (true, _) => machine.stamp_mem2::<4>(off),
        };
        // The iteration and store holding the byte at bank offset `at`.
        let holding = |at: usize| {
            let base = start + (at - start) / period * period;
            let within = at - base;
            let index = pieces
                .iter()
                .position(|&(offset, width)| {
                    (usize::from(offset)..usize::from(offset) + usize::from(width))
                        .contains(&within)
                })
                .unwrap_or(0);
            (base, index)
        };
        let (mut base, mut index) = if descending {
            (end - period, 0)
        } else {
            (start, 0)
        };
        loop {
            let (offset, width) = pieces[index];
            let off = base + usize::from(offset);
            let next = |base: usize, index: usize| {
                if index + 1 < pieces.len() {
                    Some((base, index + 1))
                } else if descending {
                    (base >= start + period).then(|| (base - period, 0))
                } else {
                    (base + period < end).then(|| (base + period, 0))
                }
            };
            let unwatched_word = bits(self, mem2)[off / WORD].get() == 0;
            let after = if watched(self, off, width) {
                stamp(self, off, width);
                next(base, index)
            } else if descending {
                // Stores below this one in its block, or in its clear word, are skipped.
                let boundary = if unwatched_word {
                    off - off % WORD
                } else {
                    off - off % BLOCK
                };
                (boundary > start).then(|| holding(boundary - 1))
            } else {
                let boundary = if unwatched_word {
                    off - off % WORD + WORD
                } else {
                    off - off % BLOCK + BLOCK
                };
                if boundary >= end {
                    None
                } else {
                    let (at, held) = holding(boundary);
                    if at + usize::from(pieces[held].0) <= off {
                        // This store reaches the next block, which it found unwatched too.
                        next(base, index)
                    } else {
                        Some((at, held))
                    }
                }
            };
            let Some(state) = after else {
                break;
            };
            (base, index) = state;
        }
    }

    /// Whether the stores of a fill loop over bank offsets `start..end` (as for
    /// `fill_loop_watch`) visit its blocks one after another in the direction of the loop,
    /// each block's stores together, none crossing into the next block, and write every byte:
    /// the stores `Output::watch_in_block_order` can take a block at a time. They do when the
    /// pieces tile an iteration in store order (as the planner records them), the span is
    /// whole iterations, and no store can start in the last `width - 1` bytes of a block.
    fn fill_visits_blocks_in_order(
        start: usize,
        end: usize,
        period: usize,
        pieces: &[(u16, u8)],
        descending: bool,
    ) -> bool {
        const BLOCK: usize = 32;
        if period == 0 || end <= start || !(end - start).is_multiple_of(period) {
            return false;
        }
        // Store addresses then strictly increase (decrease) and cover the span once.
        let mut edge = if descending { period } else { 0 };
        for &(offset, width) in pieces {
            let (offset, width) = (usize::from(offset), usize::from(width));
            if descending {
                if offset + width != edge {
                    return false;
                }
                edge = offset;
            } else {
                if offset != edge {
                    return false;
                }
                edge = offset + width;
            }
        }
        if edge != if descending { 0 } else { period } {
            return false;
        }
        // A piece starts at bank offsets congruent to `start + offset` modulo the power of two
        // `step`, the greatest dividing both `period` and the block; it crosses a block
        // boundary only from block offsets past `BLOCK - width`, none of which may have that
        // residue.
        let step = 1 << period.trailing_zeros().min(BLOCK.trailing_zeros());
        pieces.iter().all(|&(offset, width)| {
            let residue = (start + usize::from(offset)) % step;
            (BLOCK + 1 - usize::from(width)..BLOCK).all(|at| at % step != residue)
        })
    }

    pub(crate) fn library_compare(
        &self,
        context: &mut Vec<(u32, u32, u32)>,
        mut left: u32,
        mut right: u32,
        size: u32,
    ) -> std::result::Result<(u32, i32), crate::library::Reason> {
        use crate::library::Reason;
        let mut examined = 0;
        while examined < size {
            let a = self
                .translate(left, false, false)
                .map_err(|_| Reason::Access)?
                .0;
            let b = self
                .translate(right, false, false)
                .map_err(|_| Reason::Access)?
                .0;
            let remaining = |physical: u32| {
                if physical < 0x1000_0000 {
                    self.mem1.len().saturating_sub(physical as usize) as u32
                } else {
                    self.mem2
                        .len()
                        .saturating_sub((physical - 0x1000_0000) as usize)
                        as u32
                }
            };
            let block = if self.page_table_active() {
                0x1000
            } else {
                0x20000
            };
            let chunk = (size - examined)
                .min(block - (left & (block - 1)))
                .min(block - (right & (block - 1)))
                .min(remaining(a))
                .min(remaining(b));
            let a = self.library_span(context, left, chunk, false)?;
            let b = self.library_span(context, right, chunk, false)?;
            let a = self.ram_backing(a, chunk as usize).ok_or(Reason::Access)?;
            let b = self.ram_backing(b, chunk as usize).ok_or(Reason::Access)?;
            if a != b
                && let Some((offset, (&a, &b))) =
                    a.iter().zip(b).enumerate().find(|(_, (a, b))| a != b)
            {
                return Ok((examined + offset as u32 + 1, i32::from(a) - i32::from(b)));
            }
            examined += chunk;
            left = left.checked_add(chunk).ok_or(Reason::Access)?;
            right = right.checked_add(chunk).ok_or(Reason::Access)?;
        }
        Ok((size, 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdk_mem2_instruction_mapping_needs_no_entry_checks() {
        let mapped = |blocks: &[(u32, u32)]| {
            let mut m = Machine::new(crate::Config::new(Profile::Wii), NullBus);
            m.map_boot_memory();
            for (pair, &(upper, lower)) in blocks.iter().enumerate() {
                m.write_spr(560 + pair as u16 * 2, upper).unwrap();
                m.write_spr(561 + pair as u16 * 2, lower).unwrap();
            }
            m.cpu.msr = MSR_IR | MSR_DR;
            m.refresh_limits(u64::MAX);
            m
        };
        // The Wii SDK maps MEM2 in 32, 16 and 4 MiB blocks and leaves IOS's 12 MiB unmapped.
        let sdk = [
            (0x9000_03ff, 0x1000_0002),
            (0x9200_01ff, 0x1200_0002),
            (0x9300_007f, 0x1300_0002),
        ];
        let m = mapped(&sdk);
        assert_eq!(m.ibat_mem2_cut, Some(0x1340_0000));
        assert!(m.ibat_canonical && !m.entry_check_needed);
        // A prefix followed by another RAM alias, or a MEM2 alias that starts mid-bank, still
        // needs the check.
        let m = mapped(&[sdk[0], (0x9200_01ff, 0x0000_0002)]);
        assert!(!m.ibat_canonical && m.entry_check_needed);
        let m = mapped(&[(0x9000_03ff, 0x1200_0002)]);
        assert!(!m.ibat_canonical && m.entry_check_needed);
    }

    #[test]
    fn compiled_mmio_poll_falls_back_when_recording_device_reads() {
        struct Silent;
        impl crate::Host for Silent {}

        let mut m = Machine::new(crate::Config::new(Profile::GameCube), NullBus);
        m.attach_gamecube(crate::HardwareConfig::default(), Vec::new(), None, Silent);
        m.write_spr(540, 0xcc00_0003).unwrap();
        m.write_spr(541, 0x0c00_002a).unwrap();
        m.cpu.msr = MSR_DR;
        m.refresh_limits(u64::MAX);
        assert_eq!(m.fast_load::<2>(0, 0xcc00_500a), Some(0x804));
        for address in [0xcc00_0000, 0xcc00_100e] {
            let value = m.load(Access { address, width: 2 }).unwrap() as u32;
            assert_eq!(m.region_mmio_load(address, 2, 0), Some((value, false)));
        }
        for (address, width) in [(0xcc00_5004, 4), (0xcc00_5006, 2), (0xcc00_5007, 1)] {
            assert_eq!(m.region_mmio_load(address, width, 0), None);
        }

        // A plain report leaves the compiled paths alone.
        m.report = Some(Default::default());
        assert_eq!(m.fast_load::<2>(0, 0xcc00_500a), Some(0x804));
        assert_eq!(
            m.region_mmio_load(0xcc00_0000, 2, 0),
            Some((
                m.load(Access {
                    address: 0xcc00_0000,
                    width: 2
                })
                .unwrap() as u32,
                false
            ))
        );
        // Recording device reads needs every hardware-register load to take the slow path.
        m.report = Some(crate::report::Observations::with_samples());
        assert_eq!(m.fast_load::<2>(0, 0xcc00_500a), None);
        assert_eq!(m.region_mmio_load(0xcc00_500a, 2, 0), None);
        assert_eq!(m.region_mmio_load(0xcc00_0000, 2, 0), None);
        assert_eq!(
            m.load(Access {
                address: 0xcc00_500a,
                width: 2
            })
            .unwrap(),
            0x804
        );
        #[cfg(feature = "desktop")]
        {
            let transport = std::collections::VecDeque::new();
            let report = serde_json::to_value(m.run_report(&transport, 0, None)).unwrap();
            assert_eq!(
                report["device_reads"],
                serde_json::json!([{
                    "address": 0x0c00_500a,
                    "count": 1,
                    "last_value": 0x804,
                    "last_pc": m.cpu.pc,
                }])
            );
        }
    }

    #[test]
    fn direct_scalar_store_stamps_both_blocks_across_a_page_boundary() {
        struct Discard;
        impl crate::rendering::Sink for Discard {
            fn submit(&mut self, _: crate::rendering::Command) {}
        }

        let mut m = Machine::new(crate::Config::new(Profile::Wii), NullBus);
        m.set_render_sink(crate::RenderMode::Mirror, Discard);
        for (physical, effective, mem_mask) in [(0, 0x8000_0000, 2), (0x1000_0000, 0x9000_0000, 8)]
        {
            let address = physical + 0x1000;
            let before = m.render_output.as_mut().unwrap().ram.range(address, 4096);
            assert_eq!(
                m.fast_store_wii::<8>(mem_mask, effective + 0xffc, 0x0102_0304_0506_0708, 0),
                RegionStore::Continue
            );
            assert_eq!(m.ram(address - 4, 8), Some(&[1, 2, 3, 4, 5, 6, 7, 8][..]));
            let ram = &mut m.render_output.as_mut().unwrap().ram;
            let head = ram.range(address - 4, 4);
            let tail = ram.range(address, 4);
            let page = ram.range(address, 4096);
            let untouched = ram.range(address + 32, 4);
            assert!(page.generation > before.generation);
            assert_eq!(page.generation, tail.generation);
            assert_eq!(head.generation, tail.generation);
            assert_eq!(untouched.generation, before.generation);
        }
    }

    #[test]
    fn direct_float_pairs_validate_both_lanes_before_commit() {
        let mut m = Machine::new(crate::Config::new(Profile::GameCube), NullBus);
        m.cpu.msr = MSR_FP | MSR_DR;
        m.map_boot_memory();
        m.refresh_limits(u64::MAX);
        assert_eq!(m.region_mem_mask() & 3, 3);
        let last = 0x817f_fffc;
        let bits = 0xff81_2345;
        m.cpu.fpr[3] = [widen_single(bits), 42f64.to_bits()];
        assert_eq!(
            m.region_psq_store(last, 3, 0, true, 0),
            RegionStore::Continue
        );
        m.cpu.fpr[3] = [0, 0];
        assert_eq!(
            m.region_psq_store(last, 3, 0, false, 0),
            RegionStore::Fallback
        );
        assert!(!m.compiled_psq_load_checked(last, 3, 0, false));
        assert_eq!(m.cpu.fpr[3], [0, 0]);
        assert!(m.compiled_psq_load_checked(last, 3, 0, true));
        assert_eq!(m.cpu.fpr[3], [widen_single(bits), 1f64.to_bits()]);
    }

    #[test]
    fn direct_quantized_transfers_match_the_evaluator() {
        let mut direct = Machine::new(crate::Config::new(Profile::GameCube), NullBus);
        let mut reference = Machine::new(crate::Config::new(Profile::GameCube), NullBus);
        for m in [&mut direct, &mut reference] {
            m.cpu.msr = MSR_FP | MSR_DR;
            m.map_boot_memory();
            m.write_spr(920, HID2_PSE | HID2_LCE).unwrap();
            m.refresh_limits(u64::MAX);
        }
        // Force the evaluator through its translated RAM path, independently of
        // the direct MEM1 path being tested.
        reference.fast_mem_mask = 0;
        let special = [
            0.,
            -0.,
            0.01,
            -0.01,
            127.99,
            -32768.99,
            65535.99,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::from_bits(0x7ff0_0000_0000_0001),
            f64::from_bits(0xfff0_0000_0000_0001),
            f64::from_bits(0xfff8_4321_0000_0000),
            f64::from(f32::from_bits(0x7f80_0001)),
            f64::from(f32::from_bits(1)),
            f64::MAX,
        ];
        for kind in [0u32, 4, 5, 6, 7] {
            for scale in 0..64u32 {
                let gqr = (scale % 8) as u8;
                let store_control = kind | scale << 8;
                let load_control = kind | (63 - scale) << 8;
                let control = store_control | load_control << 16;
                for m in [&mut direct, &mut reference] {
                    m.cpu.spr[912 + usize::from(gqr)] = control;
                }
                for single in [false, true] {
                    let physical = if kind == 0 { 0xffc } else { 0xfff };
                    let address = 0xc000_0000 + physical;
                    let width = if kind == 0 {
                        4
                    } else {
                        1 + (kind & 1) as usize
                    };
                    let total = if single { width } else { 2 * width };
                    let instruction = |opcode: u32| {
                        lower(
                            opcode << 26
                                | 3 << 21
                                | 4 << 16
                                | u32::from(single) << 15
                                | u32::from(gqr) << 12,
                        )
                    };
                    for pair in special.windows(2) {
                        let lanes = [pair[0].to_bits(), pair[1].to_bits()];
                        for m in [&mut direct, &mut reference] {
                            m.cpu.fpr[3] = lanes;
                            m.cpu.gpr[4] = address;
                            m.write_physical(physical, &[0xa5; 8]).unwrap();
                        }
                        assert_eq!(
                            direct.region_psq_store(address, 3, gqr, single, 0),
                            RegionStore::Continue
                        );
                        evaluate(&mut reference, &instruction(60u32)).unwrap();
                        assert_eq!(direct.ram(physical, 8), reference.ram(physical, 8));
                        for m in [&mut direct, &mut reference] {
                            m.write_physical(
                                physical,
                                &[0x81, 0xfd, 0x80, 1, 0x7f, 0x80, 0, 1][..total],
                            )
                            .unwrap();
                        }
                        assert!(direct.compiled_psq_load_checked(address, 3, gqr, single));
                        evaluate(&mut reference, &instruction(56u32)).unwrap();
                        assert_eq!(direct.cpu.fpr[3], reference.cpu.fpr[3]);
                        if kind != 0 {
                            let offset = 0x3ff7;
                            let locked_address = 0xe000_0000 + offset as u32;
                            for m in [&mut direct, &mut reference] {
                                m.cpu.fpr[3] = lanes;
                                m.cpu.gpr[4] = locked_address;
                                m.locked[offset..].fill(0xa5);
                            }
                            assert_eq!(
                                direct.region_psq_store(locked_address, 3, gqr, single, 0),
                                RegionStore::Continue
                            );
                            evaluate(&mut reference, &instruction(60)).unwrap();
                            assert_eq!(direct.locked[offset..], reference.locked[offset..]);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn quantized_store_stamps_a_watched_page_on_the_far_side_of_a_lane() {
        struct Discard;
        impl crate::rendering::Sink for Discard {
            fn submit(&mut self, _: crate::rendering::Command) {}
        }

        let mut stamps = Vec::new();
        for compiled in [false, true] {
            let mut m = Machine::new(crate::Config::new(Profile::GameCube), NullBus);
            m.cpu.msr = MSR_FP | MSR_DR;
            m.map_boot_memory();
            m.write_spr(920, HID2_PSE).unwrap();
            m.write_spr(912, 5).unwrap();
            m.set_render_sink(crate::RenderMode::Mirror, Discard);
            m.refresh_limits(u64::MAX);
            assert_eq!(m.region_mem_mask(), 3);

            let before = m.render_output.as_mut().unwrap().ram.range(0x1000, 1);
            m.cpu.fpr[3][0] = 385f64.to_bits();
            m.cpu.gpr[4] = 0x8000_0fff;
            if compiled {
                assert!(m.compiled_psq_store_checked(m.cpu.gpr[4], 3, 0, true));
            } else {
                let word = 60 << 26 | 3 << 21 | 4 << 16 | 1 << 15;
                evaluate(&mut m, &lower(word)).unwrap();
            }
            assert_eq!(m.ram(0xfff, 2).unwrap(), &[1, 129]);
            let after = m.render_output.as_mut().unwrap().ram.range(0x1000, 1);
            assert!(after.generation > before.generation);
            stamps.push(after.generation - before.generation);
        }
        assert_eq!(stamps[0], stamps[1]);
    }

    /// Bit patterns for quantization: every special case, then pseudo-random doubles and
    /// singles across the whole range.
    fn quantize_inputs() -> Vec<u64> {
        let mut inputs: Vec<u64> = [
            0.,
            -0.,
            0.5,
            -0.5,
            0.99,
            -0.99,
            1.,
            -1.,
            127.5,
            128.,
            -128.5,
            -129.,
            255.99,
            256.,
            32767.5,
            -32768.99,
            -32769.,
            65535.99,
            65536.,
            2147483647.5,
            -2147483648.5,
            1e300,
            -1e300,
            f64::MAX,
            f64::MIN,
            f64::MIN_POSITIVE,
            -f64::MIN_POSITIVE,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ]
        .iter()
        .map(|f: &f64| f.to_bits())
        .collect();
        inputs.extend([
            1,                     // smallest subnormal
            0x8000_0000_0000_0001, // negative subnormal
            0x000f_ffff_ffff_ffff, // largest subnormal
            0x7ff0_0000_0000_0001, // signalling NaN
            0xfff0_0000_0000_0001, // negative signalling NaN
            0x7ff8_0000_0000_0000, // quiet NaN
            0xfff8_4321_0000_0000, // negative quiet NaN
            f64::from(f32::from_bits(1)).to_bits(),
            f64::from(f32::from_bits(0x7f80_0001)).to_bits(),
        ]);
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for i in 0..2000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            inputs.push(if i % 2 == 0 {
                state
            } else {
                // Around the clamp bounds: a single scaled by up to 2^±16.
                let exponent = 127 - 16 + (state >> 40) % 48;
                f64::from(f32::from_bits(
                    (state as u32 & 0x807f_ffff) | ((exponent as u32) << 23),
                ))
                .to_bits()
            });
        }
        inputs
    }

    #[test]
    fn quantize_lane_matches_quantize_integer() {
        fn check<const MIN: i32, const MAX: i32>(inputs: &[u64]) {
            for scale in 0..64u32 {
                let control = scale << 8;
                let factor = quantization_factor(control, true);
                let unscaled = control & 0x3f00 == 0;
                for &bits in inputs {
                    assert_eq!(
                        quantize_lane::<MIN, MAX>(bits, factor, unscaled),
                        quantize_integer(bits, factor, MIN, MAX),
                        "{bits:#018x} scale {scale}"
                    );
                }
            }
        }
        let inputs = quantize_inputs();
        check::<0, 255>(&inputs);
        check::<0, 65535>(&inputs);
        check::<-128, 127>(&inputs);
        check::<-32768, 32767>(&inputs);
    }

    /// The states the locked-cache fast paths of `region_psq_store` and
    /// `compiled_psq_load_checked` must tell apart.
    #[derive(Clone, Copy, Debug)]
    enum LockedCase {
        /// `HID2[LCE]` set through `mtspr`, translation on: the fast paths apply.
        Locked,
        /// The BAT table was rebuilt for a BAT mapping RAM over the locked cache before
        /// `HID2[LCE]` was set behind its back: BAT RAM takes precedence.
        RamShadow,
        /// The BAT table is invalid (`mtspr` to a BAT): the general path rebuilds nothing,
        /// and the locked cache wins.
        StaleTable,
        /// Translation off.
        Real,
        /// The locked cache is disabled.
        Disabled,
        /// A reservation is held: stores leave the locked cache to the evaluator.
        Reserved,
    }

    fn locked_machine(case: LockedCase) -> Machine {
        let mut m = Machine::new(crate::Config::new(Profile::GameCube), NullBus);
        m.cpu.msr = MSR_FP | MSR_DR;
        m.map_boot_memory();
        match case {
            LockedCase::RamShadow => {
                // DBAT2: 0xe000_0000, 128 KiB, read/write, onto physical 0x20_0000.
                m.write_spr(540, 0xe000_0003).unwrap();
                m.write_spr(541, 0x0020_0002).unwrap();
                m.write_spr(920, HID2_PSE).unwrap();
            }
            LockedCase::Disabled => m.write_spr(920, HID2_PSE).unwrap(),
            _ => m.write_spr(920, HID2_PSE | HID2_LCE).unwrap(),
        }
        m.refresh_limits(u64::MAX);
        match case {
            LockedCase::RamShadow => {
                m.sync_dbat_table();
                assert_ne!(m.dbat_write[LOCKED_PAGE], u32::MAX);
                m.cpu.spr[920] |= HID2_LCE;
            }
            LockedCase::StaleTable => {
                m.write_spr(541, 0x0000_0002).unwrap();
                assert!(!m.dbat_valid);
            }
            LockedCase::Real => m.cpu.msr = MSR_FP,
            LockedCase::Reserved => m.reservation = Some(0x100),
            _ => {}
        }
        m
    }

    /// The fast paths against the general ones they skip (`region_psq_store_slow`,
    /// `compiled_psq_load_inner`), and in the plain locked case against the evaluator, for
    /// every quantized type, scale and lane count at both ends of the locked cache.
    #[test]
    fn locked_cache_quantized_transfers_match_the_general_path() {
        let mut inputs = quantize_inputs();
        inputs.truncate(160);
        let cases = [
            LockedCase::Locked,
            LockedCase::RamShadow,
            LockedCase::StaleTable,
            LockedCase::Real,
            LockedCase::Disabled,
            LockedCase::Reserved,
        ];
        for case in cases {
            let mut fast = locked_machine(case);
            let mut general = locked_machine(case);
            let mut reference = locked_machine(case);
            let mut fast_stores = 0;
            for kind in [0u32, 3, 4, 5, 6, 7] {
                for scale in [0u32, 1, 5, 31, 32, 33, 63] {
                    let gqr = ((kind + scale) % 8) as u8;
                    let control = kind | scale << 8 | (kind | (63 - scale) << 8) << 16;
                    for m in [&mut fast, &mut general, &mut reference] {
                        m.cpu.spr[912 + usize::from(gqr)] = control;
                    }
                    for single in [false, true] {
                        let instruction = |opcode: u32| {
                            lower(
                                opcode << 26
                                    | 3 << 21
                                    | 4 << 16
                                    | u32::from(single) << 15
                                    | u32::from(gqr) << 12,
                            )
                        };
                        for offset in [0u32, 0x1234, 0x3ffc, 0x3ffd, 0x3fff] {
                            let address = 0xe000_0000 + offset;
                            for pair in inputs.windows(2) {
                                let lanes = [pair[0], pair[1]];
                                for m in [&mut fast, &mut general, &mut reference] {
                                    m.cpu.fpr[3] = lanes;
                                    m.cpu.gpr[4] = address;
                                    m.locked.fill(0xa5);
                                    m.mem1[0x20_0000..0x20_4000].fill(0x5a);
                                }
                                let result = fast.region_psq_store(address, 3, gqr, single, 0);
                                let expected =
                                    general.region_psq_store_slow(address, 3, gqr, single, 0);
                                assert_eq!(result, expected, "{case:?} {kind} {scale} {offset:#x}");
                                assert_eq!(fast.locked, general.locked);
                                assert_eq!(
                                    fast.mem1[0x20_0000..0x20_4000],
                                    general.mem1[0x20_0000..0x20_4000]
                                );
                                if fast.locked.iter().any(|&byte| byte != 0xa5) {
                                    fast_stores += 1;
                                }
                                if matches!(case, LockedCase::Locked)
                                    && kind >= 4
                                    && offset <= 0x3ffc
                                {
                                    evaluate(&mut reference, &instruction(60)).unwrap();
                                    assert_eq!(fast.locked, reference.locked);
                                }

                                // Loads of what is there, then of patterns with both signs.
                                for pattern in [[0x81u8, 0xfd, 0x80, 1], [0x7f, 0x80, 0, 0xff]] {
                                    for m in [&mut fast, &mut general, &mut reference] {
                                        m.cpu.fpr[3] = lanes;
                                        let end = (offset as usize + 4).min(0x4000);
                                        m.locked[offset as usize..end]
                                            .copy_from_slice(&pattern[..end - offset as usize]);
                                        let phys = 0x20_0000 + offset as usize;
                                        m.mem1[phys..phys + 4].copy_from_slice(&[9, 8, 7, 6]);
                                    }
                                    let loaded =
                                        fast.compiled_psq_load_checked(address, 3, gqr, single);
                                    let expected =
                                        general.compiled_psq_load_inner(address, 3, gqr, single);
                                    assert_eq!(loaded, expected, "{case:?} {kind} {scale}");
                                    assert_eq!(fast.cpu.fpr[3], general.cpu.fpr[3]);
                                    if matches!(case, LockedCase::Locked)
                                        && kind >= 4
                                        && offset <= 0x3ffc
                                    {
                                        assert!(loaded);
                                        evaluate(&mut reference, &instruction(56)).unwrap();
                                        assert_eq!(fast.cpu.fpr[3], reference.cpu.fpr[3]);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            // Only the locked cases store to the locked cache at all.
            assert_eq!(
                fast_stores != 0,
                matches!(
                    case,
                    LockedCase::Locked | LockedCase::StaleTable | LockedCase::Real
                ),
                "{case:?}"
            );
        }
    }

    /// The live DBAT state, for comparing a synced machine with a fresh build.
    fn dbat_state(m: &Machine) -> (Vec<u32>, Vec<u32>, Vec<u8>, u8, bool, u8) {
        (
            m.dbat_read.to_vec(),
            m.dbat_write.to_vec(),
            m.dbat_cache.to_vec(),
            m.dbat_mem_mask,
            m.dbat_mmio_fast,
            m.fast_mem_mask,
        )
    }

    /// Syncs, then checks the result against rebuilding the same inputs from scratch.
    fn sync_and_check_dbat(m: &mut Machine, label: &str) {
        let cache = m.dbat_cache.as_ptr();
        m.sync_dbat_table();
        assert!(m.dbat_valid, "{label}");
        assert_eq!(m.dbat_cache.as_ptr(), cache, "{label}: dbat_cache moved");
        assert!(m.dbat_spares.len() <= DBAT_SPARES, "{label}");
        let synced = dbat_state(m);
        let build = DbatBuild {
            key: m.current_dbat_key(),
            mem1_len: m.mem1.len(),
            mem2_len: m.mem2.len(),
        };
        assert!(m.dbat_built == Some(build), "{label}");
        m.build_dbat_table(build);
        m.update_fast_mem_mask();
        assert!(
            synced == dbat_state(m),
            "{label}: differs from a fresh build"
        );
    }

    /// Applies one of several DBAT configurations on top of the Wii boot mapping.
    fn set_dbat_config(m: &mut Machine, boot: &[u32; 1024], config: usize) {
        for spr in [536..544, 568..576, 920..922, 1011..1012]
            .into_iter()
            .flatten()
        {
            m.cpu.spr[spr] = boot[spr];
        }
        m.cpu.msr &= !MSR_PR;
        match config {
            0 => {}
            // Locked cache on.
            1 => m.cpu.spr[920] |= HID2_LCE,
            // MEM2 cached view unmapped.
            2 => {
                m.cpu.spr[568] = 0;
                m.cpu.spr[569] = 0;
            }
            // A cache-inhibited 256 KiB window at 0xe000_0000 onto MEM2, write-gathered.
            3 => {
                m.cpu.spr[542] = 0xe000_0007;
                m.cpu.spr[543] = 0x1000_0022;
                m.cpu.spr[920] |= 1 << 30;
                m.cpu.spr[921] = 0x1000_0000;
            }
            // User mode.
            4 => m.cpu.msr |= MSR_PR,
            // Read-only MEM1 cached view.
            5 => m.cpu.spr[537] = 0x0000_0001,
            _ => unreachable!(),
        }
        m.dbat_valid = false;
    }

    #[test]
    fn dbat_flips_match_fresh_builds() {
        let mut m = Machine::new(crate::Config::new(Profile::Wii), NullBus);
        m.cpu.msr = MSR_DR;
        m.map_boot_memory();
        let boot: [u32; 1024] = m.cpu.spr[..1024].try_into().unwrap();
        // Two-way flips, then more configurations than spares so the oldest is evicted.
        let order = [
            0, 1, 0, 1, 0, 2, 0, 2, 3, 0, 4, 0, 5, 1, 2, 3, 4, 5, 0, 5, 0, 3, 3,
        ];
        for (step, &config) in order.iter().enumerate() {
            set_dbat_config(&mut m, &boot, config);
            sync_and_check_dbat(&mut m, &format!("step {step}, config {config}"));
        }
        // Returning to a recent configuration reuses its buffers instead of rebuilding.
        set_dbat_config(&mut m, &boot, 0);
        m.sync_dbat_table();
        let read = m.dbat_read.as_ptr();
        set_dbat_config(&mut m, &boot, 1);
        m.sync_dbat_table();
        assert_ne!(m.dbat_read.as_ptr(), read);
        set_dbat_config(&mut m, &boot, 0);
        m.sync_dbat_table();
        assert_eq!(m.dbat_read.as_ptr(), read);
    }

    #[test]
    fn dbat_spares_follow_their_inputs() {
        let mut m = Machine::new(crate::Config::new(Profile::Wii), NullBus);
        m.cpu.msr = MSR_DR;
        m.map_boot_memory();
        let boot: [u32; 1024] = m.cpu.spr[..1024].try_into().unwrap();
        set_dbat_config(&mut m, &boot, 0);
        sync_and_check_dbat(&mut m, "boot");
        let mem2_high = (0x9200_0000u32 >> 17) as usize;
        assert_eq!(m.dbat_read[mem2_high], 0x1200_0000);
        set_dbat_config(&mut m, &boot, 1);
        sync_and_check_dbat(&mut m, "locked");

        // Invalidating with an unchanged key keeps the live tables without rebuilding them.
        let unmapped = (0x7000_0000u32 >> 17) as usize;
        assert_eq!(m.dbat_read[unmapped], u32::MAX);
        m.dbat_read[unmapped] = 7;
        m.dbat_valid = false;
        m.sync_dbat_table();
        assert_eq!(m.dbat_read[unmapped], 7);
        m.dbat_read[unmapped] = u32::MAX;
        sync_and_check_dbat(&mut m, "locked again");

        // A smaller MEM2 must not reuse the spare built for the larger one.
        m.mem2.truncate(0x0200_0000);
        set_dbat_config(&mut m, &boot, 0);
        sync_and_check_dbat(&mut m, "boot, smaller MEM2");
        assert_eq!(m.dbat_read[mem2_high], u32::MAX);
        set_dbat_config(&mut m, &boot, 1);
        sync_and_check_dbat(&mut m, "locked, smaller MEM2");

        // Through `mtspr`, and back to user mode through the MSR.
        m.write_spr(920, boot[920]).unwrap();
        assert!(!m.dbat_valid);
        sync_and_check_dbat(&mut m, "mtspr HID2");
        m.cpu.msr |= MSR_PR;
        sync_and_check_dbat(&mut m, "user");
        assert_eq!(m.dbat_read[mem2_high], u32::MAX);
    }
}
