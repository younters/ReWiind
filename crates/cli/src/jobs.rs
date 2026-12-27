//! Compiler jobs sized to the machine (spec 05 section 8.4): at most one per core, and few
//! enough that their peak memory fits in physical memory with a margin.
//!
//! Alchemii uses this for the Cargo builds and the clang processes it starts. Each generated
//! native game crate gets a copy as its build script's `jobs` module and sizes its clang pool
//! with it.

/// Memory to plan per Cargo job, in MiB: the largest workspace rustc job peaks near 1.5 GiB.
/// See `PERFORMANCE.md`, Build jobs.
const JOB_MIB: u64 = 1536;
/// Memory to plan per clang process, in MiB: the largest shard of Mario Kart Wii took 2.33 GB,
/// and two jobs left an 8 GB machine, with 2 GB available before them, 17 MB.
const CLANG_JOB_MIB: u64 = 2355;
/// Memory left for the system and the build's other processes, in MiB.
const RESERVE_MIB: u64 = 1024;
/// Memory clang leaves of what is available when it starts, in MiB. The rest of the system
/// already has its own, so this is only for what it asks for during the build.
const AVAILABLE_RESERVE_MIB: u64 = 512;
/// Job count when the machine's memory is unknown.
const UNKNOWN_MEMORY_JOBS: usize = 4;

/// Cargo jobs for this machine.
pub fn machine_jobs() -> usize {
    sized(cores(), physical_memory_mib(), JOB_MIB)
}

/// Clang processes for this machine, and on Linux for the memory available right now.
pub fn clang_jobs() -> usize {
    clang_sized(cores(), physical_memory_mib(), available_memory_mib())
}

fn clang_sized(cores: usize, memory: Option<u64>, available: Option<u64>) -> usize {
    let jobs = sized(cores, memory, CLANG_JOB_MIB);
    available.map_or(jobs, |available| {
        let fit = available.saturating_sub(AVAILABLE_RESERVE_MIB) / CLANG_JOB_MIB;
        jobs.min(usize::try_from(fit).unwrap_or(usize::MAX)).max(1)
    })
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

/// Jobs of `job` MiB for `cores` cores and `memory` MiB of physical memory.
fn sized(cores: usize, memory: Option<u64>, job: u64) -> usize {
    let by_memory = memory.map_or(UNKNOWN_MEMORY_JOBS, |memory| {
        usize::try_from(memory.saturating_sub(RESERVE_MIB) / job).unwrap_or(usize::MAX)
    });
    cores.min(by_memory).max(1)
}

/// Physical memory in MiB, lowered to this process's cgroup limit when one applies.
fn physical_memory_mib() -> Option<u64> {
    let total = if cfg!(target_os = "linux") {
        meminfo_mib(&std::fs::read_to_string("/proc/meminfo").ok()?, "MemTotal:")?
    } else if cfg!(target_os = "macos") {
        let output = std::process::Command::new("sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            .ok()?;
        String::from_utf8(output.stdout)
            .ok()?
            .trim()
            .parse::<u64>()
            .ok()?
            >> 20
    } else {
        return None;
    };
    Some(cgroup_limit_mib().map_or(total, |limit| limit.min(total)))
}

/// Memory programs can still take without swapping, in MiB. Only Linux says.
fn available_memory_mib() -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    meminfo_mib(
        &std::fs::read_to_string("/proc/meminfo").ok()?,
        "MemAvailable:",
    )
}

/// The value of a line of `/proc/meminfo`, in MiB.
fn meminfo_mib(info: &str, name: &str) -> Option<u64> {
    let kib = info.lines().find_map(|line| line.strip_prefix(name))?;
    Some(kib.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()? >> 10)
}

/// The memory limit of this process's cgroup v2 group, if it has one.
fn cgroup_limit_mib() -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let group = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = group.lines().find_map(|line| line.strip_prefix("0::"))?;
    let limit = std::fs::read_to_string(format!("/sys/fs/cgroup{}/memory.max", path.trim()));
    limit
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .map(|bytes| bytes >> 20)
}

#[cfg(test)]
mod tests {
    use super::{CLANG_JOB_MIB, JOB_MIB, clang_sized, meminfo_mib};

    #[test]
    fn clang_jobs_follow_its_larger_shards() {
        let sized = |cores, memory| super::sized(cores, memory, CLANG_JOB_MIB);
        // 8 GB machines: two at most. With 2 GB available before the build even two left 17 MB,
        // so what is available lowers it further, see below.
        assert_eq!(sized(8, Some(7_583)), 2);
        assert_eq!(sized(4, Some(8_064)), 2);
        assert_eq!(sized(8, Some(16 * 1024)), 6);
        assert_eq!(sized(14, Some(64 * 1024)), 14);
        assert_eq!(sized(8, Some(512)), 1);
        assert_eq!(sized(8, None), 4);
    }

    #[test]
    fn clang_jobs_fit_in_available_memory() {
        // The 8 GB Mac mini with its desktop running: one job, which left 666 MB.
        assert_eq!(clang_sized(8, Some(7_583), Some(2_021)), 1);
        assert_eq!(clang_sized(8, Some(7_583), Some(0)), 1);
        assert_eq!(clang_sized(8, Some(7_583), Some(5_221)), 1);
        assert_eq!(clang_sized(8, Some(7_583), Some(5_222)), 2);
        // Never more than the machine's own count.
        assert_eq!(clang_sized(8, Some(7_583), Some(7_500)), 2);
        assert_eq!(clang_sized(8, Some(16 * 1024), Some(8 * 1024)), 3);
        // Not known outside Linux.
        assert_eq!(clang_sized(8, Some(16 * 1024), None), 6);
    }

    #[test]
    fn meminfo_lines_are_read_in_mib() {
        let info = "MemTotal:        7765000 kB\nMemFree:  1 kB\nMemAvailable:    2069504 kB\n";
        assert_eq!(meminfo_mib(info, "MemTotal:"), Some(7_583));
        assert_eq!(meminfo_mib(info, "MemAvailable:"), Some(2_021));
        assert_eq!(meminfo_mib(info, "SwapTotal:"), None);
    }

    #[test]
    fn jobs_follow_cores_and_memory() {
        let sized = |cores, memory| super::sized(cores, memory, JOB_MIB);
        // 8 GB machines report about 7.4 to 7.9 GiB: four jobs.
        assert_eq!(sized(8, Some(7_583)), 4);
        assert_eq!(sized(4, Some(8_064)), 4);
        assert_eq!(sized(8, Some(6_000)), 3);
        assert_eq!(sized(8, Some(16 * 1024)), 8);
        assert_eq!(sized(14, Some(26 * 1024)), 14);
        assert_eq!(sized(4, Some(64 * 1024)), 4);
        assert_eq!(sized(8, Some(512)), 1);
        assert_eq!(sized(8, None), 4);
        assert_eq!(sized(1, None), 1);
    }
}
