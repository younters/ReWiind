//! Machine side of the graphics worker protocol. Only the worker imports
//! access the shared buffers. The guest always observes completed read-backs.

use super::FastMode;
use crate::rendering::{
    Command, CopyPixels, Frame, HEIGHT, Image, Range, Sink, WIDTH, WindowField, stream::Writer,
};
use alchemii_gx::{Primitive, State, VertexBatch};
use std::sync::Arc;

pub const COMMANDS: u32 = 0;
pub const CAPTURE: u32 = 1;
pub const PEEK: u32 = 2;
pub const COPY: u32 = 3;
pub const RESET: u32 = 4;
pub const WINDOW_FIELD: u32 = 7;
pub const CONFIGURE: u32 = 10;
/// Commands that end with a presented field, of which the worker has a few at most to draw.
pub const FIELD: u32 = 11;
/// The worker gets its commands in parts of about this many bytes, so that it draws a field
/// while the machine still runs it and the last part leaves it little to do before the field
/// can be shown.
const BATCH_BYTES: usize = 256 * 1024;
/// What a vertex of a run the worker keeps counts towards a part: about its size in a run that
/// is sent whole, as drawing it costs the worker the same.
const KEPT_VERTEX_BYTES: usize = 24;

/// Where the packets go: the worker's ring in the browser, a file when recording streams.
pub trait Port {
    /// Requests which have a reply complete before this returns its length.
    fn request(&mut self, kind: u32, bytes: &[u8]) -> usize;
    /// Copies the completed reply into this exclusive buffer.
    fn receive(&mut self, bytes: &mut [u8]);
    /// A field was presented, with its pixels when capturing.
    fn presented(&mut self, frame: Frame, captured: bool);
}

pub struct Graphics<P> {
    port: P,
    writer: Writer<Vec<u8>>,
    /// What the kept runs since the last flush count towards [`BATCH_BYTES`].
    kept_bytes: usize,
    capture: bool,
    render_scale: u32,
    field: WindowField,
    sent_field: WindowField,
}

impl<P: Port> Graphics<P> {
    pub fn new(port: P, capture: bool, render_scale: u32, fast: FastMode) -> Self {
        let mut graphics = Self {
            port,
            writer: Writer::for_worker(Vec::with_capacity(BATCH_BYTES + 64 * 1024)),
            kept_bytes: 0,
            capture,
            render_scale,
            field: WindowField::default(),
            sent_field: WindowField::default(),
        };
        graphics.submit(Command::Reset);
        graphics.flush(RESET);
        graphics.port.request(
            CONFIGURE,
            &[u8::from(fast.depth) | u8::from(fast.transform) << 1],
        );
        graphics
    }

    /// Hand the worker the commands since the last flush once they are enough work.
    fn flush_batch(&mut self) {
        if self.writer.inner_mut().len() + self.kept_bytes >= BATCH_BYTES {
            self.flush(COMMANDS);
        }
    }

    fn flush(&mut self, kind: u32) -> usize {
        self.kept_bytes = 0;
        let bytes = self.writer.inner_mut();
        if bytes.is_empty() {
            return 0;
        }
        let result = self.port.request(kind, bytes);
        bytes.clear();
        result
    }
}

impl<P: Port> Sink for Graphics<P> {
    fn submit(&mut self, mut command: Command) {
        self.writer
            .push(&mut command)
            .expect("could not encode graphics commands");
        if let Command::Present(mut present) = command {
            if !self.capture && self.field != self.sent_field {
                let metadata = serde_json::to_vec(&self.field).expect("encode window metadata");
                self.port.request(WINDOW_FIELD, &metadata);
                self.sent_field = self.field;
            }
            let returned = self.flush(if self.capture { CAPTURE } else { FIELD });
            if self.capture {
                let frame = &mut present.frame;
                assert_eq!(
                    returned,
                    frame.width * frame.height * 3,
                    "GPU field size mismatch"
                );
                frame.rgb.resize(returned, 0);
                self.port.receive(&mut frame.rgb);
            }
            self.port.presented(present.frame, self.capture);
        } else {
            self.flush_batch();
        }
    }

    fn window_field(&mut self, field: WindowField) {
        self.field = field;
    }

    fn tracks_copy_dependencies(&self) -> bool {
        !self.capture
    }

    fn submit_batch(&mut self, command: Command<VertexBatch>) {
        if let Command::Draw(draw) = command {
            self.writer
                .push_worker_draw(&draw)
                .expect("could not encode graphics draw");
            self.flush_batch();
        } else {
            self.submit(command.map_vertices(VertexBatch::decode));
        }
    }

    fn submit_draw(
        &mut self,
        state: &State,
        primitive: Primitive,
        vertices: VertexBatch,
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: [Option<Arc<Image>>; 8],
        copy_dependencies: Vec<u64>,
    ) {
        self.writer
            .push_worker_draw_parts(
                state,
                primitive,
                &vertices,
                colours,
                constants,
                &images,
                &copy_dependencies,
            )
            .expect("could not encode graphics draw");
        self.flush_batch();
    }

    fn borrows_direct_vertices(&self) -> bool {
        true
    }

    fn submit_direct_draw(
        &mut self,
        state: &State,
        primitive: Primitive,
        format: u8,
        count: usize,
        bytes: &[u8],
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: &[Option<Arc<Image>>; 8],
        copy_dependencies: &[u64],
    ) {
        self.writer
            .push_worker_direct_draw(
                state,
                primitive,
                format,
                count,
                bytes,
                colours,
                constants,
                images,
                copy_dependencies,
            )
            .expect("could not encode graphics draw");
        self.flush_batch();
    }

    fn submit_direct_run(
        &mut self,
        state: &State,
        primitive: Primitive,
        format: u8,
        counts: &[u16],
        bytes: &[u8],
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: &[Option<Arc<Image>>; 8],
        copy_dependencies: &[u64],
    ) {
        self.writer
            .push_worker_direct_run(
                state,
                primitive,
                format,
                counts,
                bytes,
                colours,
                constants,
                images,
                copy_dependencies,
            )
            .expect("could not encode graphics draw");
        self.flush_batch();
    }

    fn keeps_runs(&self) -> bool {
        true
    }

    fn submit_new_run(
        &mut self,
        state: &State,
        primitive: Primitive,
        format: u8,
        counts: &[u16],
        bytes: &[u8],
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: &[Option<Arc<Image>>; 8],
        copy_dependencies: &[u64],
    ) -> Option<u64> {
        let run = self
            .writer
            .push_worker_new_run(
                state,
                primitive,
                format,
                counts,
                bytes,
                colours,
                constants,
                images,
                copy_dependencies,
            )
            .expect("could not encode graphics draw");
        self.flush_batch();
        Some(run)
    }

    fn submit_kept_run(
        &mut self,
        state: &State,
        primitive: Primitive,
        format: u8,
        vertices: usize,
        run: u64,
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: &[Option<Arc<Image>>; 8],
        copy_dependencies: &[u64],
    ) -> bool {
        let kept = self
            .writer
            .push_worker_kept_run(
                state,
                primitive,
                format,
                vertices,
                run,
                colours,
                constants,
                images,
                copy_dependencies,
            )
            .expect("could not encode graphics draw");
        if kept {
            self.kept_bytes += vertices * KEPT_VERTEX_BYTES;
        }
        self.flush_batch();
        kept
    }

    fn samples_retained_textures(&self) -> bool {
        true
    }

    fn samples_retained_mips(&self) -> bool {
        true
    }

    fn samples_cropped_retained_textures(&self, size: [u32; 2]) -> bool {
        self.retains_overlapping_copies(size)
    }

    fn reads_frame_copies(&self) -> bool {
        true
    }

    fn retains_overlapping_copies(&self, [width, height]: [u32; 2]) -> bool {
        // The worker's internal scale is set by the display settings. Copies
        // within the EFB dimensions fit at any scale supported by its renderer.
        width <= WIDTH && height <= HEIGHT
    }

    fn presents_retained_frames(&self) -> bool {
        true
    }

    fn pending_copy_pixel_budget(&self) -> Option<usize> {
        // Budget the immutable RGBA textures at the guest renderer's startup
        // scale. Small copies need not evict an older one just to free a slot.
        let scale = self.render_scale as usize;
        Some((64 * 1024 * 1024 / 4) / scale / scale)
    }

    fn release_copy(&mut self, range: Range) {
        self.submit(Command::ReleaseCopy(range));
    }

    fn read_copy(&mut self, range: Range) -> Option<CopyPixels> {
        self.flush(COMMANDS);
        let length = self.port.request(
            COPY,
            &serde_json::to_vec(&range).expect("cannot encode GPU copy range"),
        );
        assert!(length >= 8, "GPU copy reply omitted its dimensions");
        let mut bytes = vec![0; length];
        self.port.receive(&mut bytes);
        let dimensions = [0, 4].map(|at| {
            u32::from_le_bytes(bytes[at..at + 4].try_into().expect("fixed-width slice")) as usize
        });
        assert_eq!(
            dimensions[0]
                .checked_mul(dimensions[1])
                .and_then(|n| n.checked_mul(4)),
            Some(length - 8)
        );
        bytes.drain(..8);
        // A host without that copy answers 0×0: the guest then reads memory as it is.
        if dimensions == [0, 0] {
            return None;
        }
        Some(CopyPixels {
            size: dimensions,
            rgba: bytes,
        })
    }

    fn read_efb(&mut self, state: &State, pe: &[u16; 5], address: u32) -> u32 {
        self.flush(COMMANDS);
        let mut query = [0; 18];
        query[..4].copy_from_slice(&(state.bp(0x43) & 7).to_le_bytes());
        query[4..8].copy_from_slice(&address.to_le_bytes());
        for (dst, value) in query[8..].as_chunks_mut::<2>().0.iter_mut().zip(pe) {
            *dst = value.to_le_bytes();
        }
        let mut result = [0; 4];
        assert_eq!(
            self.port.request(PEEK, &query),
            result.len(),
            "GPU EFB reply size mismatch"
        );
        self.port.receive(&mut result);
        u32::from_le_bytes(result)
    }
}
