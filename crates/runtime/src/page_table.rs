//! Page-table translation (01 §4): the hashed page table that an access uses when no BAT
//! covers it, with a small software TLB.
//!
//! A program that never writes SDR1 never reaches any of this: with SDR1 at its reset value
//! of zero an access no BAT covers faults as it did before page tables were in scope.
//!
//! The TLB holds translations found in the page table. Like the hardware's, it is not kept
//! coherent with the table: a program changes a PTE and then runs `tlbie`. Every `tlbie`,
//! `tlbsync`, segment register write and SDR1 write empties it. Referenced and changed bits are
//! written to the PTE in memory when an access commits: R when a translation enters the TLB,
//! C on the first store through an entry whose C is clear.

use crate::Machine;
use crate::ppc::{MSR_DR, MSR_IR, MSR_PR};

/// Data entries, direct-mapped by effective page.
const SETS: usize = 64;
/// Instruction entries, likewise. A title whose code is paged moves between hundreds of pages,
/// and the JIT leaves its compiled code where two of them share an entry.
const CODE_SETS: usize = 1024;

/// PTE word 1 bits.
const PTE_R: u32 = 0x100;
const PTE_C: u32 = 0x80;

/// DSISR / SRR1 cause bits.
pub(crate) const CAUSE_NO_TRANSLATION: u32 = 0x4000_0000;
pub(crate) const CAUSE_NO_EXECUTE: u32 = 0x1000_0000;
pub(crate) const CAUSE_PROTECTION: u32 = 0x0800_0000;
pub(crate) const CAUSE_DIRECT_STORE: u32 = 0x0400_0000;

#[derive(Clone, Copy, Default)]
struct Entry {
    /// Effective page number plus one; zero is an empty entry.
    tag: u32,
    /// Physical address of the PTE's second word.
    pte: u32,
    /// The PTE's second word as last read or written through this entry.
    lower: u32,
}

/// A MEM1 page that data accesses through a data TLB entry may reach without the access path,
/// because no BAT covers it and its R bit, and C for stores, is already set. JIT code reads it.
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(crate) struct DirectPage {
    /// Effective page number plus one where loads may use this page, else zero.
    pub(crate) load: u32,
    /// The same for stores.
    pub(crate) store: u32,
    /// The page's offset in MEM1.
    pub(crate) base: u32,
    unused: u32,
}

/// How JIT code finds a `DirectPage`: the effective page number's low bits index the array.
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
pub(crate) const DIRECT_INDEX_BITS: u32 = SETS.trailing_zeros();
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
pub(crate) const DIRECT_SHIFT: u32 = size_of::<DirectPage>().trailing_zeros();

/// The mapping state besides the page table that decides whether code may be fetched from a
/// page: the instruction BATs' generation and MSR[PR].
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
pub(crate) type CodeKey = (u64, u32);

/// The slot of `Tlb::code_pages` for the code at `effective`, as a byte offset, and the value it
/// holds while that page is fetched from the frame of `physical`. Never zero, an empty slot.
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
pub(crate) fn code_page(effective: u32, physical: u32) -> (usize, u32) {
    let page = effective >> 12;
    let slot = page as usize % CODE_SETS;
    let tag = page / CODE_SETS as u32;
    (slot * 4, ((tag << 20) | (physical >> 12)) + 1)
}

pub(crate) struct Tlb {
    /// One per instruction entry: the page the JIT may enter code in without asking, because the
    /// entry holds it with R set and it may be fetched from. JIT code reads it. Emptied with the
    /// entry, and when what else decides that changes (`CodeKey`).
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    pub(crate) code_pages: [u32; CODE_SETS],
    /// What `code_pages` was filled under.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    code_key: CodeKey,
    /// One per data entry, valid only while that entry holds the page. Emptied with the
    /// entry, and by `sync_dbat_table` when the BATs or another part of its key change.
    pub(crate) direct: [DirectPage; SETS],
    data: [Entry; SETS],
    code: [Entry; CODE_SETS],
    /// Whether any entry has been filled since the last flush.
    used: bool,
}

impl Default for Tlb {
    fn default() -> Self {
        Self {
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            code_pages: [0; CODE_SETS],
            #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
            code_key: (0, 0),
            direct: [DirectPage::default(); SETS],
            data: [Entry::default(); SETS],
            code: [Entry::default(); CODE_SETS],
            used: false,
        }
    }
}

impl Tlb {
    fn slot(effective: u32) -> usize {
        ((effective >> 12) as usize) % SETS
    }

    fn entry(&mut self, effective: u32, instruction: bool) -> &mut Entry {
        if instruction {
            &mut self.code[(effective >> 12) as usize % CODE_SETS]
        } else {
            &mut self.data[Self::slot(effective)]
        }
    }

    fn get(&self, effective: u32, instruction: bool) -> Option<Entry> {
        let entry = if instruction {
            self.code[(effective >> 12) as usize % CODE_SETS]
        } else {
            self.data[Self::slot(effective)]
        };
        (entry.tag == (effective >> 12) + 1).then_some(entry)
    }

    fn put(&mut self, effective: u32, instruction: bool, pte: u32, lower: u32) {
        if !instruction {
            self.direct[Self::slot(effective)] = DirectPage::default();
        }
        #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
        if instruction {
            self.code_pages[(effective >> 12) as usize % CODE_SETS] = 0;
        }
        *self.entry(effective, instruction) = Entry {
            tag: (effective >> 12) + 1,
            pte,
            lower,
        };
        self.used = true;
    }

    /// The MEM1 offset of a data access that a `DirectPage` serves.
    #[inline]
    pub(crate) fn direct_offset(&self, effective: u32, size: usize, store: bool) -> Option<u32> {
        let page = &self.direct[Self::slot(effective)];
        let tag = if store { page.store } else { page.load };
        (tag == (effective >> 12) + 1 && (effective & 0xfff) as usize + size <= 0x1000)
            .then_some(page.base | (effective & 0xfff))
    }

    /// Let accesses to the page of `effective` go straight to the MEM1 page at `base`, for an
    /// entry an access has just committed through.
    pub(crate) fn set_direct(&mut self, effective: u32, base: u32, store: bool) {
        if self.get(effective, false).is_none() {
            return;
        }
        let tag = (effective >> 12) + 1;
        let page = &mut self.direct[Self::slot(effective)];
        page.load = tag;
        if store {
            page.store = tag;
        }
        page.base = base;
    }

    /// Forget the code pages unless they were filled under `key`.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[inline]
    pub(crate) fn sync_code_pages(&mut self, key: CodeKey) {
        if self.code_key != key {
            self.code_pages.fill(0);
            self.code_key = key;
        }
    }

    pub(crate) fn clear_direct(&mut self) {
        if self.used {
            self.direct = [DirectPage::default(); SETS];
        }
    }

    fn set_lower(&mut self, effective: u32, instruction: bool, lower: u32) {
        self.entry(effective, instruction).lower = lower;
    }
}

/// Search the primary and then the secondary PTEG for the page of `effective` in the
/// segment `segment`. Returns the physical address of the matching PTE's second word and that
/// word. `word` reads a big-endian word of physical memory.
pub(crate) fn search(
    sdr1: u32,
    segment: u32,
    effective: u32,
    word: impl Fn(u32) -> Option<u32>,
) -> Option<(u32, u32)> {
    let vsid = segment & 0x00ff_ffff;
    let page = (effective >> 12) & 0xffff;
    let api = page >> 10;
    let mask = sdr1 & 0x1ff;
    let primary = (vsid & 0x7_ffff) ^ page;
    for (h, hash) in [(0, primary), (0x40, !primary & 0x7_ffff)] {
        let group = (sdr1 & 0xfe00_0000)
            | ((((sdr1 >> 16) & 0x1ff) | ((hash >> 10) & mask)) << 16)
            | ((hash & 0x3ff) << 6);
        for slot in 0..8 {
            let at = group + slot * 8;
            let Some(upper) = word(at) else { continue };
            if upper & 0x8000_0000 != 0
                && (upper >> 7) & 0x00ff_ffff == vsid
                && upper & 0x40 == h
                && upper & 0x3f == api
            {
                return word(at + 4).map(|lower| (at + 4, lower));
            }
        }
    }
    None
}

/// The protection check of a page-table translation: `None` when allowed, else the cause bits.
fn denied(segment: u32, lower: u32, msr: u32, instruction: bool, store: bool) -> Option<u32> {
    if instruction && lower & 0x08 != 0 {
        return Some(CAUSE_NO_EXECUTE);
    }
    let key = segment
        & if msr & MSR_PR != 0 {
            0x2000_0000
        } else {
            0x4000_0000
        }
        != 0;
    let pp = lower & 3;
    let refused = if store {
        pp == 3 || (key && pp != 2)
    } else {
        key && pp == 0
    };
    refused.then_some(CAUSE_PROTECTION)
}

impl Machine {
    /// Whether an access that no BAT covers goes to the page table.
    #[inline]
    pub(crate) fn page_table_active(&self) -> bool {
        self.cpu.spr[25] != 0
    }

    fn page_word(&self, physical: u32) -> Option<u32> {
        let bytes = self.ram_backing(physical, 4)?;
        Some(u32::from_be_bytes(bytes.try_into().ok()?))
    }

    /// Checks done before the table search: the segment's T and N bits.
    fn segment_fault(segment: u32, instruction: bool) -> Option<u32> {
        if segment & 0x8000_0000 != 0 {
            return Some(if instruction {
                CAUSE_NO_EXECUTE
            } else {
                CAUSE_DIRECT_STORE
            });
        }
        (instruction && segment & 0x1000_0000 != 0).then_some(CAUSE_NO_EXECUTE)
    }

    /// Translate through the TLB or the page table, without changing anything. Returns the
    /// physical address and the WIMG bits, or the cause bits of the fault.
    pub(crate) fn page_translate(
        &self,
        effective: u32,
        instruction: bool,
        store: bool,
    ) -> std::result::Result<(u32, u32), u32> {
        if !self.page_table_active() {
            return Err(CAUSE_NO_TRANSLATION);
        }
        let segment = self.cpu.sr[(effective >> 28) as usize];
        if let Some(cause) = Self::segment_fault(segment, instruction) {
            return Err(cause);
        }
        let lower = match self.tlb.get(effective, instruction) {
            Some(entry) => entry.lower,
            None => {
                search(self.cpu.spr[25], segment, effective, |at| {
                    self.page_word(at)
                })
                .ok_or(CAUSE_NO_TRANSLATION)?
                .1
            }
        };
        if let Some(cause) = denied(segment, lower, self.cpu.msr, instruction, store) {
            return Err(cause);
        }
        Ok(((lower & 0xffff_f000) | (effective & 0xfff), lower & 0x78))
    }

    /// Like `page_translate`, but only when the access would change nothing in the page
    /// table: the TLB holds the page with R set, and with C set for a store. Shortcuts that
    /// move memory without the access paths use this, so they never skip an R or C update.
    pub(crate) fn page_translate_settled(
        &self,
        effective: u32,
        instruction: bool,
        store: bool,
    ) -> std::result::Result<(u32, u32), u32> {
        let entry = self
            .tlb
            .get(effective, instruction)
            .ok_or(CAUSE_NO_TRANSLATION)?;
        if store && entry.lower & PTE_C == 0 {
            return Err(CAUSE_NO_TRANSLATION);
        }
        self.page_translate(effective, instruction, store)
    }

    /// Prepare a committing access at `effective`: when it goes through the page table, load
    /// the translation into the TLB and set R, and C for a store, in the PTE. An access that
    /// will fault changes nothing; the access path reports the fault.
    #[inline]
    pub(crate) fn page_touch(&mut self, effective: u32, instruction: bool, store: bool) {
        if self.page_table_active() {
            self.page_touch_slow(effective, instruction, store);
        }
    }

    /// `page_touch` for each 4 KiB page of `len` bytes at `effective`.
    #[inline]
    pub(crate) fn page_touch_span(&mut self, effective: u32, len: u32, store: bool) {
        if self.page_table_active() {
            let last = effective.wrapping_add(len.max(1) - 1);
            self.page_touch_slow(effective, false, store);
            if (effective ^ last) >= 0x1000 {
                self.page_touch_slow(last, false, store);
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn page_touch_slow(&mut self, effective: u32, instruction: bool, store: bool) {
        let bit = if instruction { MSR_IR } else { MSR_DR };
        if self.cpu.msr & bit == 0 || self.bat_covers(effective, instruction) {
            return;
        }
        let segment = self.cpu.sr[(effective >> 28) as usize];
        if Self::segment_fault(segment, instruction).is_some() {
            return;
        }
        let (pte, lower) = match self.tlb.get(effective, instruction) {
            Some(entry) => (entry.pte, entry.lower),
            None => {
                let Some(found) = search(self.cpu.spr[25], segment, effective, |at| {
                    self.page_word(at)
                }) else {
                    return;
                };
                found
            }
        };
        if denied(segment, lower, self.cpu.msr, instruction, store).is_some() {
            return;
        }
        let wanted = PTE_R | if store { PTE_C } else { 0 };
        let filled = self.tlb.get(effective, instruction).is_some();
        let lower = if lower & wanted != wanted {
            // Read the word again so a field the program changed since the entry was filled
            // is kept; only R and C are added.
            let current = self.page_word(pte).unwrap_or(lower);
            let updated = current | wanted;
            if updated != current {
                let _ = self.write_physical(pte, &updated.to_be_bytes());
            }
            lower | wanted
        } else {
            lower
        };
        if filled {
            self.tlb.set_lower(effective, instruction, lower);
        } else {
            self.tlb.put(effective, instruction, pte, lower);
        }
    }

    /// Drop every cached page-table translation (`tlbie`, `tlbsync`, segment registers, SDR1).
    pub(crate) fn flush_page_translations(&mut self) {
        if self.tlb.used {
            *self.tlb = Default::default();
            self.bump_mapping_epoch();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Profile;
    use crate::ppc::{Access, Fault, State, Store};
    use crate::{Config, NullBus};

    const TABLE: u32 = 0x0001_0000;

    /// A machine with data and instruction translation on, no BATs, SDR1 at `TABLE` (64 KiB
    /// table) and segment 7 = VSID 0x123 with Kp set.
    fn machine() -> Machine {
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.cpu.msr = MSR_IR | MSR_DR;
        machine.cpu.sr[7] = 0x2000_0123;
        machine.write_spr(25, TABLE).unwrap();
        machine
    }

    fn pte_address(effective: u32, secondary: bool, slot: u32) -> u32 {
        let page = (effective >> 12) & 0xffff;
        let mut hash = (0x123 ^ page) & 0x7_ffff;
        if secondary {
            hash = !hash & 0x7_ffff;
        }
        TABLE | ((hash & 0x3ff) << 6) | (slot * 8)
    }

    fn map(machine: &mut Machine, effective: u32, physical: u32, pp: u32, secondary: bool) -> u32 {
        let at = pte_address(effective, secondary, 3);
        let upper = 0x8000_0000
            | (0x123 << 7)
            | if secondary { 0x40 } else { 0 }
            | ((effective >> 22) & 0x3f);
        machine.write_physical(at, &upper.to_be_bytes()).unwrap();
        machine
            .write_physical(at + 4, &(physical | pp).to_be_bytes())
            .unwrap();
        at + 4
    }

    fn word(machine: &Machine, physical: u32) -> u32 {
        machine.page_word(physical).unwrap()
    }

    #[test]
    fn primary_and_secondary_lookups_translate_and_set_referenced_and_changed() {
        let mut m = machine();
        let first = map(&mut m, 0x7f20_1234, 0x0040_0000, 2, false);
        let second = map(&mut m, 0x7e00_5000, 0x0041_0000, 2, true);
        m.write_physical(0x0040_0234, &0xdead_beefu32.to_be_bytes())
            .unwrap();
        let read = m.load(Access {
            address: 0x7f20_1234,
            width: 4,
        });
        assert_eq!(read.unwrap(), 0xdead_beef);
        assert_eq!(word(&m, first) & (PTE_R | PTE_C), PTE_R);
        m.store(Store {
            access: Access {
                address: 0x7e00_5010,
                width: 4,
            },
            value: 7,
        })
        .unwrap();
        assert_eq!(word(&m, 0x0041_0010), 7);
        assert_eq!(word(&m, second) & (PTE_R | PTE_C), PTE_R | PTE_C);
        // A store through an entry already in the TLB sets C on its first store.
        m.store(Store {
            access: Access {
                address: 0x7f20_1238,
                width: 4,
            },
            value: 9,
        })
        .unwrap();
        assert_eq!(word(&m, first) & (PTE_R | PTE_C), PTE_R | PTE_C);
    }

    #[test]
    fn faults_carry_the_cause_bits_and_tlbie_drops_cached_translations() {
        let mut m = machine();
        let none = m.load(Access {
            address: 0x7f30_0000,
            width: 4,
        });
        assert!(matches!(
            none,
            Err(crate::ppc::Error::Fault(Fault::Storage { cause, .. })) if cause == CAUSE_NO_TRANSLATION
        ));
        // PP 1 with Kp set (user mode): read only.
        let lower = map(&mut m, 0x7f30_0000, 0x0042_0000, 1, false);
        m.cpu.msr |= MSR_PR;
        assert!(
            m.load(Access {
                address: 0x7f30_0000,
                width: 4
            })
            .is_ok()
        );
        let store = m.store(Store {
            access: Access {
                address: 0x7f30_0000,
                width: 4,
            },
            value: 1,
        });
        assert!(matches!(
            store,
            Err(crate::ppc::Error::Fault(Fault::Storage { cause, .. }))
                if cause == CAUSE_PROTECTION | 0x0200_0000
        ));
        assert_eq!(word(&m, lower) & PTE_C, 0);
        // The TLB keeps the old translation until tlbie, as the hardware's does.
        m.write_physical(lower, &(0x0043_0000u32 | 2).to_be_bytes())
            .unwrap();
        assert_eq!(
            m.page_translate(0x7f30_0000, false, false),
            Ok((0x0042_0000, 0))
        );
        m.translation_changed();
        assert_eq!(
            m.page_translate(0x7f30_0000, false, false),
            Ok((0x0043_0000, 0))
        );
    }

    #[test]
    fn writing_sdr1_drops_cached_translations() {
        let mut m = machine();
        let lower = map(&mut m, 0x7f30_0000, 0x0042_0000, 2, false);
        let read = Access {
            address: 0x7f30_0000,
            width: 4,
        };
        m.load(read).unwrap();
        m.write_physical(lower, &(0x0043_0000u32 | 2).to_be_bytes())
            .unwrap();
        assert_eq!(
            m.page_translate(0x7f30_0000, false, false),
            Ok((0x0042_0000, 0))
        );
        m.write_spr(25, TABLE).unwrap();
        assert_eq!(
            m.page_translate(0x7f30_0000, false, false),
            Ok((0x0043_0000, 0))
        );
    }

    #[test]
    fn nothing_is_searched_while_sdr1_is_zero() {
        let mut m = machine();
        map(&mut m, 0x7f20_0000, 0x0040_0000, 2, false);
        m.write_spr(25, 0).unwrap();
        assert_eq!(
            m.page_translate(0x7f20_0000, false, false),
            Err(CAUSE_NO_TRANSLATION)
        );
    }

    #[test]
    fn built_code_loads_through_the_page_table_like_the_evaluator() {
        use crate::region_abi::pprt_load_slow;
        const PAGES: u32 = 24;
        const BASE: u32 = 0x7f20_0000;
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut random = |limit: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 32) as u32 % limit
        };
        let mut pair = [machine(), machine()];
        let mut tables = Vec::new();
        for page in 0..PAGES {
            // RAM for most pages, then a device, the end of RAM and no mapping at all.
            let physical = match page % 8 {
                6 => 0x0c00_3000,
                7 if page > 8 => 0x017f_f000,
                7 => continue,
                _ => 0x0040_0000 + ((page * 7) % 32) * 0x1000,
            };
            let (pp, secondary) = (random(4), random(2) == 1);
            let bits = random(2) * PTE_R;
            for m in &mut pair {
                let at = map(m, BASE + page * 0x1000, physical | bits, pp, secondary);
                if !tables.contains(&at) {
                    tables.push(at);
                }
            }
        }
        let data: Vec<u8> = (0..0x2_0000).map(|_| random(256) as u8).collect();
        for m in &mut pair {
            m.write_physical(0x0040_0000, &data).unwrap();
        }
        let (mut in_place, mut left, mut faults) = (0, 0, 0);
        for round in 0..40_000 {
            match random(200) {
                0 => pair.iter_mut().for_each(Machine::translation_changed),
                1 => pair.iter_mut().for_each(|m| m.cpu.msr ^= MSR_PR),
                2 => {
                    // Ks and Kp.
                    let segment = 0x123 | random(4) << 29;
                    for m in &mut pair {
                        m.cpu.sr[7] = segment;
                        m.translation_changed();
                    }
                }
                3 => {
                    let at = tables[random(tables.len() as u32) as usize];
                    for m in &mut pair {
                        let lower = word(m, at) & !PTE_R;
                        m.write_physical(at, &lower.to_be_bytes()).unwrap();
                        m.translation_changed();
                    }
                }
                4 => pair
                    .iter_mut()
                    .for_each(|m| m.reservation = Some(0x0040_0100)),
                _ => {}
            }
            let width = 1u32 << random(4);
            let offset = match random(4) {
                0 => 0x1000 - random(9),
                _ => random(0x1000),
            };
            let address = BASE + random(PAGES) * 0x1000 + offset;
            let [built, reference] = &mut pair;
            let before: Vec<u32> = tables.iter().map(|&at| word(built, at)).collect();
            let access = Access {
                address,
                width: width as u8,
            };
            let expected = reference.load(access);
            let mut value = 0;
            let label = format!("round {round}: {width} bytes at {address:#x}");
            match pprt_load_slow(built, address, width, 0, &mut value) {
                0 => {
                    assert_eq!(expected, Ok(value), "{label}");
                    in_place += 1;
                }
                status => {
                    assert_eq!(status, 2, "{label}");
                    let after: Vec<u32> = tables.iter().map(|&at| word(built, at)).collect();
                    assert_eq!(before, after, "{label}: a refused load changed a PTE");
                    let crosses = (address & 0xfff) + width > 0x1000;
                    let page = (address - BASE) >> 12;
                    assert!(
                        expected.is_err() || crosses || page % 8 >= 6,
                        "{label}: left to the evaluator"
                    );
                    faults += u32::from(expected.is_err());
                    assert_eq!(built.load(access), expected, "{label}");
                    left += 1;
                }
            }
            for &at in &tables {
                assert_eq!(word(built, at), word(reference, at), "{label}: PTE");
            }
            assert_eq!(built.reservation, reference.reservation, "{label}");
            assert_eq!(built.cpu, reference.cpu, "{label}");
        }
        assert!(pair[0].mem1 == pair[1].mem1);
        assert!(
            in_place > 10_000 && left > 1_000 && faults > 500,
            "{in_place} in place, {left} left, {faults} faults"
        );
    }

    #[test]
    fn built_code_uses_direct_pages_like_the_evaluator() {
        use crate::ppc::{quantized_single, widen_single};
        use crate::region_abi::{pprt_load_slow, pprt_psq_load, pprt_psq_store, pprt_store_slow};
        const PAGES: u32 = 72;
        const BASE: u32 = 0x7f20_0000;
        const LCE: u32 = 0x1000_0000;
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut random = |limit: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 32) as u32 % limit
        };
        let data: Vec<u8> = (0..0x2_0000).map(|_| random(256) as u8).collect();
        let mut pair = [machine(), machine()];
        for m in &mut pair {
            // BATs over MEM1, paired singles, and quantizer 1 for unsigned halfwords.
            m.write_spr(539, 0x0000_002a).unwrap();
            m.write_spr(538, 0xc000_1fff).unwrap();
            m.write_spr(537, 0x0000_0002).unwrap();
            m.write_spr(536, 0x8000_1fff).unwrap();
            m.write_spr(920, 0x2000_0000 | LCE).unwrap();
            m.write_spr(913, 0x0005_0005).unwrap();
            m.cpu.msr |= 0x2000;
            // Eight pages share a TLB entry with another, some are read-only, and some lie
            // in the same frame.
            for page in 0..PAGES {
                let physical = 0x0040_0000 + (page * 7 % 32) * 0x1000;
                let pp = if page % 9 == 5 { 3 } else { 2 };
                map(m, BASE + page * 0x1000, physical, pp, page % 5 == 1);
            }
            m.write_physical(0x0040_0000, &data).unwrap();
        }
        let (mut direct, mut locked, mut refused) = ([0u32; 4], [0u32; 2], 0);
        for round in 0..60_000 {
            match random(400) {
                0 => pair.iter_mut().for_each(Machine::translation_changed),
                1 => pair.iter_mut().for_each(|m| {
                    m.cpu.msr ^= MSR_DR;
                    m.update_fast_mem_mask();
                }),
                2 => {
                    let hid2 = pair[0].cpu.spr[920] ^ LCE;
                    for m in &mut pair {
                        m.write_spr(920, hid2).unwrap();
                    }
                }
                3 => {
                    // DBAT3 over the first 128 KiB of the pages, or off.
                    let on = pair[0].cpu.spr[542] == 0;
                    for m in &mut pair {
                        m.write_spr(543, 0x0060_0002).unwrap();
                        m.write_spr(542, if on { BASE | 3 } else { 0 }).unwrap();
                    }
                }
                4..14 => {
                    // Held until a store clears it or a later round lets it go.
                    let held = random(2) == 0;
                    let line = 0x0040_0000 + random(0x1000) * 32;
                    pair.iter_mut().for_each(|m| {
                        m.reservation = held.then_some(line);
                        m.update_fast_mem_mask();
                    });
                }
                14 => {
                    let page = random(PAGES);
                    let physical = 0x0040_0000 + random(32) * 0x1000;
                    for m in &mut pair {
                        map(m, BASE + page * 0x1000, physical, 2, page % 5 == 1);
                        m.translation_changed();
                    }
                }
                15..60 => pair.iter_mut().for_each(|m| {
                    m.cpu.msr |= MSR_DR;
                    m.reservation = None;
                    m.update_fast_mem_mask();
                }),
                _ => {}
            }
            pair.iter_mut().for_each(Machine::sync_dbat_table);
            let kind = random(4);
            let paired = kind >= 2;
            let halves = kind == 2 && random(4) == 0;
            let single = random(3) == 0;
            let width = match (paired, halves, single) {
                (true, true, true) => 2,
                (true, false, false) => 8,
                (true, ..) => 4,
                (false, ..) => 1 << random(4),
            };
            let offset = match random(8) {
                0 => 0x1000 - random(9),
                1 => random(0x1000),
                _ => random(0x1000) & !7,
            };
            let address = if let Some(line) = pair[0].reservation
                && random(2) == 0
            {
                // The reserved line itself, through a page that starts out mapped to it.
                let frame = (line - 0x0040_0000) >> 12;
                let page = (0..PAGES).find(|page| page * 7 % 32 == frame).unwrap();
                BASE + page * 0x1000 + (line & 0xfe0) + (offset & 0x18)
            } else if random(8) == 0 {
                0xe000_0000 + random(3) * 0x1000 + offset
            } else {
                BASE + random(PAGES) * 0x1000 + offset
            };
            let access = Access {
                address,
                width: width as u8,
            };
            let store = kind & 1 != 0;
            let label = format!("round {round}: kind {kind}, {width} bytes at {address:#x}");
            let [built, reference] = &mut pair;
            direct[kind as usize] +=
                u32::from(built.direct_page(address, width as usize, store).is_some());
            let lanes = [
                f64::from(random(1 << 20)).to_bits(),
                f64::from(random(1 << 20)).to_bits(),
            ];
            let value = if paired && store {
                for m in [&mut *built, &mut *reference] {
                    m.cpu.fpr[3] = lanes;
                }
                let [first, second] = lanes.map(|lane| u64::from(quantized_single(lane)));
                if single { first } else { first << 32 | second }
            } else {
                (u64::from(random(u32::MAX)) * 0x1_0000_0001) & (u64::MAX >> (64 - 8 * width))
            };
            let mut loaded = 0;
            let done = match kind {
                0 => pprt_load_slow(built, address, width, 0, &mut loaded) == 0,
                1 => pprt_store_slow(built, address, value, 0, width, 0) == 0,
                2 => pprt_psq_load(built, address, 3, u32::from(halves), u32::from(single)) == 1,
                _ => pprt_psq_store(built, address, 3, 0, u32::from(single), 0, 0) == 0,
            };
            if !done {
                // Nothing has happened yet: the evaluator does it on both.
                refused += 1;
                if store {
                    let store = Store { access, value };
                    assert_eq!(built.store(store), reference.store(store), "{label}");
                } else {
                    assert_eq!(built.load(access), reference.load(access), "{label}");
                }
            } else if store {
                assert_eq!(reference.store(Store { access, value }), Ok(()), "{label}");
            } else {
                let expected = reference
                    .load(access)
                    .unwrap_or_else(|e| panic!("{label}: {e:?}"));
                if paired {
                    let lane = |index: u32| {
                        if single && index == 1 {
                            1f64.to_bits()
                        } else if halves {
                            let shift = if single { 0 } else { 16 * (1 - index) };
                            f64::from((expected >> shift) as u16).to_bits()
                        } else {
                            let shift = if single { 0 } else { 32 * (1 - index) };
                            widen_single((expected >> shift) as u32)
                        }
                    };
                    reference.cpu.fpr[3] = [lane(0), lane(1)];
                } else {
                    assert_eq!(loaded, expected, "{label}");
                }
            }
            if done && address >= 0xe000_0000 && paired {
                locked[usize::from(store)] += 1;
            }
            assert_eq!(built.reservation, reference.reservation, "{label}");
            assert_eq!(built.cpu.fpr[3], reference.cpu.fpr[3], "{label}");
            if round % 64 == 0 {
                assert!(built.mem1 == reference.mem1, "{label}: RAM");
                assert!(built.locked == reference.locked, "{label}: locked cache");
            }
        }
        assert!(pair[0].mem1 == pair[1].mem1 && pair[0].locked == pair[1].locked);
        assert!(
            direct.iter().all(|&n| n > 2_000) && locked.iter().all(|&n| n > 500) && refused > 500,
            "direct {direct:?}, locked {locked:?}, {refused} refused"
        );
    }
}
