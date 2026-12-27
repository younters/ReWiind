//! The fast transform ([`TransformCache::emit_fast`]) against the exact one: on random,
//! well-conditioned states, the fast transform keeps every triangle the exact transform keeps
//! whole and drops every one it culls, keeps no triangle well inside the clip volume that the
//! exact transform does not keep, packs only its triangles' vertices, and their values agree
//! to rounding. The GPU crate's pixel test checks the pictures on a real device.

use std::collections::{HashMap, HashSet};

use alchemii_gx::{Decoder, Primitive, Vertex};

use crate::tests::{Rng, Setup, randomise};
use crate::{FastOutput, ShapeRef, TransformCache};

const DEPTH: f32 = 16_777_215.0;
const DEVICE: [f32; 2] = [640.0, 528.0];
/// Every colour and coordinate: 4 + 8 + 24 words.
const FULL: FastOutput = FastOutput {
    rasters: 3,
    coords: 0xff,
    device: DEVICE,
    indexed: true,
};
const WORDS: usize = 36;

fn uniform(rng: &mut Rng, range: f32) -> f32 {
    (rng.next() as f32 / u32::MAX as f32 * 2.0 - 1.0) * range
}

fn floats(values: impl IntoIterator<Item = f32>) -> Vec<u32> {
    values.into_iter().map(f32::to_bits).collect()
}

/// The depth ranges tested: the usual full range, its inverse, and a range inside the device's
/// that GX clips more tightly than the GPU.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Depth {
    Full,
    Inverted,
    Inner,
}

#[derive(Clone, Copy, Debug)]
struct Config {
    orthographic: bool,
    /// Negative x and positive y viewport scales: mirrored and upside-down images.
    flip: [bool; 2],
    culling: u32,
    depth: Depth,
}

/// A random state with finite banks, lights whose attenuation stays positive, a usual
/// projection and a viewport filling the EFB.
fn conditioned(rng: &mut Rng, config: Config) -> Setup {
    let mut setup = Setup(Decoder::new());
    randomise(&mut setup, rng, true);
    // Position (and texture) matrices near the identity at every third row index.
    let mut matrices = Vec::new();
    for _ in 0..21 {
        for row in 0..3 {
            for column in 0..4 {
                let base = if row == column { 1.0 } else { 0.0 };
                matrices.push(base + uniform(rng, 0.1));
            }
        }
    }
    matrices.extend((0..4).map(|_| uniform(rng, 1.0)));
    setup.raw_xf(0, &floats(matrices));
    setup.raw_xf(0x400, &floats((0..96).map(|_| uniform(rng, 1.0))));
    setup.raw_xf(0x500, &floats((0..256).map(|_| uniform(rng, 1.0))));
    let mut lights = Vec::new();
    for _ in 0..8 {
        lights.extend([rng.next(), rng.next(), rng.next(), rng.next()]);
        let a = [0; 3].map(|_| uniform(rng, 1.0));
        let k = [
            0.5 + uniform(rng, 1.0).abs(),
            uniform(rng, 0.5).abs(),
            uniform(rng, 0.2).abs(),
        ];
        let position = [uniform(rng, 4.0), uniform(rng, 4.0), uniform(rng, 4.0)];
        let direction = [0; 3].map(|_| uniform(rng, 1.0));
        lights.extend(floats(
            a.into_iter().chain(k).chain(position).chain(direction),
        ));
    }
    setup.raw_xf(0x600, &lights);

    let jitter = |rng: &mut Rng, value: f32| value + uniform(rng, 0.1);
    let projection = if config.orthographic {
        // Clip z = 0.3 z - 0.1 is in [-1, -0.4] for view z in [-3, -1].
        [jitter(rng, 0.9), 0.05, jitter(rng, 1.0), -0.05, 0.3, -0.1]
    } else {
        // Near 0.5 and far 10: clip z is -w at the near plane and 0 at the far one.
        [
            jitter(rng, 1.1),
            0.05,
            jitter(rng, 1.2),
            -0.05,
            -0.5 / 9.5,
            -5.0 / 9.5,
        ]
    };
    setup.raw_xf(0x1020, &floats(projection));
    setup.raw_xf(0x1026, &[u32::from(config.orthographic)]);
    let [scale_z, origin_z] = match config.depth {
        Depth::Full => [DEPTH, DEPTH],
        Depth::Inverted => [-DEPTH, 0.0],
        Depth::Inner => [0.5 * DEPTH, 0.75 * DEPTH],
    };
    let viewport = [
        if config.flip[0] { -320.0 } else { 320.0 },
        if config.flip[1] { 264.0 } else { -264.0 },
        scale_z,
        320.0,
        264.0,
        origin_z,
    ];
    setup.raw_xf(0x101a, &floats(viewport));
    setup.bp(0x59, 0);
    setup.bp(0, config.culling << 14);
    // Opaque with the depth test on and updating, so that the order of a draw's triangles does
    // not show.
    setup.bp(0x40, 1 | 3 << 1 | 1 << 4);
    setup.bp(0x41, 1 << 3 | 1 << 4);
    setup
}

/// Vertices in front of the eye, mostly inside the view, with matrix indices at matrices near
/// the identity: constant for the draw or each vertex's own.
fn draw_vertices(rng: &mut Rng, count: usize, depth: [f32; 2]) -> Vec<Vertex> {
    let varying = rng.chance(4);
    let position_matrix = 3 * rng.below(21) as u8;
    let texture_matrices = [0; 8].map(|_| 3 * rng.below(21) as u8);
    (0..count)
        .map(|_| {
            let mut vertex = Vertex {
                position_matrix,
                texture_matrices,
                ..Vertex::default()
            };
            if varying {
                vertex.position_matrix = 3 * rng.below(21) as u8;
                vertex.texture_matrices = [0; 8].map(|_| 3 * rng.below(21) as u8);
            }
            let [near, far] = depth;
            let z = near + (far - near) * (rng.next() as f32 / u32::MAX as f32);
            vertex.position = [uniform(rng, 1.1), uniform(rng, 1.1), z];
            for normal in &mut vertex.normals {
                *normal = [0; 3].map(|_| uniform(rng, 1.5));
            }
            for colour in &mut vertex.colours {
                *colour = rng.next().to_le_bytes();
            }
            for texture in &mut vertex.textures {
                *texture = [uniform(rng, 8.0), uniform(rng, 8.0)];
            }
            vertex
        })
        .collect()
}

const TRIANGLES: [Primitive; 4] = [
    Primitive::Triangles,
    Primitive::TriangleStrip,
    Primitive::TriangleFan,
    Primitive::Quads,
];

fn words(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| f32::from_le_bytes(*word))
        .collect()
}

fn index_list(bytes: &[u8]) -> Vec<usize> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_le_bytes(*word) as usize)
        .collect()
}

/// A corner of an exact triangle: its device position over w, colours and coordinates.
type Corner = ([f32; 3], Vec<[f32; 4]>, Vec<[f32; 3]>);

/// A triangle of the exact transform: its corners' indices in the draw when none is clipped,
/// and its corners.
struct Exact {
    sources: Option<[usize; 3]>,
    points: Vec<Corner>,
    /// The area the exact transform culls by, in EFB pixels: positive when clockwise on the
    /// y-down screen.
    area: f32,
}

fn exact(state: &alchemii_gx::State, primitive: Primitive, vertices: &[Vertex]) -> Vec<Exact> {
    let mut cache = TransformCache::default();
    let mut triangles = Vec::new();
    cache.emit_shapes_device(state, primitive, vertices, None, DEVICE, |shape| {
        if let ShapeRef::Triangle(points) = shape {
            let sources = points.map(|p| p.source_index());
            let [a, b, c] = points.each_ref().map(|p| p.position);
            let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
            triangles.push(Exact {
                area,
                sources: (sources.iter().all(Option::is_some)).then(|| sources.map(Option::unwrap)),
                points: points
                    .iter()
                    .map(|p| {
                        let [x, y, z, w] = p.device;
                        (
                            [x / w, y / w, z / w],
                            p.colours().to_vec(),
                            p.textures().to_vec(),
                        )
                    })
                    .collect(),
            });
        }
    });
    triangles
}

/// What GX does with a triangle whose corners have these device positions over w.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Fate {
    Kept,
    Culled,
    /// Near a clip plane or of almost no area: the transforms may disagree within rounding.
    Unsure,
}

/// The device depths over w of the GX near and far clip planes, lowest first.
fn gx_depths(depth: Depth) -> [f32; 2] {
    match depth {
        Depth::Full | Depth::Inverted => [0.0, 1.0],
        Depth::Inner => [0.25, 0.75],
    }
}

/// The fate of a triangle with corners `[x / w, y / w, z / w]`, wholly inside the clip volume
/// by a margin, and `area` in EFB pixels (positive when clockwise on the y-down screen).
fn fate(corners: [[f32; 3]; 3], area: f32, config: Config) -> Fate {
    let [low, high] = gx_depths(config.depth);
    let margin = 1e-3;
    let inside = corners.iter().all(|&[x, y, z]| {
        x.abs() <= 1.0 - margin
            && y.abs() <= 1.0 - margin
            && z >= low + margin
            && z <= high - margin
    });
    if !inside || area.abs() < 0.5 {
        return Fate::Unsure;
    }
    let kept = match config.culling {
        1 => area > 0.0,
        2 => area < 0.0,
        3 => false,
        _ => true,
    };
    if kept { Fate::Kept } else { Fate::Culled }
}

/// The EFB-pixel area of a triangle of device positions over w, as [`fate`] takes it.
fn screen_area(corners: [[f32; 3]; 3]) -> f32 {
    let [a, b, c] =
        corners.map(|[x, y, _]| [(x + 1.0) * DEVICE[0] / 2.0, (1.0 - y) * DEVICE[1] / 2.0]);
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

/// Packs the triangles the fast transform hands to the exact one as [`FULL`] vertices, with
/// indices when `indexed`, as the GPU renderer does.
fn pack_exact(indexed: bool) -> impl FnMut(&mut Vec<u8>, &mut Vec<u8>, ShapeRef<'_>) {
    move |vertices, indices, shape| {
        let ShapeRef::Triangle(points) = shape else {
            panic!("the exact transform of triangles gives triangles");
        };
        for point in points {
            if indexed {
                let index = (vertices.len() / FULL.stride()) as u32;
                indices.extend_from_slice(&index.to_le_bytes());
            }
            let mut words = point.device.to_vec();
            for i in 0..2 {
                words.extend(point.colours().get(i).copied().unwrap_or([0.0; 4]));
            }
            for t in 0..8 {
                words.extend(point.textures().get(t).copied().unwrap_or([0.0; 3]));
            }
            for word in words {
                vertices.extend_from_slice(&word.to_le_bytes());
            }
        }
    }
}

fn close(a: f32, b: f32, tolerance: f32) -> bool {
    !a.is_finite() || !b.is_finite() || (a - b).abs() <= tolerance * (1.0 + a.abs().max(b.abs()))
}

#[test]
fn fast_transform_keeps_and_culls_the_exact_triangles_with_their_values() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let [
        mut kept,
        mut culled,
        mut compared,
        mut values,
        mut handed_total,
        mut dropped,
    ] = [0usize; 6];
    for case in 0..1200 {
        let config = Config {
            orthographic: rng.chance(5),
            flip: [rng.chance(4), rng.chance(4)],
            culling: rng.below(4),
            depth: [Depth::Full, Depth::Full, Depth::Inverted, Depth::Inner][rng.below(4) as usize],
        };
        let mut setup = conditioned(&mut rng, config);
        let state = setup.0.state().clone();
        // The same state without culling, for the triangles the exact transform culls.
        setup.bp(0, 0);
        let open_state = setup.0.state().clone();
        let primitive = TRIANGLES[rng.below(4) as usize];
        let count = 3 + rng.below(40) as usize;
        // Perspective draws sometimes reach past the near plane at 0.5 and behind the eye.
        let depth = if config.orthographic {
            [-3.0, -1.0]
        } else if rng.chance(4) {
            [-3.0, 0.3]
        } else {
            [-3.0, -0.6]
        };
        let vertices = draw_vertices(&mut rng, count, depth);

        let mut cache = TransformCache::default();
        let [mut vertex_bytes, mut index_bytes] = [Vec::new(), Vec::new()];
        // The triangles handed to the exact transform are kept apart here.
        let mut handed = 0;
        let result = cache.emit_fast(
            &state,
            primitive,
            &vertices,
            FULL,
            &mut vertex_bytes,
            &mut index_bytes,
            |_, _, _| handed += 1,
        );
        let expected = exact(&state, primitive, &vertices);
        if config.culling == 3 {
            assert_eq!(result, Some(0), "case {case}");
            assert!(vertex_bytes.is_empty() && index_bytes.is_empty());
            assert!(
                expected.is_empty(),
                "case {case}: the exact transform culls everything too"
            );
            continue;
        }
        let transformed = result.unwrap_or_else(|| panic!("case {case}: {config:?}"));
        handed_total += handed;
        let whole = match primitive {
            Primitive::Triangles => 3,
            Primitive::Quads => 4,
            _ => 1,
        };
        assert_eq!(transformed, count / whole * whole, "case {case}");

        // The packed vertices are the draw's vertices at `order`, each once and in draw order.
        let packed = words(&vertex_bytes);
        let order = cache.fast_packed();
        assert_eq!(packed.len(), order.len() * WORDS, "case {case}");
        assert!(order.is_sorted_by(|a, b| a < b), "case {case}");
        let slot_of: HashMap<usize, usize> = order
            .iter()
            .enumerate()
            .map(|(slot, &v)| (v, slot))
            .collect();
        let corners_of = |slot: usize| &packed[slot * WORDS..(slot + 1) * WORDS];
        let slots: Vec<[usize; 3]> = if primitive == Primitive::Triangles {
            assert!(index_bytes.is_empty());
            (0..order.len() / 3)
                .map(|t| [3 * t, 3 * t + 1, 3 * t + 2])
                .collect()
        } else {
            index_list(&index_bytes).as_chunks::<3>().0.to_vec()
        };
        let mut used = vec![false; order.len()];
        for &slot in slots.as_flattened() {
            used[slot] = true;
        }
        assert!(
            used.iter().all(|&used| used),
            "case {case}: a vertex packed for no triangle"
        );
        let fast: HashSet<[usize; 3]> = slots
            .iter()
            .map(|triangle| triangle.map(|slot| order[slot]))
            .collect();
        dropped += (match primitive {
            Primitive::Triangles => count / 3,
            Primitive::Quads => count / 4 * 2,
            _ => count - 2,
        })
        .saturating_sub(fast.len() + handed);

        // Every triangle the fast transform keeps well inside the clip volume, the exact one
        // keeps whole.
        let unclipped: HashSet<[usize; 3]> = expected.iter().filter_map(|t| t.sources).collect();
        for triangle in &slots {
            let corners = triangle.map(|slot| {
                let words = corners_of(slot);
                [
                    words[0] / words[3],
                    words[1] / words[3],
                    words[2] / words[3],
                ]
            });
            let sources = triangle.map(|slot| order[slot]);
            if fate(corners, screen_area(corners), config) == Fate::Kept {
                assert!(
                    unclipped.contains(&sources),
                    "case {case} {config:?} {primitive:?}: the fast transform keeps {sources:?}, which the exact transform does not"
                );
            }
        }
        // Every triangle the exact transform keeps whole, or culls, the fast one keeps or drops.
        for triangle in exact(&open_state, primitive, &vertices) {
            let Some(sources) = triangle.sources else {
                continue;
            };
            let corners: [[f32; 3]; 3] = std::array::from_fn(|i| triangle.points[i].0);
            match fate(corners, triangle.area, config) {
                Fate::Kept => {
                    kept += 1;
                    assert!(
                        fast.contains(&sources),
                        "case {case} {config:?} {primitive:?}: the fast transform drops {sources:?}, which the exact transform keeps"
                    );
                }
                Fate::Culled => {
                    culled += 1;
                    assert!(
                        !fast.contains(&sources),
                        "case {case} {config:?} {primitive:?}: the fast transform keeps {sources:?}, which the exact transform culls"
                    );
                }
                Fate::Unsure => {}
            }
        }
        // The values of every exact triangle the fast transform keeps.
        for triangle in &expected {
            let Some(sources) = triangle.sources else {
                continue;
            };
            if !fast.contains(&sources) {
                continue;
            }
            compared += 1;
            for (&source, (position, colours, textures)) in sources.iter().zip(&triangle.points) {
                let fast = corners_of(slot_of[&source]);
                let w = fast[3];
                for axis in 0..3 {
                    let tolerance = if axis == 2 { 1e-5 } else { 1e-3 };
                    assert!(
                        (fast[axis] / w - position[axis]).abs() <= tolerance,
                        "case {case} {config:?}: vertex {source} axis {axis}: {} against {}",
                        fast[axis] / w,
                        position[axis]
                    );
                }
                for (i, colour) in colours.iter().enumerate() {
                    for c in 0..4 {
                        let value = fast[4 + 4 * i + c];
                        assert!(
                            !colour[c].is_finite() || (value - colour[c]).abs() <= 1.0,
                            "case {case} {config:?}: vertex {source} colour {i}: {value} against {}",
                            colour[c]
                        );
                        values += 1;
                    }
                }
                for c in colours.len()..2 {
                    assert_eq!(fast[4 + 4 * c..8 + 4 * c], [0.0; 4], "case {case}");
                }
                for (t, texture) in textures.iter().enumerate() {
                    for c in 0..3 {
                        let value = fast[12 + 3 * t + c];
                        assert!(
                            close(value, texture[c], 2e-2),
                            "case {case} {config:?}: vertex {source} coordinate {t}: {value} against {}",
                            texture[c]
                        );
                        values += 1;
                    }
                }
                for t in textures.len()..8 {
                    assert_eq!(fast[12 + 3 * t..15 + 3 * t], [0.0; 3], "case {case}");
                }
            }
        }
    }
    println!(
        "kept {kept}, culled {culled}, dropped {dropped}, compared {compared} triangles and \
         {values} values, {handed_total} exact shapes"
    );
    assert!(
        kept > 2000 && culled > 1000 && compared > 2000 && dropped > 1000,
        "{kept} {culled} {compared} {dropped}"
    );
    assert!(handed_total > 100, "{handed_total}");
}

#[test]
fn fast_transform_packs_nothing_of_triangles_outside_the_view_or_culled() {
    let mut rng = Rng(0x5151_A0A0_3C3C_9696);
    let mut checked = 0;
    for case in 0..300 {
        let config = Config {
            orthographic: rng.chance(5),
            flip: [rng.chance(4), rng.chance(4)],
            culling: 0,
            depth: Depth::Full,
        };
        let mut setup = conditioned(&mut rng, config);
        let primitive = TRIANGLES[rng.below(4) as usize];
        let count = 4 + rng.below(40) as usize;
        let mut vertices = draw_vertices(&mut rng, count, [-2.5, -1.2]);
        let run = |setup: &Setup, vertices: &[Vertex], output: FastOutput| {
            let state = setup.0.state().clone();
            let mut cache = TransformCache::default();
            let [mut vertex_bytes, mut index_bytes] = [Vec::new(), Vec::new()];
            let result = cache.emit_fast(
                &state,
                primitive,
                vertices,
                output,
                &mut vertex_bytes,
                &mut index_bytes,
                pack_exact(output.indexed && primitive != Primitive::Triangles),
            );
            assert!(result.is_some(), "case {case}");
            let stats = cache.statistics();
            (
                vertex_bytes,
                index_bytes,
                stats.fast_packed_vertices,
                stats.fast_dropped_triangles,
            )
        };
        // Each face's triangles, whichever way the draw is packed, are those kept without
        // culling that wind that way.
        let output = FastOutput {
            indexed: rng.chance(8),
            ..FULL
        };
        let stride = FULL.stride();
        let triangles = |bytes: &(Vec<u8>, Vec<u8>, u64, u64)| -> Vec<Vec<u8>> {
            let (vertex_bytes, index_bytes, ..) = bytes;
            if primitive != Primitive::Triangles && output.indexed {
                index_list(index_bytes)
                    .into_iter()
                    .map(|i| vertex_bytes[i * stride..(i + 1) * stride].to_vec())
                    .collect::<Vec<_>>()
                    .chunks(3)
                    .map(|corners| corners.concat())
                    .collect()
            } else {
                vertex_bytes
                    .chunks(3 * stride)
                    .map(<[u8]>::to_vec)
                    .collect()
            }
        };
        let all = run(&setup, &vertices, output);
        setup.bp(0, 1 << 14);
        let front = run(&setup, &vertices, output);
        setup.bp(0, 2 << 14);
        let back = run(&setup, &vertices, output);
        let [all, front, back] = [&all, &front, &back].map(triangles);
        let mut both: Vec<Vec<u8>> = front.iter().chain(&back).cloned().collect();
        both.sort();
        let mut all_sorted = all.clone();
        all_sorted.sort();
        assert_eq!(both, all_sorted, "case {case} {primitive:?}");
        if !front.is_empty() && !back.is_empty() {
            checked += 1;
        }

        // A draw wholly off to one side packs nothing and drops every triangle.
        setup.bp(0, 0);
        let side = rng.below(4) as usize;
        for vertex in &mut vertices {
            let axis = side / 2;
            let sign = if side.is_multiple_of(2) { 1.0 } else { -1.0 };
            vertex.position[axis] = vertex.position[axis] * 0.1 + sign * 40.0;
        }
        let (vertex_bytes, index_bytes, packed, dropped) = run(&setup, &vertices, output);
        assert!(
            vertex_bytes.is_empty() && index_bytes.is_empty(),
            "case {case}"
        );
        assert_eq!(packed, 0, "case {case}");
        let triangles = match primitive {
            Primitive::Triangles => count / 3,
            Primitive::Quads => count / 4 * 2,
            _ => count - 2,
        };
        assert_eq!(dropped, triangles as u64, "case {case}");
    }
    assert!(checked > 100, "{checked}");
}

#[test]
fn fast_transform_writes_only_the_inputs_asked_for_with_the_same_bits() {
    let mut rng = Rng(0x1234_5678_9ABC_DEF1);
    for case in 0..400 {
        let config = Config {
            orthographic: rng.chance(5),
            flip: [false; 2],
            culling: 0,
            depth: Depth::Full,
        };
        let setup = conditioned(&mut rng, config);
        let state = setup.0.state().clone();
        let primitive = TRIANGLES[rng.below(4) as usize];
        let count = 3 + rng.below(30) as usize;
        // Inside the near and far planes, whatever the matrices near the identity do.
        let vertices = draw_vertices(&mut rng, count, [-2.5, -1.2]);
        let mut full = Vec::new();
        let mut cache = TransformCache::default();
        cache
            .emit_fast(
                &state,
                primitive,
                &vertices,
                FULL,
                &mut full,
                &mut Vec::new(),
                |_, _, _| {},
            )
            .unwrap();
        let full = words(&full);
        // The vertices packed: those of the triangles kept, the same whatever is carried.
        let count = full.len() / WORDS;
        let output = FastOutput {
            rasters: rng.below(4) as u8,
            coords: rng.below(256) as u8,
            ..FULL
        };
        // A fresh cache, as a cache keeps nothing between draws that changes values.
        let mut part = Vec::new();
        let mut indices = Vec::new();
        TransformCache::default()
            .emit_fast(
                &state,
                primitive,
                &vertices,
                output,
                &mut part,
                &mut indices,
                |_, _, _| {},
            )
            .unwrap();
        let part = words(&part);
        let stride = output.stride() / 4;
        assert_eq!(part.len(), count * stride, "case {case}");
        for vertex in 0..count {
            let whole = &full[vertex * WORDS..(vertex + 1) * WORDS];
            let mut expected = whole[..4].to_vec();
            for i in (0..2).filter(|i| output.rasters & (1 << i) != 0) {
                expected.extend_from_slice(&whole[4 + 4 * i..8 + 4 * i]);
            }
            for t in (0..8).filter(|t| output.coords & (1 << t) != 0) {
                expected.extend_from_slice(&whole[12 + 3 * t..15 + 3 * t]);
            }
            let got = &part[vertex * stride..(vertex + 1) * stride];
            assert_eq!(
                got.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                expected.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                "case {case} vertex {vertex} {output:?}"
            );
        }
    }
}

#[test]
fn fast_transform_expands_unindexed_draws_into_the_indexed_triangles() {
    let mut rng = Rng(0x0F0F_1234_ABCD_9876);
    for case in 0..200 {
        let config = Config {
            orthographic: rng.chance(8),
            flip: [rng.chance(8), rng.chance(8)],
            culling: rng.below(3),
            depth: Depth::Full,
        };
        let setup = conditioned(&mut rng, config);
        let state = setup.0.state().clone();
        let primitive = TRIANGLES[rng.below(4) as usize];
        let count = 3 + rng.below(30) as usize;
        // Some triangles reaching past the near plane, handed to the exact transform.
        let vertices = draw_vertices(&mut rng, count, [-3.0, -0.2]);
        // Draws appended after others index from the start of the buffer.
        let lead = rng.below(4) as usize * FULL.stride();
        let mut indexed = vec![0; lead];
        let mut indices = Vec::new();
        TransformCache::default()
            .emit_fast(
                &state,
                primitive,
                &vertices,
                FULL,
                &mut indexed,
                &mut indices,
                pack_exact(primitive != Primitive::Triangles),
            )
            .unwrap();
        let mut expanded = vec![0; lead];
        let mut none = Vec::new();
        let unindexed = FastOutput {
            indexed: false,
            ..FULL
        };
        TransformCache::default()
            .emit_fast(
                &state,
                primitive,
                &vertices,
                unindexed,
                &mut expanded,
                &mut none,
                pack_exact(false),
            )
            .unwrap();
        assert!(none.is_empty());
        let stride = FULL.stride();
        let expected: Vec<u8> = if primitive == Primitive::Triangles {
            assert!(indices.is_empty());
            indexed.clone()
        } else {
            indexed[..lead]
                .iter()
                .copied()
                .chain(
                    index_list(&indices)
                        .into_iter()
                        .flat_map(|index| indexed[index * stride..(index + 1) * stride].to_vec()),
                )
                .collect()
        };
        assert_eq!(expanded, expected, "case {case} {primitive:?}");
    }
}

#[test]
fn fast_transform_leaves_lines_points_and_unusable_positions_to_the_exact_transform() {
    let mut rng = Rng(77);
    let config = Config {
        orthographic: false,
        flip: [false; 2],
        culling: 0,
        depth: Depth::Full,
    };
    let state = conditioned(&mut rng, config).0.state().clone();
    let mut vertices = draw_vertices(&mut rng, 12, [-3.0, -1.0]);
    let [mut vertex_bytes, mut index_bytes] = [vec![1, 2, 3], vec![4]];
    let mut cache = TransformCache::default();
    for primitive in [Primitive::Lines, Primitive::LineStrip, Primitive::Points] {
        let result = cache.emit_fast(
            &state,
            primitive,
            &vertices,
            FULL,
            &mut vertex_bytes,
            &mut index_bytes,
            |_, _, _| {},
        );
        assert_eq!(result, None);
    }
    vertices[7].position[1] = f32::NAN;
    for primitive in TRIANGLES {
        let result = cache.emit_fast(
            &state,
            primitive,
            &vertices,
            FULL,
            &mut vertex_bytes,
            &mut index_bytes,
            |_, _, _| {},
        );
        assert_eq!(result, None, "{primitive:?}");
        assert_eq!(
            (vertex_bytes.as_slice(), index_bytes.as_slice()),
            (&[1, 2, 3][..], &[4][..])
        );
    }
    let stats = cache.statistics();
    assert_eq!((stats.fast_draws, stats.fast_fallback_draws), (0, 7));

    // A depth range GX clips more tightly than the device: triangles past GX's far plane take
    // the exact transform.
    let inner = Config {
        depth: Depth::Inner,
        ..config
    };
    let state = conditioned(&mut rng, inner).0.state().clone();
    let mut vertices = draw_vertices(&mut rng, 12, [-3.0, -1.0]);
    // Away from the sides of the view, where colours are the exact transform's too.
    for vertex in &mut vertices {
        vertex.position[0] *= 0.2;
        vertex.position[1] *= 0.2;
    }
    let mut out = Vec::new();
    let mut cache = TransformCache::default();
    let fast = |cache: &mut TransformCache, vertices: &[Vertex], out: &mut Vec<u8>| {
        let mut handed = 0;
        let result = cache.emit_fast(
            &state,
            Primitive::TriangleStrip,
            vertices,
            FULL,
            out,
            &mut Vec::new(),
            |_, _, _| handed += 1,
        );
        (result, handed)
    };
    assert_eq!(fast(&mut cache, &vertices, &mut out), (Some(12), 0));
    // Beyond the far plane at 10: the three strip triangles with that corner, whatever the GPU
    // keeps of them, are the exact transform's.
    vertices[5].position[2] = -20.0;
    out.clear();
    let (result, _) = fast(&mut cache, &vertices, &mut out);
    assert_eq!(result, Some(12));
    assert_eq!(cache.statistics().fast_exact_triangles, 3);
}

/// A strip of four triangles in front of the eye, of which the last two reach past the right
/// side of the viewport at the view depth `far` of their last corners, and the rest is at 2.
fn strip_past_a_side(far: f32) -> Vec<Vertex> {
    let point = |x: f32, y: f32, z: f32, shade: u8| Vertex {
        position: [x, y, z],
        colours: [[shade, 255 - shade, 90, 255]; 2],
        ..Vertex::default()
    };
    vec![
        point(-0.5, -0.5, -2.0, 0),
        point(-0.5, 0.5, -2.0, 60),
        point(0.5, -0.5, -2.0, 120),
        point(0.5, 0.5, -2.0, 180),
        point(1.5 * far, -0.5, -far, 240),
        point(1.5 * far, 0.5, -far, 255),
    ]
}

/// The GPU interpolates colours in screen space over a whole triangle and the exact transform
/// over its part in view, so one reaching past a side of the viewport at differing depths is the
/// exact transform's, if it has colours to interpolate.
#[test]
fn fast_transform_hands_over_coloured_triangles_past_a_side_at_differing_depths() {
    let mut setup = Setup(Decoder::new());
    let identity = [1.0, 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.];
    setup.raw_xf(0, &floats(identity));
    setup.raw_xf(0x101a, &floats([320.0, -264.0, DEPTH, 320.0, 264.0, DEPTH]));
    let perspective = [1.0, 0.0, 1.0, 0.0, -0.5 / 9.5, -5.0 / 9.5];
    setup.raw_xf(0x1020, &floats(perspective));
    setup.raw_xf(0x1026, &[0]);
    setup.raw_xf(0x1009, &[1]);
    setup.raw_xf(0x103f, &[0]);
    // Positions and colour 0, direct.
    setup.cp(0x50, 1 << 9 | 1 << 13);
    setup.bp(0x59, 0);
    let mut run = |control: u32, depth: u32, blend: u32, vertices: &[Vertex]| {
        // Both parts of colour 0 from the vertices (1) or the register (0), unlit.
        setup.raw_xf(0x100e, &[control]);
        setup.raw_xf(0x1010, &[control]);
        setup.bp(0x40, depth);
        setup.bp(0x41, blend);
        let mut cache = TransformCache::default();
        let result = cache.emit_fast(
            setup.0.state(),
            Primitive::TriangleStrip,
            vertices,
            FULL,
            &mut Vec::new(),
            &mut Vec::new(),
            |_, _, _| {},
        );
        (result, cache.statistics().fast_exact_triangles)
    };
    const TESTED: u32 = 1 | 3 << 1 | 1 << 4;
    const OPAQUE: u32 = 1 << 3 | 1 << 4;
    let deep = strip_past_a_side(6.0);
    assert_eq!(run(1, TESTED, OPAQUE, &deep), (Some(6), 2));
    // One colour, or one depth: the two ways to interpolate agree.
    assert_eq!(run(0, TESTED, OPAQUE, &deep), (Some(6), 0));
    assert_eq!(
        run(1, TESTED, OPAQUE, &strip_past_a_side(2.0)),
        (Some(6), 0)
    );
    assert_eq!(
        run(1, TESTED, OPAQUE, &strip_past_a_side(2.06)),
        (Some(6), 0)
    );
    // Inside the view, depths do not matter.
    let mut inside = deep.clone();
    for vertex in &mut inside[4..] {
        vertex.position[0] = 3.0;
    }
    assert_eq!(run(1, TESTED, OPAQUE, &inside), (Some(6), 0));
    // The exact transform's triangles come last, so a draw whose order shows is all its own:
    // blended, combined, or without the depth test or its updates.
    for (depth, blend) in [
        (TESTED, OPAQUE | 1),
        (TESTED, OPAQUE | 2),
        (TESTED & !1, OPAQUE),
        (TESTED & !(1 << 4), OPAQUE),
    ] {
        assert_eq!(
            run(1, depth, blend, &deep),
            (None, 0),
            "{depth:x} {blend:x}"
        );
        assert_eq!(run(1, depth, blend, &inside), (Some(6), 0));
        // Unless the exact transform takes every triangle anyway.
        assert_eq!(run(1, depth, blend, &deep[2..]), (Some(4), 2));
    }
}

#[test]
fn fast_transform_reusing_unchanged_setup_packs_the_same_bytes() {
    let mut rng = Rng(0x0DDB_A11C_AFE5_EED5);
    // Runs of draws sharing one state (and so its bank stamps), some changing only the BP
    // culling or the XF viewport, with draw-constant and varying matrix indices, some wholly
    // culled or outside, some reaching past the near plane.
    let mut draws = Vec::new();
    for _ in 0..60 {
        let config = Config {
            orthographic: rng.chance(5),
            flip: [rng.chance(4), rng.chance(4)],
            culling: rng.below(4),
            depth: [Depth::Full, Depth::Full, Depth::Inverted, Depth::Inner][rng.below(4) as usize],
        };
        let mut setup = conditioned(&mut rng, config);
        // Matrix indices from the vertices' draw-constant fields, not from each vertex, and
        // often two regular texture coordinates from their own matrices.
        let vcd = setup.0.state().cp(0x50);
        setup.cp(0x50, vcd & !0x1ff);
        if rng.chance(8) {
            setup.raw_xf(0x103f, &[2]);
            setup.raw_xf(0x1040, &[5 << 7, 6 << 7]);
        }
        let mut state = setup.0.state().clone();
        let depth = if config.orthographic {
            [-3.0, -1.0]
        } else {
            [-3.0, 0.3]
        };
        let count = 3 + rng.below(30) as usize;
        let shared = draw_vertices(&mut rng, count, depth);
        for _ in 0..8 {
            match rng.below(8) {
                0 => {
                    setup.bp(0, rng.below(4) << 14);
                    state = setup.0.state().clone();
                }
                1 => {
                    let scale = 100.0 + uniform(&mut rng, 50.0);
                    setup.raw_xf(0x101a, &floats([scale, -scale]));
                    state = setup.0.state().clone();
                }
                _ => {}
            }
            let vertices = if rng.chance(9) {
                // The same indices as the draw before.
                let mut vertices = shared.clone();
                for vertex in &mut vertices {
                    vertex.position[0] += uniform(&mut rng, 0.3);
                }
                vertices
            } else if rng.chance(4) {
                // The same position matrix but other texture matrices.
                let texture_matrices = [0; 8].map(|_| 3 * rng.below(21) as u8);
                let mut vertices = shared.clone();
                for vertex in &mut vertices {
                    vertex.texture_matrices = texture_matrices;
                }
                vertices
            } else if rng.chance(2) {
                // Wholly outside the view.
                let mut vertices = shared.clone();
                for vertex in &mut vertices {
                    vertex.position[0] += 40.0;
                }
                vertices
            } else {
                let count = 3 + rng.below(30) as usize;
                draw_vertices(&mut rng, count, depth)
            };
            let output = FastOutput {
                rasters: rng.below(4) as u8,
                coords: rng.next() as u8,
                indexed: rng.chance(8),
                ..FULL
            };
            draws.push((
                state.clone(),
                TRIANGLES[rng.below(4) as usize],
                vertices,
                output,
            ));
        }
    }
    let run = |reuse: bool| {
        let mut cache = TransformCache::default();
        cache.set_setup_reuse(reuse);
        let packed: Vec<_> = draws
            .iter()
            .map(|(state, primitive, vertices, output)| {
                let [mut vertex_bytes, mut index_bytes] = [Vec::new(), Vec::new()];
                let result = cache.emit_fast(
                    state,
                    *primitive,
                    vertices,
                    *output,
                    &mut vertex_bytes,
                    &mut index_bytes,
                    pack_exact(output.indexed),
                );
                (result, vertex_bytes, index_bytes)
            })
            .collect();
        (packed, cache.statistics())
    };
    let (recomputed, recomputed_stats) = run(false);
    let (reused, reused_stats) = run(true);
    assert_eq!(recomputed_stats.setup_reuses, 0);
    assert_eq!(recomputed_stats.fast_plan_reuses, 0);
    assert!(
        reused_stats.setup_reuses > 10 && reused_stats.fast_plan_reuses > 100,
        "{} setup and {} plan reuses",
        reused_stats.setup_reuses,
        reused_stats.fast_plan_reuses
    );
    assert!(reused_stats.fast_exact_triangles > 10 && reused_stats.fast_culled_draws > 10);
    for (index, (reused, recomputed)) in reused.iter().zip(&recomputed).enumerate() {
        assert!(reused == recomputed, "draw {index} packs differently");
    }
    let counts = |stats: crate::Statistics| {
        crate::Statistics {
            setup_reuses: 0,
            fast_plan_reuses: 0,
            ..stats
        }
        .lines()
    };
    assert_eq!(counts(reused_stats), counts(recomputed_stats));
}

#[test]
fn fast_transform_split_passes_choose_the_layout_after_the_positions() {
    let mut rng = Rng(0x7A11_5EED_0BAD_CAFE);
    let mut pending = 0;
    let mut done = 0;
    for _ in 0..200 {
        let config = Config {
            orthographic: rng.chance(5),
            flip: [rng.chance(4), rng.chance(4)],
            culling: rng.below(4),
            depth: Depth::Full,
        };
        let state = conditioned(&mut rng, config).0.state().clone();
        let primitive = TRIANGLES[rng.below(4) as usize];
        let count = 3 + rng.below(30) as usize;
        let mut vertices = draw_vertices(&mut rng, count, [-3.0, 0.3]);
        if rng.chance(4) {
            for vertex in &mut vertices {
                vertex.position[1] -= 40.0;
            }
        }
        let output = FastOutput {
            rasters: rng.below(4) as u8,
            coords: rng.next() as u8,
            indexed: rng.chance(8),
            ..FULL
        };
        let [mut whole_vertices, mut whole_indices] = [Vec::new(), Vec::new()];
        let whole = TransformCache::default().emit_fast(
            &state,
            primitive,
            &vertices,
            output,
            &mut whole_vertices,
            &mut whole_indices,
            pack_exact(output.indexed),
        );
        let mut cache = TransformCache::default();
        let [mut split_vertices, mut split_indices] = [Vec::new(), Vec::new()];
        let split = match cache.begin_fast(&state, primitive, &vertices, DEVICE) {
            crate::FastPass::Exact => None,
            crate::FastPass::Done(count) => {
                done += 1;
                Some(count)
            }
            crate::FastPass::Pending(count) => {
                pending += 1;
                let finished = cache.finish_fast(
                    &state,
                    primitive,
                    &vertices,
                    output,
                    &mut split_vertices,
                    &mut split_indices,
                    pack_exact(output.indexed),
                );
                assert_eq!(finished, count);
                Some(count)
            }
        };
        assert_eq!(split, whole);
        assert!(split_vertices == whole_vertices && split_indices == whole_indices);
        if split.is_some() && whole_vertices.is_empty() {
            // Nothing packed: the first pass already knew, unless the exact transform clipped
            // away all it was handed.
            assert!(cache.statistics().fast_exact_triangles > 0 || done > 0);
        }
    }
    assert!(pending > 50 && done > 20, "{pending} pending, {done} done");
}

/// A quad lying on GX's near or far plane, as games draw to fill a shadow map or a background:
/// where GX keeps it, rounding must not put it past the device's depth range, or the GPU clips
/// all of it.
#[test]
fn fast_transform_keeps_quads_on_the_depth_planes_inside_the_device() {
    let mut rng = Rng(4096);
    // Super Smash Bros. Melee's shadow maps, then ordinary planes. Each is a projection's depth
    // terms and the view depth of the quad.
    let mut cases = vec![(true, [-0.000_200_000_04, -1.000_000_2], -0.001_100_000_1)];
    for _ in 0..500 {
        let near = 0.001 + uniform(&mut rng, 5.0).abs();
        let far = near + 1.0 + uniform(&mut rng, 20_000.0).abs();
        let range = far - near;
        for z in [-near, -far] {
            cases.push((true, [-1.0 / range, -far / range], z));
            cases.push((false, [-near / range, -far * near / range], z));
        }
    }
    let mut kept = 0;
    for (index, (orthographic, [e, f], z)) in cases.into_iter().enumerate() {
        for depth in [Depth::Full, Depth::Inverted] {
            let config = Config {
                orthographic,
                flip: [false; 2],
                culling: 0,
                depth,
            };
            let mut setup = conditioned(&mut rng, config);
            let identity = [
                1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0f32,
            ];
            setup.raw_xf(0, &floats(identity));
            let side = if orthographic { 0.9 } else { 0.9 * -z };
            setup.raw_xf(0x1020, &floats([1.0, 0.0, 1.0, 0.0, e, f]));
            let state = setup.0.state().clone();
            let vertices =
                [[-1.0, 1.0], [1.0, 1.0], [1.0, -1.0], [-1.0, -1.0]].map(|[x, y]| Vertex {
                    position: [x * side, y * side, z],
                    ..Vertex::default()
                });
            let whole = exact(&state, Primitive::Quads, &vertices).len();
            let [mut vertex_bytes, mut index_bytes] = [Vec::new(), Vec::new()];
            let mut cache = TransformCache::default();
            cache.emit_fast(
                &state,
                Primitive::Quads,
                &vertices,
                FULL,
                &mut vertex_bytes,
                &mut index_bytes,
                |_, _, _| {},
            );
            if whole != 2 || cache.statistics().fast_exact_triangles != 0 {
                // GX drops the quad or clips it, or the exact transform draws it.
                assert_ne!(index, 0, "the shadow map's quad is drawn whole");
                continue;
            }
            // Fused arithmetic can put a vertex past the far plane that the exact transform has
            // on it: the GPU's to clip.
            if e.mul_add(z, f) > 0.0 {
                continue;
            }
            for vertex in words(&vertex_bytes).as_chunks::<WORDS>().0 {
                let [depth_w, w] = [vertex[2], vertex[3]];
                assert!(
                    (0.0..=w).contains(&depth_w),
                    "case {index} {depth:?}: {depth_w:e} of {w}"
                );
                kept += 1;
            }
        }
    }
    assert!(kept > 1000, "{kept}");
}
