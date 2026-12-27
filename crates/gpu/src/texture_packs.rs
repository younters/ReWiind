//! Local texture assets resolved from original guest texture bytes.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, BufReader},
    path::{Path, PathBuf},
};

use png::{BitDepth, ColorType, Decoder, Encoder};
use alchemii_gfx::{Backend, Roles};
use alchemii_render::{Draw, Image, keyed_levels};
use alchemii_shader::Key;
use alchemii_texture::{
    Format, Palette, PaletteFormat, decode, indexed_texels, level_dimensions, level_size,
};
use sha2::{Digest, Sha256};

use crate::{Renderer, ReplacementView, ReplacementViews, images, owned::ImageView};

type TextureKey = [u8; 32];
const CACHE_ENTRIES: usize = 256;
const CACHE_BYTES: u64 = 64 * 1024 * 1024;

/// Local directories resolved using the native shell's effective storage directory.
pub struct Paths {
    pub pack: Option<PathBuf>,
    pub dumps: Option<PathBuf>,
}

impl<B: Backend> Renderer<B> {
    /// Set local asset paths before configuring presentation or submitting draws.
    pub fn configure_texture_assets(&mut self, paths: Paths) {
        #[cfg(feature = "record-ops")]
        if let Some(log) = self.record.lock().expect("op log").as_deref_mut() {
            log.unsupported("configure_texture_assets");
        }
        self.texture_assets = Some(Box::new(Assets::new(paths)));
    }
}

pub(crate) struct Assets<B: Backend> {
    paths: Paths,
    snapshots: HashMap<(u64, usize), Option<TextureKey>>,
    loaded: HashMap<TextureKey, Option<ReplacementView<B>>>,
    loaded_bytes: u64,
    next_replacement_id: u64,
    dumped: HashSet<TextureKey>,
    bad_pack: HashSet<TextureKey>,
    bad_dump: HashSet<TextureKey>,
}

impl<B: Backend> Assets<B> {
    fn new(paths: Paths) -> Self {
        Self {
            paths,
            snapshots: HashMap::new(),
            loaded: HashMap::new(),
            loaded_bytes: 0,
            next_replacement_id: 1,
            dumped: HashSet::new(),
            bad_pack: HashSet::new(),
            bad_dump: HashSet::new(),
        }
    }

    pub(crate) fn replaces_textures(&self) -> bool {
        self.paths.pack.is_some()
    }

    pub(crate) fn reset(&mut self) {
        self.snapshots.clear();
    }

    pub(crate) fn observe(
        &mut self,
        renderer: &mut Renderer<B>,
        draw: &Draw,
    ) -> ReplacementViews<B> {
        let bp = |index| draw.state.bp(index);
        let direct = Key::new(&bp, draw.state.xf(0x103f)).direct_colour_maps();
        std::array::from_fn(|map| {
            if direct & (1 << map) == 0 {
                return None;
            }
            let image = draw.images[map].as_deref()?;
            if renderer.uses_retained_copy(image) {
                return None;
            }
            let unit = (map / 4 * 32 + map % 4) as u8;
            let count = keyed_levels(bp(0x80 + unit), bp(0x84 + unit), image.size)?;
            if self.snapshots.len() >= CACHE_ENTRIES {
                self.snapshots.clear();
            }
            let key = (*self
                .snapshots
                .entry((image.id, count))
                .or_insert_with(|| GuestImage::new(image, count).map(|image| image.key())))?;
            if let Some(root) = &self.paths.dumps
                && !self.dumped.contains(&key)
                && let Some(guest) = GuestImage::new(image, count)
            {
                let path = root.join(hex_key(key));
                match guest.dump(&path) {
                    Ok(()) => {
                        if self.dumped.len() >= CACHE_ENTRIES {
                            self.dumped.clear();
                        }
                        self.dumped.insert(key);
                    }
                    Err(error) => {
                        if self.bad_dump.insert(key) {
                            report(
                                renderer,
                                format!("texture dump {}: {error}", path.display()),
                            );
                        }
                    }
                }
            }
            let root = self.paths.pack.as_ref()?;
            if let Some(replacement) = self.loaded.get(&key) {
                return replacement.clone();
            }
            let path = root.join(hex_key(key));
            let loaded = match load_entry(renderer.backend(), &path, image.size, count) {
                Ok(replacement) => replacement.map(|(view, bytes)| {
                    let id = self.next_replacement_id;
                    self.next_replacement_id += 1;
                    ReplacementView { id, view, bytes }
                }),
                Err(error) => {
                    if self.bad_pack.insert(key) {
                        report(
                            renderer,
                            format!("texture pack entry {}: {error}", path.display()),
                        );
                    }
                    None
                }
            };
            let bytes = loaded.as_ref().map_or(0, |entry| entry.bytes);
            if self.loaded.len() >= CACHE_ENTRIES || self.loaded_bytes + bytes > CACHE_BYTES {
                self.loaded.clear();
                self.loaded_bytes = 0;
            }
            self.loaded.insert(key, loaded.clone());
            self.loaded_bytes += bytes;
            loaded
        })
    }
}

fn report<B: Backend>(renderer: &mut Renderer<B>, message: String) {
    if let Some(log) = &mut renderer.diagnostic {
        log(&message);
    }
}

struct GuestImage<'a> {
    packet: &'a Image,
    count: usize,
    format: Format,
    palette: Option<Palette<'a>>,
}

impl<'a> GuestImage<'a> {
    fn new(packet: &'a Image, count: usize) -> Option<Self> {
        if packet.key_unavailable {
            return None;
        }
        let format = Format::from_code(packet.format)?;
        let palette = if format.uses_palette() {
            let palette = packet.palette.as_ref()?;
            Some(Palette {
                format: PaletteFormat::from_code(palette.format)?,
                bytes: &palette.bytes,
            })
        } else {
            None
        };
        let image = Self {
            packet,
            count,
            format,
            palette,
        };
        for index in 0..count {
            let (width, height) =
                level_dimensions(packet.size[0], packet.size[1], index as u32).ok()?;
            if image.bytes(index)?.len() != level_size(format, width, height).ok()? {
                return None;
            }
        }
        Some(image)
    }

    fn bytes(&self, index: usize) -> Option<&[u8]> {
        if index == self.packet.levels.len() {
            self.packet.key_mip.as_deref()
        } else {
            self.packet.levels.get(index).map(Vec::as_slice)
        }
    }

    fn levels(&self) -> impl Iterator<Item = ([u32; 2], &[u8])> {
        (0..self.count).map(|index| {
            let size = self.packet.size.map(|side| (side >> index).max(1));
            (size, self.bytes(index).expect("validated texture level"))
        })
    }

    fn key(&self) -> TextureKey {
        let mut hash = Sha256::new();
        hash.update(b"AlchemiiTexture\x01");
        hash.update([self.packet.format as u8]);
        for side in self.packet.size {
            hash.update((side as u16).to_be_bytes());
        }
        hash.update([self.count as u8]);
        let mut referenced = match self.format {
            Format::C4 => vec![false; 16],
            Format::C8 => vec![false; 256],
            Format::C14x2 => vec![false; 16384],
            _ => Vec::new(),
        };
        for ([width, height], bytes) in self.levels() {
            hash.update(bytes);
            if self.palette.is_some()
                && let Some(indices) = indexed_texels(self.format, width, height, bytes)
            {
                for index in indices {
                    referenced[usize::from(index)] = true;
                }
            }
        }
        if let Some(palette) = self.palette {
            let format = self
                .packet
                .palette
                .as_ref()
                .expect("validated palette")
                .format;
            hash.update([format as u8]);
            hash.update((referenced.iter().filter(|&&used| used).count() as u16).to_be_bytes());
            for (index, _) in referenced.iter().enumerate().filter(|(_, used)| **used) {
                hash.update((index as u16).to_be_bytes());
                if let Some(value) = palette.bytes.get(index * 2..index * 2 + 2) {
                    hash.update([1]);
                    hash.update(value);
                } else {
                    hash.update([0]);
                }
            }
        } else {
            hash.update([255, 0, 0]);
        }
        hash.finalize().into()
    }

    fn dump(&self, root: &Path) -> io::Result<()> {
        fs::create_dir_all(root)?;
        for (level, ([width, height], bytes)) in self.levels().enumerate() {
            let path = root.join(format!("{level}.png"));
            match fs::symlink_metadata(&path) {
                Ok(_) => continue,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            let rgba = decode(self.format, width, height, bytes, self.palette)
                .map_err(io::Error::other)?;
            write_new(&path, |file| {
                let mut encoder = Encoder::new(file, width, height);
                encoder.set_color(ColorType::Rgba);
                encoder.set_depth(BitDepth::Eight);
                let mut writer = encoder.write_header().map_err(io::Error::other)?;
                writer.write_image_data(&rgba).map_err(io::Error::other)?;
                writer.finish().map_err(io::Error::other)
            })?;
        }
        Ok(())
    }
}

fn hex_key(key: TextureKey) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(64);
    for byte in key {
        write!(text, "{byte:02x}").expect("writing to a string");
    }
    text
}

fn load_entry<B: Backend>(
    gfx: &B,
    root: &Path,
    guest_size: [u32; 2],
    count: usize,
) -> io::Result<Option<(ImageView<B>, u64)>> {
    match fs::symlink_metadata(root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => {
            result?;
        }
    }
    let limit = gfx.limit(alchemii_gfx::Limit::MaxTextureSize);
    let (base, rgba) = read_level(&root.join("0.png"), |size| {
        let scale = size[0] / guest_size[0];
        (1..=8).contains(&scale)
            && size == guest_size.map(|side| side * scale)
            && size[0].max(size[1]) <= limit
    })?;
    let texture = images::texture(gfx, base, count as u32, Roles::COPY_DEST | Roles::SAMPLED);
    let mut bytes = rgba.len() as u64;
    images::write(gfx, &texture, 0, base, &rgba);
    drop(rgba);
    for level in 1..count {
        let expected = base.map(|side| (side >> level).max(1));
        let (size, rgba) = read_level(&root.join(format!("{level}.png")), |size| size == expected)?;
        bytes += rgba.len() as u64;
        images::write(gfx, &texture, level as u32, size, &rgba);
    }
    Ok(Some((texture.view(), bytes)))
}

fn read_level(
    path: &Path,
    dimensions_valid: impl FnOnce([u32; 2]) -> bool,
) -> io::Result<([u32; 2], Vec<u8>)> {
    let result = (|| {
        let mut decoder = Decoder::new(BufReader::new(File::open(path)?));
        decoder.set_ignore_iccp_chunk(true);
        decoder.set_ignore_text_chunk(true);
        let mut reader = decoder.read_info().map_err(io::Error::other)?;
        let info = reader.info();
        let size = [info.width, info.height];
        if info.color_type != ColorType::Rgba
            || info.bit_depth != BitDepth::Eight
            || info.animation_control.is_some()
            || !dimensions_valid(size)
        {
            return Err(io::Error::other(
                "expected static RGBA8 PNG with supported dimensions",
            ));
        }
        let length = reader
            .output_buffer_size()
            .ok_or_else(|| io::Error::other("PNG is too large"))?;
        let mut rgba = vec![0; length];
        reader.next_frame(&mut rgba).map_err(io::Error::other)?;
        reader.finish().map_err(io::Error::other)?;
        if reader.info().animation_control.is_some() {
            return Err(io::Error::other("animated PNG is unsupported"));
        }
        Ok((size, rgba))
    })();
    result.map_err(|error: io::Error| io::Error::other(format!("{}: {error}", path.display())))
}

fn write_new(
    destination: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let root = destination.parent().expect("a dump has a key directory");
    let (temp, mut file) = (0..)
        .find_map(|index| {
            let temp = root.join(format!(".alchemii-pending-{}-{index}", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&temp) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => None,
                result => Some(result.map(|file| (temp, file))),
            }
        })
        .expect("an unused temporary filename")?;
    let result = (|| {
        write(&mut file)?;
        file.sync_all()?;
        drop(file);
        // Linking is atomic and never replaces a final file published by another run.
        match fs::hard_link(&temp, destination) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            result => result,
        }
    })();
    let _ = fs::remove_file(&temp);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn dump_publication_hides_incomplete_data_and_preserves_a_concurrent_file() {
        let root =
            std::env::temp_dir().join(format!("alchemii-dump-atomic-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = root.join("0.png");
        write_new(&path, |file| {
            file.write_all(b"partial file")?;
            assert!(!path.exists());
            fs::write(&path, b"first completed file")?;
            file.write_all(b" remainder")
        })
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"first completed file");
        let other = root.join("1.png");
        assert!(
            write_new(&other, |file| {
                file.write_all(b"partial file")?;
                Err(io::Error::other("test write interrupted"))
            })
            .is_err()
        );
        assert!(!other.exists());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }
}
