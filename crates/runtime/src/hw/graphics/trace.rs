//! ALCHEMII_GX_TRACE records draws, texture resources and video events in FIFO order.
//! Binary records contain three little-endian u64 words. See perf/README.md.

use alchemii_gx::{Primitive, Vertex};
use alchemii_render::Image;
use std::collections::HashMap;
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufWriter, Write};
use std::sync::Arc;

/// Whether `ALCHEMII_GX_TRACE` asks for a trace.
pub(super) fn requested() -> bool {
    !cfg!(target_arch = "wasm32") && std::env::var_os("ALCHEMII_GX_TRACE").is_some()
}

/// A hash of one draw's primitive and vertices.
pub(super) fn draw_hash(primitive: Primitive, vertices: &[Vertex]) -> u64 {
    let mut hasher = DefaultHasher::new();
    primitive.hash(&mut hasher);
    for vertex in vertices {
        vertex.position_matrix.hash(&mut hasher);
        vertex.texture_matrices.hash(&mut hasher);
        let floats = vertex
            .position
            .iter()
            .chain(vertex.normals.iter().flatten())
            .chain(vertex.textures.iter().flatten());
        for value in floats {
            value.to_bits().hash(&mut hasher);
        }
        vertex.colours.hash(&mut hasher);
    }
    hasher.finish()
}

/// A hash of one draw's primitive and its vertices in FIFO form.
pub(super) fn direct_hash(primitive: Primitive, format: u8, bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    primitive.hash(&mut hasher);
    format.hash(&mut hasher);
    bytes.hash(&mut hasher);
    hasher.finish()
}

fn image_hash(image: &Image) -> u64 {
    let mut hasher = DefaultHasher::new();
    image.size.hash(&mut hasher);
    image.format.hash(&mut hasher);
    image
        .source
        .as_ref()
        .map(|range| (range.address, range.bytes))
        .hash(&mut hasher);
    image.levels.hash(&mut hasher);
    image.palette_contents().hash(&mut hasher);
    hasher.finish()
}

pub(super) struct Trace {
    draws: BufWriter<File>,
    slots: BufWriter<File>,
    fields: BufWriter<File>,
    draw_count: u64,
    slot_count: u64,
    /// Image hashes of this field, by image, and the images themselves so that an address is
    /// not reused while it is a key.
    images: HashMap<usize, u64>,
    kept: Vec<Arc<Image>>,
}

impl Trace {
    pub fn create() -> Option<Self> {
        let open = |name: &str| {
            File::create(name)
                .ok()
                .map(|file| BufWriter::with_capacity(1 << 20, file))
        };
        Some(Self {
            draws: open("gx-trace-draws.bin")?,
            slots: open("gx-trace-slots.bin")?,
            fields: open("gx-trace-fields.txt")?,
            draw_count: 0,
            slot_count: 0,
            images: HashMap::new(),
            kept: Vec::new(),
        })
    }

    fn record(out: &mut BufWriter<File>, words: [u64; 3]) {
        for word in words {
            // A debug trace that cannot be written is simply incomplete.
            let _ = out.write_all(&word.to_le_bytes());
        }
    }

    /// Decoded draw records: (block, hash, vertices).
    pub fn draws(&mut self, records: &[[u64; 3]]) {
        for &record in records {
            Self::record(&mut self.draws, record);
        }
        self.draw_count += records.len() as u64;
    }

    /// A slot filled with `images` and `dependencies`, begun in `block`.
    pub fn slot(&mut self, block: u64, images: &[Option<Arc<Image>>; 8], dependencies: &[u64]) {
        let mut hasher = DefaultHasher::new();
        let mut first = 0;
        for image in images {
            let Some(image) = image else {
                0u64.hash(&mut hasher);
                continue;
            };
            if first == 0 {
                first = image
                    .source
                    .as_ref()
                    .map_or(1, |range| u64::from(range.address));
            }
            let key = Arc::as_ptr(image) as usize;
            let hash = *self.images.entry(key).or_insert_with(|| {
                self.kept.push(Arc::clone(image));
                image_hash(image)
            });
            hash.hash(&mut hasher);
        }
        dependencies.hash(&mut hasher);
        Self::record(&mut self.slots, [block, hasher.finish(), first]);
        self.slot_count += 1;
    }

    /// A video event in `field` at `time`; everything consumed before it has been recorded.
    pub fn field(&mut self, field: u64, time: u64) {
        let _ = writeln!(
            self.fields,
            "{field} {time} {} {}",
            self.draw_count, self.slot_count
        );
        self.images.clear();
        self.kept.clear();
        // The game may exit without dropping the machine.
        let _ = self.draws.flush();
        let _ = self.slots.flush();
        let _ = self.fields.flush();
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        let _ = self.draws.flush();
        let _ = self.slots.flush();
        let _ = self.fields.flush();
    }
}
