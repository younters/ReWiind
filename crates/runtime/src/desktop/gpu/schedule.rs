/// How a thread was scheduled, from Linux's per-thread `schedstat` and `status`: time on a
/// CPU, time runnable but waiting for one, the times it ran, and its voluntary (blocking) and
/// involuntary (preempted) switches.
#[derive(Clone, Copy, Debug, Default)]
pub struct Schedule {
    pub cpu_ns: u64,
    pub runnable_ns: u64,
    pub slices: u64,
    pub voluntary: u64,
    pub involuntary: u64,
}

impl Schedule {
    /// The thread at `/proc/...` path `thread` (`thread-self` or `self/task/<id>`); None where
    /// the system does not report it.
    fn read(thread: &str) -> Option<Self> {
        let stat = std::fs::read_to_string(format!("/proc/{thread}/schedstat")).ok()?;
        let mut fields = stat.split_whitespace().map(str::parse::<u64>);
        let mut next = || fields.next().and_then(Result::ok);
        let (cpu_ns, runnable_ns, slices) = (next()?, next()?, next()?);
        let status = std::fs::read_to_string(format!("/proc/{thread}/status")).ok()?;
        let field = |name: &str| {
            status.lines().find_map(|line| {
                line.strip_prefix(name)?
                    .strip_prefix(':')?
                    .trim()
                    .parse::<u64>()
                    .ok()
            })
        };
        Some(Self {
            cpu_ns,
            runnable_ns,
            slices,
            voluntary: field("voluntary_ctxt_switches")?,
            involuntary: field("nonvoluntary_ctxt_switches")?,
        })
    }

    /// The calling thread's schedule.
    pub fn this_thread() -> Option<Self> {
        Self::read("thread-self")
    }

    /// The schedule of this process's thread with Linux thread id `id` ([`thread_id`]), while
    /// it runs.
    pub fn of_thread(id: u64) -> Option<Self> {
        (id != 0).then(|| Self::read(&format!("self/task/{id}")))?
    }
}

/// This thread's Linux thread id, from `/proc/thread-self`, or zero.
pub fn thread_id() -> u64 {
    std::fs::read_link("/proc/thread-self")
        .ok()
        .and_then(|path| path.file_name()?.to_str()?.parse().ok())
        .unwrap_or(0)
}
