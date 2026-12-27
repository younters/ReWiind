//! A Wii title's pictures (spec 07, tile contents): the `icon.bin` layout of its `opening.bnr`
//! and its animation for the tile, and `banner.bin` with `sound.bin` for the title's page. [`Icon::quads`] says what a frame consists of, for the menu to
//! draw on the GPU; [`Icon::still`] draws the frame that shows the most.
//!
//! Every read is checked: a damaged file gives no picture.

pub mod blend;
mod text;

use crate::{Disc, jingle::Sound};
use blend::{Mix, Parts, Shading};
use alchemii_texture::{Format, Palette, PaletteFormat, decode};
use std::collections::{BTreeMap, BTreeSet};
pub use text::{Lettering, Line};

/// The width of an icon's and of a banner's layout that shows, around its centre.
const ICON: f32 = 128.;
const BANNER: f32 = 608.;
/// The height of a banner's layout. The console's buttons cover its lower end.
const TALL: f32 = 456.;
/// A wide screen's pixels are this much wider than a layout's units.
const WIDE: f32 = 4. / 3.;
/// The languages whose groups hold the panes shown in one language only.
const LANGUAGES: [&str; 10] = [
    "JPN", "ENG", "GER", "FRA", "SPA", "ITA", "NED", "CHN", "TWN", "KOR",
];
const MOST: usize = 16 << 20;
/// Frames looked at to choose the still.
const STILLS: usize = 24;

type Files = BTreeMap<String, Vec<u8>>;
type Color = [f32; 4];

/// The title's icon in a language (IPL.LNG order), or none when it has no such layout. Its texts
/// are written with `font`.
pub fn read(disc: &mut Disc, language: u8, font: &dyn Lettering) -> Option<Icon> {
    Icon::parse(&opening(disc)?, LANGUAGES.get(usize::from(language))?, font)
}

/// What the title's page shows and plays.
pub struct Banner {
    pub picture: Icon,
    pub sound: Option<Sound>,
}

impl Banner {
    /// As [`read`].
    pub fn read(disc: &mut Disc, language: u8, font: &dyn Lettering) -> Option<Self> {
        Self::parse(&opening(disc)?, LANGUAGES.get(usize::from(language))?, font)
    }

    /// As [`Icon::parse`].
    pub fn parse(opening: &[u8], language: &str, font: &dyn Lettering) -> Option<Self> {
        let parts = parts(opening)?;
        let sound = || Sound::parse(&unpack(part(&parts, "sound")?)?);
        Some(Banner {
            picture: Icon::layout(&parts, "banner", language, font)?,
            sound: sound(),
        })
    }
}

/// The title's `opening.bnr`.
fn opening(disc: &mut Disc) -> Option<Vec<u8>> {
    Some(if let Some(wad) = &disc.channel {
        let content = wad.contents.iter().find(|content| content.index == 0)?;
        content.bytes.clone()
    } else {
        let file = disc.files.iter().find(|file| file.path == "opening.bnr")?;
        let mut bytes = vec![0; (file.size as usize).min(MOST)];
        disc.read_file("opening.bnr", 0, &mut bytes).ok()?;
        bytes
    })
}

/// The files in an `opening.bnr`.
fn parts(opening: &[u8]) -> Option<Files> {
    // The archive follows the header, whose length differs between discs and channels.
    let start = (0x600..=0x640)
        .step_by(0x40)
        .find(|&at| opening.get(at..at + 4) == Some(&[0x55, 0xaa, 0x38, 0x2d]))?;
    archive(&opening[start..])
}

/// One of them, without its checksum.
fn part<'a>(parts: &'a Files, name: &str) -> Option<&'a [u8]> {
    let part = parts.get(&format!("meta/{name}.bin"))?;
    if part.starts_with(b"IMD5") {
        part.get(32..)
    } else {
        Some(part)
    }
}

pub(crate) fn u8_at(bytes: &[u8], at: usize) -> Option<u8> {
    bytes.get(at).copied()
}

pub(crate) fn u16_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?).into())
}

pub(crate) fn u32_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(bytes.get(at..at.checked_add(4)?)?.try_into().ok()?) as usize)
}

fn f32_at(bytes: &[u8], at: usize) -> Option<f32> {
    let value = f32::from_bits(u32_at(bytes, at)? as u32);
    value.is_finite().then_some(value)
}

fn floats<const N: usize>(bytes: &[u8], at: usize) -> Option<[f32; N]> {
    let mut out = [0.; N];
    for (n, value) in out.iter_mut().enumerate() {
        *value = f32_at(bytes, at + 4 * n)?;
    }
    Some(out)
}

/// Text up to its zero, in a field of `size` bytes.
fn name(bytes: &[u8], at: usize, size: usize) -> Option<String> {
    let field = bytes.get(at..bytes.len().min(at.checked_add(size)?))?;
    let text = field.split(|&byte| byte == 0).next()?;
    Some(String::from_utf8_lossy(text).into_owned())
}

/// The files of a U8 archive by path.
fn archive(bytes: &[u8]) -> Option<Files> {
    if bytes.get(..4)? != [0x55, 0xaa, 0x38, 0x2d] {
        return None;
    }
    let root = u32_at(bytes, 4)?;
    let count = u32_at(bytes, root + 8)?.min(bytes.len() / 12);
    let names = root + 12 * count;
    let mut files = Files::new();
    let mut folders = vec![(count, String::new())];
    for n in 1..count {
        let node = root + 12 * n;
        let head = u32_at(bytes, node)?;
        let (offset, size) = (u32_at(bytes, node + 4)?, u32_at(bytes, node + 8)?);
        while folders.len() > 1 && folders.last()?.0 <= n {
            folders.pop();
        }
        let path = &folders.last()?.1;
        let entry = name(bytes, names + (head & 0xff_ffff), 256)?;
        if head >> 24 == 0 {
            let file = bytes.get(offset..offset.checked_add(size)?)?;
            files.insert(format!("{path}{entry}"), file.to_vec());
        } else {
            // The outermost folder is written ".".
            let path = if entry == "." {
                path.clone()
            } else {
                format!("{path}{entry}/")
            };
            folders.push((size, path));
        }
    }
    Some(files)
}

/// Undoes LZ77 type 0x10, with or without its magic; anything else is as it is.
fn unpack(bytes: &[u8]) -> Option<Vec<u8>> {
    let bytes = bytes.strip_prefix(b"LZ77").unwrap_or(bytes);
    if u8_at(bytes, 0)? != 0x10 {
        return Some(bytes.to_vec());
    }
    let size = u32::from_le_bytes([bytes[0], *bytes.get(1)?, *bytes.get(2)?, *bytes.get(3)?]) >> 8;
    let size = size as usize;
    let mut out = Vec::with_capacity(size.min(MOST));
    let mut at = 4;
    while out.len() < size {
        let flags = u8_at(bytes, at)?;
        at += 1;
        for bit in 0..8 {
            if out.len() >= size {
                break;
            }
            if flags & (0x80 >> bit) == 0 {
                out.push(u8_at(bytes, at)?);
                at += 1;
            } else {
                let pair = u16_at(bytes, at)?;
                at += 2;
                let from = out.len().checked_sub((pair & 0xfff) + 1)?;
                for n in 0..(pair >> 12) + 3 {
                    out.push(out[from + n]);
                }
            }
        }
    }
    Some(out)
}

/// The sections of a layout or animation file.
fn sections(bytes: &[u8]) -> Option<Vec<(&[u8], &[u8])>> {
    let (mut at, count) = (u16_at(bytes, 12)?, u16_at(bytes, 14)?);
    let mut sections = Vec::new();
    for _ in 0..count {
        let size = u32_at(bytes, at + 4)?.max(8);
        let section = bytes.get(at..at.checked_add(size)?)?;
        sections.push((&section[..4], section));
        at += size;
    }
    Some(sections)
}

/// One rectangle of a frame, turned and stretched as it may be, in the order to draw them on white.
#[derive(Clone, Debug, PartialEq)]
pub struct Quad {
    /// `x' = a x + c y + e`, `y' = b x + d y + f` from the unit square, down from its top left
    /// corner, to the pixels of the picture.
    pub place: [f32; 6],
    /// In [`Icon::textures`].
    pub texture: Option<usize>,
    /// Clamped (0), repeated (1) or mirrored (2) outside the texture, across and down.
    pub wrap: [u8; 2],
    /// Where the corners are in the texture, 0 to 1: top left, top right, bottom left, bottom
    /// right.
    pub uv: [[f32; 2]; 4],
    /// The corners' colours, which the picture is multiplied with.
    pub colors: [Color; 4],
    /// The colours that black and white in the texture become, before that.
    pub black: Color,
    pub white: Color,
    /// Adds its light to what is under it, instead of covering it.
    pub adds: bool,
    /// Works out the picture's colour from several textures, instead of `texture`, `black` and
    /// `white`. The pane's colour is a part of it then.
    pub mix: Option<Mix>,
}

#[derive(Clone, Copy)]
struct Pane {
    parent: Option<usize>,
    visible: bool,
    /// Its alpha counts for its children.
    passes_alpha: bool,
    /// Keeps its proportions on a wide screen, where everything else is stretched.
    keeps_shape: bool,
    origin: u8,
    alpha: f32,
    /// Translation, rotation (degrees), scale and size: the animation's order.
    place: [f32; 10],
    picture: Option<Shape>,
    text: Option<Written>,
}

/// The rows of a text pane, in [`Icon::rows`].
#[derive(Clone, Copy)]
struct Written {
    from: usize,
    to: usize,
    /// How tall they are together, and how wide the widest is.
    size: [f32; 2],
    align: [f32; 2],
}

#[derive(Clone, Copy)]
struct Shape {
    material: usize,
    /// Top left, top right, bottom left, bottom right.
    colors: [Color; 4],
    uv: [[f32; 2]; 4],
}

/// The place of a texture that nothing moves: translation, rotation and scale.
const AS_IT_IS: [f32; 5] = [0., 0., 0., 1., 1.];

/// What an animation may change of a material.
#[derive(Clone, Copy)]
struct Material {
    /// Its own colour, the colours that black and white in the texture become, one more
    /// register, and four constants.
    colors: [Color; 8],
    /// The textures, past their end when the file lacks one: nothing is drawn then. And how they
    /// go on outside.
    maps: [(usize, [u8; 2]); blend::MAPS],
    mapped: usize,
    places: [[f32; 5]; blend::PLACES],
    placed: usize,
    /// How much its textures bend one another.
    bends: [[f32; 5]; blend::MATRICES],
    adds: bool,
}

/// RGBA rows, top first.
pub struct Texture {
    pub size: [usize; 2],
    pub pixels: Vec<u8>,
}

/// What a curve of the animation moves.
#[derive(Clone, Copy)]
enum Target {
    Place(usize, usize),
    Visible(usize),
    Alpha(usize),
    Corner(usize, usize),
    /// A field of one of the places, counted through all of them.
    TexturePlace(usize, usize),
    /// A field of one of the ways that textures bend one another, counted the same.
    Bend(usize, usize),
    /// A channel of one of the colours, counted the same.
    Color(usize, usize),
    Texture(usize, usize),
}

struct Track {
    target: Target,
    curve: Curve,
}

/// Keys of frame, value and slope, in the order of their frames.
struct Curve {
    /// Keeps each key's value until the next, instead of bending between them.
    steps: bool,
    keys: Vec<[f32; 3]>,
}

/// An animation of a layout.
#[derive(Default)]
struct Motion {
    tracks: Vec<Track>,
    /// The textures that its texture curves count.
    swaps: Vec<usize>,
    frames: usize,
}

/// A parsed layout with its animation.
#[derive(Default)]
pub struct Icon {
    /// How much of it shows.
    width: f32,
    panes: Vec<Pane>,
    materials: Vec<Material>,
    shadings: Vec<Shading>,
    /// The coordinate sets of each pane, for the materials with stages.
    sets: Vec<blend::Sets>,
    rows: Vec<text::Row>,
    textures: Vec<Texture>,
    /// Runs once, before the other begins.
    intro: Motion,
    motion: Motion,
    /// The game's own picture among a Virtual Console title's textures.
    game: Option<usize>,
}

fn byte_color(bytes: &[u8], at: usize) -> Option<Color> {
    let bytes = bytes.get(at..at + 4)?;
    Some(std::array::from_fn(|c| f32::from(bytes[c]) / 255.))
}

/// The colour registers of a material: signed, out of range on purpose at times.
fn register(bytes: &[u8], at: usize) -> Option<Color> {
    let mut color = [0.; 4];
    for (c, value) in color.iter_mut().enumerate() {
        *value = f32::from(u16_at(bytes, at + 2 * c)? as u16 as i16) / 255.;
    }
    Some(color)
}

fn texture(bytes: &[u8]) -> Option<Texture> {
    if u32_at(bytes, 0)? != 0x0020_af30 {
        return None;
    }
    let table = u32_at(bytes, 8)?;
    let (image, palette) = (u32_at(bytes, table)?, u32_at(bytes, table + 4)?);
    let (height, width) = (u16_at(bytes, image)?, u16_at(bytes, image + 2)?);
    let format = Format::from_code(u32_at(bytes, image + 4)? as u32)?;
    let data = bytes.get(u32_at(bytes, image + 8)?..)?;
    let palette = if format.uses_palette() {
        Some(Palette {
            format: PaletteFormat::from_code(u32_at(bytes, palette + 4)? as u32)?,
            bytes: bytes.get(u32_at(bytes, palette + 8)?..)?,
        })
    } else {
        None
    };
    let pixels = decode(format, width as u32, height as u32, data, palette).ok()?;
    Some(Texture {
        size: [width, height],
        pixels,
    })
}

impl Icon {
    /// Reads an `opening.bnr`; `language` is the name of its group.
    /// Its texts are written with `font`.
    pub fn parse(opening: &[u8], language: &str, font: &dyn Lettering) -> Option<Self> {
        Self::layout(&parts(opening)?, "icon", language, font)
    }

    /// Reads the layout `kind`.
    fn layout(parts: &Files, kind: &str, language: &str, font: &dyn Lettering) -> Option<Self> {
        let files = archive(&unpack(part(parts, kind)?)?)?;
        // Titles differ in the names' case.
        let file = |name: String| {
            files
                .iter()
                .find(|(path, _)| path.eq_ignore_ascii_case(&name))
                .map(|(_, bytes)| bytes)
        };
        let layout = file(format!("arc/blyt/{kind}.brlyt"))?;

        let mut textures = Vec::new();
        let mut found = BTreeMap::new();
        for (path, bytes) in &files {
            if let Some(name) = path.strip_prefix("arc/timg/")
                && let Some(texture) = texture(bytes)
            {
                found.insert(name, textures.len());
                textures.push(texture);
            }
        }
        let find = |name: &str| found.get(name).copied().unwrap_or(usize::MAX);

        let mut names = Vec::new();
        let mut pane_names: Vec<String> = Vec::new();
        let mut material_names = Vec::new();
        let mut materials = Vec::new();
        let mut shadings = Vec::new();
        let mut sets = Vec::new();
        let mut texts = Vec::new();
        let mut panes: Vec<Pane> = Vec::new();
        let mut parents: Vec<usize> = Vec::new();
        let mut mine = BTreeSet::new();
        let mut others = BTreeSet::new();
        for (kind, bytes) in sections(layout)? {
            match kind {
                b"txl1" => {
                    for n in 0..u16_at(bytes, 8)? {
                        names.push(find(&name(bytes, 12 + u32_at(bytes, 12 + 8 * n)?, 128)?));
                    }
                }
                b"mat1" => {
                    for n in 0..u16_at(bytes, 8)? {
                        let at = u32_at(bytes, 12 + 4 * n)?;
                        let bytes = bytes.get(at..)?;
                        material_names.push(name(bytes, 0, 20)?);
                        materials.push(material(bytes, &names)?);
                        shadings.push(Shading::read(bytes)?);
                    }
                }
                b"pan1" | b"pic1" | b"txt1" | b"wnd1" | b"bnd1" => {
                    let flags = u8_at(bytes, 8)?;
                    let content = match kind {
                        b"pic1" => Some(76),
                        // What a window shows inside its frame. The frame is as thick as its
                        // textures: without any, as in the icons seen, there is none.
                        b"wnd1" => Some(u32_at(bytes, 96)?),
                        _ => None,
                    };
                    let picture = match content {
                        Some(at) => Some(shape(bytes, at)?),
                        None if kind == b"txt1" => Some(Shape {
                            material: u16_at(bytes, 80)?,
                            colors: text::colors(bytes)?,
                            uv: WHOLE,
                        }),
                        None => None,
                    };
                    sets.push(
                        content
                            .and_then(|at| blend::sets(bytes, at))
                            .unwrap_or_default(),
                    );
                    texts.push(if kind == b"txt1" {
                        Some((text::read(bytes)?, text::align(bytes)?))
                    } else {
                        None
                    });
                    pane_names.push(name(bytes, 12, 16)?);
                    panes.push(Pane {
                        parent: parents.last().copied(),
                        visible: flags & 1 != 0,
                        passes_alpha: flags & 2 != 0,
                        keeps_shape: flags & 4 != 0,
                        origin: u8_at(bytes, 9)?,
                        alpha: f32::from(u8_at(bytes, 10)?) / 255.,
                        place: floats(bytes, 36)?,
                        picture,
                        text: None,
                    });
                }
                b"pas1" => parents.push(panes.len().checked_sub(1)?),
                b"pae1" => {
                    parents.pop();
                }
                b"grp1" => {
                    let group = name(bytes, 8, 16)?;
                    if LANGUAGES.contains(&group.as_str()) {
                        let set = if group == language {
                            &mut mine
                        } else {
                            &mut others
                        };
                        for n in 0..u16_at(bytes, 24)? {
                            set.insert(name(bytes, 28 + 16 * n, 16)?);
                        }
                    }
                }
                _ => {}
            }
        }
        // A title made for other languages only shows the first of them.
        if !mine.is_empty() {
            for (pane, name) in panes.iter_mut().zip(&mut pane_names) {
                if others.contains(name) && !mine.contains(name) {
                    name.clear();
                    pane.visible = false;
                }
            }
        }
        let mut rows = Vec::new();
        let mut writer = text::Writer::default();
        for ((pane, name), text) in panes.iter_mut().zip(&pane_names).zip(&texts) {
            let Some((text, align)) = text else {
                continue;
            };
            // Those of other languages never show.
            let written = if name.is_empty() {
                None
            } else {
                writer.write(text, font, &mut textures)
            };
            let Some((written, tall)) = written else {
                pane.picture = None;
                continue;
            };
            let from = rows.len();
            rows.extend(written);
            let wide = rows[from..].iter().map(|row| row.size[0]);
            pane.text = Some(Written {
                from,
                to: rows.len(),
                size: [wide.fold(0., f32::max), tall],
                align: *align,
            });
        }
        let mut icon = Icon {
            panes,
            materials,
            shadings,
            sets,
            rows,
            textures,
            width: if kind == "icon" { ICON } else { BANNER },
            intro: Motion::default(),
            motion: Motion::default(),
            game: found.get("IconVCPic.tpl").copied(),
        };
        let motion = |suffix: &str| {
            let bytes = file(format!("arc/anim/{kind}{suffix}.brlan"))?;
            let mut motion = Motion::default();
            // What was read before a damaged part still counts.
            let _ = motion.fill(bytes, &pane_names, &material_names, &icon.materials, &find);
            Some(motion)
        };
        if let Some(motion) = motion("_loop") {
            icon.motion = motion;
        } else if let Some(motion) = motion("") {
            icon.motion = motion;
        }
        if let Some(motion) = motion("_start") {
            icon.intro = motion;
        }
        Some(icon)
    }

    /// The length of the animation that repeats, in frames, of which 60 make a second.
    pub fn frames(&self) -> usize {
        self.motion.frames
    }

    /// The frames that run once before those.
    pub fn intro(&self) -> usize {
        self.intro.frames
    }

    /// The frame that shows when `frame` frames have passed since the first.
    pub fn repeated(&self, frame: f64) -> f32 {
        let intro = self.intro.frames as f64;
        if frame < intro {
            return frame.max(0.) as f32;
        }
        (intro + (frame - intro) % self.motion.frames.max(1) as f64) as f32
    }

    /// Whether anything ever moves.
    pub fn moves(&self) -> bool {
        [&self.intro, &self.motion]
            .iter()
            .any(|motion| motion.frames > 1 && !motion.tracks.is_empty())
    }

    pub fn textures(&self) -> &[Texture] {
        &self.textures
    }

    /// The frame with the most to see, judged small, and its picture: opaque RGBA rows of `size`.
    pub fn still(&self, size: [usize; 2]) -> Option<(f32, Vec<u8>)> {
        let (intro, frames) = (self.intro.frames, self.motion.frames);
        let small = size.map(|side| (side / 6).max(8));
        let best = (0..=STILLS)
            .map(|n| (intro + n * frames / STILLS) as f32)
            .map(|frame| {
                let seen = detail(&self.draw(frame, small, 1), small);
                (frame, seen * self.shows_game(frame))
            })
            .reduce(|best, next| if next.1 > best.1 * 1.02 { next } else { best })?;
        (best.1 > 0.).then(|| (best.0, self.draw(best.0, size, 2)))
    }

    /// The panes and materials as they are at `frame`.
    fn at(&self, frame: f32) -> (Vec<Pane>, Vec<Material>) {
        let (mut panes, mut materials) = (self.panes.clone(), self.materials.clone());
        let intro = self.intro.frames as f32;
        let (motion, frame) = if frame < intro {
            (&self.intro, frame)
        } else {
            (&self.motion, frame - intro)
        };
        for Track { target, curve } in &motion.tracks {
            let value = curve.at(frame);
            // The targets were checked when they were read.
            match *target {
                Target::Place(pane, field) => panes[pane].place[field] = value,
                Target::Visible(pane) => panes[pane].visible = value != 0.,
                Target::Alpha(pane) => panes[pane].alpha = value / 255.,
                Target::Corner(pane, field) => {
                    if let Some(shape) = &mut panes[pane].picture {
                        shape.colors[field / 4][field % 4] = value / 255.;
                    }
                }
                Target::TexturePlace(material, n) => {
                    materials[material].places[n / 5][n % 5] = value;
                }
                Target::Bend(material, n) => materials[material].bends[n / 5][n % 5] = value,
                Target::Color(material, n) => {
                    materials[material].colors[n / 4][n % 4] = value / 255.;
                }
                Target::Texture(material, map) => {
                    if let Some(&texture) = motion.swaps.get(value as usize) {
                        materials[material].maps[map].0 = texture;
                    }
                }
            }
        }
        (panes, materials)
    }

    /// Virtual Console titles share one layout, which takes turns between the old console's logo
    /// and the game's own picture: how much of the picture there is. One for every other title.
    fn shows_game(&self, frame: f32) -> f32 {
        let Some(game) = self.game else {
            return 1.;
        };
        let (panes, materials) = self.at(frame);
        let shown = |pane: &Pane| {
            let material = materials.get(pane.picture.as_ref()?.material)?;
            let maps = &material.maps[..material.mapped];
            (pane.visible && maps.iter().any(|&(texture, _)| texture == game))
                .then_some(pane.alpha * material.colors[2][3])
        };
        panes.iter().filter_map(shown).fold(0.01, f32::max)
    }

    /// What to draw for `frame` in a picture of `size`, first the furthest back. The picture
    /// starts white.
    pub fn quads(&self, frame: f32, size: [f32; 2]) -> Vec<Quad> {
        let (panes, materials) = self.at(frame);
        // As on a wide screen: panes stretch unless they keep their shape.
        let across = size[0] / self.width.max(1.);
        let down = across / WIDE;
        // The top of a banner shows, the middle of an icon.
        let middle = if self.width == BANNER {
            down * TALL / 2.
        } else {
            size[1] / 2.
        };
        let root = Affine([across, 0., 0., -down, size[0] / 2., middle]);
        let mut drawn: Vec<(Affine, f32, bool)> = Vec::with_capacity(panes.len());
        let mut quads = Vec::new();
        for (n, pane) in panes.iter().enumerate() {
            let (parent, passed, shown) = pane.parent.map_or((root, 1., true), |n| drawn[n]);
            let [mut x, y, _, rx, ry, rz, mut sx, sy, width, height] = pane.place;
            if pane.keeps_shape {
                x /= WIDE;
                sx /= WIDE;
            }
            let at = parent.then(Affine::turned([rx, ry, rz], [sx, sy], [x, y]));
            let shown = shown && pane.visible;
            let alpha = pane.alpha * passed;
            drawn.push((at, if pane.passes_alpha { alpha } else { passed }, shown));
            let Some(shape) = &pane.picture else {
                continue;
            };
            let (Some(material), Some(shading)) = (
                materials.get(shape.material),
                self.shadings.get(shape.material),
            ) else {
                continue;
            };
            if !shown || alpha <= 0. {
                continue;
            }
            let left = -width * f32::from(pane.origin % 3) / 2.;
            let top = height * f32::from(pane.origin / 3) / 2.;
            // The quad on a part of the pane, from the pane's top left corner.
            let piece = |[x, y]: [f32; 2], [width, height]: [f32; 2]| {
                // From the unit square, down from the top left corner.
                let place = at.then(Affine([width, 0., 0., -height, left + x, top - y]));
                let corners = CORNERS.map(|one| place.apply(one));
                let outside = |axis: usize| {
                    corners.iter().all(|corner| corner[axis] <= 0.)
                        || corners.iter().all(|corner| corner[axis] >= size[axis])
                };
                let seen =
                    !outside(0) && !outside(1) && place.0.iter().all(|value| value.is_finite());
                seen.then(|| Quad {
                    place: place.0,
                    texture: None,
                    wrap: [0; 2],
                    uv: WHOLE,
                    colors: shape.colors.map(|[r, g, b, a]| [r, g, b, a * alpha]),
                    black: material.colors[1],
                    white: material.colors[2],
                    adds: material.adds,
                    mix: None,
                })
            };
            if let Some(text) = &pane.text {
                // Our letters may be wider than the console's: they never leave the pane.
                let squeeze = (width / text.size[0].max(1.)).clamp(0., 1.);
                let above = (height - text.size[1]) * text.align[1];
                for row in &self.rows[text.from..text.to] {
                    let wide = row.size[0] * squeeze;
                    let across = (width - wide) * text.align[0];
                    if let Some(quad) = piece([across, above + row.down], [wide, row.size[1]]) {
                        quads.push(Quad {
                            texture: Some(row.texture),
                            ..quad
                        });
                    }
                }
                continue;
            }
            let maps = &material.maps[..material.mapped];
            let Some(quad) = piece([0.; 2], [width, height]) else {
                continue;
            };
            match shading {
                Shading::Plain => {
                    let first = maps.first();
                    if first.is_some_and(|&(texture, _)| texture >= self.textures.len()) {
                        continue;
                    }
                    let place = if material.placed > 0 {
                        material.places[0]
                    } else {
                        AS_IT_IS
                    };
                    quads.push(Quad {
                        texture: first.map(|map| map.0),
                        wrap: first.map_or([0; 2], |map| map.1),
                        uv: placed(shape.uv, place),
                        ..quad
                    });
                }
                Shading::Staged(stages) => {
                    let mix = Mix::new(stages, material, &self.sets[n]);
                    if mix.is_none()
                        || maps
                            .iter()
                            .any(|&(texture, _)| texture >= self.textures.len())
                    {
                        continue;
                    }
                    let tint = material.colors[0];
                    quads.push(Quad {
                        colors: quad.colors.map(|pane| Mix::raster(stages, pane, tint)),
                        mix,
                        ..quad
                    });
                }
                Shading::Unknown => {}
            }
        }
        quads
    }

    /// The layout at `frame` as opaque RGBA rows, each pixel the mean of `samples` by `samples`.
    pub fn draw(&self, frame: f32, [w, h]: [usize; 2], samples: usize) -> Vec<u8> {
        let size = [w * samples, h * samples];
        let mut canvas = vec![[1f32; 3]; size[0] * size[1]];
        for quad in self.quads(frame, size.map(|side| side as f32)) {
            self.paint(&mut canvas, size, &quad);
        }
        let mut pixels = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let mut sum = [0.; 3];
                for row in 0..samples {
                    let start = (y * samples + row) * size[0] + x * samples;
                    for sample in &canvas[start..start + samples] {
                        for (sum, value) in sum.iter_mut().zip(sample) {
                            *sum += value;
                        }
                    }
                }
                let scale = 255. / (samples * samples) as f32;
                pixels.extend(sum.map(|value| (value * scale).round() as u8));
                pixels.push(255);
            }
        }
        pixels
    }

    fn paint(&self, canvas: &mut [[f32; 3]], [w, h]: [usize; 2], quad: &Quad) {
        let at = Affine(quad.place);
        let Some(back) = at.inverse() else {
            return;
        };
        let texture = quad.texture.map(|n| &self.textures[n]);
        let corners = CORNERS.map(|corner| at.apply(corner));
        let range = |axis: usize, size: usize| {
            let along = corners.map(|corner| corner[axis]);
            let low = along.into_iter().fold(f32::INFINITY, f32::min);
            let high = along.into_iter().fold(f32::NEG_INFINITY, f32::max);
            // The casts saturate.
            (low.floor() as usize).min(size)..(high.ceil() as usize).min(size)
        };
        for y in range(1, h) {
            for x in range(0, w) {
                let [u, v] = back.apply([x as f32 + 0.5, y as f32 + 0.5]);
                if !(0. ..1.).contains(&u) || !(0. ..1.).contains(&v) {
                    continue;
                }
                let weights = [(1. - u) * (1. - v), u * (1. - v), (1. - u) * v, u * v];
                let mix = |values: [f32; 4]| -> f32 {
                    values.iter().zip(weights).map(|(a, b)| a * b).sum()
                };
                let own: Color = std::array::from_fn(|c| mix(quad.colors.map(|color| color[c])));
                let color: Color = if let Some(mix) = &quad.mix {
                    mix.shade(&self.textures, [u, v], own)
                } else {
                    let texel = texture.map_or([1.; 4], |texture| {
                        texture.sample([0, 1].map(|n| mix(quad.uv.map(|uv| uv[n]))), quad.wrap)
                    });
                    std::array::from_fn(|c| {
                        let (black, white) = (quad.black[c], quad.white[c]);
                        let value = (black + (white - black) * texel[c]).clamp(0., 1.);
                        (value * own[c]).clamp(0., 1.)
                    })
                };
                for (under, over) in canvas[y * w + x].iter_mut().zip(color) {
                    let kept = if quad.adds { 1. } else { 1. - color[3] };
                    *under = (*under * kept + over * color[3]).min(1.);
                }
            }
        }
    }
}

/// The corners of the unit square, and of a whole texture: top left, top right, bottom left,
/// bottom right.
const CORNERS: [[f32; 2]; 4] = [[0., 0.], [1., 0.], [0., 1.], [1., 1.]];
const WHOLE: [[f32; 2]; 4] = CORNERS;

/// The colours, material and texture corners of a picture, or of a window's inside.
fn shape(bytes: &[u8], at: usize) -> Option<Shape> {
    let mut colors = [[0.; 4]; 4];
    for (n, color) in colors.iter_mut().enumerate() {
        *color = byte_color(bytes, at.checked_add(4 * n)?)?;
    }
    let mut uv = WHOLE;
    if u8_at(bytes, at + 18)? > 0 {
        for (n, uv) in uv.iter_mut().enumerate() {
            *uv = floats(bytes, at + 20 + 8 * n)?;
        }
    }
    Some(Shape {
        material: u16_at(bytes, at + 16)?,
        colors,
        uv,
    })
}

/// Corners in a texture that is moved, turned and scaled about its centre.
fn placed(corners: [[f32; 2]; 4], [tx, ty, turn, sx, sy]: [f32; 5]) -> [[f32; 2]; 4] {
    let (sin, cos) = turn.to_radians().sin_cos();
    corners.map(|[s, t]| {
        let (s, t) = ((s - 0.5) * sx, (t - 0.5) * sy);
        [s * cos - t * sin + tx + 0.5, s * sin + t * cos + ty + 0.5]
    })
}

fn material(bytes: &[u8], names: &[usize]) -> Option<Material> {
    let parts = Parts::read(bytes)?;
    let mut maps = [(usize::MAX, [0; 2]); blend::MAPS];
    let mapped = parts.count(0, 15).min(maps.len());
    for (n, map) in maps[..mapped].iter_mut().enumerate() {
        let at = 64 + 4 * n;
        *map = (
            *names.get(u16_at(bytes, at)?)?,
            [u8_at(bytes, at + 2)?, u8_at(bytes, at + 3)?],
        );
    }
    let mut places = [AS_IT_IS; blend::PLACES];
    let placed = parts.count(4, 15).min(places.len());
    for (n, place) in places[..placed].iter_mut().enumerate() {
        *place = parts.place(bytes, n)?;
    }
    let mut bends = [AS_IT_IS; blend::MATRICES];
    for (n, bend) in bends[..parts.count(13, 3)].iter_mut().enumerate() {
        *bend = floats(bytes, parts.matrices + 20 * n)?;
    }
    let mut colors = [parts.tint(bytes)?; 8];
    for (n, color) in colors[1..].iter_mut().enumerate() {
        *color = if n < 3 {
            register(bytes, 20 + 8 * n)?
        } else {
            byte_color(bytes, 44 + 4 * (n - 3))?
        };
    }
    Some(Material {
        colors,
        maps,
        mapped,
        places,
        placed,
        bends,
        // Blended (1) by its alpha (4) over all of what is there (1).
        adds: parts.has(24) && bytes.get(parts.blend..parts.blend + 3) == Some(&[1, 4, 1]),
    })
}

impl Motion {
    /// Reads the curves of an animation.
    fn fill(
        &mut self,
        bytes: &[u8],
        panes: &[String],
        material_names: &[String],
        materials: &[Material],
        find: &dyn Fn(&str) -> usize,
    ) -> Option<()> {
        let sections = sections(bytes)?;
        let (_, bytes) = sections.iter().find(|(kind, _)| kind == b"pai1")?;
        self.frames = u16_at(bytes, 8)?;
        let (textures, entries) = (u16_at(bytes, 12)?, u16_at(bytes, 14)?);
        for n in 0..textures {
            let at = 20 + u32_at(bytes, 20 + 4 * n)?;
            self.swaps.push(find(&name(bytes, at, 128)?));
        }
        let table = u32_at(bytes, 16)?;
        for n in 0..entries {
            let entry = u32_at(bytes, table.checked_add(4 * n)?)?;
            let target = name(bytes, entry, 20)?;
            let is_pane = u8_at(bytes, entry + 21)? == 0;
            let names = if is_pane { panes } else { material_names };
            for n in 0..usize::from(u8_at(bytes, entry + 20)?) {
                let tag = entry + u32_at(bytes, entry + 24 + 4 * n)?;
                let kind = bytes.get(tag..tag + 4)?;
                for n in 0..usize::from(u8_at(bytes, tag + 4)?) {
                    let at = tag + u32_at(bytes, tag + 8 + 4 * n)?;
                    // Which of several, then what of it.
                    let which = usize::from(u8_at(bytes, at)?);
                    let field = usize::from(u8_at(bytes, at + 1)?);
                    let of = |n: usize| {
                        Some(match (is_pane, kind, field) {
                            (true, b"RLPA", 0..10) => Target::Place(n, field),
                            (true, b"RLVI", _) => Target::Visible(n),
                            (true, b"RLVC", 16) => Target::Alpha(n),
                            (true, b"RLVC", 0..16) => Target::Corner(n, field),
                            (false, b"RLTS", 0..5) if which < materials[n].placed => {
                                Target::TexturePlace(n, 5 * which + field)
                            }
                            (false, b"RLIM", 0..5) if which < blend::MATRICES => {
                                Target::Bend(n, 5 * which + field)
                            }
                            (false, b"RLMC", 0..32) => Target::Color(n, field),
                            (false, b"RLTP", 0) if which < materials[n].mapped => {
                                Target::Texture(n, which)
                            }
                            _ => return None,
                        })
                    };
                    for (n, _) in names
                        .iter()
                        .enumerate()
                        .filter(|(_, name)| **name == target)
                    {
                        if let Some(target) = of(n) {
                            let curve = Curve::read(bytes, at)?;
                            self.tracks.push(Track { target, curve });
                        }
                    }
                }
            }
        }
        Some(())
    }
}

impl Curve {
    fn read(bytes: &[u8], at: usize) -> Option<Self> {
        let steps = u8_at(bytes, at + 2)? == 1;
        let count = u16_at(bytes, at + 4)?;
        let start = at + u32_at(bytes, at + 8)?;
        let mut keys = Vec::new();
        for n in 0..count {
            keys.push(if steps {
                let key = start + 8 * n;
                [f32_at(bytes, key)?, u16_at(bytes, key + 4)? as f32, 0.]
            } else {
                floats(bytes, start + 12 * n)?
            });
        }
        // Frames out of order would hide keys from the search.
        (!keys.is_empty() && keys.is_sorted_by(|a, b| a[0] <= b[0]))
            .then_some(Curve { steps, keys })
    }

    /// The value at `frame`: a step's, or that of the Hermite piece between two keys.
    fn at(&self, frame: f32) -> f32 {
        let next = self.keys.partition_point(|key| key[0] <= frame);
        let [from, a, slope_a] = self.keys[next.saturating_sub(1)];
        if self.steps || next == 0 || next == self.keys.len() {
            return a;
        }
        let [to, b, slope_b] = self.keys[next];
        let length = to - from;
        let t = (frame - from) / length;
        let (t2, t3) = (t * t, t * t * t);
        a * (2. * t3 - 3. * t2 + 1.)
            + b * (3. * t2 - 2. * t3)
            + length * (slope_a * (t3 - 2. * t2 + t) + slope_b * (t3 - t2))
    }
}

impl Texture {
    fn sample(&self, [s, t]: [f32; 2], wrap: [u8; 2]) -> Color {
        let (x, y) = (s * self.size[0] as f32 - 0.5, t * self.size[1] as f32 - 0.5);
        let (fx, fy) = (x - x.floor(), y - y.floor());
        let texel = |dx: i64, dy: i64| -> Color {
            let x = wrapped((x.floor() as i64).saturating_add(dx), self.size[0], wrap[0]);
            let y = wrapped((y.floor() as i64).saturating_add(dy), self.size[1], wrap[1]);
            let at = (y * self.size[0] + x) * 4;
            std::array::from_fn(|c| f32::from(self.pixels[at + c]) / 255.)
        };
        let (a, b, c, d) = (texel(0, 0), texel(1, 0), texel(0, 1), texel(1, 1));
        std::array::from_fn(|n| {
            let (top, bottom) = (a[n] + (b[n] - a[n]) * fx, c[n] + (d[n] - c[n]) * fx);
            top + (bottom - top) * fy
        })
    }
}

/// Clamps (0), repeats (1) or mirrors (2) a texel's place.
fn wrapped(at: i64, size: usize, wrap: u8) -> usize {
    let size = size as i64;
    let at = match wrap {
        1 => at.rem_euclid(size),
        2 => {
            let at = at.rem_euclid(2 * size);
            at.min(2 * size - 1 - at)
        }
        _ => at.clamp(0, size - 1),
    };
    at as usize
}

/// How much there is to see: the differences between neighbours, those near the centre, where
/// titles are, counting most.
fn detail(pixels: &[u8], [w, h]: [usize; 2]) -> f32 {
    let color = |x: usize, y: usize| &pixels[(y * w + x) * 4..][..3];
    let change = |a: &[u8], b: &[u8]| -> u32 {
        a.iter()
            .zip(b)
            .map(|(&a, &b)| u32::from(a.abs_diff(b)))
            .sum()
    };
    let central = |at: usize, size: usize| at.min(size - 1 - at) as f32 / size as f32;
    let mut sum = 0.;
    for y in 0..h - 1 {
        for x in 0..w - 1 {
            let here = color(x, y);
            let change = change(here, color(x + 1, y)) + change(here, color(x, y + 1));
            sum += change as f32 * central(x, w) * central(y, h);
        }
    }
    sum
}

/// `x' = a x + c y + e`, `y' = b x + d y + f`.
#[derive(Clone, Copy)]
struct Affine([f32; 6]);

impl Affine {
    /// Scaled, turned about x, y and z in degrees, then moved, seen from the front.
    fn turned(turn: [f32; 3], [sx, sy]: [f32; 2], [x, y]: [f32; 2]) -> Self {
        let [(sinx, cosx), (siny, cosy), (sinz, cosz)] =
            turn.map(|turn| turn.to_radians().sin_cos());
        Affine([
            cosy * cosz * sx,
            cosy * sinz * sx,
            (sinx * siny * cosz - cosx * sinz) * sy,
            (sinx * siny * sinz + cosx * cosz) * sy,
            x,
            y,
        ])
    }

    /// `inner`, then this.
    fn then(self, inner: Affine) -> Self {
        let [a, b, c, d, ..] = self.0;
        let [ia, ib, ic, id, ie, iff] = inner.0;
        let [e, f] = self.apply([ie, iff]);
        Affine([
            a * ia + c * ib,
            b * ia + d * ib,
            a * ic + c * id,
            b * ic + d * id,
            e,
            f,
        ])
    }

    fn apply(self, [x, y]: [f32; 2]) -> [f32; 2] {
        let [a, b, c, d, e, f] = self.0;
        [a * x + c * y + e, b * x + d * y + f]
    }

    fn inverse(self) -> Option<Self> {
        let [a, b, c, d, e, f] = self.0;
        let area = a * d - b * c;
        if !area.is_finite() || area.abs() < 1e-6 {
            return None;
        }
        let (a, b, c, d) = (d / area, -b / area, -c / area, a / area);
        Some(Affine([a, b, c, d, -(a * e + c * f), -(b * e + d * f)]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Letters as solid blocks, half as wide as they are tall. It has none for `?`.
    struct Blocks;

    impl Lettering for Blocks {
        fn line(&self, text: &str, height: f32, spacing: f32) -> Option<Line> {
            let count = text.chars().filter(|&char| char != '?').count();
            let width = count as f32 * (height / 2. + spacing) - spacing;
            let size = [width.max(0.) as usize, height as usize];
            (count > 0).then(|| Line {
                size,
                cover: vec![255; size[0] * size[1]],
            })
        }
    }

    /// A section: its kind, size and body.
    fn section(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = kind.to_vec();
        out.extend((body.len() as u32 + 8).to_be_bytes());
        out.extend(body);
        out
    }

    fn file(kind: &[u8; 4], sections: &[Vec<u8>]) -> Vec<u8> {
        let mut out = kind.to_vec();
        out.extend([0xfe, 0xff, 0, 8, 0, 0, 0, 0, 0, 16]);
        out.extend((sections.len() as u16).to_be_bytes());
        out.extend(sections.concat());
        out
    }

    fn field(text: &str, size: usize) -> Vec<u8> {
        let mut out = text.as_bytes().to_vec();
        out.resize(size, 0);
        out
    }

    /// A picture pane without a texture: its place, size, flags and colour.
    fn pane(name: &str, flags: u8, x: f32, size: [f32; 2], color: [u8; 4]) -> Vec<u8> {
        let mut body = vec![flags, 4, 255, 0];
        body.extend(field(name, 24));
        for value in [x, 0., 0., 0., 0., 0., 1., 1., size[0], size[1]] {
            body.extend(value.to_be_bytes());
        }
        body.extend([color; 4].concat());
        body.extend([0; 4]);
        section(b"pic1", &body)
    }

    /// A text pane with letters 8 units tall, blue at the top and red at the bottom.
    fn text(name: &str, size: [f32; 2], align: u8, spacing: [f32; 2], text: &str) -> Vec<u8> {
        let mut body = pane(name, 1, 0., size, [0; 4])[8..76].to_vec();
        // After the head: the lengths, the material, the font and the alignment.
        let units: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let length = (units.len() as u16).to_be_bytes();
        body.extend([length, length].concat());
        body.extend([0, 0, 0, 0, align, 0, 0, 0]);
        body.extend(116u32.to_be_bytes());
        body.extend([0, 0, 255, 255, 255, 0, 0, 255]);
        for value in [8., 8., spacing[0], spacing[1]] {
            body.extend(value.to_be_bytes());
        }
        body.extend(units);
        section(b"txt1", &body)
    }

    /// An icon of a plain material and `panes`.
    fn icon(panes: &[Vec<u8>]) -> Option<Icon> {
        let mut sections = vec![materials(&[plain()])];
        sections.extend(panes.iter().cloned());
        let layout = file(b"RLYT", &sections);
        let inner = packed(&[("arc/blyt/Icon.brlyt", &layout)]);
        let mut banner = vec![0; 0x600];
        banner.extend(packed(&[("meta/icon.bin", &inner)]));
        Icon::parse(&banner, "ENG", &Blocks)
    }

    /// Where the pieces of a picture with a pixel for each unit are: left, top, width, height.
    fn places(icon: &Icon) -> Vec<[f32; 4]> {
        let quads = icon.quads(0., [ICON, ICON / WIDE * 2.]);
        let place = |quad: &Quad| {
            let [w, _, _, h, x, y] = quad.place;
            [x - 64., (y - 48. * 2.) * WIDE, w, h * WIDE].map(f32::round)
        };
        quads.iter().map(place).collect()
    }

    #[test]
    fn text_stands_where_its_pane_says() {
        let at = |align, spacing, words: &str| {
            places(&icon(&[text("t", [40., 30.], align, spacing, words)]).unwrap())
        };
        // Three letters of four, in the pane from -20, -15.
        assert_eq!(at(0, [0.; 2], "abc"), [[-20., -15., 12., 8.]]);
        assert_eq!(at(4, [0.; 2], "abc"), [[-6., -4., 12., 8.]]);
        assert_eq!(at(8, [0.; 2], "abc"), [[8., 7., 12., 8.]]);
        // Rows stand under one another, each aligned by itself.
        assert_eq!(
            at(1, [0., 2.], "abc\na"),
            [[-6., -15., 12., 8.], [-2., -5., 4., 8.]]
        );
        assert_eq!(at(0, [1., 0.], "abc"), [[-20., -15., 14., 8.]]);
        // Too long for the pane, and ending at its zero.
        assert_eq!(
            at(4, [0.; 2], "abcdefghijklmnopqrst"),
            [[-20., -4., 40., 8.]]
        );
        assert_eq!(at(0, [0.; 2], "a\0bc"), [[-20., -15., 4., 8.]]);
        // What the font lacks is left out.
        assert_eq!(at(0, [0.; 2], "a??"), [[-20., -15., 4., 8.]]);
        assert!(at(0, [0.; 2], "??").is_empty());
        assert!(at(0, [0.; 2], "").is_empty());
    }

    #[test]
    fn text_has_its_colours_and_shares_equal_lines() {
        let line = || text("t", [40., 30.], 4, [0.; 2], "abc");
        let icon = icon(&[line(), line()]).unwrap();
        assert_eq!(icon.textures().len(), 1);
        let quad = &icon.quads(0., [128., 96.])[0];
        let (blue, red) = ([0., 0., 1., 1.], [1., 0., 0., 1.]);
        assert_eq!(quad.colors, [blue, blue, red, red]);
    }

    #[test]
    fn damaged_text_does_no_harm() {
        let whole = text("t", [40., 30.], 4, [0.; 2], "abc\nd");
        for at in 8..whole.len() {
            for value in [0, 1, 0x7f, 0x80, 0xff] {
                let mut damaged = whole.clone();
                damaged[at] = value;
                if let Some(icon) = icon(&[damaged]) {
                    icon.draw(0., [16, 9], 1);
                }
            }
        }
    }

    #[test]
    fn an_animation_moves_the_texture_it_names() {
        let bytes = blend::tests::material(&[blend::tests::PICTURE, blend::tests::MASK], None);
        let material = material(&bytes, &[0, 1]).unwrap();
        // One curve for the material: the second place's shift across, from 0 to 3.
        let mut curve = vec![1, 0, 2, 0, 0, 2, 0, 0, 0, 0, 0, 12];
        for value in [0f32, 0., 0., 10., 3., 0.] {
            curve.extend(value.to_be_bytes());
        }
        let mut tag = b"RLTS".to_vec();
        tag.extend([1, 0, 0, 0, 0, 0, 0, 12]);
        tag.extend(curve);
        let mut entry = field("mixed", 20);
        entry.extend([1, 1, 0, 0, 0, 0, 0, 28]);
        entry.extend(tag);
        let mut body = vec![0, 11, 0, 0, 0, 0, 0, 1, 0, 0, 0, 20, 0, 0, 0, 24];
        body.extend(entry);
        let bytes = file(b"RLAN", &[section(b"pai1", &body)]);
        let mut icon = Icon {
            materials: vec![material],
            ..Icon::default()
        };
        icon.motion
            .fill(&bytes, &[], &["mixed".into()], &icon.materials, &|_| 0)
            .unwrap();
        let places = icon.at(10.).1[0].places;
        assert_eq!((places[0][0], places[1][0]), (0., 3.));
    }

    fn plain() -> Vec<u8> {
        let mut material = field("plain", 20);
        for value in [0u16; 4].into_iter().chain([255; 4]).chain([0; 4]) {
            material.extend(value.to_be_bytes());
        }
        material.extend([0; 20]);
        material
    }

    fn materials(all: &[Vec<u8>]) -> Vec<u8> {
        let mut body = (all.len() as u16).to_be_bytes().to_vec();
        body.extend([0, 0]);
        let mut at = 12 + 4 * all.len();
        for one in all {
            body.extend((at as u32).to_be_bytes());
            at += one.len();
        }
        body.extend(all.concat());
        section(b"mat1", &body)
    }

    fn layout() -> Vec<u8> {
        let group = |language: &str, pane: &str| {
            let mut body = field(language, 16);
            body.extend([0, 1, 0, 0]);
            body.extend(field(pane, 16));
            section(b"grp1", &body)
        };
        file(
            b"RLYT",
            &[
                materials(&[plain()]),
                pane("back", 1, 0., [200., 200.], [0, 0, 255, 255]),
                pane("title", 5, 0., [64., 48.], [255, 0, 0, 255]),
                pane("titel", 1, 0., [64., 48.], [0, 255, 0, 255]),
                pane("hidden", 0, 0., [64., 48.], [9, 9, 9, 255]),
                group("ENG", "title"),
                group("GER", "titel"),
            ],
        )
    }

    fn packed(files: &[(&str, &[u8])]) -> Vec<u8> {
        // One flat folder is enough: paths may hold slashes.
        let count = files.len() + 1;
        let mut names = vec![0];
        let mut nodes = [1 << 24, 0, count as u32].map(u32::to_be_bytes).concat();
        let start = 32 + 12 * count + files.iter().map(|file| file.0.len() + 1).sum::<usize>() + 1;
        let mut data = Vec::new();
        for (path, bytes) in files {
            let node = [names.len(), start + data.len(), bytes.len()];
            nodes.extend(node.map(|value| (value as u32).to_be_bytes()).concat());
            names.extend(path.as_bytes());
            names.push(0);
            data.extend(*bytes);
        }
        let mut out = vec![0x55, 0xaa, 0x38, 0x2d, 0, 0, 0, 32];
        out.resize(32, 0);
        out.extend([nodes, names, data].concat());
        out
    }

    fn banner() -> Vec<u8> {
        let inner = packed(&[("arc/blyt/icon.brlyt", &layout())]);
        // LZ77 with nothing but literals.
        let mut icon = b"LZ77".to_vec();
        icon.extend(((inner.len() as u32) << 8 | 0x10).to_le_bytes());
        for chunk in inner.chunks(8) {
            icon.push(0);
            icon.extend(chunk);
        }
        let mut banner = vec![0; 0x600];
        banner.extend(packed(&[("meta/icon.bin", &icon)]));
        banner
    }

    #[test]
    fn a_layout_shows_its_language_and_keeps_marked_panes_in_shape() {
        let banner = banner();
        let size = [512, 288];
        let still = |language| {
            let (_, still) = Icon::parse(&banner, language, &Blocks)
                .unwrap()
                .still(size)
                .unwrap();
            move |x: usize, y: usize| <[u8; 4]>::try_from(&still[(y * 512 + x) * 4..][..4]).unwrap()
        };
        let (english, german) = (still("ENG"), still("GER"));
        assert_eq!(english(5, 5), [0, 0, 255, 255]);
        assert_eq!(english(256, 144), [255, 0, 0, 255]);
        assert_eq!(german(256, 144), [0, 255, 0, 255]);
        // Half as wide as the view when stretched, 64 by 48 when it keeps its shape.
        assert_eq!(german(130, 144), [0, 255, 0, 255]);
        assert_eq!(english(130, 144), [0, 0, 255, 255]);
        assert_eq!(english(162, 144), [255, 0, 0, 255]);
    }

    #[test]
    fn a_damaged_banner_has_no_picture_and_does_no_harm() {
        let banner = banner();
        for length in 0..banner.len() {
            assert!(
                Icon::parse(&banner[..length], "ENG", &Blocks).is_none(),
                "{length}"
            );
        }
        for at in 0x600..banner.len() {
            for value in [0, 0x7f, 0xff] {
                let mut banner = banner.clone();
                banner[at] = value;
                if let Some(icon) = Icon::parse(&banner, "ENG", &Blocks) {
                    icon.still([16, 9]);
                }
            }
        }
    }

    #[test]
    fn an_introduction_runs_once() {
        let motion = |frames| Motion {
            frames,
            ..Motion::default()
        };
        let mut icon = Icon {
            intro: motion(10),
            motion: motion(4),
            ..Icon::default()
        };
        let at = [0., 9.5, 10., 13., 14., 22.5].map(|frame| icon.repeated(frame));
        assert_eq!(at, [0., 9.5, 10., 13., 10., 10.5]);
        icon.intro = motion(0);
        assert_eq!(
            [3.5, 4., 9.].map(|frame| icon.repeated(frame)),
            [3.5, 0., 1.]
        );
    }

    #[test]
    fn curves_step_and_bend() {
        let curve = |kind: u8, keys: &[u8]| {
            let mut out = vec![0, 0, kind, 0, 0, 2, 0, 0, 0, 0, 0, 12];
            out.extend(keys);
            out
        };
        let floats = |values: &[f32]| {
            values
                .iter()
                .flat_map(|v| v.to_be_bytes())
                .collect::<Vec<_>>()
        };
        let bend = curve(2, &floats(&[0., 0., 0., 10., 8., 0.]));
        let bend = Curve::read(&bend, 0).unwrap();
        let at = |frame| bend.at(frame);
        assert_eq!(
            [at(-1.), at(0.), at(5.), at(10.), at(99.)],
            [0., 0., 4., 8., 8.]
        );
        let mut keys = floats(&[0.]);
        keys.extend([0, 1, 0, 0]);
        keys.extend(floats(&[4.]));
        keys.extend([0, 7, 0, 0]);
        let steps = Curve::read(&curve(1, &keys), 0).unwrap();
        assert_eq!([steps.at(3.9), steps.at(4.)], [1., 7.]);
    }
}
