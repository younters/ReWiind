//! The fast CPU transform ([`Renderer::set_fast_transform`]) against the exact one on a real
//! GPU: random scenes of every triangle primitive, GX culling mode, viewport orientation, both
//! projections and three depth ranges, drawn both ways with depth testing. Scenes of one flat
//! colour per draw reach past the viewport, the near and far planes and the eye, and check what
//! is drawn where: culling, winding, clipping and depth. Scenes of vertex and lit colours check
//! the colours, inside the clip volume and reaching past it, where the fast transform leaves to
//! the exact one the triangles whose colours the GPU would spread over their whole rather than
//! over their part in view. The pictures may differ only along edges (the fast transform does not snap to
//! sixteenths of a pixel), never in a solid region, as a triangle culled the wrong way,
//! missing, clipped wrongly or wrongly coloured would.

use alchemii_gx::{Decoder, Memory, Primitive, Problem, Sink, State, Vertex};
use alchemii_render::{Command, Copy, Draw, Frame, Present, Range, Rect};

use crate::{Options, gpu_test};

type Renderer = crate::Renderer<gpu_test::Gfx>;

struct Null;

impl Memory for Null {
    fn read(&self, _: u32, out: &mut [u8]) -> bool {
        out.fill(0);
        false
    }
}

impl Sink for Null {
    fn draw(&mut self, _: &State, _: Primitive, _: &[Vertex]) {}
    fn bp_write(&mut self, _: &State, _: u8, _: u32) {}
    fn display_list(&mut self, _: u32, _: u32) {}
    fn problem(&mut self, issue: Problem) {
        panic!("{issue:?}");
    }
}

pub(crate) fn state(cp: &[(u8, u32)], xf: &[(u16, u32)], bp: &[(u8, u32)]) -> State {
    let mut data = Vec::new();
    for &(register, value) in cp {
        data.extend([8, register]);
        data.extend(value.to_be_bytes());
    }
    for &(register, value) in xf {
        data.extend([0x10, 0, 0]);
        data.extend(register.to_be_bytes());
        data.extend(value.to_be_bytes());
    }
    for &(register, value) in bp {
        let [_, a, b, c] = value.to_be_bytes();
        data.extend([0x61, register, a, b, c]);
    }
    let mut decoder = Decoder::new();
    decoder.feed(&data, &Null, &mut Null);
    decoder.state().clone()
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }

    fn below(&mut self, limit: u32) -> u32 {
        self.next() % limit
    }

    fn uniform(&mut self, range: f32) -> f32 {
        (self.next() as f32 / u32::MAX as f32 * 2.0 - 1.0) * range
    }
}

const DEPTH: f32 = 16_777_215.0;
/// The captured part of the EFB, past the viewport's right and bottom edges.
const SIZE: [u32; 2] = [160, 120];
/// The viewport: 128 by 96 EFB pixels at the top left.
const VIEWPORT: [f32; 2] = [128.0, 96.0];

#[derive(Clone, Copy, Debug)]
struct Scene {
    orthographic: bool,
    flip: [bool; 2],
    /// The viewport's depth scale and origin.
    depth: [f32; 2],
}

/// How a draw is coloured: one colour, the vertex colours, or lit vertex colours.
#[derive(Clone, Copy)]
enum Colour {
    Flat(u32),
    Vertex,
    Lit,
}

fn draw_state(scene: Scene, culling: u32, colour: Colour) -> State {
    let mut xf: Vec<(u16, u32)> = [1.0f32, 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.]
        .into_iter()
        .enumerate()
        .map(|(i, value)| (i as u16, value.to_bits()))
        .collect();
    let [width, height] = VIEWPORT;
    let viewport = [
        if scene.flip[0] {
            -width / 2.0
        } else {
            width / 2.0
        },
        if scene.flip[1] {
            height / 2.0
        } else {
            -height / 2.0
        },
        scene.depth[0],
        width / 2.0,
        height / 2.0,
        scene.depth[1],
    ];
    xf.extend((0..6).map(|i| (0x101a + i as u16, viewport[i].to_bits())));
    let projection = if scene.orthographic {
        [0.8f32, 0.05, 0.9, -0.05, 0.3, -0.1]
    } else {
        // Near 0.5 and far 10.
        [1.1, 0.05, 1.2, -0.05, -0.5 / 9.5, -5.0 / 9.5]
    };
    xf.extend((0..6).map(|i| (0x1020 + i as u16, projection[i].to_bits())));
    xf.push((0x1026, u32::from(scene.orthographic)));
    xf.extend([(0x1009, 1), (0x103f, 0)]);
    // Colour 0: the material colour, the vertex colour, or the vertex colour lit by light 0.
    let (control, material) = match colour {
        Colour::Flat(material) => (0, material),
        Colour::Vertex => (1, u32::MAX),
        Colour::Lit => (1 | 2 | 4 | (2 << 7), u32::MAX),
    };
    xf.extend([
        (0x100a, 0x30_30_30_ff),
        (0x100c, material),
        (0x100e, control),
        (0x1010, control & 1),
    ]);
    xf.extend([0x400, 0x404, 0x408].map(|address| (address, 1.0f32.to_bits())));
    xf.push((0x603, 0xf0_d0_b0_ff));
    xf.extend(
        [1.0f32, 2.0, 3.0]
            .into_iter()
            .enumerate()
            .map(|(i, value)| (0x60a + i as u16, value.to_bits())),
    );
    let bp = [
        (0x00, culling << 14),
        (0x20, 0),
        (0x21, (639 << 12) | 527),
        (0x59, 0),
        // Depth test less, with updates.
        // Depth test greater (the reset leaves depth zero), with updates.
        (0x40, 1 | (4 << 1) | 0x10),
        (0x41, 8 | 16),
        (0xf3, 0x3f0000),
        (0xf6, 4),
        (0xf7, 14),
        // Rasterised colour 0 straight through.
        (0x28, 0),
        (0xc0, 0x8fffa),
        (0xc1, 0x8ffd0),
        // The EFB copy's vertical filter: the centre row alone.
        (0x53, (32 << 12) | (32 << 18)),
    ];
    let vcd = (1 << 9) | (1 << 11) | (1 << 13);
    state(&[(0x50, vcd), (0x60, 1), (0x70, 9 | (9 << 21))], &xf, &bp)
}

/// Vertices in small clusters: when `clipped`, mostly in view and some past the viewport's
/// edges, the near and far planes or the eye, else all inside the clip volume.
fn vertices(rng: &mut Rng, scene: Scene, count: usize, clipped: bool) -> Vec<Vertex> {
    let (depth, spread, size, walk) = match (clipped, scene.orthographic) {
        (true, true) => ([-4.5, 0.5], 1.4, [0.5, 0.6], 0.15),
        // Past the far plane at 10 too.
        (true, false) => ([-11.0, 0.4], 1.4, [0.5, 0.6], 0.15),
        // Clip z = 0.3 z - 0.1 inside [-1, 0].
        (false, true) => ([-2.7, -0.7], 0.5, [0.35, 0.2], 0.005),
        (false, false) => ([-3.3, -1.4], 0.55, [0.35, 0.2], 0.005),
    };
    let mut centre = [rng.uniform(spread), rng.uniform(spread), 0.0];
    centre[2] = depth[0] + (depth[1] - depth[0]) * (rng.next() as f32 / u32::MAX as f32);
    (0..count)
        .map(|_| {
            let mut vertex = Vertex {
                position: [
                    centre[0] + rng.uniform(size[0]),
                    centre[1] + rng.uniform(size[0]),
                    centre[2] + rng.uniform(size[1]),
                ],
                ..Vertex::default()
            };
            vertex.normals[0] = [rng.uniform(1.0), rng.uniform(1.0), 1.0];
            vertex.colours[0] = [
                40 + rng.below(215) as u8,
                40 + rng.below(215) as u8,
                40 + rng.below(215) as u8,
                255,
            ];
            // Strips and fans walk on, so that their later triangles are elsewhere.
            centre[0] += rng.uniform(walk);
            centre[1] += rng.uniform(walk);
            vertex
        })
        .collect()
}

fn picture(renderer: &mut Renderer, state: &State) -> Vec<u8> {
    let [w, h] = SIZE;
    let stride = w * 2;
    let range = Range {
        address: 0x8000,
        bytes: (stride * h) as usize,
        generation: 1,
    };
    renderer.push(Command::Copy(Box::new(Copy {
        pending_ram: false,
        state: state.clone(),
        control: 1 << 14,
        rect: Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        },
        destination: range.address,
        stride,
        range: Some(range),
    })));
    let picture = renderer
        .push(Command::Present(Present {
            frame: Frame {
                number: 0,
                time: 0,
                field_cycles: 0,
                width: w as usize,
                height: h as usize,
                even: false,
                interlaced: false,
                rgb: vec![0; (w * h * 3) as usize],
            },
            range: Some(range),
            stride,
            yuyv: None,
            bands: Vec::new(),
        }))
        .unwrap();
    renderer.capture(picture).unwrap().rgb
}

/// Pixels that differ with all four neighbours differing too: inside a region that differs,
/// not along an edge.
fn solid_differences(a: &[u8], b: &[u8]) -> (usize, usize) {
    let [w, h] = SIZE.map(|v| v as usize);
    let differs = |x: usize, y: usize| {
        let at = 3 * (y * w + x);
        (0..3).any(|c| a[at + c].abs_diff(b[at + c]) > 6)
    };
    let mut edges = 0;
    let mut solid = 0;
    for y in 0..h {
        for x in 0..w {
            if !differs(x, y) {
                continue;
            }
            edges += 1;
            if x > 0
                && y > 0
                && x + 1 < w
                && y + 1 < h
                && differs(x - 1, y)
                && differs(x + 1, y)
                && differs(x, y - 1)
                && differs(x, y + 1)
            {
                solid += 1;
            }
        }
    }
    (edges, solid)
}

#[test]
fn fast_transform_draws_the_exact_transforms_picture() {
    let Some(gfx) = gpu_test::gfx() else {
        println!("fast transform GPU test skipped: no GPU device");
        return;
    };

    let primitives = [
        Primitive::Triangles,
        Primitive::TriangleStrip,
        Primitive::TriangleFan,
        Primitive::Quads,
    ];
    let mut rng = Rng(0xDEAD_BEEF_1234_5678);
    let mut covered_total = 0;
    for (flat, clipped) in [(true, true), (false, false), (false, true)] {
        for orthographic in [false, true] {
            for flip in [[false, false], [true, false], [false, true], [true, true]] {
                for depth in [[DEPTH, DEPTH], [-DEPTH, 0.0], [0.5 * DEPTH, 0.75 * DEPTH]] {
                    let scene = Scene {
                        orthographic,
                        flip,
                        depth,
                    };
                    let mut draws = Vec::new();
                    for _ in 0..3 {
                        for primitive in primitives {
                            for culling in 0..4 {
                                let colour = if flat {
                                    // Bright, and different for each draw.
                                    Colour::Flat(0x40_40_40_ff | (rng.next() & 0xbf_bf_bf_00))
                                } else if rng.below(2) == 0 {
                                    Colour::Lit
                                } else {
                                    Colour::Vertex
                                };
                                let count = 4 * (2 + rng.below(4) as usize);
                                draws.push(Draw {
                                    state: draw_state(scene, culling, colour),
                                    primitive,
                                    vertices: vertices(&mut rng, scene, count, clipped),
                                    colours: [[0; 4]; 4],
                                    constants: [[0; 4]; 4],
                                    copy_dependencies: Vec::new(),
                                    images: Default::default(),
                                });
                            }
                        }
                    }
                    let render = |fast: bool| {
                        let mut renderer = Renderer::new(
                            gfx.clone(),
                            Options {
                                scale: 1,
                                efb_readbacks: true,
                            },
                        )
                        .unwrap();
                        // The device's own vertex sharing, which the fast transform indexes like
                        // the exact one.
                        renderer.share_gradient_vertices();
                        renderer.set_fast_transform(fast);
                        renderer.push(Command::Reset);
                        for draw in &draws {
                            renderer.push(Command::Draw(Box::new(draw.clone())));
                        }
                        let stats = renderer.statistics().transform;
                        let picture = picture(&mut renderer, &draws[0].state);
                        (picture, stats)
                    };
                    let (exact, exact_stats) = render(false);
                    let (fast, fast_stats) = render(true);
                    assert_eq!(exact_stats.fast_draws, 0);
                    assert!(fast_stats.fast_draws > 0, "{scene:?}: no fast draws");
                    assert_eq!(fast_stats.fast_fallback_draws, 0, "{scene:?}");
                    if !clipped {
                        assert_eq!(fast_stats.fast_exact_triangles, 0, "{scene:?}");
                    }
                    let [w, h] = SIZE.map(|v| v as usize);
                    let lit = |picture: &[u8], x: usize, y: usize| {
                        picture[3 * (y * w + x)..3 * (y * w + x) + 3]
                            .iter()
                            .any(|&c| c > 8)
                    };
                    // Nothing outside the viewport, either way.
                    for y in 0..h {
                        for x in 0..w {
                            if x >= VIEWPORT[0] as usize || y >= VIEWPORT[1] as usize {
                                assert!(!lit(&exact, x, y), "{scene:?}: exact drew ({x}, {y})");
                                assert!(
                                    !lit(&fast, x, y),
                                    "{scene:?}: fast drew ({x}, {y}) past the viewport"
                                );
                            }
                        }
                    }
                    let covered = (0..h)
                        .flat_map(|y| (0..w).map(move |x| (x, y)))
                        .filter(|&(x, y)| lit(&exact, x, y))
                        .count();
                    covered_total += covered;
                    let (edges, solid) = solid_differences(&exact, &fast);
                    println!(
                        "flat {flat} clipped {clipped} {scene:?}: {covered} pixels drawn, {edges} differ, {solid} inside a differing region, fast draws {} culled {}, exact triangles {}",
                        fast_stats.fast_draws,
                        fast_stats.fast_culled_draws,
                        fast_stats.fast_exact_triangles,
                    );
                    assert!(covered > 1000, "{scene:?}: only {covered} pixels drawn");
                    assert!(
                        solid <= 3 && edges * 20 <= covered,
                        "flat {flat} clipped {clipped} {scene:?}: {edges} pixels differ, {solid} inside a differing region"
                    );
                }
            }
        }
    }
    assert!(covered_total > 0);
}

/// What a renderer's unflushed batch holds: the bytes for the GPU, the draw records and their
/// states.
type BatchContents = (
    Vec<u8>,
    Vec<u8>,
    Vec<u8>,
    Vec<(std::ops::Range<u32>, bool, [u32; 4], usize)>,
    Vec<(crate::geometry::Layout, u32)>,
);

fn batch_contents(renderer: &Renderer) -> BatchContents {
    (
        renderer.vertices.clone(),
        renderer.indices.clone(),
        renderer.uniforms.clone(),
        renderer
            .draws
            .iter()
            .map(|draw| {
                (
                    draw.elements.clone(),
                    draw.indexed,
                    draw.scissor,
                    draw.state,
                )
            })
            .collect(),
        renderer
            .batch_states
            .iter()
            .map(|state| (state.layout, state.uniform_offset))
            .collect(),
    )
}

#[test]
fn reused_draw_setup_and_deferred_plans_leave_the_same_batches_and_pictures() {
    let Some(gfx) = gpu_test::gfx() else {
        println!("draw reuse GPU test skipped: no GPU device");
        return;
    };

    let primitives = [
        Primitive::Triangles,
        Primitive::TriangleStrip,
        Primitive::TriangleFan,
        Primitive::Quads,
    ];
    let mut rng = Rng(0x5EED_D2A7_0B5E_55ED);
    let mut checked = 0;
    for orthographic in [false, true] {
        for depth in [[DEPTH, DEPTH], [-DEPTH, 0.0], [0.5 * DEPTH, 0.75 * DEPTH]] {
            let scene = Scene {
                orthographic,
                flip: [false, false],
                depth,
            };
            // Runs of draws sharing one state (and so its register stamps), as the worker
            // gives them, among draws changing it; some wholly outside the view or culled,
            // some reaching past the near plane, some lines the fast transform leaves.
            let mut draws: Vec<Draw> = Vec::new();
            let mut state = draw_state(scene, 0, Colour::Vertex);
            for _ in 0..120 {
                if rng.below(4) == 0 {
                    let colour = match rng.below(3) {
                        0 => Colour::Flat(0x40_40_40_ff | (rng.next() & 0xbf_bf_bf_00)),
                        1 => Colour::Vertex,
                        _ => Colour::Lit,
                    };
                    state = draw_state(scene, rng.below(4), colour);
                }
                // Changes to the scissor or the viewport alone, as register deltas.
                let bp = (State::REGISTER_SNAPSHOT_WORDS - 257) as u16;
                let xf = bp - 0x58;
                match rng.below(10) {
                    0 => {
                        let corner = ((60 + rng.below(100)) << 12) | (40 + rng.below(80));
                        assert!(state.apply_register_delta(&[(bp + 0x21, corner)]));
                    }
                    1 => {
                        let scale = VIEWPORT[0] / 2.0 + rng.uniform(16.0);
                        assert!(state.apply_register_delta(&[(xf + 0x1a, scale.to_bits())]));
                    }
                    _ => {}
                }
                let count = 4 * (2 + rng.below(4) as usize);
                let clipped = rng.below(2) == 0;
                let mut vertices = vertices(&mut rng, scene, count, clipped);
                if rng.below(5) == 0 {
                    for vertex in &mut vertices {
                        vertex.position[0] += 30.0;
                    }
                }
                let primitive = if rng.below(16) == 0 {
                    Primitive::Lines
                } else {
                    primitives[rng.below(4) as usize]
                };
                draws.push(Draw {
                    state: state.clone(),
                    primitive,
                    vertices,
                    colours: [[0; 4]; 4],
                    constants: [[0; 4]; 4],
                    copy_dependencies: Vec::new(),
                    images: Default::default(),
                });
            }
            let render = |reuse: bool| {
                let mut renderer = Renderer::new(
                    gfx.clone(),
                    Options {
                        scale: 1,
                        efb_readbacks: true,
                    },
                )
                .unwrap();
                renderer.share_gradient_vertices();
                renderer.set_fast_transform(true);
                renderer.set_draw_reuse(reuse);
                renderer.push(Command::Reset);
                for draw in &draws {
                    renderer.push(Command::Draw(Box::new(draw.clone())));
                }
                let batch = batch_contents(&renderer);
                let stats = renderer.statistics();
                let picture = picture(&mut renderer, &draws[0].state);
                (batch, stats, picture)
            };
            let (recomputed, recomputed_stats, recomputed_picture) = render(false);
            let (reused, reused_stats, reused_picture) = render(true);
            assert!(reused == recomputed, "{scene:?}: the batches differ");
            assert!(
                reused_picture == recomputed_picture,
                "{scene:?}: the pictures differ"
            );
            let [reused_flushes, recomputed_flushes] =
                [reused_stats.flushes, recomputed_stats.flushes];
            assert_eq!(reused_flushes.empty_plans, recomputed_flushes.empty_plans);
            assert_eq!(
                reused_flushes.padding_bytes,
                recomputed_flushes.padding_bytes
            );
            assert_eq!(reused_flushes.vertices, recomputed_flushes.vertices);
            assert_eq!(recomputed_flushes.deferred_empty_plans, 0);
            assert_eq!(recomputed_stats.draw_reuses, 0);
            assert!(
                reused_flushes.deferred_empty_plans > 0,
                "{scene:?}: none deferred"
            );
            assert!(reused_stats.draw_reuses > 30, "{scene:?}: few reuses");
            assert!(reused_stats.transform.setup_reuses > 0);
            assert!(
                !reused.0.is_empty() && reused.3.len() > 10,
                "{scene:?}: little drawn"
            );
            println!(
                "{scene:?}: {} records, {} empty plans ({} deferred), {} clip and {} setup reuses",
                reused.3.len(),
                reused_flushes.empty_plans,
                reused_flushes.deferred_empty_plans,
                reused_stats.draw_reuses,
                reused_stats.transform.setup_reuses,
            );
            checked += 1;
        }
    }
    assert_eq!(checked, 6);
}

/// [`Renderer::draw_run`] leaves the very batch that drawing the draws one by one does, and
/// refuses the runs of which the exact transform takes a part without leaving anything.
#[test]
fn runs_drawn_as_one_leave_the_batches_of_their_draws() {
    let Some(gfx) = gpu_test::gfx() else {
        println!("draw run GPU test skipped: no GPU device");
        return;
    };
    let mut rng = Rng(0x0DD5_0F57_1219_5501);
    let (mut whole, mut refused) = (0, 0);
    for orthographic in [false, true] {
        for depth in [[DEPTH, DEPTH], [-DEPTH, 0.0], [0.5 * DEPTH, 0.75 * DEPTH]] {
            let scene = Scene {
                orthographic,
                flip: [false, false],
                depth,
            };
            let mut runs: Vec<(Draw, Vec<u16>)> = Vec::new();
            for _ in 0..80 {
                let colour = match rng.below(3) {
                    0 => Colour::Flat(0x40_40_40_ff | (rng.next() & 0xbf_bf_bf_00)),
                    1 => Colour::Vertex,
                    _ => Colour::Lit,
                };
                let clipped = rng.below(3) == 0;
                let (mut all, mut counts) = (Vec::new(), Vec::new());
                // Draws of too few vertices and with some left over, draws wholly outside the
                // view, and runs of those alone.
                let outside = rng.below(8) == 0;
                for _ in 0..2 + rng.below(6) {
                    let count = rng.below(14) as usize;
                    let mut vertices = vertices(&mut rng, scene, count, clipped);
                    if outside || rng.below(5) == 0 {
                        for vertex in &mut vertices {
                            vertex.position[0] += 30.0;
                        }
                    }
                    all.extend(vertices);
                    counts.push(count as u16);
                }
                let primitive = match rng.below(9) {
                    0 | 1 => Primitive::Triangles,
                    2 | 3 => Primitive::TriangleFan,
                    4 | 5 => Primitive::Quads,
                    6 | 7 => Primitive::TriangleStrip,
                    _ => Primitive::LineStrip,
                };
                let draw = Draw {
                    state: draw_state(scene, rng.below(4), colour),
                    primitive,
                    vertices: all,
                    colours: [[0; 4]; 4],
                    constants: [[0; 4]; 4],
                    copy_dependencies: Vec::new(),
                    images: Default::default(),
                };
                runs.push((draw, counts));
            }
            for share in [false, true] {
                let mut render = |together: bool| {
                    let mut renderer = Renderer::new(
                        gfx.clone(),
                        Options {
                            scale: 1,
                            efb_readbacks: true,
                        },
                    )
                    .unwrap();
                    if share {
                        renderer.share_gradient_vertices();
                    }
                    renderer.set_fast_transform(true);
                    renderer.set_draw_reuse(true);
                    renderer.push(Command::Reset);
                    for (draw, counts) in &runs {
                        if together {
                            let before = batch_contents(&renderer);
                            let draws = renderer.statistics().draws;
                            if renderer.draw_run(draw, counts) {
                                whole += 1;
                                continue;
                            }
                            refused += 1;
                            assert!(batch_contents(&renderer) == before);
                            assert_eq!(renderer.statistics().draws, draws);
                        }
                        let mut first = 0;
                        for &count in counts {
                            let mut one = draw.clone();
                            one.vertices = draw.vertices[first..][..usize::from(count)].to_vec();
                            first += usize::from(count);
                            renderer.draw(&one);
                        }
                    }
                    (batch_contents(&renderer), renderer.statistics())
                };
                let (separate, separate_stats) = render(false);
                let (together, together_stats) = render(true);
                assert!(together == separate, "{scene:?}: the batches differ");
                assert!(!together.0.is_empty() && together.3.len() > 10);
                assert_eq!(together_stats.draws, separate_stats.draws);
                let [together, separate] = [together_stats, separate_stats]
                    .map(|stats| (stats.transform.fast_draws, stats.flushes.vertices));
                assert_eq!(together.1, separate.1);
                // Draws without a triangle count too when they are part of a run.
                assert!(together.0 >= separate.0);
            }
        }
    }
    println!("{whole} runs drawn whole, {refused} refused");
    assert!(whole > 300 && refused > 100);
}

/// A release-build measurement of the renderer's per-draw CPU time with draw reuse and deferred
/// plans on and off, on runs of small fast-transform draws sharing their states, a fifth of
/// them wholly culled after a state change. Run with
/// `cargo test --release -p alchemii-gpu draw_reuse_speed -- --ignored --nocapture`.
#[test]
#[ignore = "release measurement on a real GPU"]
fn draw_reuse_speed() {
    let Some(gfx) = gpu_test::gfx() else {
        println!("draw reuse speed skipped: no GPU device");
        return;
    };
    let scene = Scene {
        orthographic: false,
        flip: [false, false],
        depth: [DEPTH, DEPTH],
    };
    let mut rng = Rng(0x0123_4567_89AB_CDEF);
    let states: Vec<State> = (0..8)
        .map(|i| {
            // The pipelines differ by the culling mode's BP word.
            let colour = if i % 2 == 0 {
                Colour::Lit
            } else {
                Colour::Vertex
            };
            draw_state(scene, i % 3, colour)
        })
        .collect();
    let mut draws = Vec::new();
    for run in 0..400 {
        let state = &states[run % states.len()];
        for index in 0..5 {
            let mut vertices = vertices(&mut rng, scene, 9, false);
            if index == 0 && run % 5 == 0 {
                for vertex in &mut vertices {
                    vertex.position[0] += 30.0;
                }
            }
            draws.push(Draw {
                state: state.clone(),
                primitive: Primitive::Triangles,
                vertices,
                colours: [[0; 4]; 4],
                constants: [[0; 4]; 4],
                copy_dependencies: Vec::new(),
                images: Default::default(),
            });
        }
    }
    for reuse in [false, true, false, true] {
        let mut renderer = Renderer::new(
            gfx.clone(),
            Options {
                scale: 1,
                efb_readbacks: false,
            },
        )
        .unwrap();
        renderer.share_gradient_vertices();
        renderer.set_fast_transform(true);
        renderer.set_draw_reuse(reuse);
        renderer.push(Command::Reset);
        let mut best = f64::INFINITY;
        for _ in 0..20 {
            let start = std::time::Instant::now();
            for draw in &draws {
                renderer.draw(draw);
            }
            best = best.min(start.elapsed().as_secs_f64() * 1e9 / draws.len() as f64);
            renderer.flush();
        }
        let stats = renderer.statistics();
        println!(
            "reuse {reuse}: {best:.0} ns/draw ({} deferred empty plans, {} clip reuses)",
            stats.flushes.deferred_empty_plans, stats.draw_reuses
        );
    }
}
