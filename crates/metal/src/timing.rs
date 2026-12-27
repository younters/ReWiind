//! GPU time by kind of command buffer, for measurement. `ALCHEMII_GPU_TIMING=<file>` writes
//! one line per finished command buffer: its serial, what it did, when it was committed and
//! when the GPU started and finished it, in microseconds since the first line's clock
//! (`mach_absolute_time`, the clock Metal's timestamps use). `scripts/gpu_time.py` reads it.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::sync::OnceLock;

use objc2_metal::MTLCommandBuffer as _;

use crate::Serial;
use crate::queue::CommandBuffer;

/// Whether `ALCHEMII_GPU_TIMING` names a file.
pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ALCHEMII_GPU_TIMING").is_some())
}

/// The trace, open while `ALCHEMII_GPU_TIMING` names a file that can be created.
pub(crate) fn open() -> Option<BufWriter<File>> {
    let path = std::env::var_os("ALCHEMII_GPU_TIMING")?;
    match File::create(path) {
        Ok(file) => {
            let mut out = BufWriter::with_capacity(1 << 20, file);
            let _ = writeln!(out, "serial\tkind\tpasses\tkernel_us\tstart_us\tend_us");
            Some(out)
        }
        Err(error) => {
            eprintln!("GPU timing: {error}");
            None
        }
    }
}

/// Writes the line of `command`, which has completed.
pub(crate) fn record(
    out: &mut BufWriter<File>,
    serial: Serial,
    (kind, passes): (&'static str, u32),
    command: &CommandBuffer,
) {
    // SAFETY: property reads on a completed command buffer.
    let [kernel, start, end] = unsafe {
        [
            command.kernelStartTime(),
            command.GPUStartTime(),
            command.GPUEndTime(),
        ]
    }
    .map(|seconds| seconds * 1e6);
    let _ = writeln!(
        out,
        "{serial}\t{kind}\t{passes}\t{kernel:.1}\t{start:.1}\t{end:.1}"
    );
}
