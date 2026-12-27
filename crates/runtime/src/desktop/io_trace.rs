//! Host I/O timing on the machine thread. When `ALCHEMII_IO_TIMING` names a file, every disc
//! read request and every save (`persist`) call that takes longer than 1 ms writes one line:
//!
//! `field  kind  start_ns  host_ns  offset  bytes`
//!
//! `field` is the number of fields the machine thread had delivered when the call started,
//! `kind` is `disc`, `wii` (a Wii transport read), `storage` (Wii system storage) or `card`,
//! `start_ns` is monotonic nanoseconds since the trace opened and `host_ns` the call's wall
//! time. `offset` and `bytes` describe a read; for saves `bytes` is the number of storage
//! records written (`storage`) or card bytes written (`card`). The last line, `total`,
//! counts every call and its summed time per kind, including the short ones.
//! The lines collect in a buffer that is written when the process ends, so tracing adds no
//! I/O of its own to the machine thread. `scripts/io_timing.py` compares them with a
//! `ALCHEMII_FIELD_TIMING` trace of the same run.

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::{
        fmt::Write as _,
        sync::{
            Mutex, OnceLock,
            atomic::{AtomicU64, Ordering},
        },
        time::Instant,
    };

    const LOGGED_NS: u64 = 1_000_000;
    const KINDS: [&str; 4] = ["disc", "wii", "storage", "card"];

    struct Trace {
        path: std::ffi::OsString,
        start: Instant,
        lines: String,
        counts: [(u64, u64); 4],
    }

    static TRACE: OnceLock<Option<Mutex<Trace>>> = OnceLock::new();
    static FIELD: AtomicU64 = AtomicU64::new(0);

    fn trace() -> Option<&'static Mutex<Trace>> {
        TRACE
            .get_or_init(|| {
                let path = std::env::var_os("ALCHEMII_IO_TIMING")?;
                Some(Mutex::new(Trace {
                    path,
                    start: Instant::now(),
                    lines: String::from("field\tkind\tstart_ns\thost_ns\toffset\tbytes\n"),
                    counts: [(0, 0); 4],
                }))
            })
            .as_ref()
    }

    #[cfg(feature = "window-shell")]
    pub(crate) fn set_field(field: u64) {
        FIELD.store(field, Ordering::Relaxed);
    }

    pub(crate) struct Span(Option<(Instant, u64)>);

    pub(crate) fn start() -> Span {
        Span(trace().map(|_| (Instant::now(), FIELD.load(Ordering::Relaxed))))
    }

    impl Span {
        pub(crate) fn end(self, kind: super::Kind, offset: u64, bytes: u64) {
            let (Some((at, field)), Some(trace)) = (self.0, trace()) else {
                return;
            };
            let host_ns = at.elapsed().as_nanos() as u64;
            let Ok(mut trace) = trace.lock() else {
                return;
            };
            let count = &mut trace.counts[kind as usize];
            count.0 += 1;
            count.1 += host_ns;
            if host_ns > LOGGED_NS {
                let start_ns = at.saturating_duration_since(trace.start).as_nanos();
                let name = KINDS[kind as usize];
                let _ = writeln!(
                    trace.lines,
                    "{field}\t{name}\t{start_ns}\t{host_ns}\t{offset}\t{bytes}"
                );
            }
        }
    }

    /// Writes the trace. Later calls write it again with any newer lines.
    pub(crate) fn finish() {
        let Some(trace) = trace() else {
            return;
        };
        let Ok(trace) = trace.lock() else {
            return;
        };
        let mut text = trace.lines.clone();
        for (name, (count, ns)) in KINDS.iter().zip(trace.counts) {
            let _ = writeln!(text, "total\t{name}\t{count}\t{ns}\t0\t0");
        }
        if let Err(error) = std::fs::write(&trace.path, text) {
            eprintln!("io timing: {error}");
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    #[cfg(feature = "window-shell")]
    pub(crate) fn set_field(_: u64) {}
    pub(crate) struct Span;
    pub(crate) fn start() -> Span {
        Span
    }
    impl Span {
        pub(crate) fn end(self, _: super::Kind, _: u64, _: u64) {}
    }
    pub(crate) fn finish() {}
}

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Disc = 0,
    Wii = 1,
    Storage = 2,
    Card = 3,
}

#[cfg(feature = "window-shell")]
pub(crate) use imp::set_field;
pub(crate) use imp::{finish, start};
