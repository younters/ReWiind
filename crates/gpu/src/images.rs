use std::{
    cell::RefCell,
    hash::{BuildHasher, Hash, Hasher},
    sync::Arc,
};

use alchemii_gfx::{
    AddressMode, Backend, FilterMode, List, Rect, Ring, Roles, SamplerDesc, TextureDesc,
};
use alchemii_render::Image;
use alchemii_texture::{Format, Palette, PaletteFormat, decode, level_dimensions};

use crate::{
    FastBuildHasher, FastMap,
    owned::{GpuTexture, ImageView, OwnedTexture},
};

pub fn texture<B: Backend>(gfx: &B, size: [u32; 2], levels: u32, roles: Roles) -> OwnedTexture<B> {
    OwnedTexture::new(
        gfx,
        TextureDesc {
            levels,
            ..TextureDesc::new(size[0], size[1], roles)
        },
    )
}

thread_local! {
    /// Uploads, each submitted as soon as its texture's levels are recorded, so a texture is
    /// written at once as it was with a queue write.
    static UPLOADS: RefCell<List> = RefCell::new(List::new());
}

/// Uploads `levels` (level and size) of `texture` and submits them at once; `fill` writes
/// each level's texels, four bytes each, given its index in `levels`.
pub fn upload_levels<B: Backend>(
    gfx: &B,
    texture: &GpuTexture<B>,
    levels: &[(u32, [u32; 2])],
    mut fill: impl FnMut(usize, &mut [u8]),
) {
    UPLOADS.with_borrow_mut(|list| {
        for (index, &(level, [width, height])) in levels.iter().enumerate() {
            let span = gfx.reserve(list, Ring::Upload, width * height * 4, 4);
            list.upload(
                texture.id,
                level,
                Rect::sized(width, height),
                span,
                width * 4,
            );
            fill(index, gfx.span_mut(list, span));
        }
        gfx.submit(list);
        list.clear();
    });
}

pub fn write<B: Backend>(
    gfx: &B,
    texture: &GpuTexture<B>,
    level: u32,
    size: [u32; 2],
    bytes: &[u8],
) {
    upload_levels(gfx, texture, &[(level, size)], |_, texels| {
        texels.copy_from_slice(bytes);
    });
}

pub fn upload<B: Backend>(gfx: &B, image: &Image) -> ImageView<B> {
    let [width, height] = image.size;
    let texture = texture(
        gfx,
        image.size,
        image.levels.len() as u32,
        Roles::COPY_DEST | Roles::SAMPLED,
    );
    let format = Format::from_code(image.format).expect("image packets use a supported format");
    let palette = image.palette.as_ref().and_then(|palette| {
        Some(Palette {
            format: PaletteFormat::from_code(palette.format)?,
            bytes: &palette.bytes,
        })
    });
    let levels: Vec<_> = (0..image.levels.len() as u32)
        .map(|mip| {
            let (w, h) = level_dimensions(width, height, mip)
                .expect("image packets carry valid mip dimensions");
            (mip, [w, h])
        })
        .collect();
    upload_levels(gfx, &texture, &levels, |index, texels| {
        let [w, h] = levels[index].1;
        match decode(format, w, h, &image.levels[index], palette) {
            Ok(rgba) => texels.copy_from_slice(&rgba),
            Err(_) => texels.fill(0),
        }
    });
    texture.view()
}

const MAX_CONTENTS: usize = 2048;
// Leave room for submitted work and the browser compositor on unified memory.
const MAX_CONTENT_BYTES: usize = if cfg!(target_arch = "wasm32") {
    32 * 1024 * 1024
} else {
    64 * 1024 * 1024
};

// Contents are found by a fast hash of their bytes: the decoded image is reused only when
// every byte also compares equal, so a collision costs an upload, never a wrong image.
pub struct Contents<V> {
    entries: FastMap<u64, Decoded<V>>,
    // The hash of each snapshot resolved, by the address of its allocation, so that one bound
    // again (after the renderer drops its texture bindings) is found without hashing and
    // comparing its bytes. An entry counts only while the hash's decoded image is that same
    // snapshot, which it keeps alive, so a stale address never finds another image.
    snapshots: FastMap<usize, u64>,
    bytes: usize,
    clock: u64,
}

// Past this many snapshots the lookup by address starts again.
const MAX_SNAPSHOTS: usize = 4 * MAX_CONTENTS;

struct Decoded<V> {
    image: Arc<Image>,
    value: V,
    bytes: usize,
    used: u64,
}

impl<V: Clone> Contents<V> {
    pub fn new() -> Self {
        Self {
            entries: FastMap::default(),
            snapshots: FastMap::default(),
            bytes: 0,
            clock: 0,
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.snapshots.clear();
        self.bytes = 0;
        self.clock = 0;
    }

    pub fn resolve(&mut self, image: &Arc<Image>, upload: impl FnOnce(&Image) -> V) -> V {
        let address = Arc::as_ptr(image) as usize;
        if let Some(hash) = self.snapshots.get(&address)
            && let Some(decoded) = self.entries.get_mut(hash)
            && Arc::ptr_eq(&decoded.image, image)
        {
            // What hashing and comparing the same snapshot's bytes would find.
            self.clock += 1;
            decoded.used = self.clock;
            return decoded.value.clone();
        }
        let mut hash = FastBuildHasher.build_hasher();
        image.format.hash(&mut hash);
        image.size.hash(&mut hash);
        image.levels.hash(&mut hash);
        image.palette_contents().hash(&mut hash);
        let hash = hash.finish();
        if self.snapshots.len() >= MAX_SNAPSHOTS {
            self.snapshots.clear();
        }
        self.snapshots.insert(address, hash);
        self.resolve_hashed(hash, image, upload)
    }

    fn resolve_hashed(
        &mut self,
        hash: u64,
        image: &Arc<Image>,
        upload: impl FnOnce(&Image) -> V,
    ) -> V {
        self.clock += 1;
        if let Some(decoded) = self.entries.get_mut(&hash)
            && decoded.image.same_contents(image)
        {
            decoded.used = self.clock;
            return decoded.value.clone();
        }
        let value = upload(image);
        let bytes = content_bytes(image);
        if bytes > MAX_CONTENT_BYTES {
            return value;
        }
        // A hash collision replaces one cache entry. Reuse always requires exact equality.
        self.evict(hash);
        while self.entries.len() >= MAX_CONTENTS || self.bytes + bytes > MAX_CONTENT_BYTES {
            let (&oldest, _) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .expect("a content entry must be evicted to make room");
            self.evict(oldest);
        }
        self.entries.insert(
            hash,
            Decoded {
                image: Arc::clone(image),
                value: value.clone(),
                bytes,
                used: self.clock,
            },
        );
        self.bytes += bytes;
        value
    }

    fn evict(&mut self, hash: u64) {
        if let Some(old) = self.entries.remove(&hash) {
            self.bytes -= old.bytes;
        }
    }
}

fn content_bytes(image: &Image) -> usize {
    let encoded: usize = image.levels.iter().map(Vec::capacity).sum();
    let palette = image.palette.as_ref().map_or(0, |p| p.bytes.capacity());
    let [width, height] = image.size;
    let decoded: usize = (0..image.levels.len())
        .filter_map(|mip| level_dimensions(width, height, mip as u32).ok())
        .map(|(w, h)| w as usize * h as usize * 4)
        .sum();
    encoded + palette + decoded
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Sampling(u32, u32);

impl Sampling {
    pub fn new(mode: u32, lod: u32) -> Self {
        Self(mode & 0xff, lod & 0xffff)
    }

    pub fn depends_on_gradients(self, levels: usize) -> bool {
        let [mag, min] = self.filters();
        let Self(mode, lod) = self;
        lod >> 8 != 0 && (mag != min || (levels > 1 && matches!(mode >> 5 & 3, 1 | 2)))
    }

    fn filters(self) -> [FilterMode; 2] {
        [16, 128].map(|mask| {
            if self.0 & mask != 0 {
                FilterMode::Linear
            } else {
                FilterMode::Nearest
            }
        })
    }

    fn lod_range(self) -> [f32; 2] {
        let Self(mode, lod) = self;
        let max = if matches!(mode >> 5 & 3, 1 | 2) {
            (lod >> 8) as f32 / 16.0
        } else {
            0.0
        };
        [(lod as u8 as f32 / 16.0).min(max), max]
    }

    /// Samples explicit minification levels without hardware LOD clamps or blending.
    pub fn minification(self) -> Self {
        let linear = self.0 & 128;
        Self((self.0 & 15) | linear | (linear >> 3), 1 << 16)
    }

    pub fn sampler<B: Backend>(self, gfx: &B) -> alchemii_gfx::Sampler {
        let Self(mode, _) = self;
        let wrap = |mode| match mode {
            1 => AddressMode::Repeat,
            2 => AddressMode::MirrorRepeat,
            _ => AddressMode::ClampToEdge,
        };
        let [mag_filter, min_filter] = self.filters();
        let [lod_min_clamp, lod_max_clamp] = if self.1 & (1 << 16) != 0 {
            [0.0, 32.0]
        } else {
            self.lod_range()
        };
        // WebGPU does not expose a sampler LOD bias with explicit gradients.
        gfx.create_sampler(&SamplerDesc {
            address_u: wrap(mode & 3),
            address_v: wrap(mode >> 2 & 3),
            mag: mag_filter,
            min: min_filter,
            mipmap: if mode >> 5 & 3 == 2 {
                FilterMode::Linear
            } else {
                FilterMode::Nearest
            },
            lod_min: lod_min_clamp,
            lod_max: lod_max_clamp,
            ..SamplerDesc::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alchemii_render::{Palette, Range};

    fn image(id: u64, texel: u8, colour: u8) -> Arc<Image> {
        let mut level = vec![0; 32];
        let mut palette = vec![0; 512];
        level[0] = texel;
        palette[0] = colour;
        Arc::new(Image {
            key_mip: None,
            key_unavailable: false,
            retained_mips: None,
            id,
            size: [8, 4],
            format: 9,
            source: Some(Range {
                address: (id as u32) << 5,
                bytes: 32,
                generation: id,
            }),
            levels: vec![level].into(),
            palette: Some(Palette {
                format: 0,
                bytes: palette,
            }),
        })
    }

    #[test]
    fn uploads_only_when_image_or_palette_contents_change() {
        let mut contents = Contents::new();
        let upload = |image: &Image| image.id;
        assert_eq!(contents.resolve(&image(1, 0, 32), upload), 1);
        assert_eq!(contents.resolve(&image(2, 0, 32), upload), 1);
        assert_eq!(contents.resolve(&image(3, 1, 32), upload), 3);
        assert_eq!(contents.resolve(&image(4, 1, 64), upload), 4);
        assert_eq!(contents.resolve(&image(5, 0, 32), upload), 1);
    }

    #[test]
    fn a_snapshot_bound_again_finds_its_contents_while_they_are_cached() {
        let mut contents = Contents::new();
        let upload = |image: &Image| image.id;
        let first = image(1, 0, 32);
        assert_eq!(contents.resolve(&first, upload), 1);
        assert_eq!(contents.resolve(&first, upload), 1);
        assert_eq!(contents.clock, 2);
        // Another snapshot of the same contents finds them by their bytes.
        let second = image(2, 0, 32);
        assert_eq!(contents.resolve(&second, upload), 1);
        assert_eq!(contents.resolve(&second, upload), 1);
        // Once the contents are replaced, the first snapshot's address no longer finds them.
        let hash = contents.snapshots[&(Arc::as_ptr(&first) as usize)];
        contents.evict(hash);
        let changed = image(3, 1, 32);
        contents
            .snapshots
            .insert(Arc::as_ptr(&first) as usize, hash);
        assert_eq!(contents.resolve_hashed(hash, &changed, upload), 3);
        assert_eq!(contents.resolve(&first, upload), 1);
        assert_eq!(contents.resolve(&changed, upload), 3);
    }

    #[test]
    fn hashes_only_select_candidates_for_exact_comparison() {
        let mut contents = Contents::new();
        let original = image(1, 0, 32);
        let upload = |image: &Image| image.id;
        for (index, change) in [
            (0, (8, [8, 4], false, 0)),
            (1, (9, [8, 8], false, 0)),
            (2, (9, [8, 4], true, 0)),
            (3, (9, [8, 4], false, 1)),
        ] {
            let id = 2 + index;
            let mut packet = image(id, 0, 32);
            let input = Arc::get_mut(&mut packet).expect("this packet is unshared");
            let (format, size, mip, palette_format) = change;
            input.format = format;
            input.size = size;
            if mip {
                input.levels = [&input.levels[..], &[vec![0; 32]]].concat().into();
            }
            input.palette.as_mut().expect("indexed image").format = palette_format;
            assert_eq!(contents.resolve_hashed(0, &original, upload), 1);
            assert_eq!(contents.resolve_hashed(0, &packet, upload), id);
        }
        assert_eq!(contents.resolve_hashed(0, &original, upload), 1);
        assert_eq!(contents.resolve_hashed(0, &image(6, 1, 32), upload), 6);
        assert_eq!(contents.resolve_hashed(0, &image(7, 1, 64), upload), 7);
    }

    #[test]
    fn evicts_the_least_recently_used_contents() {
        let mut contents = Contents::new();
        let upload = |image: &Image| image.id;
        for id in 0..MAX_CONTENTS as u64 {
            let mut distinct = image(id, id as u8, 32);
            let input = Arc::get_mut(&mut distinct).expect("unshared");
            let mut level = input.levels[0].clone();
            level[1] = (id >> 8) as u8;
            input.levels = vec![level].into();
            assert_eq!(contents.resolve(&distinct, upload), id);
        }
        let next = MAX_CONTENTS as u64;
        assert_eq!(contents.resolve(&image(next, 0, 32), upload), 0);
        assert_eq!(contents.resolve(&image(next + 1, 0, 64), upload), next + 1);
        assert_eq!(contents.resolve(&image(next + 2, 0, 32), upload), 0);
        assert_eq!(contents.resolve(&image(next + 3, 1, 32), upload), next + 3);
        assert_eq!(contents.entries.len(), MAX_CONTENTS);
    }

    /// A release-build measurement of finding a texture's decoded contents again under a new
    /// snapshot id, as each image bind does: hashing and comparing every byte. Run with
    /// `cargo test --release -p alchemii-gpu contents_lookup_speed -- --ignored --nocapture`.
    #[test]
    #[ignore = "release measurement"]
    fn contents_lookup_speed() {
        let mut contents = Contents::new();
        let packet = |id: u64| {
            let mut packet = image(id, 0, 32);
            let input = Arc::get_mut(&mut packet).expect("unshared");
            input.size = [256, 256];
            input.levels = vec![(0..32 * 1024).map(|i| (i * 7 + i / 3) as u8).collect()].into();
            packet
        };
        let upload = |image: &Image| image.id;
        assert_eq!(contents.resolve(&packet(1), upload), 1);
        let packets: Vec<_> = (2..10).map(packet).collect();
        let rounds = 20_000;
        let start = std::time::Instant::now();
        for round in 0..rounds {
            let packet = &packets[round % packets.len()];
            assert_eq!(contents.resolve(std::hint::black_box(packet), upload), 1);
        }
        let ns = start.elapsed().as_secs_f64() * 1e9 / rounds as f64;
        println!("contents lookup of a 32 KiB texture: {ns:.0} ns");
    }
}
