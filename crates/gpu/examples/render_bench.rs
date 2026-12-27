//! Steady-state speed of the renderer on one back end: a recorded desktop render stream
//! (`--record-render`) replayed several times in one process, offscreen, with a capture
//! (readback) after every field, as the Pi 5 comparison in `docs/rust-no-wgpu-pi.md` measured.
//!
//! `render_bench <stream.render> [--backend metal|vulkan] [--runs n] [--repeat n]`
//!
//! Each run decodes the stream `--repeat` times (default 8, untimed), then replays it. The first run warms up; the rest
//! print one line each: steady fields/s from the first to the last present, and the main
//! (recording and submitting) thread's and the whole process's CPU time over the same span.

use std::time::{Duration, Instant};

use alchemii_gfx::Backend;
use alchemii_gpu::{Options, Renderer};
use alchemii_render::stream::Reader;

#[repr(C)]
struct Timespec {
    sec: i64,
    nsec: i64,
}

unsafe extern "C" {
    fn clock_gettime(clock: i32, time: *mut Timespec) -> i32;
}

#[cfg(target_os = "macos")]
const THREAD_CPU: i32 = 16;
#[cfg(target_os = "macos")]
const PROCESS_CPU: i32 = 12;
#[cfg(not(target_os = "macos"))]
const THREAD_CPU: i32 = 3;
#[cfg(not(target_os = "macos"))]
const PROCESS_CPU: i32 = 2;

fn cpu(clock: i32) -> Duration {
    let mut time = Timespec { sec: 0, nsec: 0 };
    // SAFETY: a plain libc call writing the struct it is given.
    unsafe { clock_gettime(clock, &mut time) };
    Duration::new(time.sec as u64, time.nsec as u32)
}

struct Run {
    fields: u64,
    steady: Duration,
    main_cpu: Duration,
    process_cpu: Duration,
}

fn run<B: Backend>(renderer: &mut Renderer<B>, stream: &[u8], repeat: u32) -> Result<Run, String> {
    let mut first: Option<(Instant, Duration, Duration)> = None;
    let mut last = None;
    let mut fields = 0;
    // Decode first: the stream's JSON parse would otherwise dominate the main thread.
    let mut decoded = Vec::new();
    for _ in 0..repeat {
        let mut reader = Reader::new(stream).map_err(|e| e.to_string())?;
        while let Some(command) = reader.read().map_err(|e| e.to_string())? {
            decoded.push(command);
        }
    }
    if std::env::var_os("RENDER_BENCH_MARK").is_some() {
        eprintln!("decoded {} commands", decoded.len());
    }
    {
        for command in decoded {
            if let Some(picture) = renderer.push(command) {
                renderer.capture(picture)?;
                let now = (Instant::now(), cpu(THREAD_CPU), cpu(PROCESS_CPU));
                if first.is_none() {
                    first = Some(now);
                } else {
                    fields += 1;
                }
                last = Some(now);
            }
        }
    }
    renderer.flush();
    let (Some(first), Some(last)) = (first, last) else {
        return Err("the stream presents no fields".into());
    };
    Ok(Run {
        fields,
        steady: last.0 - first.0,
        main_cpu: last.1 - first.1,
        process_cpu: last.2 - first.2,
    })
}

fn bench<B: Backend>(
    name: &str,
    gfx: B,
    stream: &[u8],
    runs: u32,
    repeat: u32,
) -> Result<(), String> {
    let mut renderer = Renderer::new(
        gfx,
        Options {
            scale: 1,
            efb_readbacks: false,
        },
    )?;
    // The settings of the Pi comparison and the live headless native run.
    renderer.batch_field_submissions();
    renderer.share_gradient_vertices();
    renderer.set_diagnostic(|line| eprintln!("{line}"));
    for index in 0..runs {
        let r = run(&mut renderer, stream, repeat)?;
        let label = if index == 0 { "warmup" } else { "run" };
        println!(
            "{label} backend={name} fields={} steady_s={:.3} fields_per_s={:.2} main_cpu_ms={:.0} process_cpu_ms={:.0}",
            r.fields,
            r.steady.as_secs_f64(),
            r.fields as f64 / r.steady.as_secs_f64(),
            r.main_cpu.as_secs_f64() * 1e3,
            r.process_cpu.as_secs_f64() * 1e3,
        );
    }
    let stats = renderer.statistics();
    println!(
        "stats backend={name} draws={} shaders={} pipelines={}",
        stats.draws, stats.shaders, stats.pipelines
    );
    Ok(())
}

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or(
        "usage: render_bench <stream.render> [--backend metal|vulkan] [--runs n] [--repeat n]",
    )?;
    let mut backend = String::from(if cfg!(target_os = "macos") {
        "metal"
    } else {
        "vulkan"
    });
    let (mut runs, mut repeat) = (4, 8);
    while let Some(arg) = args.next() {
        let value = args.next().ok_or(format!("{arg} needs a value"))?;
        match arg.as_str() {
            "--backend" => backend = value,
            "--runs" => runs = value.parse().map_err(|_| "bad --runs")?,
            "--repeat" => repeat = value.parse().map_err(|_| "bad --repeat")?,
            _ => return Err(format!("unknown option {arg}")),
        }
    }
    let stream = std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
    match backend.as_str() {
        #[cfg(target_os = "macos")]
        "metal" => {
            let device = alchemii_metal::Device::new().ok_or("no Metal device")?;
            let mut options = alchemii_metal::Options::new(640, 528);
            if let Ok(frames) = std::env::var("ALCHEMII_METAL_FRAMES_IN_FLIGHT") {
                options.frames_in_flight = frames.parse().map_err(|_| "bad frames in flight")?;
            }
            let gfx = alchemii_metal::Metal::new(device, options).map_err(|e| e.to_string())?;
            bench("metal", gfx, &stream, runs, repeat)
        }
        "vulkan" => {
            let options = alchemii_vulkan::Options::for_build();
            let device = std::sync::Arc::new(
                alchemii_vulkan::Device::new(&options).map_err(|e| e.to_string())?,
            );
            bench(
                "vulkan",
                alchemii_vulkan::Vulkan::new(device),
                &stream,
                runs,
                repeat,
            )
        }
        other => Err(format!("unknown back end {other}")),
    }
}
