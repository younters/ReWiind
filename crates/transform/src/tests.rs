//! The block transform against the per-vertex transform it replaced ([`reference`]), bit for bit,
//! on random register states and vertices covering every specialised shape: both projections,
//! with and without lit normals, every channel kind and light control, every texture-coordinate
//! source, dual transforms, constant and varying matrix indices, every primitive, blocks of
//! every length and draws that change or keep the state of the draw before.

use alchemii_gx::{Decoder, Memory, Primitive, Problem, Sink, State, Vertex};

use crate::{HorizontalMapping, ShapeRef, TransformCache, reference};

pub(crate) struct Null;

impl Memory for Null {
    fn read(&self, _address: u32, out: &mut [u8]) -> bool {
        out.fill(0);
        false
    }
}

impl Sink for Null {
    fn draw(&mut self, _state: &State, _primitive: Primitive, _vertices: &[Vertex]) {}
    fn bp_write(&mut self, _state: &State, _register: u8, _value: u32) {}
    fn display_list(&mut self, _address: u32, _length: u32) {}
    fn problem(&mut self, _problem: Problem) {}
}

pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    pub(crate) fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }

    pub(crate) fn below(&mut self, limit: u32) -> u32 {
        self.next() % limit
    }

    pub(crate) fn chance(&mut self, sixteenths: u32) -> bool {
        self.below(16) < sixteenths
    }

    /// Mostly ordinary values in a small range, sometimes not-a-number, infinities, signed
    /// zeros, denormals, extremes or arbitrary bits.
    pub(crate) fn float(&mut self, range: f32) -> f32 {
        self.float_or_special(range, 80)
    }

    /// [`Self::float`] with about ten in `rarity` values special.
    pub(crate) fn float_or_special(&mut self, range: f32, rarity: u32) -> f32 {
        match self.below(rarity) {
            0 => f32::NAN,
            1 => f32::INFINITY,
            2 => f32::NEG_INFINITY,
            3 => -0.0,
            4 => 0.0,
            5 => f32::from_bits(self.below(0x80_0000) | (self.next() & 0x8000_0000)),
            6 => f32::MAX,
            7 => -f32::MAX,
            8 => f32::from_bits(self.next()),
            9 => f32::from_bits(0x7FC0_0000 | self.below(0x40_0000) | (self.next() & 0x8000_0000)),
            _ => (self.next() as f32 / u32::MAX as f32 * 2.0 - 1.0) * range,
        }
    }
}

pub(crate) struct Setup(pub(crate) Decoder);

impl Setup {
    pub(crate) fn raw_xf(&mut self, address: u16, values: &[u32]) {
        for (chunk, values) in values.chunks(16).enumerate() {
            let mut command = vec![0x10, 0, values.len() as u8 - 1];
            command.extend_from_slice(&(address + 16 * chunk as u16).to_be_bytes());
            for value in values {
                command.extend_from_slice(&value.to_be_bytes());
            }
            self.0.feed(&command, &Null, &mut Null);
        }
    }

    fn floats(&mut self, rng: &mut Rng, address: u16, count: usize, range: f32) {
        let rarity = if rng.chance(8) { 4000 } else { 80 };
        let values: Vec<u32> = (0..count)
            .map(|_| rng.float_or_special(range, rarity).to_bits())
            .collect();
        self.raw_xf(address, &values);
    }

    pub(crate) fn cp(&mut self, register: u8, value: u32) {
        let mut command = vec![0x08, register];
        command.extend_from_slice(&value.to_be_bytes());
        self.0.feed(&command, &Null, &mut Null);
    }

    pub(crate) fn bp(&mut self, register: u8, value: u32) {
        let mut command = vec![0x61, register];
        command.extend_from_slice(&value.to_be_bytes()[1..]);
        self.0.feed(&command, &Null, &mut Null);
    }
}

fn channel_control(rng: &mut Rng) -> u32 {
    let mut control = rng.next() & !(3 << 9);
    // Every attenuation and diffuse mode, mostly enabled with a few lights.
    control |= rng.below(4) << 9;
    if rng.chance(12) {
        control |= 2;
    }
    if rng.chance(4) {
        control &= !(0xF << 2 | 0xF << 11);
    }
    control
}

fn texgen_control(rng: &mut Rng) -> u32 {
    let kind = match rng.below(8) {
        0..=3 => 0,
        4 => 1,
        5 => 2,
        6 => 3,
        _ => 4 + rng.below(4),
    };
    let row = if rng.chance(10) {
        5 + rng.below(8)
    } else {
        rng.below(16)
    };
    rng.below(8) | kind << 4 | row << 7 | rng.below(8) << 12 | rng.below(8) << 15
}

/// Writes a random state over `setup`: everything when `all`, else a few registers.
pub(crate) fn randomise(setup: &mut Setup, rng: &mut Rng, all: bool) {
    let some = |rng: &mut Rng| all || rng.chance(3);
    if some(rng) {
        setup.floats(rng, 0, 256, 2.0);
        if rng.chance(10) {
            // Near-identity position matrices, so that most vertices are visible.
            let mut matrices = Vec::new();
            for _ in 0..21 {
                for row in 0..3 {
                    for column in 0..4 {
                        let base = if row == column { 1.0 } else { 0.0 };
                        matrices.push((base + rng.float_or_special(0.2, 4000)).to_bits());
                    }
                }
            }
            setup.raw_xf(0, &matrices[..252]);
        }
    }
    if some(rng) {
        setup.floats(rng, 0x400, 96, 2.0);
    }
    if some(rng) {
        setup.floats(rng, 0x500, 256, 2.0);
    }
    if some(rng) {
        let mut lights = Vec::new();
        for _ in 0..8 {
            lights.extend([rng.next(), rng.next(), rng.next(), rng.next()]);
            lights.extend((0..12).map(|_| rng.float(4.0).to_bits()));
        }
        setup.raw_xf(0x600, &lights);
    }
    if some(rng) && rng.chance(12) {
        // A usual projection and viewport, so that most triangles are visible.
        let orthographic = rng.below(2);
        let projection = if orthographic == 0 {
            [1.2, 0.1, 1.5, -0.1, -0.5, -0.4]
        } else {
            [0.4, 0.05, 0.5, -0.02, 0.3, -0.5]
        };
        let jitter = projection.map(|value| value + rng.float_or_special(0.05, 4000));
        setup.raw_xf(0x1020, &jitter.map(f32::to_bits));
        setup.raw_xf(0x1026, &[orthographic]);
        let viewport = [320.0, -264.0, 16_777_215.0, 662.0, 606.0, 16_777_215.0];
        setup.raw_xf(0x101A, &viewport.map(|value: f32| value.to_bits()));
    } else if some(rng) {
        let projection = [
            rng.float(2.0),
            rng.float(1.0),
            rng.float(2.0),
            rng.float(1.0),
            rng.float(1.0),
            rng.float(2.0),
        ];
        setup.raw_xf(0x1020, &projection.map(f32::to_bits));
        setup.raw_xf(0x1026, &[rng.below(2)]);
        let viewport = [
            rng.float(400.0),
            rng.float(300.0),
            rng.float(16_777_215.0),
            342.0 + rng.float(100.0),
            342.0 + rng.float(100.0),
            rng.float(16_777_215.0),
        ];
        setup.raw_xf(0x101A, &viewport.map(f32::to_bits));
    }
    if some(rng) {
        setup.raw_xf(0x1009, &[rng.below(4)]);
        setup.raw_xf(0x100A, &[rng.next(), rng.next(), rng.next(), rng.next()]);
        let controls = [0; 4].map(|_| channel_control(rng));
        setup.raw_xf(0x100E, &controls);
        // Often the same controls for colour and alpha, which share their light sums.
        if rng.chance(8) {
            setup.raw_xf(0x1010, &controls[..2]);
        }
    }
    if some(rng) {
        setup.raw_xf(0x1012, &[rng.below(2)]);
        setup.raw_xf(0x103F, &[rng.below(10)]);
        let controls = [0; 8].map(|_| texgen_control(rng));
        setup.raw_xf(0x1040, &controls);
        if rng.chance(6) {
            // Repeated regular coordinates, which the regular path reuses.
            setup.raw_xf(0x1041, &controls[..1]);
        }
        let duals = [0; 8].map(|_| rng.next() & 0x13F);
        setup.raw_xf(0x1050, &duals);
    }
    if some(rng) {
        setup.cp(0x50, rng.next());
    }
    if some(rng) {
        setup.bp(0x59, rng.next() & 0xFF_FFFF);
        let culling = if rng.chance(8) { 0 } else { rng.below(4) };
        setup.bp(0, rng.next() & 0xFF_3FFF | culling << 14);
    }
}

/// Random vertices with matrix indices constant for the draw, in runs, or each its own.
fn vertices(rng: &mut Rng, count: usize) -> Vec<Vertex> {
    let mode = rng.below(3);
    let position_matrix = rng.below(64) as u8;
    let texture_matrices = [0; 8].map(|_| rng.below(64) as u8);
    let mut vertex = Vertex::default();
    (0..count)
        .map(|_| {
            match mode {
                0 => {
                    vertex.position_matrix = position_matrix;
                    vertex.texture_matrices = texture_matrices;
                }
                1 if !rng.chance(3) => {}
                _ => {
                    vertex.position_matrix = rng.below(256) as u8;
                    for index in &mut vertex.texture_matrices {
                        *index = rng.below(256) as u8;
                    }
                }
            }
            vertex.position = [
                rng.float_or_special(1.0, 400),
                rng.float_or_special(1.0, 400),
                rng.float_or_special(1.0, 400) - 2.0,
            ];
            for normal in &mut vertex.normals {
                *normal = [0; 3].map(|_| rng.float(1.5));
            }
            for colour in &mut vertex.colours {
                *colour = rng.next().to_le_bytes();
            }
            for texture in &mut vertex.textures {
                *texture = [rng.float(8.0), rng.float(8.0)];
            }
            vertex
        })
        .collect()
}

/// A point's values as bits, with every not-a-number the same: the GPU and the rasteriser do
/// not tell their payloads apart.
fn bits(value: f32) -> u32 {
    if value.is_nan() {
        u32::MAX
    } else {
        value.to_bits()
    }
}

#[derive(Debug, PartialEq)]
struct Seen {
    kind: u8,
    points: Vec<(Vec<u32>, Option<usize>)>,
}

fn seen_point(position: [f32; 4], colours: &[[f32; 4]], textures: &[[f32; 3]]) -> Vec<u32> {
    let mut values = position.map(bits).to_vec();
    values.push(colours.len() as u32);
    values.extend(colours.as_flattened().iter().copied().map(bits));
    values.push(textures.len() as u32);
    values.extend(textures.as_flattened().iter().copied().map(bits));
    values
}

fn seen(shape: ShapeRef<'_>) -> Seen {
    let (kind, points): (u8, Vec<_>) = match shape {
        ShapeRef::Triangle(points) => (0, points.to_vec()),
        ShapeRef::Line(points) => (1, points.to_vec()),
        ShapeRef::Point(point) => (2, vec![point]),
    };
    Seen {
        kind,
        points: points
            .into_iter()
            .map(|p| {
                (
                    seen_point(p.position, p.colours(), p.textures()),
                    p.source_index(),
                )
            })
            .collect(),
    }
}

fn seen_reference(shape: reference::ShapeRef<'_>) -> Seen {
    let (kind, points): (u8, Vec<_>) = match shape {
        reference::ShapeRef::Triangle(points) => (0, points.to_vec()),
        reference::ShapeRef::Line(points) => (1, points.to_vec()),
        reference::ShapeRef::Point(point) => (2, vec![point]),
    };
    Seen {
        kind,
        points: points
            .into_iter()
            .map(|p| {
                (
                    seen_point(p.position, p.colours(), p.textures()),
                    p.source_index(),
                )
            })
            .collect(),
    }
}

const PRIMITIVES: [Primitive; 7] = [
    Primitive::Quads,
    Primitive::Triangles,
    Primitive::TriangleStrip,
    Primitive::TriangleFan,
    Primitive::Lines,
    Primitive::LineStrip,
    Primitive::Points,
];

#[test]
fn block_transform_matches_the_per_vertex_transform_bit_for_bit() {
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let [mut shapes, mut prepared, mut devices] = [0, 0, 0];
    for case in 0..400 {
        let mut setup = Setup(Decoder::new());
        randomise(&mut setup, &mut rng, true);
        let mut cache = TransformCache::default();
        let mut old = reference::TransformCache::default();
        for draw in 0..12 {
            if draw != 0 && rng.chance(6) {
                randomise(&mut setup, &mut rng, false);
            }
            let state = setup.0.state().clone();
            let primitive = PRIMITIVES[rng.below(7) as usize];
            let count = match rng.below(4) {
                0 => rng.below(8),
                1 => rng.below(40),
                _ => rng.below(150),
            } as usize;
            let vertices = vertices(&mut rng, count);
            let horizontal = rng.chance(3).then(|| HorizontalMapping {
                clip_scale: rng.float(1.5),
                viewport_scale: rng.float(1.5),
                viewport_shift: rng.float(100.0),
            });
            let mut new = Vec::new();
            if rng.chance(8) {
                cache.emit_shapes_mapped(&state, primitive, &vertices, horizontal, |shape| {
                    new.push(seen(shape));
                });
            } else {
                // Device positions from the lanes, checked against the GPU packer's formula.
                let width = [640.0, 853.333_3, 1.0 + rng.below(2000) as f32][rng.below(3) as usize];
                let device = [width, 528.0];
                cache.emit_shapes_device(
                    &state,
                    primitive,
                    &vertices,
                    horizontal,
                    device,
                    |shape| {
                        let points = match &shape {
                            ShapeRef::Triangle(points) => points.to_vec(),
                            ShapeRef::Line(points) => points.to_vec(),
                            ShapeRef::Point(point) => vec![*point],
                        };
                        for point in points {
                            assert_eq!(
                                point.device.map(bits),
                                packed_position(point.position, width).map(bits),
                                "case {case} draw {draw}: device position of {:?}",
                                point.position
                            );
                            devices += 1;
                        }
                        new.push(seen(shape));
                    },
                );
            }
            let mut expected = Vec::new();
            old.emit_shapes_mapped(
                &state,
                primitive,
                &vertices,
                horizontal.map(|h| reference::HorizontalMapping {
                    clip_scale: h.clip_scale,
                    viewport_scale: h.viewport_scale,
                    viewport_shift: h.viewport_shift,
                }),
                |shape| expected.push(seen_reference(shape)),
            );
            assert_eq!(
                new, expected,
                "case {case} draw {draw}: {primitive:?} of {count} vertices"
            );
            shapes += new.len();
            assert_eq!(
                cache.prepared(&state, &vertices),
                old.prepared(&state, &vertices),
                "case {case} draw {draw}: prepared vertices"
            );
            prepared += vertices.len();

            // The owned shapes of the one-draw entry point, with full interpolant arrays.
            let mut owned = Vec::new();
            crate::transform(&state, primitive, &vertices, &mut owned);
            let mut owned_expected = Vec::new();
            reference::transform(&state, primitive, &vertices, &mut owned_expected);
            let flatten = |points: &[[u32; 44]]| points.to_vec();
            let owned: Vec<_> = owned
                .iter()
                .map(|shape| match shape {
                    crate::Shape::Triangle(points) => flatten(&points.map(point_bits)),
                    crate::Shape::Line(points) => flatten(&points.map(point_bits)),
                    crate::Shape::Point(point) => flatten(&[point_bits(*point)]),
                })
                .collect();
            let owned_expected: Vec<_> = owned_expected
                .iter()
                .map(|shape| match shape {
                    reference::Shape::Triangle(points) => {
                        flatten(&points.map(reference_point_bits))
                    }
                    reference::Shape::Line(points) => flatten(&points.map(reference_point_bits)),
                    reference::Shape::Point(point) => flatten(&[reference_point_bits(*point)]),
                })
                .collect();
            assert_eq!(
                owned, owned_expected,
                "case {case} draw {draw}: owned shapes"
            );
        }
    }
    assert!(shapes > 2_000, "only {shapes} shapes were compared");
    assert!(prepared > 100_000, "only {prepared} vertices were compared");
    assert!(
        devices > 20_000,
        "only {devices} device positions were compared"
    );
}

/// The GPU packer's position as it was written before the transform's lanes worked it out.
fn packed_position(position: [f32; 4], render_width: f32) -> [f32; 4] {
    let fixed = |v: f32| (v * 16.0).round() / 16.0;
    let [x, y, z, w] = position;
    [
        (fixed(x) * 2.0 / render_width - 1.0) * w,
        (1.0 - fixed(y) * 2.0 / 528.0) * w,
        z / 16_777_215.0 * w,
        w,
    ]
}

fn point_bits(p: crate::Point) -> [u32; 44] {
    let mut values = [0; 44];
    let all = [p.x, p.y, p.z, p.w]
        .into_iter()
        .chain(p.colours.into_iter().flatten())
        .chain(p.textures.into_iter().flatten());
    for (out, value) in values.iter_mut().zip(all) {
        *out = bits(value);
    }
    values
}

fn reference_point_bits(p: reference::Point) -> [u32; 44] {
    point_bits(crate::Point {
        x: p.x,
        y: p.y,
        z: p.z,
        w: p.w,
        colours: p.colours,
        textures: p.textures,
    })
}

/// Lit channels need lights, normals and finite positions to produce more than a constant: a
/// state built for them, with every light control on both channels.
#[test]
fn lighting_matches_the_per_vertex_transform_for_every_control() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for case in 0..2048u32 {
        let mut setup = Setup(Decoder::new());
        randomise(&mut setup, &mut rng, true);
        // Finite matrices and lights, perspective, two lit channels.
        let finite = |rng: &mut Rng, count: usize, range: f32| -> Vec<u32> {
            (0..count)
                .map(|_| ((rng.next() as f32 / u32::MAX as f32) * 2.0 - 1.0) * range)
                .map(f32::to_bits)
                .collect()
        };
        let matrices = finite(&mut rng, 256, 2.0);
        setup.raw_xf(0, &matrices);
        let normals = finite(&mut rng, 96, 2.0);
        setup.raw_xf(0x400, &normals);
        let mut lights = Vec::new();
        for _ in 0..8 {
            lights.extend([0, 0, 0, rng.next()]);
            lights.extend(finite(&mut rng, 12, 3.0));
        }
        setup.raw_xf(0x600, &lights);
        setup.raw_xf(0x1009, &[2]);
        let diffuse = case & 3;
        let attenuation = (case >> 2) & 3;
        let lights = (case >> 4) & 0xFF | 1;
        let control = 2
            | (lights & 15) << 2
            | (lights >> 4) << 11
            | diffuse << 7
            | attenuation << 9
            | ((case >> 12) & 1)
            | ((case >> 13) & 1) << 6;
        let alpha = if case & (1 << 10) != 0 {
            control
        } else {
            channel_control(&mut rng)
        };
        setup.raw_xf(0x100E, &[control, control ^ 1, alpha, alpha ^ 0x40]);
        setup.cp(0x50, rng.next() | 3 << 11 | 3 << 13);
        let state = setup.0.state().clone();
        let count = 1 + rng.below(60) as usize;
        let vertices = vertices(&mut rng, count);
        let new = TransformCache::default().prepared(&state, &vertices);
        let expected = reference::TransformCache::default().prepared(&state, &vertices);
        assert_eq!(new, expected, "case {case}");
    }
}

/// Vertices on and next to every clip plane and the near-plane epsilon, through an identity
/// transform: clip x, y and z are the position and w is minus its z.
#[test]
fn clip_plane_edges_match_the_per_vertex_transform() {
    let mut setup = Setup(Decoder::new());
    let identity = [
        1.0f32, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0,
    ];
    setup.raw_xf(0, &identity.map(f32::to_bits));
    setup.raw_xf(0x1020, &[1.0f32, 0.0, 1.0, 0.0, 1.0, 0.0].map(f32::to_bits));
    setup.raw_xf(0x1026, &[0]);
    let viewport = [320.0f32, -264.0, 16_777_215.0, 662.0, 606.0, 16_777_215.0];
    setup.raw_xf(0x101A, &viewport.map(f32::to_bits));
    setup.raw_xf(0x1009, &[1]);
    setup.raw_xf(0x103F, &[2]);
    setup.raw_xf(0x1040, &[5 << 7, 2 << 4]);
    setup.cp(0x50, 1 << 13);
    let state = setup.0.state().clone();
    let near = [1e-6f32, 2e-6, 5e-6, 1e-5, 0.5, 1.0];
    let mut depths = Vec::new();
    for w in near {
        depths.extend([w, w.next_up(), w.next_down()]);
    }
    let mut rng = Rng(0x1234_5678_9ABC_DEF1);
    let mut vertices = Vec::new();
    for &w in &depths {
        for scale in [0.0f32, 0.5, 1.0, 1.0f32.next_up(), 1.0f32.next_down(), 2.0] {
            for sign in [1.0f32, -1.0] {
                let mut vertex = Vertex {
                    position: [sign * scale * w, -sign * scale * w, -w],
                    ..Vertex::default()
                };
                vertex.colours[0] = rng.next().to_le_bytes();
                vertex.textures[0] = [rng.float(4.0), rng.float(4.0)];
                vertices.push(vertex);
            }
        }
    }
    // Shuffled neighbours make triangles across every pair of planes.
    for i in (1..vertices.len()).rev() {
        vertices.swap(i, rng.below(i as u32 + 1) as usize);
    }
    // A fan's first vertex well inside, so that its triangles are not all degenerate.
    vertices.insert(
        0,
        Vertex {
            position: [0.1, 0.2, -0.5],
            ..Vertex::default()
        },
    );
    assert_eq!(
        TransformCache::default().prepared(&state, &vertices),
        reference::TransformCache::default().prepared(&state, &vertices),
    );
    for primitive in PRIMITIVES {
        let mut new = Vec::new();
        TransformCache::default().emit_shapes_mapped(&state, primitive, &vertices, None, |shape| {
            new.push(seen(shape));
        });
        let mut expected = Vec::new();
        reference::TransformCache::default().emit_shapes_mapped(
            &state,
            primitive,
            &vertices,
            None,
            |shape| expected.push(seen_reference(shape)),
        );
        assert!(!new.is_empty(), "{primitive:?}");
        assert_eq!(new, expected, "{primitive:?}");
    }
}

/// One matrix, light or register written between draws that keep their vertices, so that the
/// cached setup is kept for the quarters and registers the write leaves alone and rebuilt for
/// those it changes, against a fresh per-vertex transform for every draw.
#[test]
fn partial_writes_match_a_fresh_per_vertex_transform() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut totals = TransformCache::default().statistics();
    let mut compared = 0;
    for case in 0..300 {
        let mut setup = Setup(Decoder::new());
        randomise(&mut setup, &mut rng, true);
        let mut cache = TransformCache::default();
        let count = 1 + rng.below(60) as usize;
        let mut vertices = vertices(&mut rng, count);
        for draw in 0..16 {
            if draw != 0 {
                partial_write(&mut setup, &mut rng);
            }
            if rng.chance(2) {
                vertices = self::vertices(&mut rng, count);
            }
            let state = setup.0.state().clone();
            let primitive = PRIMITIVES[rng.below(7) as usize];
            let mut new = Vec::new();
            cache.emit_shapes_mapped(&state, primitive, &vertices, None, |shape| {
                new.push(seen(shape));
            });
            let mut expected = Vec::new();
            reference::TransformCache::default().emit_shapes_mapped(
                &state,
                primitive,
                &vertices,
                None,
                |shape| expected.push(seen_reference(shape)),
            );
            assert_eq!(new, expected, "case {case} draw {draw}: {primitive:?}");
            assert_eq!(
                cache.prepared(&state, &vertices),
                reference::TransformCache::default().prepared(&state, &vertices),
                "case {case} draw {draw}: prepared vertices"
            );
            compared += vertices.len();
        }
        let stats = cache.statistics();
        totals.register_updates += stats.register_updates;
        totals.channel_rebuilds += stats.channel_rebuilds;
        totals.texgen_rebuilds += stats.texgen_rebuilds;
        totals.light_loads += stats.light_loads;
        totals.matrix_loads += stats.matrix_loads;
    }
    assert!(compared > 50_000, "only {compared} vertices were compared");
    // Register updates that left the channels or the generators alone skipped their rebuild.
    assert!(totals.channel_rebuilds * 2 < totals.register_updates);
    assert!(totals.texgen_rebuilds * 2 < totals.register_updates);
    assert!(totals.light_loads > 0 && totals.matrix_loads > 0);
}

/// Writes one position, normal or post-transform matrix, one light, one channel or generator
/// register, or the vertex layout.
fn partial_write(setup: &mut Setup, rng: &mut Rng) {
    let matrix = rng.below(62) as u16;
    match rng.below(7) {
        0 | 1 => setup.floats(rng, 4 * matrix, 12, 2.0),
        2 => setup.floats(rng, 0x400 + 3 * (matrix & 31), 9, 2.0),
        3 => setup.floats(rng, 0x500 + 4 * matrix, 12, 2.0),
        4 => {
            let mut light = vec![rng.next(), rng.next(), rng.next(), rng.next()];
            light.extend((0..12).map(|_| rng.float(4.0).to_bits()));
            setup.raw_xf(0x600 + 16 * rng.below(8) as u16, &light);
        }
        5 => {
            let (address, value) = match rng.below(4) {
                0 => (0x1009 + rng.below(9) as u16, rng.next()),
                1 => (0x100E + rng.below(4) as u16, channel_control(rng)),
                2 => (0x1040 + rng.below(8) as u16, texgen_control(rng)),
                _ => (0x1050 + rng.below(8) as u16, rng.next() & 0x13F),
            };
            setup.raw_xf(address, &[value]);
        }
        _ => setup.cp(0x50, rng.next()),
    }
}
