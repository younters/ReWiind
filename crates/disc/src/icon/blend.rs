//! Materials with colour stages of their own (spec 02b-drawing, sections 6 and 7): each pixel
//! mixes several textures, fixed colours and the pane's colour, and one texture may bend another.
//! The menu runs the stages on the GPU; [`Mix::shade`] says what must come out.

use super::{Color, Texture, floats, u8_at, u32_at};
use std::sync::Arc;

/// The most of each that the console has.
pub const MAPS: usize = 8;
pub const COORDS: usize = 8;
pub const STAGES: usize = 16;
pub const BENDS: usize = 4;
pub const MATRICES: usize = 3;
/// The places of its textures that a material may have.
pub(super) const PLACES: usize = 10;

/// How a material is drawn.
#[derive(Clone)]
pub(super) enum Shading {
    /// By its first texture between two colours, times the pane's colour.
    Plain,
    Staged(Arc<Stages>),
    /// In a way not known here: not at all.
    Unknown,
}

/// The unchanging part of a material's stages.
#[derive(Debug, Default, PartialEq)]
pub struct Stages {
    /// As the file has them, 16 bytes each.
    pub list: Vec<[u8; 16]>,
    pub bends: Vec<Bend>,
    /// Which channels become red, green, blue and alpha, by table.
    pub swaps: [u8; 4],
    /// Where each coordinate comes from: one of the pane's sets, then one of the places.
    sources: Vec<[usize; 2]>,
    /// Whether the pane's own colour and alpha count, instead of the material's.
    from_pane: [bool; 2],
    /// Covers what is under it whatever its alpha.
    pub solid: bool,
}

/// A texture that moves the coordinates of others.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bend {
    pub coord: usize,
    pub map: usize,
    /// Its own coordinates are this much smaller, across and down.
    pub scale: [f32; 2],
}

/// The corners of a pane in its textures, by coordinate set.
pub(super) type Sets = Vec<[[f32; 2]; 4]>;

/// What the stages of one pane work with in a frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Mix {
    pub stages: Arc<Stages>,
    /// The textures, in [`super::Icon::textures`], and how they go on outside.
    pub maps: Vec<(usize, [u8; 2])>,
    /// Each coordinate at the pane's corners: top left, top right, bottom left, bottom right.
    pub coords: Vec<[[f32; 2]; 4]>,
    /// The three registers that the file fills; the result starts at zero.
    pub registers: [Color; 3],
    pub constants: [Color; 4],
    /// What a bending texel is multiplied with to give a way across and down, in texels.
    pub matrices: [[[f32; 3]; 2]; MATRICES],
}

/// The coordinate sets of the picture or window at `at`.
pub(super) fn sets(bytes: &[u8], at: usize) -> Option<Sets> {
    (0..usize::from(u8_at(bytes, at + 18)?))
        .map(|set| {
            let mut corners = [[0.; 2]; 4];
            for (n, corner) in corners.iter_mut().enumerate() {
                *corner = floats(bytes, at + 20 + 32 * set + 8 * n)?;
            }
            Some(corners)
        })
        .collect()
}

/// Where the parts of a material start that follow its textures.
pub(super) struct Parts {
    flags: usize,
    places: usize,
    sources: usize,
    channel: usize,
    tint: usize,
    swaps: usize,
    pub matrices: usize,
    bends: usize,
    stages: usize,
    pub blend: usize,
}

impl Parts {
    pub fn read(bytes: &[u8]) -> Option<Self> {
        let flags = u32_at(bytes, 60)?;
        let count = |bit: u32, mask: usize| flags >> bit & mask;
        let places = 64 + 4 * count(0, 15);
        let sources = places + 20 * count(4, 15);
        let channel = sources + 4 * count(8, 15);
        let tint = channel + 4 * count(25, 1);
        let swaps = tint + 4 * count(27, 1);
        let matrices = swaps + 4 * count(12, 1);
        let bends = matrices + 20 * count(13, 3);
        let stages = bends + 4 * count(15, 7);
        // The alpha test comes between.
        let blend = stages + 16 * count(18, 31) + 4 * count(23, 1);
        Some(Parts {
            flags,
            places,
            sources,
            channel,
            tint,
            swaps,
            matrices,
            bends,
            stages,
            blend,
        })
    }

    pub fn count(&self, bit: u32, mask: usize) -> usize {
        self.flags >> bit & mask
    }

    pub fn has(&self, bit: u32) -> bool {
        self.count(bit, 1) == 1
    }

    pub fn place(&self, bytes: &[u8], n: usize) -> Option<[f32; 5]> {
        floats(bytes, self.places + 20 * n)
    }

    /// The material's own colour.
    pub fn tint(&self, bytes: &[u8]) -> Option<Color> {
        if self.has(27) {
            super::byte_color(bytes, self.tint)
        } else {
            Some([1.; 4])
        }
    }
}

/// The two stages that a material without any stands for: one texture between two colours, then
/// the pane's colour.
fn usual(stages: &[[u8; 16]]) -> bool {
    let bare = |stage: &[u8; 16]| {
        // Nothing but the clamping of a result within bounds may differ.
        let clamped = |byte: u8| byte & 7 == 0 || byte & 7 == 1;
        (stage[6] == 0 && stage[10] == 0 && clamped(stage[7]) && clamped(stage[11]))
            .then_some([stage[4], stage[5], stage[8], stage[9]])
    };
    let [first, second] = stages else {
        return false;
    };
    first[..3] == [0, 0xff, 0]
        && first[3] == 0
        && bare(first) == Some([0x42, 0xf8, 0x21, 0x74])
        && second[1] == 4
        && bare(second) == Some([0x0f, 0xfa, 0x07, 0x75])
}

impl Shading {
    /// None when the file ends early.
    pub fn read(bytes: &[u8]) -> Option<Self> {
        let parts = Parts::read(bytes)?;
        let [maps, sources, bends, stages] =
            [(0, 15), (8, 15), (15, 7), (18, 31)].map(|(bit, mask)| parts.count(bit, mask));
        if stages == 0 {
            return Some(Shading::Plain);
        }
        let list: Vec<[u8; 16]> = (0..stages)
            .map(|n| {
                let at = parts.stages + 16 * n;
                bytes.get(at..at + 16)?.try_into().ok()
            })
            .collect::<Option<_>>()?;
        if maps <= 1 && usual(&list) {
            return Some(Shading::Plain);
        }
        let source = |n: usize| {
            let at = parts.sources + 4 * n;
            Some([
                usize::from(u8_at(bytes, at + 1)?).wrapping_sub(4),
                usize::from(u8_at(bytes, at + 2)?).wrapping_sub(30) / 3,
            ])
        };
        let bend = |n: usize| {
            let at = parts.bends + 4 * n;
            let part = |n: usize| Some(usize::from(u8_at(bytes, at + n)?));
            let shift = |n: usize| Some(0.5f32.powi(i32::from(u8_at(bytes, at + n)? & 15)));
            Some(Bend {
                coord: part(0)?,
                map: part(1)?,
                scale: [shift(2)?, shift(3)?],
            })
        };
        let blend = if parts.has(24) {
            u8_at(bytes, parts.blend)?
        } else {
            1
        };
        let mut swaps = [0xe4; 4];
        if parts.has(12) {
            swaps = bytes.get(parts.swaps..parts.swaps + 4)?.try_into().ok()?;
        }
        let from_pane = if parts.has(25) {
            [0, 1].map(|n| bytes.get(parts.channel + n) != Some(&0))
        } else {
            [true; 2]
        };
        let all = Stages {
            sources: (0..sources).map(source).collect::<Option<_>>()?,
            bends: (0..bends).map(bend).collect::<Option<_>>()?,
            list,
            swaps,
            from_pane,
            solid: blend == 0,
        };
        let known = maps <= MAPS
            && sources <= COORDS
            && bends <= BENDS
            && stages <= STAGES
            && all.list.iter().all(|stage| known(stage, maps, &all));
        Some(if known {
            Shading::Staged(Arc::new(all))
        } else {
            Shading::Unknown
        })
    }
}

/// Whether everything that a stage asks for is known here and there.
fn known(stage: &[u8; 16], maps: usize, all: &Stages) -> bool {
    let sampled = |map: usize, coord: usize| map < maps && coord < all.sources.len();
    // Sums and differences, not comparisons.
    let sums = [stage[6], stage[10]]
        .iter()
        .all(|&op| op & 15 <= 1 && op >> 4 & 3 <= 2);
    let texture = stage[2] == 0xff || sampled(usize::from(stage[2]), usize::from(stage[0]));
    // The pane's colour, or none.
    let raster = matches!(stage[1], 4 | 0xff);
    // Whole bytes of a texel, by one of the matrices.
    let matrix = usize::from(stage[13] >> 3);
    let bent = matrix == 0
        || (matrix <= MATRICES
            && stage[14] == 0
            && stage[15] == 0
            && all
                .bends
                .get(usize::from(stage[12]))
                .is_some_and(|bend| sampled(bend.map, bend.coord)));
    sums && texture && raster && bent
}

/// A matrix for bending, as the file's place describes it.
fn matrix([tx, ty, turn, sx, sy]: [f32; 5]) -> [[f32; 3]; 2] {
    let (sin, cos) = turn.to_radians().sin_cos();
    [[cos * sx, -sin * sy, tx], [sin * sx, cos * sy, ty]]
}

impl Mix {
    /// None when the pane has no coordinates for them.
    pub(super) fn new(
        stages: &Arc<Stages>,
        material: &super::Material,
        sets: &Sets,
    ) -> Option<Self> {
        let places = &material.places[..material.placed];
        let coords = stages.sources.iter().map(|&[set, place]| {
            let place = places.get(place).copied().unwrap_or(super::AS_IT_IS);
            Some(super::placed(*sets.get(set)?, place))
        });
        let [_, black, white, third, ..] = material.colors;
        Some(Mix {
            coords: coords.collect::<Option<_>>()?,
            maps: material.maps[..material.mapped].to_vec(),
            registers: [black, white, third],
            constants: std::array::from_fn(|n| material.colors[4 + n]),
            matrices: material.bends.map(matrix),
            stages: stages.clone(),
        })
    }

    /// The pane's colour as the stages see it.
    pub(super) fn raster(stages: &Stages, pane: Color, tint: Color) -> Color {
        std::array::from_fn(|c| {
            if stages.from_pane[usize::from(c == 3)] {
                pane[c]
            } else {
                tint[c]
            }
        })
    }

    /// The colour `across` and `down` the pane, from 0 to 1, where its own colour is `raster`.
    pub fn shade(&self, textures: &[Texture], [across, down]: [f32; 2], raster: Color) -> Color {
        let coord = |n: usize| {
            [0, 1].map(|axis| {
                let [a, b, c, d] = self.coords[n].map(|corner| corner[axis]);
                let (top, bottom) = (a + (b - a) * across, c + (d - c) * across);
                top + (bottom - top) * down
            })
        };
        let sample = |map: usize, at: [f32; 2]| {
            let (texture, wrap) = self.maps[map];
            textures[texture].sample(at, wrap)
        };
        let swapped = |color: Color, table: u8| {
            let table = self.stages.swaps[usize::from(table & 3)];
            std::array::from_fn(|c| color[usize::from(table >> (2 * c) & 3)])
        };
        // The result so far, and the registers.
        let [first, second, third] = self.registers;
        let mut kept = [[0.; 4], first, second, third];
        for stage in &self.stages.list {
            let mut texel = [1.; 4];
            if stage[2] != 0xff {
                let map = usize::from(stage[2]);
                let mut at = coord(usize::from(stage[0]));
                if let Some(matrix) = usize::from(stage[13] >> 3).checked_sub(1) {
                    let bend = self.stages.bends[usize::from(stage[12])];
                    let own = coord(bend.coord);
                    let [_, green, blue, alpha] =
                        sample(bend.map, [0, 1].map(|n| own[n] * bend.scale[n]));
                    let mut by = [alpha, blue, green].map(|value| value * 255.);
                    for (n, by) in by.iter_mut().enumerate() {
                        *by -= if stage[13] >> n & 1 == 1 { 128. } else { 0. };
                    }
                    let size = textures[self.maps[map].0].size;
                    for (axis, at) in at.iter_mut().enumerate() {
                        let row = self.matrices[matrix][axis];
                        let way: f32 = row.iter().zip(by).map(|(a, b)| a * b).sum();
                        *at += way / size[axis] as f32;
                    }
                }
                texel = swapped(sample(map, at), stage[3] >> 3);
            }
            let raster = if stage[1] == 0xff {
                [0.; 4]
            } else {
                swapped(raster, stage[3] >> 1)
            };
            let next = run(stage, &kept, texel, raster, &self.constants);
            kept[usize::from(stage[7] >> 1 & 3)][..3].copy_from_slice(&next[..3]);
            kept[usize::from(stage[11] >> 1 & 3)][3] = next[3];
        }
        let mut out = kept[0].map(|value| value.clamp(0., 1.));
        if self.stages.solid {
            out[3] = 1.;
        }
        out
    }
}

/// The channel `c` of the constant that a stage selects.
fn constant(which: u8, constants: &[Color; 4], c: usize) -> f32 {
    match which {
        0..8 => f32::from(8 - which) / 8.,
        12..16 if c < 3 => constants[usize::from(which - 12)][c],
        16.. => constants[usize::from(which & 3)][usize::from(which - 16) / 4],
        _ => 0.,
    }
}

/// One stage: `(d + bias ± (a (1 - c) + b c)) scale`, for the colour and for the alpha.
fn run(
    stage: &[u8; 16],
    kept: &[Color; 4],
    texel: Color,
    raster: Color,
    constants: &[Color; 4],
) -> Color {
    let color = |which: u8, c: usize| match which {
        0..8 => {
            let register = kept[usize::from(which / 2)];
            register[if which.is_multiple_of(2) { c } else { 3 }]
        }
        8 => texel[c],
        9 => texel[3],
        10 => raster[c],
        11 => raster[3],
        12 => 1.,
        13 => 0.5,
        14 => constant(stage[7] >> 3, constants, c),
        _ => 0.,
    };
    let alpha = |which: u8| match which & 7 {
        which @ 0..4 => kept[usize::from(which)][3],
        4 => texel[3],
        5 => raster[3],
        6 => constant(stage[11] >> 3, constants, 3),
        _ => 0.,
    };
    let mix = |bytes: &[u8], value: &dyn Fn(u8) -> f32| {
        let part = |which: u8| value(which).clamp(0., 1.);
        let (a, b, c) = (
            part(bytes[0] & 15),
            part(bytes[0] >> 4),
            part(bytes[1] & 15),
        );
        let mixed = a + (b - a) * c;
        let bias = [0., 0.5, -0.5, 0.][usize::from(bytes[2] >> 4 & 3)];
        let scale = [1., 2., 4., 0.5][usize::from(bytes[2] >> 6)];
        let d = value(bytes[1] >> 4) + bias;
        let sum = if bytes[2] & 1 == 1 {
            d - mixed
        } else {
            d + mixed
        };
        if bytes[3] & 1 == 1 {
            (sum * scale).clamp(0., 1.)
        } else {
            // What a register holds.
            (sum * scale).clamp(-1024. / 255., 1023. / 255.)
        }
    };
    std::array::from_fn(|c| {
        if c < 3 {
            mix(&stage[4..8], &|which| color(which, c))
        } else {
            mix(&stage[8..12], &alpha)
        }
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A material with a picture and a mask: names, colours, two maps, two places, two sources
    /// and `stages`; with `bend` its second texture bends others.
    pub fn material(stages: &[[u8; 16]], bend: Option<[f32; 5]>) -> Vec<u8> {
        let mut out = vec![0; 28];
        // White, a third colour, and four constants.
        out.extend([0, 255].repeat(4));
        out.extend([0, 0, 0, 51, 0, 102, 0, 153]);
        out.extend([
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 51, 102, 153, 204,
        ]);
        let bent = u32::from(bend.is_some());
        let flags = 2 | 2 << 4 | 2 << 8 | bent << 13 | bent << 15 | (stages.len() as u32) << 18;
        out.extend(flags.to_be_bytes());
        out.extend([0, 0, 0, 0, 0, 1, 0, 0]);
        for value in [0f32, 0., 0., 1., 1., 0.5, 0., 0., 1., 1.] {
            out.extend(value.to_be_bytes());
        }
        out.extend([1, 4, 30, 0, 1, 5, 33, 0]);
        if let Some(place) = bend {
            out.extend(place.iter().flat_map(|value| value.to_be_bytes()));
            out.extend([1, 1, 0, 0]);
        }
        out.extend(stages.concat());
        out
    }

    /// The colours at the middles of the left and the right half of a pane coloured `pane`.
    fn mixed(bytes: &[u8], pane: Color) -> Option<[[u8; 4]; 2]> {
        let textures = [
            // Two texels, then a mask that is clear on its left.
            Texture {
                size: [2, 1],
                pixels: vec![200, 100, 50, 255, 40, 80, 120, 255],
            },
            Texture {
                size: [2, 1],
                pixels: vec![0, 0, 0, 0, 255, 255, 255, 255],
            },
        ];
        let material = crate::icon::material(bytes, &[0, 1])?;
        let Shading::Staged(stages) = Shading::read(bytes)? else {
            return None;
        };
        let whole = vec![crate::icon::WHOLE; 2];
        let mix = Mix::new(&stages, &material, &whole)?;
        Some([0.25, 0.75].map(|x| {
            mix.shade(&textures, [x, 0.5], pane)
                .map(|value| (value * 255.).round() as u8)
        }))
    }

    /// The picture's colour, then the mask's alpha with the colour kept.
    pub const PICTURE: [u8; 16] = [0, 4, 0, 0, 0xff, 0x8f, 0, 1, 0x77, 0x47, 0, 1, 0, 0, 0, 0];
    pub const MASK: [u8; 16] = [1, 4, 1, 0, 0xff, 0x0f, 0, 1, 0x77, 0x47, 0, 1, 0, 0, 0, 0];

    #[test]
    fn a_mask_cuts_out_a_picture_at_its_own_place() {
        let white = [1.; 4];
        // The mask is half its width further on, and stays filled there.
        let halves = mixed(&material(&[PICTURE, MASK], None), white).unwrap();
        assert_eq!(halves, [[200, 100, 50, 255], [40, 80, 120, 255]]);
        // All of the picture's alpha less that of the mask.
        let mut less = MASK;
        less[8..10].copy_from_slice(&[0x44, 0x07]);
        less[10] = 1;
        let halves = mixed(&material(&[PICTURE, less], None), white).unwrap();
        assert_eq!(halves.map(|half| half[3]), [0, 0]);
    }

    #[test]
    fn stages_double_halve_and_use_constants_and_the_panes_colour() {
        let one = |change: &dyn Fn(&mut [u8; 16]), pane| {
            let mut stage = PICTURE;
            change(&mut stage);
            mixed(&material(&[stage], None), pane).unwrap()[0]
        };
        let white = [1.; 4];
        assert_eq!(one(&|stage| stage[6] = 1 << 6, white)[..3], [255, 200, 100]);
        assert_eq!(one(&|stage| stage[6] = 3 << 6, white)[..3], [100, 50, 25]);
        // Half less, then twice that.
        assert_eq!(one(&|stage| stage[6] = 0x60, white)[..3], [145, 0, 0]);
        // Times the fourth constant, times its blue alone, times a quarter.
        let times = |which: u8| {
            move |stage: &mut [u8; 16]| {
                stage[4..6].copy_from_slice(&[0x8f, 0xfe]);
                stage[7] = which << 3 | 1;
            }
        };
        assert_eq!(one(&times(15), white)[..3], [40, 40, 30]);
        assert_eq!(one(&times(27), white)[..3], [120, 60, 30]);
        assert_eq!(one(&times(6), white)[..3], [50, 25, 13]);
        // The pane's colour, and its alpha.
        let pane = one(
            &|stage| {
                stage[4..6].copy_from_slice(&[0xff, 0xaf]);
                stage[8..10].copy_from_slice(&[0x77, 0x57]);
            },
            [0.2, 0.4, 0.6, 0.8],
        );
        assert_eq!(pane, [51, 102, 153, 204]);
    }

    #[test]
    fn one_texture_bends_another() {
        let mut bent = PICTURE;
        // By the second texture's alpha less 128, with the first matrix.
        bent[13] = 1 << 3 | 1;
        // One texel for 127, across.
        let across = [0., 0., 0., 1. / 127., 1.];
        let halves = |stage, bend| mixed(&material(&[stage], bend), [1.; 4]).unwrap();
        assert_eq!(halves(bent, Some([0.; 5]))[0], [200, 100, 50, 255]);
        // The mask is filled over all of the pane, so all of it moves a texel on.
        assert_eq!(halves(bent, Some(across))[0], [40, 80, 120, 255]);
        // Without a bias it moves twice as far, to the edge.
        bent[13] = 1 << 3;
        assert_eq!(halves(bent, Some(across))[0], [40, 80, 120, 255]);
    }

    #[test]
    fn unknown_and_damaged_stages_mix_nothing_and_do_no_harm() {
        let white = [1.; 4];
        for (at, value) in [
            (6, 8),
            (6, 0x30),
            (1, 5),
            (2, 2),
            (0, 2),
            (13, 1 << 3),
            (13, 4 << 3),
        ] {
            let mut stage = PICTURE;
            stage[at] = value;
            let bytes = material(&[stage], None);
            assert!(
                matches!(Shading::read(&bytes), Some(Shading::Unknown)),
                "{at} {value}"
            );
        }
        let mut bent = PICTURE;
        bent[13] = 1 << 3 | 7;
        let whole = material(&[bent, MASK], Some([1.; 5]));
        for at in 0..whole.len() {
            assert!(mixed(&whole[..at], white).is_none());
            for value in [0, 1, 0x7f, 0xff] {
                let mut damaged = whole.clone();
                damaged[at] = value;
                mixed(&damaged, white);
            }
        }
    }

    #[test]
    fn the_usual_stages_take_the_short_way() {
        let tint = [
            0, 0xff, 0, 0, 0x42, 0xf8, 0, 0xf8, 0x21, 0x74, 0, 0xf8, 0, 7, 0, 0,
        ];
        let pane = [
            0xff, 4, 0xff, 0, 0x0f, 0xfa, 0, 0x61, 0x07, 0x75, 0, 0xe1, 0, 7, 0, 0,
        ];
        let mut one = material(&[tint, pane], None);
        assert!(
            matches!(Shading::read(&one), Some(Shading::Staged(_))),
            "two textures"
        );
        // With one texture, place and source, whose data the others' then follow.
        one = one[..64].to_vec();
        one[60..64].copy_from_slice(&(1u32 | 1 << 4 | 1 << 8 | 2 << 18).to_be_bytes());
        one.extend([0; 4 + 20 + 4]);
        one.extend([tint, pane].concat());
        assert!(matches!(Shading::read(&one), Some(Shading::Plain)));
    }
}
