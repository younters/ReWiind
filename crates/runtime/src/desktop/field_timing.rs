//! Per-field host timing (spec 05 sections 7 and 8). When `ALCHEMII_FIELD_TIMING` names a
//! file, the GPU worker timestamps each field just before handing it to the machine
//! thread and writes one line after the handoff. This keeps trace I/O out of the handoff.
//! The lines collect in a 1 MiB `BufWriter`, which holds a whole timed run (about 530 KB for
//! 110 s of Wii Sports), so the file is written when the trace finishes or drops, not on the
//! field path. `scripts/field_timing.py` reads them.
//!
//! The `field` column counts delivered fields from 1, `number` is the frame's zero-based field
//! number, `host_ns` is monotonic nanoseconds since the trace opened. The rest are the worker's
//! cumulative counters: `wait_ns`, `wait_polls` and `wait_blocked` are `gpu_field_wait_*`,
//! `flushes` counts draw batches and fill-only passes, and `pipelines` and `shaders` count
//! compilations. `copy_reads` counts synchronous copy reads, including failures, and
//! `copy_ns` measures worker time servicing those reads. `general_draws` counts draws with the
//! general pipeline and `general_misses` changes of state that waited because it was missing too.
//!
//! The usual non-Metal `--no-frame-pixels` path waits one field behind. Field N's
//! timestamp follows submission of N and completion of N-1. Fast depth snapshots
//! have their own completion path.

use alchemii_gpu::Statistics;
use std::{
    fs::File,
    io::{self, BufWriter, Write},
    time::Instant,
};

/// Bytes buffered before a write. Longer runs write once per this many bytes.
const BUFFER: usize = 1 << 20;

const HEADER: &str = "field\tnumber\thost_ns\twait_ns\twait_polls\twait_blocked\tdraws\t\
                      flushes\treadback_flushes\tmapped_misses\tsubmits\tpipelines\tshaders\t\
                      copy_reads\tcopy_ns\tgeneral_draws\tgeneral_misses";

pub(super) struct FieldTrace {
    out: BufWriter<File>,
    start: Instant,
    copy_reads: u64,
    copy_ns: u64,
}

impl FieldTrace {
    pub(super) fn from_environment() -> Option<Self> {
        let path = std::env::var_os("ALCHEMII_FIELD_TIMING")?;
        let opened = File::create(path).and_then(|file| {
            let mut out = BufWriter::with_capacity(BUFFER, file);
            writeln!(out, "{HEADER}")?;
            Ok(out)
        });
        match opened {
            Ok(out) => Some(Self {
                out,
                start: Instant::now(),
                copy_reads: 0,
                copy_ns: 0,
            }),
            Err(error) => {
                eprintln!("field timing: {error}");
                None
            }
        }
    }

    pub(super) fn elapsed_ns(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }

    pub(super) fn finish(mut self) {
        if let Err(error) = self.out.flush() {
            eprintln!("field timing: {error}");
        }
    }
}

/// Time only the renderer call, excluding the request queue and reply.
pub(super) fn read_copy<T>(trace: &mut Option<FieldTrace>, read: impl FnOnce() -> T) -> T {
    let Some(trace) = trace else {
        return read();
    };
    let start = Instant::now();
    let result = read();
    trace.copy_ns += start.elapsed().as_nanos() as u64;
    trace.copy_reads += 1;
    result
}

/// Records one delivered field. A write error is reported once and ends the trace.
pub(super) fn record(
    trace: &mut Option<FieldTrace>,
    field: u64,
    number: u64,
    host_ns: u64,
    stats: &Statistics,
) {
    let Some(t) = trace else {
        return;
    };
    if let Err(error) = write_line(
        &mut t.out,
        field,
        number,
        host_ns,
        stats,
        t.copy_reads,
        t.copy_ns,
    ) {
        eprintln!("field timing: {error}");
        *trace = None;
    }
}

fn write_line(
    out: &mut impl Write,
    field: u64,
    number: u64,
    host_ns: u64,
    stats: &Statistics,
    copy_reads: u64,
    copy_ns: u64,
) -> io::Result<()> {
    let waits = stats.field_waits;
    let f = stats.flushes;
    let flushes = f.draw_limit
        + f.upload_limit
        + f.image_limit
        + f.copy
        + f.readback
        + f.reset
        + f.other
        + f.fill_passes;
    writeln!(
        out,
        "{field}\t{number}\t{host_ns}\t{}\t{}\t{}\t{}\t{flushes}\t{}\t{}\t{}\t{}\t{}\t\
         {copy_reads}\t{copy_ns}\t{}\t{}",
        waits.time.as_nanos(),
        waits.polls,
        waits.blocked,
        stats.draws,
        f.readback,
        f.mapped_misses,
        stats.submits,
        stats.pipelines,
        stats.shaders,
        stats.general_draws,
        stats.general_misses,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_match_the_header() {
        let mut stats = Statistics::default();
        stats.field_waits.time = std::time::Duration::from_micros(3);
        stats.flushes.copy = 2;
        stats.flushes.readback = 1;
        stats.flushes.fill_passes = 3;
        let mut out = Vec::new();
        write_line(&mut out, 1, 7, 42, &stats, 4, 5000).unwrap();
        let line = String::from_utf8(out).unwrap();
        assert_eq!(
            line,
            "1\t7\t42\t3000\t0\t0\t0\t6\t1\t0\t0\t0\t0\t4\t5000\t0\t0\n"
        );
        assert_eq!(
            line.trim_end().split('\t').count(),
            HEADER.split('\t').count()
        );
    }
}
