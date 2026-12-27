//! Game pictures into Rune's `NativeSurface` (docs/rune-gui-rust.md, "Frames").
//!
//! On macOS the presenter hands over IOSurfaces it is still writing, with the shared event
//! value that marks them written; Rune samples them in place behind that fence and the slot
//! returns to the ring when Rune lets go. `ALCHEMII_RUNE_FRAMES=bytes` instead waits for each
//! picture and copies it into a byte frame (the fallback, and the only path elsewhere).

use alchemii_runtime::desktop::host::FrameSink;
use rune::NativeSurface;
use rune::native_surface::{ByteFrame, Format};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub struct Sink {
    surface: NativeSurface,
    /// `ALCHEMII_RUNE_FRAMES=bytes`: copy Metal frames instead of sampling them in place.
    #[cfg(target_os = "macos")]
    bytes: bool,
    next: AtomicU64,
    covered: AtomicBool,
    #[cfg(target_os = "linux")]
    renewal: crate::refused::Renewal,
}

impl Sink {
    pub fn new(surface: NativeSurface) -> Self {
        Sink {
            surface,
            #[cfg(target_os = "macos")]
            bytes: std::env::var("ALCHEMII_RUNE_FRAMES").is_ok_and(|mode| mode == "bytes"),
            next: AtomicU64::new(1),
            covered: AtomicBool::new(false),
            #[cfg(target_os = "linux")]
            renewal: Default::default(),
        }
    }

    /// Frames handed to the surface so far.
    pub fn pushed(&self) -> u64 {
        self.next.load(Ordering::Relaxed) - 1
    }

    pub fn cover(&self, on: bool) {
        self.covered.store(on, Ordering::Release);
    }

    fn id(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    fn report(&self, result: Result<(), String>) {
        if let Err(error) = result {
            eprintln!("rune frames: {error}");
        }
    }
}

impl FrameSink for Sink {
    fn covered(&self) -> bool {
        self.covered.load(Ordering::Acquire)
    }

    fn bytes(&self, width: u32, height: u32, pitch: usize, bgra: Vec<u8>) {
        // A readback may already have been in flight when HOME opened.
        if self.covered() {
            return;
        }
        #[cfg(target_os = "linux")]
        let height = if height > 1 && self.renewal.short() {
            height - 1
        } else {
            height
        };
        let row = width as usize * 4;
        let packed = if pitch == row {
            let mut bgra = bgra;
            bgra.truncate(row * height as usize);
            bgra
        } else {
            bgra.chunks(pitch)
                .take(height as usize)
                .flat_map(|line| &line[..row])
                .copied()
                .collect()
        };
        let frame = ByteFrame::new(
            width,
            height,
            Format::Bgra,
            Default::default(),
            [packed, Vec::new()],
        );
        let id = self.id();
        self.report(self.surface.push_bytes(frame, id));
    }

    #[cfg(target_os = "macos")]
    fn metal(&self, frame: alchemii_metal::export::ExportedFrame) {
        use rune::native_surface::ProducerFence;
        use rune::native_surface::macos::PixelBuffer;
        if self.bytes {
            frame.wait();
            let (bgra, pitch) = frame.surface.read();
            self.bytes(frame.width, frame.height, pitch, bgra);
            return;
        }
        let release = frame.release();
        let id = self.id();
        // SAFETY: the surface is a live BGRA IOSurface; the presenter writes it only before
        // the fence value and not again until `release` drops, which Rune's release callback
        // does once every use of the frame has finished.
        let buffer =
            unsafe { PixelBuffer::from_iosurface(frame.surface.as_ptr(), Default::default()) };
        // SAFETY: the event is the executor's live `MTLSharedEvent`, which the presenter's
        // command buffer signals to `value` once it completes.
        let fence =
            unsafe { ProducerFence::from_metal_shared_event(frame.event_ptr(), frame.value) };
        let result = buffer.and_then(|buffer| {
            let buffer = buffer
                .with_producer_fence(fence?)
                .on_release(move || drop(release));
            self.surface.push(buffer, id)
        });
        self.report(result);
    }
}
