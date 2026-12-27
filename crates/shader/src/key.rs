#[derive(Clone, Debug, PartialEq, Eq, Hash)]
/// Everything that changes the generated shader text.
pub struct Key {
    pub(crate) stages: Vec<Stage>,
    pub(crate) indirect: [Option<Sample>; 4],
    pub(crate) alpha: AlphaTest,
    pub(crate) fog: Option<(u8, bool)>,
    pub(crate) z_texture: Option<(u8, u8)>,
    /// Texture maps whose samples the level of detail cannot change ([`Key::with_lod_free_maps`]).
    pub(crate) lod_free_maps: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Stage {
    pub colour: u32,
    pub alpha: u32,
    pub raster: Option<(u8, u8)>,
    pub texture_swap: Option<u8>,
    pub texture: Option<u8>,
    pub coord: Option<Coordinate>,
    pub konst_colour: Option<u8>,
    pub konst_alpha: Option<u8>,
    pub bump: Option<(u8, u8, u8)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Coordinate {
    pub source: Option<u8>,
    pub wrap: [u8; 2],
    pub add_previous: bool,
    pub offset: Option<Offset>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Offset {
    pub sample: Option<u8>,
    pub format: u8,
    pub bias: u8,
    pub matrix: u8,
    pub kind: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Sample {
    pub map: u8,
    pub coord: Option<u8>,
    pub shifts: [u8; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum AlphaTest {
    Pass,
    Fail,
    Compare(u8, u8, u8),
}

pub(crate) fn field(word: u32, shift: u32, mask: u32) -> u8 {
    ((word >> shift) & mask) as u8
}

pub(crate) fn selectors(word: u32, alpha: bool) -> [u8; 4] {
    if alpha {
        [13, 10, 7, 4].map(|shift| field(word, shift, 7))
    } else {
        [12, 8, 4, 0].map(|shift| field(word, shift, 15))
    }
}

impl Key {
    /// Texture maps whose samples contribute colour or alpha to TEV.
    pub fn direct_colour_maps(&self) -> u8 {
        self.stages.iter().fold(0, |mask, stage| {
            if let (Some(map), Some(_)) = (stage.texture, stage.texture_swap) {
                mask | (1 << map)
            } else {
                mask
            }
        })
    }

    /// The key with `maps` marked as sampled the same at every level of detail: their samplers
    /// filter alike when magnifying and minifying, and either the image has one level or the
    /// sampler clamps the level of detail to a single value. Their samples then take the level
    /// of detail directly rather than from coordinate gradients (`textureSampleLevel` instead
    /// of `textureSampleGrad`), which some GPUs (Broadcom V3D among them) compute in the
    /// shader. The pixels are the same.
    pub fn with_lod_free_maps(mut self, maps: u8) -> Self {
        // Only the maps the shader samples, so unused bindings make no new shader.
        let sampled = self
            .indirect
            .iter()
            .flatten()
            .map(|sample| sample.map)
            .chain(self.stages.iter().filter_map(|stage| stage.texture))
            .fold(0, |mask, map| mask | 1 << map);
        self.lod_free_maps = maps & sampled;
        self
    }

    /// Whether this configuration has no alpha discard.
    pub fn alpha_passes(&self) -> bool {
        self.alpha == AlphaTest::Pass
    }

    /// Decodes the shader configuration from BP and the number of XF texture coordinates.
    pub fn new(bp: &dyn Fn(u8) -> u32, numtex: u32) -> Key {
        let generation = bp(0);
        let count = field(generation, 10, 15) + 1;
        let nbmp = field(generation, 16, 7);
        let mut indirect = [None; 4];
        let available = |coord| (u32::from(coord) < numtex).then_some(coord);
        let mut use_indirect = |index: u8| {
            if index >= nbmp {
                return None;
            }
            let reference = bp(0x27) >> (6 * index);
            let coord = available(field(reference, 3, 7));
            let scale = bp(0x25 + index / 2) >> (8 * (index % 2));
            indirect[usize::from(index)] = Some(Sample {
                map: field(reference, 0, 7),
                coord,
                shifts: if coord.is_some() {
                    [field(scale, 0, 15), field(scale, 4, 15)]
                } else {
                    [0; 2]
                },
            });
            Some(index)
        };
        let swap =
            |table| (bp(0xf6 + 2 * table) & 15) as u8 | ((bp(0xf7 + 2 * table) & 15) as u8) << 4;

        // Work backwards so a stage without a texture still computes a coordinate
        // if the next stage adds it to its own.
        let mut previous_needed = false;
        let mut stages = Vec::with_capacity(usize::from(count));
        for index in (0..count).rev() {
            let colour = bp(0xc0 + 2 * index) & 0xff_ffff;
            let alpha_word = bp(0xc1 + 2 * index);
            let alpha = alpha_word & 0xff_fff0;
            let c = selectors(colour, false);
            let a = selectors(alpha, true);
            let order = bp(0x28 + index / 2) >> (12 * (index % 2));
            let enable = field(order, 6, 1) != 0;
            let channel = match field(order, 7, 7) {
                channel @ (0 | 1 | 5 | 6) => channel,
                _ => 7,
            };
            let raster = (c.contains(&10) || c.contains(&11) || a.contains(&5)).then(|| {
                // Swaps only affect the two non-uniform raster colours.
                let swizzle = if channel < 2 {
                    swap(field(alpha_word, 0, 3))
                } else {
                    0
                };
                (channel, swizzle)
            });
            let texture_swap = (enable && (c.contains(&8) || c.contains(&9) || a.contains(&4)))
                .then(|| swap(field(alpha_word, 2, 3)));
            let ksel = bp(0xf6 + index / 2);
            let kshift = 4 + 10 * u32::from(index % 2);
            let konst_colour = c.contains(&14).then(|| match field(ksel, kshift, 31) {
                8..=11 => 8,
                select => select,
            });
            let konst_alpha = a.contains(&6).then(|| match field(ksel, kshift + 5, 31) {
                8..=15 => 8,
                select => select,
            });
            let cmd = bp(0x10 + index);
            let bt = field(cmd, 0, 3);
            let format = field(cmd, 2, 3);
            let bump_select = field(cmd, 7, 3);
            let bump = if raster.is_some() && matches!(channel, 5 | 6) && bump_select != 0 {
                use_indirect(bt).map(|sample| {
                    (
                        sample,
                        [248, 224, 240, 248][usize::from(format)],
                        bump_select,
                    )
                })
            } else {
                None
            };
            let coord = (enable || previous_needed).then(|| {
                let matrix = field(cmd, 9, 3);
                let kind = field(cmd, 11, 3);
                let offset = (matrix != 0 && kind != 3).then(|| Offset {
                    sample: use_indirect(bt),
                    format,
                    bias: field(cmd, 4, 7),
                    matrix: matrix - 1,
                    kind,
                });
                Coordinate {
                    source: available(field(order, 3, 7)),
                    wrap: [field(cmd, 13, 7), field(cmd, 16, 7)]
                        .map(|w| if w == 7 { 0 } else { w }),
                    add_previous: index != 0 && field(cmd, 20, 1) != 0,
                    offset,
                }
            });
            previous_needed = coord.as_ref().is_some_and(|coord| coord.add_previous);
            stages.push(Stage {
                colour,
                alpha,
                raster,
                texture_swap,
                texture: enable.then(|| field(order, 0, 7)),
                coord,
                konst_colour,
                konst_alpha,
                bump,
            });
        }
        stages.reverse();

        let fog = bp(0xf1);
        let fog_kind = field(fog, 21, 7);
        let z = bp(0xf5);
        let (z_type, z_op) = (field(z, 0, 3), field(z, 2, 3));
        Self {
            stages,
            indirect,
            alpha: AlphaTest::decode(bp(0xf3)),
            fog: matches!(fog_kind, 2 | 4..=7).then(|| (fog_kind, field(fog, 20, 1) != 0)),
            z_texture: (field(bp(0x43), 6, 1) == 0 && z_type < 3 && matches!(z_op, 1 | 2))
                .then_some((z_type, z_op)),
            lod_free_maps: 0,
        }
    }
}

impl AlphaTest {
    fn decode(word: u32) -> Self {
        let (first, second, logic) = (field(word, 16, 7), field(word, 19, 7), field(word, 22, 3));
        let possible = |op| match op {
            0 => &[false][..],
            7 => &[true][..],
            _ => &[false, true][..],
        };
        let mut results = 0;
        for &a in possible(first) {
            for &b in possible(second) {
                let pass = match logic {
                    0 => a && b,
                    1 => a || b,
                    2 => a != b,
                    _ => a == b,
                };
                results |= 1 << u8::from(pass);
            }
        }
        match results {
            1 => Self::Fail,
            2 => Self::Pass,
            _ => Self::Compare(first, second, logic),
        }
    }
}
