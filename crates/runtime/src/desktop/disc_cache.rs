//! Turns on the disc's decoded-block cache and read-ahead (see `alchemii_disc::CacheOptions`)
//! with the shell's "Memory for game data" setting, and keeps each game's read profile: which
//! blocks it read and when it first read them. The next run decodes those blocks ahead in that
//! order. Reads return the same bytes at the same guest times; the cache and the profile only
//! keep the machine thread from waiting on host storage and decompression.

use alchemii_disc::{CacheOptions, Disc, Profile};
use std::path::{Path, PathBuf};

/// Memory left for everything else when the whole disc is loaded or Auto sizes the cache.
const RESERVE: u64 = 2 << 30;
/// Auto's bounds, and its size when free memory is unknown.
const AUTO_MIN: u64 = 256 << 20;
const AUTO_MAX: u64 = 1 << 30;
/// Auto's least on Linux: graphics drivers there refuse memory
/// by what the system has left, and this cache would take it from the game's picture.
const AUTO_LOW: u64 = 64 << 20;
const AUTO_UNKNOWN: u64 = 512 << 20;

/// Auto's budget: free memory less the reserve, between its bounds. `available` counts what the
/// cache holds already.
fn auto_budget(available: Option<u64>) -> u64 {
    let least = if cfg!(target_os = "linux") {
        AUTO_LOW
    } else {
        AUTO_MIN
    };
    available.map_or(AUTO_UNKNOWN, |bytes| {
        bytes.saturating_sub(RESERVE).clamp(least, AUTO_MAX)
    })
}

/// What the cache keeps for a while after the game was refused memory.
#[cfg(target_os = "linux")]
const STARVED: u64 = 8 << 20;
#[cfg(target_os = "linux")]
const STARVED_SECONDS: u64 = 30;

/// The thread that follows free memory, and whether memory was refused since it last looked.
#[cfg(target_os = "linux")]
static FOLLOWER: std::sync::OnceLock<std::thread::Thread> = std::sync::OnceLock::new();
#[cfg(target_os = "linux")]
static REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Memory was refused: the cache gives up what it can at once, before the next try.
#[cfg(all(target_os = "linux", feature = "vulkan"))]
pub(super) fn give_way() {
    REFUSED.store(true, std::sync::atomic::Ordering::Release);
    if let Some(follower) = FOLLOWER.get() {
        follower.unpark();
    }
}

/// Lets Auto's budget follow free memory while the game runs. The game itself, its picture and
/// other apps take memory after the start.
#[cfg(target_os = "linux")]
fn follow(limit: alchemii_disc::CacheLimit) {
    let log = std::env::var_os("ALCHEMII_MEMORY_LOG").is_some();
    let watch = move || {
        let _ = FOLLOWER.set(std::thread::current());
        let mut starved = None::<std::time::Instant>;
        for second in 0u64.. {
            std::thread::park_timeout(std::time::Duration::from_secs(1));
            if REFUSED.swap(false, std::sync::atomic::Ordering::AcqRel) {
                starved = Some(std::time::Instant::now());
            }
            let Some(held) = limit.bytes() else { return };
            let Some(available) = available_memory() else {
                return;
            };
            let budget = match starved {
                Some(at) if at.elapsed().as_secs() < STARVED_SECONDS => STARVED,
                _ => auto_budget(Some(available + held)),
            };
            let given_up = limit.set(budget);
            // The allocator keeps small blocks for itself otherwise.
            #[cfg(all(target_env = "gnu", feature = "window-shell"))]
            if given_up >= 16 << 20 {
                // SAFETY: it only gives unused memory back.
                unsafe { libc::malloc_trim(0) };
            }
            if log && second.is_multiple_of(10) {
                eprintln!(
                    "memory: {} MB available, disc cache {} of {} MB, {} MB given up",
                    available >> 20,
                    (held - given_up) >> 20,
                    budget >> 20,
                    given_up >> 20
                );
            }
        }
    };
    let _ = std::thread::Builder::new()
        .name("alchemii-disc-limit".into())
        .spawn(watch);
}

/// `cache_mib` `None` is Auto; `in_ram` is "Whole disc". `profile` is the game's profile file.
/// `image` caches whole-image reads, which a game module in the wasm host makes, instead of the
/// machine's own.
pub(super) fn enable(
    disc: &mut Disc,
    path: &Path,
    cache_mib: Option<u32>,
    in_ram: bool,
    profile: Option<&Path>,
    image: bool,
) {
    let size = if image {
        disc.image_size()
    } else {
        disc.logical_size()
    };
    // The wasm host reads an extracted folder's files itself.
    if size == 0 || image && path.is_dir() {
        return;
    }
    let mut budget = match cache_mib {
        Some(mib) => u64::from(mib) << 20,
        None => auto_budget(available_memory()),
    };
    let mut whole = false;
    if in_ram {
        match available_memory() {
            Some(available) if size.saturating_add(RESERVE) <= available => {
                budget = budget.max(size);
                whole = true;
            }
            available => eprintln!(
                "disc: not loading the disc into memory: it needs {} MiB plus {} MiB spare, {}",
                size >> 20,
                RESERVE >> 20,
                available.map_or_else(
                    || "and free memory is unknown".into(),
                    |bytes| format!("{} MiB is free", bytes >> 20)
                ),
            ),
        }
    }
    if budget == 0 {
        return;
    }
    let profile = profile.and_then(load).unwrap_or_default();
    let path = path.to_owned();
    disc.enable_cache(
        Box::new(move || {
            if image {
                Disc::from_dump_source(Box::new(std::fs::File::open(&path)?))
            } else {
                Disc::open(&path)
            }
        }),
        CacheOptions {
            budget,
            whole,
            image,
            profile,
        },
    );
    #[cfg(target_os = "linux")]
    if cache_mib.is_none()
        && !whole
        && let Some(limit) = disc.cache_limit()
    {
        follow(limit);
    }
}

/// The profile file of a game in a storage area.
pub(super) fn profile_path(root: &Path, game: &crate::states::GameIdentity) -> PathBuf {
    root.join("disc-profiles")
        .join(format!("{}.ppdisc", game.directory()))
}

fn load(path: &Path) -> Option<Profile> {
    Profile::decode(&std::fs::read(path).ok()?)
}

/// Merges this run's reads into the game's profile file. Best effort: a failure only costs the
/// next run its warm-up.
pub(super) fn save(disc: &Disc, path: &Path) {
    let Some(run) = disc.read_profile().filter(|run| !run.is_empty()) else {
        return;
    };
    let mut profile = load(path).unwrap_or_default();
    profile.merge(&run);
    let result = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            super::storage::atomic_write(path, |file| {
                std::io::Write::write_all(file, &profile.encode())
            })
        });
    if let Err(error) = result {
        eprintln!(
            "disc: could not save the read profile {}: {error}",
            path.display()
        );
    }
}

/// Memory the system can give this process without swapping, if known.
#[cfg(target_os = "linux")]
pub(super) fn available_memory() -> Option<u64> {
    memory("MemAvailable:")
}

/// Whether so little memory is free that a window's pictures, `picture` bytes each, should shrink.
/// `now` is whether they are small already. Graphics drivers refuse memory while about an eighth
/// of it is still free, and small pictures give about five large ones back.
#[cfg(all(target_os = "linux", feature = "window-shell"))]
pub(super) fn short_for_pictures(now: bool, picture: u64) -> bool {
    let (Some(free), Some(total)) = (memory("MemAvailable:"), memory("MemTotal:")) else {
        return false;
    };
    pictures_short(now, picture, free, total)
}

#[cfg(all(target_os = "linux", feature = "window-shell"))]
fn pictures_short(now: bool, picture: u64, free: u64, total: u64) -> bool {
    free < total / 8 + picture * if now { 10 } else { 4 }
}

#[cfg(target_os = "linux")]
fn memory(name: &str) -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|line| line.starts_with(name))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    kib.checked_mul(1024)
}

/// Free, inactive, speculative and purgeable pages from `vm_stat`.
#[cfg(target_os = "macos")]
pub(super) fn available_memory() -> Option<u64> {
    let output = std::process::Command::new("/usr/bin/vm_stat")
        .output()
        .ok()?;
    parse_vm_stat(std::str::from_utf8(&output.stdout).ok()?)
}

#[cfg(any(target_os = "macos", test))]
fn parse_vm_stat(text: &str) -> Option<u64> {
    let mut lines = text.lines();
    let page: u64 = lines
        .next()?
        .split("page size of ")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let mut pages = 0u64;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if matches!(
            name.trim(),
            "Pages free" | "Pages inactive" | "Pages speculative" | "Pages purgeable"
        ) {
            pages += value.trim().trim_end_matches('.').parse::<u64>().ok()?;
        }
    }
    pages.checked_mul(page)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn available_memory() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    #[cfg(all(target_os = "linux", feature = "window-shell"))]
    #[test]
    fn pictures_shrink_near_the_drivers_limit_and_grow_only_with_room_for_large_ones() {
        let (picture, total) = (32 << 20, 7580 << 20);
        let short = |now, free: u64| super::pictures_short(now, picture, free << 20, total);
        assert!(!short(false, 1180));
        assert!(short(false, 1050));
        // What the small pictures gave back does not make them large again.
        assert!(short(true, 1050 + 165));
        assert!(!short(true, 1340));
    }

    #[test]
    fn auto_takes_free_memory_less_the_reserve_within_bounds() {
        assert_eq!(super::auto_budget(None), 512 << 20);
        let low = if cfg!(target_os = "linux") { 64 } else { 256 };
        assert_eq!(super::auto_budget(Some(1 << 30)), low << 20);
        assert_eq!(super::auto_budget(Some(2 << 30)), low << 20);
        assert_eq!(super::auto_budget(Some((2 << 30) + (700 << 20))), 700 << 20);
        assert_eq!(super::auto_budget(Some(16 << 30)), 1 << 30);
    }

    #[test]
    fn vm_stat_counts_reclaimable_pages() {
        let text = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\n\
                    Pages free:                               10.\n\
                    Pages active:                            500.\n\
                    Pages inactive:                           20.\n\
                    Pages speculative:                         3.\n\
                    Pages purgeable:                           1.\n";
        assert_eq!(super::parse_vm_stat(text), Some(34 * 16384));
    }
}
