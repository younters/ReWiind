//! Passive op log for moving the GPU tests to the Zig renderer (graphics step 8c).
//!
//! With the `record-ops` feature and `ALCHEMII_RECORD_OPS=<dir>`, each renderer made by
//! [`crate::Renderer::new`] writes `<dir>/<test thread>-<n>.ops`: every public call the
//! tests make, then what the back end returned. Nothing the renderer receives changes: commands
//! are encoded for the worker as the browser does, and the encoder restores what it
//! borrows. Image side data the worker format cannot carry is logged as unsupported.
//! Records use the stream framing: kind and length (u32 little endian), bytes, zeros to 8.
//! `tests/port/R2/README.md` describes the kinds and their Zig replay.

use alchemii_render::{Command, Range, WindowField, stream::Writer};

use std::{
    io::Write,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

pub const OPTIONS: u32 = 1;
pub const PUSH: u32 = 2;
pub const WINDOW: u32 = 3;
pub const DRAW: u32 = 4;
pub const DRAW_RUN: u32 = 5;
pub const FLUSH: u32 = 6;
pub const CAPTURE: u32 = 7;
pub const READ_EFB: u32 = 8;
pub const READ_COPY: u32 = 9;
pub const CONFIGURE_PRESENTATION: u32 = 10;
pub const CONFIGURE_WIDESCREEN: u32 = 11;
pub const PREPARE_WINDOW: u32 = 12;
pub const APPLY_WINDOW: u32 = 13;
pub const SETTING: u32 = 14;
pub const FINISH_WITHOUT_PIXELS: u32 = 15;
pub const REQUEST_COPY: u32 = 16;
pub const TAKE_COPIES: u32 = 17;
pub const UNSUPPORTED: u32 = 18;
pub const TAKE_READBACK: u32 = 19;
pub const PRESENT_TO: u32 = 20;
/// Results follow their request: raw bytes, then a JSON description.
pub const EXPECT_BYTES: u32 = 32;
pub const EXPECT_JSON: u32 = 33;

static FILES: AtomicU64 = AtomicU64::new(0);

pub struct Log {
    path: PathBuf,
    bytes: Vec<u8>,
    writer: Writer<Vec<u8>>,
    pictures: u64,
}

impl Log {
    pub fn open(scale: u32, efb_readbacks: bool) -> Option<Box<Self>> {
        let directory = PathBuf::from(std::env::var_os("ALCHEMII_RECORD_OPS")?);
        std::fs::create_dir_all(&directory).expect("create op log directory");
        let thread = std::thread::current();
        let name: String = thread
            .name()
            .unwrap_or("main")
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let n = FILES.fetch_add(1, Ordering::Relaxed);
        let mut log = Box::new(Self {
            path: directory.join(format!("{name}-{n}.ops")),
            bytes: Vec::new(),
            writer: Writer::for_worker(Vec::new()),
            pictures: 0,
        });
        log.json(
            OPTIONS,
            &serde_json::json!({ "scale": scale, "efb_readbacks": efb_readbacks }),
        );
        Some(log)
    }

    pub fn packet(&mut self, kind: u32, body: &[u8]) {
        let length = u32::try_from(body.len()).expect("op record under 4 GiB");
        self.bytes.extend(kind.to_le_bytes());
        self.bytes.extend(length.to_le_bytes());
        self.bytes.extend(body);
        self.bytes.resize(self.bytes.len().next_multiple_of(8), 0);
    }

    pub fn json(&mut self, kind: u32, value: &serde_json::Value) {
        let text = serde_json::to_vec(value).expect("encode op JSON");
        self.packet(kind, &text);
    }

    fn sidecars(&mut self, images: &[Option<std::sync::Arc<alchemii_render::Image>>; 8]) {
        if images
            .iter()
            .flatten()
            .any(|image| image.retained_mips.is_some() || image.key_mip.is_some())
        {
            self.unsupported("image side data");
        }
    }

    pub fn push(&mut self, command: &mut Command, field: WindowField) {
        if field != WindowField::default() {
            self.json(WINDOW, &serde_json::to_value(field).expect("window field"));
        }
        if let Command::Draw(draw) = command {
            self.sidecars(&draw.images);
        }
        // The encoder takes these; give the renderer its own copy back.
        let generations = match command {
            Command::LiveCopyGenerations(generations) => Some(generations.clone()),
            _ => None,
        };
        self.writer.push(command).expect("encode command");
        if let (Some(kept), Command::LiveCopyGenerations(generations)) = (generations, command) {
            *generations = kept;
        }
        let body = std::mem::take(self.writer.inner_mut());
        self.packet(PUSH, &body);
    }

    /// Numbers the pictures pushes return, in order, from 1.
    pub fn picture(&mut self) -> u64 {
        self.pictures += 1;
        self.pictures
    }

    pub fn draw(&mut self, draw: &crate::Draw, counts: Option<&[u16]>) {
        if let Some(counts) = counts {
            self.json(DRAW_RUN, &serde_json::json!({ "counts": counts }));
        }
        self.sidecars(&draw.images);
        self.writer
            .push_worker_draw_parts(
                &draw.state,
                draw.primitive,
                &alchemii_gx::VertexBatch::Decoded(draw.vertices.clone()),
                draw.colours,
                draw.constants,
                &draw.images,
                &draw.copy_dependencies,
            )
            .expect("encode draw");
        let body = std::mem::take(self.writer.inner_mut());
        self.packet(DRAW, &body);
    }

    pub fn capture(
        &mut self,
        kind: u32,
        picture: u64,
        result: &Result<alchemii_render::Frame, String>,
    ) {
        self.json(kind, &serde_json::json!({ "picture": picture }));
        match result {
            Ok(frame) => {
                self.packet(EXPECT_BYTES, &frame.rgb);
                let mut meta = frame.clone();
                meta.rgb = Vec::new();
                self.json(EXPECT_JSON, &serde_json::to_value(meta).expect("frame"));
            }
            Err(error) => self.json(EXPECT_JSON, &serde_json::json!({ "error": error })),
        }
    }

    pub fn efb(&mut self, kind: u32, snapshot: Option<(&[u8], &[u8], usize, usize)>) {
        self.packet(kind, &[]);
        match snapshot {
            Some((colour, depth, stride, scale)) => {
                self.packet(EXPECT_BYTES, colour);
                self.packet(EXPECT_BYTES, depth);
                self.json(
                    EXPECT_JSON,
                    &serde_json::json!({ "stride": stride, "scale": scale }),
                );
            }
            None => self.json(EXPECT_JSON, &serde_json::Value::Null),
        }
    }

    pub fn copy(&mut self, range: Range, pixels: Option<&alchemii_render::CopyPixels>) {
        self.range(READ_COPY, range);
        match pixels {
            Some(pixels) => {
                self.packet(EXPECT_BYTES, &pixels.rgba);
                self.json(EXPECT_JSON, &serde_json::json!({ "size": pixels.size }));
            }
            None => self.json(EXPECT_JSON, &serde_json::Value::Null),
        }
    }

    pub fn copies(&mut self, ready: &[(Range, alchemii_render::CopyPixels)]) {
        self.packet(TAKE_COPIES, &[]);
        for (range, pixels) in ready {
            self.packet(EXPECT_BYTES, &pixels.rgba);
            self.json(
                EXPECT_JSON,
                &serde_json::json!({ "range": range, "size": pixels.size }),
            );
        }
        self.json(EXPECT_JSON, &serde_json::json!({ "copies": ready.len() }));
    }

    pub fn presentation(
        &mut self,
        kind: u32,
        options: crate::PresentationOptions,
        hud: Option<crate::WidescreenHud>,
    ) {
        self.json(
            kind,
            &serde_json::json!({
                "anisotropy": options.anisotropy,
                "msaa": options.msaa,
                "separate_image": options.separate_image,
                "hud": hud.map(|hud| format!("{hud:?}")),
            }),
        );
    }

    pub fn window(
        &mut self,
        kind: u32,
        scale: u32,
        anisotropy: u8,
        msaa: u32,
        hud: Option<crate::WidescreenHud>,
    ) {
        self.json(
            kind,
            &serde_json::json!({
                "scale": scale,
                "anisotropy": anisotropy,
                "msaa": msaa,
                "hud": hud.map(|hud| format!("{hud:?}")),
            }),
        );
    }

    /// Reads the target back after presenting, as the tests do, tightly packed.
    pub fn present_to<B: alchemii_gfx::Backend>(
        &mut self,
        picture: u64,
        target: &crate::owned::OwnedTexture<B>,
    ) {
        use alchemii_gfx::{Aspect, Format, List, Read, ReadState, Rect, Roles};
        let [width, height] = target.size();
        if !target.roles().contains(Roles::COPY_SOURCE) || target.format() == Format::Depth32f {
            self.unsupported("present_to an unreadable target");
            return;
        }
        self.json(
            PRESENT_TO,
            &serde_json::json!({
                "picture": picture,
                "width": width,
                "height": height,
                "format": match target.format() {
                    Format::Bgra8 => "Bgra8Unorm",
                    _ => "Rgba8Unorm",
                },
            }),
        );
        let gfx = target.backend();
        let row = width * 4;
        let pitch = row.next_multiple_of(256);
        let slot = gfx.create_read_slot(pitch * height);
        let mut list = List::new();
        list.read(Read {
            texture: target.id,
            mip: 0,
            aspect: Aspect::All,
            rect: Rect::sized(width, height),
            slot,
            offset: 0,
            bytes_per_row: pitch,
        });
        let serial = gfx.submit(&list);
        gfx.wait(serial);
        while gfx.read_state(slot) == ReadState::Pending {
            gfx.poll(true);
        }
        assert_eq!(gfx.read_state(slot), ReadState::Ready, "map");
        let mut bytes = Vec::with_capacity((row * height) as usize);
        gfx.read_with(slot, |mapped| {
            for line in mapped.chunks_exact(pitch as usize) {
                bytes.extend_from_slice(&line[..row as usize]);
            }
        });
        gfx.destroy_read_slot(slot);
        self.packet(EXPECT_BYTES, &bytes);
    }

    pub fn range(&mut self, kind: u32, range: Range) {
        self.json(kind, &serde_json::to_value(range).expect("range"));
    }

    pub fn setting(&mut self, name: &str, value: serde_json::Value) {
        self.json(
            SETTING,
            &serde_json::json!({ "name": name, "value": value }),
        );
    }

    pub fn unsupported(&mut self, name: &str) {
        self.json(UNSUPPORTED, &serde_json::json!({ "name": name }));
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        if let Ok(mut file) = std::fs::File::create_new(&self.path) {
            let _ = file.write_all(&self.bytes);
        }
    }
}
