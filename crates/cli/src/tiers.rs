//! Spec 05c: profile tiers for Play v2 code size.
//!

//! Play emits each direct region in full or compact form. Profile builds use the
//! sampled offsets recorded by `--learn-entries --report` and learned entries.

use crate::emit::Tier;
use crate::lift::{CompiledRegion, Program, Region};
use alchemii_runtime::LearnedEntry;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// `--play-tiers`: which regions take which tier (spec 05c §4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// Every region full: the build without tiers.
    Full,
    /// Hot regions full, cold regions compact.
    Profile,
    /// Every region compact.
    Compact,
}

impl Policy {
    pub fn parse(text: &str) -> Result<Self> {
        Ok(match text {
            "full" => Self::Full,
            "profile" => Self::Profile,
            "compact" => Self::Compact,
            _ => {
                return Err(
                    format!("--play-tiers takes full, profile or compact, not {text}").into(),
                );
            }
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Profile => "profile",
            Self::Compact => "compact",
        }
    }

    /// Whether the policy needs a profile that marks a region hot.
    pub fn needs_profile(self) -> bool {
        matches!(self, Self::Profile)
    }

    /// The tier of a region the profile marks `hot` or not.
    fn tier(self, hot: bool) -> Tier {
        match (self, hot) {
            (Self::Full, _) | (Self::Profile, true) => Tier::Full,
            (Self::Compact, _) | (Self::Profile, false) => Tier::Compact,
        }
    }
}

/// The tier options of a build: `--play-tiers` and each `--play-profile`.
#[derive(Clone, Debug, Default)]
pub struct TierOptions {
    pub policy: Option<Policy>,
    pub profiles: Vec<PathBuf>,
    /// Set by a site build of a title that `Selection::check` built without tiers.
    pub fell_back: Cell<bool>,
}

impl TierOptions {
    /// The policy a Play v2 build applies: the explicit one; else, for the web with a
    /// `--play-profile`, `profile` where it marks a region hot and `full` where it does not
    /// (spec 05c §4.1, `Selection::check`); else `full`. The list in the build's own cache
    /// does not ask for a smaller build by itself, because compact code is slower.
    pub fn policy(&self, web: bool) -> Policy {
        self.policy.unwrap_or(if web && !self.profiles.is_empty() {
            Policy::Profile
        } else {
            Policy::Full
        })
    }

    /// Whether the policy is the default, not an explicit `--play-tiers`.
    pub fn is_default(&self) -> bool {
        self.policy.is_none()
    }
}

/// A `--play-profile` file: a sampled-offset list. A missing file or one that is not such a
/// list is an error.
pub fn read_profile(path: &Path) -> Result<Vec<LearnedEntry>> {
    let bytes = std::fs::read(path)
        .map_err(|error| format!("--play-profile {}: {error}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "--play-profile {}: not a sampled-offset list ({error})",
            path.display()
        )
        .into()
    })
}

/// The union of sampled-offset lists, adding the counts of equal entries, in a fixed order.
pub fn union(lists: &[Vec<LearnedEntry>]) -> Vec<LearnedEntry> {
    let mut merged: BTreeMap<(u32, u8, String, u32), u64> = BTreeMap::new();
    for entry in lists.iter().flatten() {
        let key = (
            entry.module,
            entry.section,
            entry.section_sha256.clone(),
            entry.offset,
        );
        let count = merged.entry(key).or_default();
        *count = count.saturating_add(entry.count);
    }
    merged
        .into_iter()
        .map(
            |((module, section, section_sha256, offset), count)| LearnedEntry {
                module,
                section,
                section_sha256,
                offset,
                count,
            },
        )
        .collect()
}

/// The compiled region whose block holds the instruction `entry` names, if any: the entry's
/// section is one of `regions` (by identity and bytes) and its offset an instruction of a
/// compiled block there.
fn region_at(
    regions: &[Region<'_>],
    hashes: &[String],
    program: &Program,
    entry: &LearnedEntry,
) -> Option<usize> {
    let section = (0..regions.len())
        .find(|&index| crate::lift::names_section(&regions[index], &hashes[index], entry))?;
    if !entry.offset.is_multiple_of(4) {
        return None;
    }
    let slots = program.regions.get(section)?;
    let slot = entry.offset as usize / 4;
    if slot >= slots.len() {
        return None;
    }
    let first = 1u32 << program.region_bits;
    let mask = first - 1;
    // Interior slots of a block hold 2; the block's first slot holds its region and block.
    let start = (0..=slot).rev().take(65).find(|&at| slots[at] != 2)?;
    let id = slots[start];
    if id < first {
        return None;
    }
    let index = ((id >> program.region_bits) - 1) as usize;
    let region: &CompiledRegion = program.compiled.get(index)?;
    let block = region.blocks.get((id & mask) as usize)?;
    (slot < start + block.insns.len()).then_some(index)
}

/// What a profile selects.
pub struct Selection {
    pub tiers: Vec<Tier>,
    /// Whether any region is hot.
    pub any_hot: bool,
    /// Profile entries that name an instruction of a compiled region, and the others.
    pub used: usize,
    pub ignored: usize,
}

/// Spec 05c §2: the least sampled regions stay cold while together they hold less than one
/// part in this many of the profile's samples.
const COLD_PART: u64 = 200;

/// Which regions the profile's sample counts make hot.
fn hot_by_samples(samples: &[Option<u64>]) -> Vec<bool> {
    let mut hot: Vec<_> = samples.iter().map(Option::is_some).collect();
    let mut order: Vec<_> = (0..samples.len()).filter(|&index| hot[index]).collect();
    order.sort_by_key(|&index| samples[index]);
    let total = samples
        .iter()
        .flatten()
        .fold(0u64, |sum, &count| sum.saturating_add(count));
    let mut cold = 0u64;
    for index in order {
        cold = cold.saturating_add(samples[index].unwrap_or_default());
        if cold >= total.div_ceil(COLD_PART) {
            break;
        }
        hot[index] = false;
    }
    hot
}

/// Spec 05c §2 and §4: a region is hot when the profile gives it enough of the samples or the
/// learned-entry list names an instruction in it.
pub fn select(
    policy: Policy,
    regions: &[Region<'_>],
    program: &Program,
    profile: &[LearnedEntry],
    learned: &[LearnedEntry],
) -> Result<Selection> {
    let hashes: Vec<_> = regions
        .iter()
        .map(|region| alchemii_runtime::section_sha256(region.bytes))
        .collect();
    let mut samples = vec![None::<u64>; program.compiled.len()];
    let (mut used, mut ignored) = (0, 0);
    for entry in profile {
        match region_at(regions, &hashes, program, entry) {
            Some(index) => {
                let count = samples[index].get_or_insert(0);
                *count = count.saturating_add(entry.count);
                used += 1;
            }
            None => ignored += 1,
        }
    }
    let mut hot = hot_by_samples(&samples);
    for entry in learned {
        if let Some(index) = region_at(regions, &hashes, program, entry) {
            hot[index] = true;
        }
    }
    let any_hot = hot.contains(&true);
    Ok(Selection {
        tiers: hot.into_iter().map(|hot| policy.tier(hot)).collect(),
        any_hot,
        used,
        ignored,
    })
}

impl Selection {
    /// Spec 05c §4: `profile` needs a hot region. Without one, the web
    /// default (`default`, §4.1) is `full` and says how to record a profile; a title of a
    /// multi-title site (`site`) is built `full` and the build says so; both return true. A
    /// build of one title with an explicit policy stops.
    pub fn check(&self, policy: Policy, default: bool, site: bool) -> Result<bool> {
        if !policy.needs_profile() || self.any_hot {
            return Ok(false);
        }
        if default {
            eprintln!(
                "play tiers: no profile marks a region hot ({} profile entries used, {} \
                 ignored), so this build is full; a profile of this disc would make the \
                 module smaller but slower: run a native Play v2 build of this disc with --play --headless \
                 --learn-entries --report <file> and pass the sampled-offsets.json it leaves in \
                 its .cache with --play-profile <file>",
                self.used, self.ignored
            );
            return Ok(true);
        }
        if site {
            eprintln!(
                "play tiers: no profile entry names this title's translated code ({} profile \
                 entries used, {} ignored); this title is built as without --play-tiers (full)",
                self.used, self.ignored
            );
            return Ok(true);
        }
        Err(format!(
            "--play-tiers {} needs a profile that names translated code, and this build has none \
             ({} profile entries used, {} ignored). Record one with a run of a Play v2 build of \
             this disc: alchemii-game <disc> --play --headless --learn-entries --report <file> \
             adds its samples to the list in the cache beside the executable. Then build in the \
             same directory, or pass that list with --play-profile <file>",
            policy.name(),
            self.used,
            self.ignored
        )
        .into())
    }
}

/// The selection record a tiered build leaves in its cache (`.cache/play-tiers.json`, never in
/// a site): the policy, the entry counts, and per compiled region its tier and its blocks as
/// `[module, section, offset, instructions]`, so a check can find the named instruction in
/// each hot region (spec 05c §8 item 8(b)).
pub fn record(
    policy: Policy,
    regions: &[Region<'_>],
    program: &Program,
    selection: &Selection,
) -> serde_json::Value {
    let mut blocks: Vec<Vec<[u32; 4]>> = vec![Vec::new(); program.compiled.len()];
    let first = 1u32 << program.region_bits;
    let mask = first - 1;
    for (section, slots) in program.regions.iter().enumerate() {
        let region = &regions[section];
        for (slot, &id) in slots.iter().enumerate() {
            if id < first {
                continue;
            }
            let index = ((id >> program.region_bits) - 1) as usize;
            let block = &program.compiled[index].blocks[(id & mask) as usize];
            blocks[index].push([
                region.module,
                region.section.index as u32,
                4 * slot as u32,
                block.insns.len() as u32,
            ]);
        }
    }
    serde_json::json!({
        "policy": policy.name(),
        "used": selection.used,
        "ignored": selection.ignored,
        "regions": selection
            .tiers
            .iter()
            .zip(blocks)
            .map(|(&tier, blocks)| serde_json::json!({
                "tier": TIER_NAMES[tier_index(tier)],
                "blocks": blocks,
            }))
            .collect::<Vec<_>>(),
    })
}

/// Per tier: regions and guest instructions.
pub fn counts(program: &Program, tiers: &[Tier]) -> [(usize, usize); 2] {
    let mut counts = [(0, 0); 2];
    for (region, &tier) in program.compiled.iter().zip(tiers) {
        let slot = &mut counts[tier_index(tier)];
        slot.0 += 1;
        slot.1 += region.instruction_count();
    }
    counts
}

pub fn tier_index(tier: Tier) -> usize {
    match tier {
        Tier::Full => 0,
        Tier::Compact => 1,
    }
}

pub const TIER_NAMES: [&str; 2] = ["full", "compact"];

#[cfg(test)]
mod tests {
    use super::hot_by_samples;

    #[test]
    fn rarely_sampled_regions_stay_cold() {
        // 1,000 samples: regions with fewer than 5 together stay cold.
        let samples = [Some(990), None, Some(2), Some(6), Some(1), Some(1)];
        assert_eq!(
            hot_by_samples(&samples),
            [true, false, false, true, false, false]
        );
        // A fifth sample would reach the limit, so the last region to fit is kept.
        let samples = [Some(990), Some(3), Some(5), Some(2)];
        assert_eq!(hot_by_samples(&samples), [true, true, true, false]);
    }

    #[test]
    fn a_small_or_uncounted_profile_keeps_every_region_it_names() {
        assert_eq!(
            hot_by_samples(&[Some(1), None, Some(1)]),
            [true, false, true]
        );
        assert_eq!(hot_by_samples(&[Some(0), None]), [true, false]);
        assert_eq!(hot_by_samples(&[None, None]), [false, false]);
    }
}
