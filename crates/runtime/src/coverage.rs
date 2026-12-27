//! Spec 05 section 3.1 items 3 to 5: where execution falls back, for measuring and improving
//! discovery. Host statistics only; nothing here changes what the guest sees.

use crate::Machine;
use crate::code::{FallbackReason, Region, ram_page};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

// 24 MiB of MEM1 and 64 MiB of MEM2 in 4 KiB pages.
const PAGES: usize = 6144 + 16384;

// Counts by (module, section, offset), with the region for its section hash.
type Learned = HashMap<(u32, u8, u32), (u64, &'static Region)>;

#[derive(Default)]
pub(crate) struct Coverage {
    // Item 5: distinct fallback entries already logged.
    entries: Option<HashSet<(u32, FallbackReason)>>,
    // Item 4: `not_discovered` entries inside translated sections.
    learned: Option<Learned>,
    // Item 3: 4 KiB pages of code executed outside every translated section.
    uncovered: Option<Vec<u64>>,
    // The address after the last fallback instruction, so that running on is not an entry.
    next: u32,
}

/// A `not_discovered` entry point, by section identity and offset (05 section 3.1 item 4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearnedEntry {
    pub module: u32,
    pub section: u8,
    /// SHA-256 of the section's bytes as the build translated them.
    pub section_sha256: String,
    pub offset: u32,
    pub count: u64,
}

/// Executed code outside every translated section (05 section 3.1 item 3).
#[derive(Clone, Debug, Serialize)]
pub struct UncoveredRegion {
    pub address: u32,
    pub size: u32,
    /// SHA-256 of its first 64 bytes as they are in memory at the end of the run.
    pub first_64_sha256: String,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The section identity a learned entry is keyed by.
pub fn section_sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

impl Machine {
    /// Turns on the fallback measurements: a log line for each distinct fallback entry
    /// (`--report-fallback-entries`), learned entries, and uncovered regions.
    pub fn measure_fallback(&mut self, entries: bool, learn: bool, uncovered: bool) {
        let coverage = self.coverage.get_or_insert_with(Box::default);
        if entries {
            coverage.entries.get_or_insert_with(HashSet::new);
        }
        if learn {
            coverage.learned.get_or_insert_with(HashMap::new);
        }
        if uncovered {
            coverage
                .uncovered
                .get_or_insert_with(|| vec![0; PAGES / 64]);
        }
    }

    #[inline]
    pub(crate) fn fallback_ran_on(&mut self, pc: u32) {
        if let Some(coverage) = &mut self.coverage {
            coverage.next = pc.wrapping_add(4);
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn note_fallback(&mut self, pc: u32, physical: u32, reason: FallbackReason) {
        let Some(coverage) = &mut self.coverage else {
            return;
        };
        let entry = coverage.next != pc;
        coverage.next = pc.wrapping_add(4);
        let region = self.code.at(physical);
        if let Some(uncovered) = &mut coverage.uncovered
            && region.is_none()
            && let Some(page) = ram_page(physical)
        {
            uncovered[page / 64] |= 1 << (page % 64);
        }
        if !entry {
            return;
        }
        if let Some(seen) = &mut coverage.entries
            && seen.insert((pc, reason))
        {
            self.diagnostics.push(format!(
                "fallback entry {pc:#010x} (physical {physical:#010x}): {}",
                reason.name()
            ));
        }
        if let Some(learned) = &mut coverage.learned
            && matches!(reason, FallbackReason::NotDiscovered)
            && let Some((region, offset)) = region
        {
            learned
                .entry((region.module, region.section, offset))
                .or_insert((0, region))
                .0 += 1;
        }
    }

    /// The `not_discovered` entries reached inside translated sections, in address order.
    pub fn learned_entries(&self) -> Vec<LearnedEntry> {
        let Some(learned) = self.coverage.as_ref().and_then(|c| c.learned.as_ref()) else {
            return Vec::new();
        };
        let mut hashes = HashMap::new();
        let mut entries: Vec<_> = learned
            .iter()
            .map(|(&(module, section, offset), &(count, region))| {
                let section_sha256 = hashes
                    .entry((module, section))
                    .or_insert_with(|| section_sha256(region.original))
                    .clone();
                LearnedEntry {
                    module,
                    section,
                    section_sha256,
                    offset,
                    count,
                }
            })
            .collect();
        entries.sort_by_key(|entry| (entry.module, entry.section, entry.offset));
        entries
    }

    /// The run report's sampled PCs that fall in translated sections, by section identity and
    /// offset: where translated code spends its time. A later build compiles the code no run
    /// sampled at a lower optimisation level (spec 05 section 6).
    pub fn sampled_offsets(&self) -> Vec<LearnedEntry> {
        let Some(report) = &self.report else {
            return Vec::new();
        };
        let mut counts: Learned = HashMap::new();
        for (&pc, &count) in report.sampled_pcs() {
            let Some(physical) = self.instruction_address_fast(pc) else {
                continue;
            };
            if let Some((region, offset)) = self.code.at(physical) {
                counts
                    .entry((region.module, region.section, offset))
                    .or_insert((0, region))
                    .0 += count;
            }
        }
        let mut hashes = HashMap::new();
        let mut entries: Vec<_> = counts
            .into_iter()
            .map(
                |((module, section, offset), (count, region))| LearnedEntry {
                    module,
                    section,
                    section_sha256: hashes
                        .entry((module, section))
                        .or_insert_with(|| section_sha256(region.original))
                        .clone(),
                    offset,
                    count,
                },
            )
            .collect();
        entries.sort_by_key(|entry| (entry.module, entry.section, entry.offset));
        entries
    }

    /// Runs of executed 4 KiB pages outside every translated section.
    pub fn uncovered_regions(&self) -> Vec<UncoveredRegion> {
        let Some(pages) = self.coverage.as_ref().and_then(|c| c.uncovered.as_ref()) else {
            return Vec::new();
        };
        let address = |page: usize| {
            if page < 6144 {
                (page as u32) << 12
            } else {
                0x1000_0000 + (((page - 6144) as u32) << 12)
            }
        };
        let mut regions = Vec::new();
        let mut page = 0;
        while page < PAGES {
            if pages[page / 64] & (1 << (page % 64)) == 0 {
                page += 1;
                continue;
            }
            let start = page;
            page += 1;
            // A run stops at the end of MEM1.
            while page < PAGES && page != 6144 && pages[page / 64] & (1 << (page % 64)) != 0 {
                page += 1;
            }
            let start_address = address(start);
            let first = self
                .ram_backing(start_address, 64)
                .map(|bytes| hex(&Sha256::digest(bytes)));
            regions.push(UncoveredRegion {
                address: start_address,
                size: ((page - start) as u32) << 12,
                first_64_sha256: first.unwrap_or_default(),
            });
        }
        regions
    }
}
