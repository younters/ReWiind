use super::*;
use alchemii_gx::{Decoder, Memory, Problem, Sink, Vertex};
use alchemii_transform::transform;
use std::{hint::black_box, time::Instant};

struct Null;

impl Memory for Null {
    fn read(&self, _: u32, _: &mut [u8]) -> bool {
        false
    }
}

impl Sink for Null {
    fn draw(&mut self, _: &State, _: Primitive, _: &[Vertex]) {}
    fn bp_write(&mut self, _: &State, _: u8, _: u32) {}
    fn display_list(&mut self, _: u32, _: u32) {}
    fn problem(&mut self, _: Problem) {}
}

fn xf(decoder: &mut Decoder, address: u16, values: &[u32]) {
    let mut bytes = vec![0x10, 0, values.len() as u8 - 1];
    bytes.extend(address.to_be_bytes());
    for value in values {
        bytes.extend(value.to_be_bytes());
    }
    decoder.feed(&bytes, &Null, &mut Null);
}

fn setup(tex_count: u32) -> Decoder {
    let mut decoder = Decoder::new();
    xf(
        &mut decoder,
        0,
        &[1.0_f32, 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.].map(f32::to_bits),
    );
    xf(
        &mut decoder,
        0x1020,
        &[1.0_f32, 0., 1., 0., 1., 0.].map(f32::to_bits),
    );
    xf(&mut decoder, 0x1026, &[1]);
    xf(
        &mut decoder,
        0x101a,
        &[320.0_f32, 240., 1., 320., 240., 0.].map(f32::to_bits),
    );
    xf(&mut decoder, 0x103f, &[tex_count]);
    xf(&mut decoder, 0x1040, &[5 << 7; 8]);
    xf(&mut decoder, 0x1009, &[1]);
    xf(&mut decoder, 0x100c, &[0x20304050]);
    decoder
}

fn scene(tex_count: u32, primitive: Primitive, repeats: usize) -> Draw {
    let decoder = setup(tex_count);
    let strip = [
        Vertex {
            position: [-0.5, -0.5, -0.125],
            textures: [[0.25, 2.]; 8],
            ..Vertex::default()
        },
        Vertex {
            position: [0.5, -0.5, -0.25],
            textures: [[0.75, 3.]; 8],
            ..Vertex::default()
        },
        Vertex {
            position: [-0.5, 0.5, -0.5],
            textures: [[1.25, 4.]; 8],
            ..Vertex::default()
        },
        Vertex {
            position: [0.5, 0.5, -0.75],
            textures: [[1.75, 5.]; 8],
            ..Vertex::default()
        },
    ];
    Draw {
        state: decoder.state().clone(),
        primitive,
        vertices: strip.repeat(repeats),
        colours: [[0; 4]; 4],
        constants: [[0; 4]; 4],
        copy_dependencies: Vec::new(),
        images: Default::default(),
    }
}

fn signature(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    })
}

fn expand(vertices: &[u8], indices: &[u8]) -> Vec<u8> {
    let vertices = vertices.as_chunks::<{ STRIDE as usize }>().0;
    indices
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&index| vertices[u32::from_le_bytes(index) as usize])
        .collect()
}

#[test]
#[ignore = "release geometry measurement"]
fn transform_and_pack() {
    for primitive in [Primitive::Quads, Primitive::TriangleStrip] {
        for count in [0, 1, 2, 8] {
            let draw = scene(count, primitive, 4096);
            let mut shapes = Vec::new();
            let mut vertices = Vec::new();
            let mut indices = Vec::new();
            let mut geometry = || {
                vertices.clear();
                indices.clear();
                append(black_box(&draw), &mut vertices, &mut indices);
                black_box((vertices.as_slice(), indices.as_slice()));
            };
            geometry();
            let start = Instant::now();
            for _ in 0..120 {
                geometry();
            }
            let geometry_ms = start.elapsed().as_secs_f64() * 1000.0 / 120.0;
            let mut direct = || {
                shapes.clear();
                transform(
                    &draw.state,
                    draw.primitive,
                    black_box(&draw.vertices),
                    &mut shapes,
                );
                black_box(shapes.as_slice());
            };
            direct();
            let start = Instant::now();
            for _ in 0..120 {
                direct();
            }
            let transform_ms = start.elapsed().as_secs_f64() * 1000.0 / 120.0;
            let expanded = expand(&vertices, &indices);
            println!(
                "{primitive:?} tex={count}: geometry {geometry_ms:.3} ms, transform {transform_ms:.3} ms, {} upload bytes, {} expanded bytes, {:016x}",
                vertices.len() + indices.len(),
                expanded.len(),
                signature(&expanded)
            );
        }
    }
}

#[test]
#[ignore = "release geometry measurement"]
fn fast_transform_and_pack() {
    // Draws whose shaders read colour 0 and coordinate 0, as a typical textured draw's do, of
    // `count` coordinates, packed by the exact and the fast transform: large draws, and draws
    // of 12 vertices, about the size of a typical game draw.
    let layout = Layout::new(VertexInputs {
        rasters: 1,
        coords: 1,
    });
    for primitive in [
        Primitive::Triangles,
        Primitive::TriangleStrip,
        Primitive::Quads,
    ] {
        // As drawn, culling each face (one of which culls every triangle but the strip's
        // joins), and moved wholly off to the right of the view.
        let cases = [
            ("visible", 0_u32, 0.0),
            ("cull 1", 1, 0.0),
            ("cull 2", 2, 0.0),
            ("off-screen", 0, 10.0),
        ];
        let sizes = [(4096, 120), (3, 100_000)];
        for ((repeats, runs), count, (case, culling, shift)) in sizes.into_iter().flat_map(|size| {
            [1, 8]
                .into_iter()
                .flat_map(move |count| cases.map(|case| (size, count, case)))
        }) {
            let mut draw = scene(count, primitive, repeats);
            let mut decoder = setup(count);
            let [_, a, b, c] = (culling << 14).to_be_bytes();
            decoder.feed(&[0x61, 0, a, b, c], &Null, &mut Null);
            draw.state = decoder.state().clone();
            for vertex in &mut draw.vertices {
                vertex.position[0] += shift;
            }
            let indexed = use_indices(&draw, true);
            let mut cache = TransformCache::default();
            let [mut vertices, mut indices] = [Vec::new(), Vec::new()];
            let mut time = |fast: bool| {
                let mut run = || {
                    vertices.clear();
                    indices.clear();
                    if fast {
                        append_fast(
                            black_box(&draw),
                            &mut cache,
                            &mut vertices,
                            &mut indices,
                            layout,
                            indexed,
                        );
                    } else {
                        append_cached(
                            black_box(&draw),
                            &mut cache,
                            &mut vertices,
                            &mut indices,
                            layout,
                            indexed,
                        );
                    }
                    black_box((vertices.as_slice(), indices.as_slice()));
                };
                run();
                let start = Instant::now();
                for _ in 0..runs {
                    run();
                }
                start.elapsed().as_secs_f64() * 1e6 / runs as f64
            };
            let exact_us = time(false);
            let fast_us = time(true);
            let exact_bytes = {
                vertices.clear();
                indices.clear();
                append_cached(
                    &draw,
                    &mut cache,
                    &mut vertices,
                    &mut indices,
                    layout,
                    indexed,
                );
                vertices.len() + indices.len()
            };
            vertices.clear();
            indices.clear();
            append_fast(
                &draw,
                &mut cache,
                &mut vertices,
                &mut indices,
                layout,
                indexed,
            );
            let fast_bytes = vertices.len() + indices.len();
            println!(
                "{primitive:?} {} vertices tex={count} {case}: exact {exact_us:.3} us {exact_bytes} B, \
                 fast {fast_us:.3} us {fast_bytes} B ({:.2}x)",
                draw.vertices.len(),
                exact_us / fast_us
            );
        }
    }
}

#[test]
fn line_and_point_offsets_reach_inactive_coordinates() {
    let mut decoder = setup(0);
    decoder.feed(&[0x61, 0x22, 0x24, 0x18, 0x18], &Null, &mut Null);
    decoder.feed(&[0x61, 0x3e, 0x0c, 0, 0], &Null, &mut Null);

    for (primitive, count, corners) in [
        (
            Primitive::Lines,
            2,
            [
                [0.0, 0.0],
                [0.0, 0.0],
                [0.5, 0.5],
                [0.0, 0.0],
                [0.5, 0.5],
                [0.5, 0.5],
            ],
        ),
        (
            Primitive::Points,
            1,
            [
                [0.0, 0.0],
                [0.5, 0.0],
                [0.5, 0.5],
                [0.0, 0.0],
                [0.5, 0.5],
                [0.0, 0.5],
            ],
        ),
    ] {
        let mut draw = scene(0, primitive, 1);
        draw.state = decoder.state().clone();
        draw.vertices.truncate(count);
        let mut bytes = Vec::new();
        let mut indices = Vec::new();
        append(&draw, &mut bytes, &mut indices);
        let bytes = expand(&bytes, &indices);
        assert_eq!(bytes.len(), 6 * STRIDE as usize);
        for (vertex, [s, t]) in bytes
            .as_chunks::<{ STRIDE as usize }>()
            .0
            .iter()
            .zip(corners)
        {
            let expected = [s, t, 0.0_f32].map(f32::to_le_bytes);
            assert_eq!(&vertex[33 * size_of::<f32>()..], expected.as_flattened());
        }
    }
}

/// Every packed vertex is the point's device position, colours and coordinates, with the
/// colours and coordinates past the draw's own zero, indexed or not.
#[test]
fn packed_vertices_are_the_points_with_omitted_values_zero() {
    let words = |values: &[f32]| {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect::<Vec<_>>()
    };
    for primitive in [
        Primitive::Triangles,
        Primitive::Quads,
        Primitive::TriangleStrip,
        Primitive::TriangleFan,
    ] {
        for tex_count in [0, 3, 8] {
            let draw = scene(tex_count, primitive, 3);
            let mut expected = Vec::new();
            TransformCache::default().emit_shapes_device(
                &draw.state,
                primitive,
                &draw.vertices,
                None,
                [WIDTH as f32, HEIGHT as f32],
                |shape| {
                    let alchemii_transform::ShapeRef::Triangle(points) = shape else {
                        panic!("{primitive:?} emits triangles");
                    };
                    for p in points {
                        let point = p.to_point();
                        expected.extend(words(&p.device));
                        expected.extend(words(point.colours.as_flattened()));
                        expected.extend(words(point.textures.as_flattened()));
                    }
                },
            );
            assert!(!expected.is_empty());
            for indexed in [false, primitive != Primitive::Triangles] {
                let (mut vertices, mut indices) = (Vec::new(), Vec::new());
                append_cached(
                    &draw,
                    &mut TransformCache::default(),
                    &mut vertices,
                    &mut indices,
                    Layout::FULL,
                    indexed,
                );
                assert_eq!(indices.is_empty(), !indexed);
                let bytes = if indexed {
                    expand(&vertices, &indices)
                } else {
                    vertices
                };
                assert!(
                    bytes == expected,
                    "{primitive:?}, {tex_count} coordinates, indexed {indexed}"
                );
            }
        }
    }
}

#[test]
fn full_layout_is_the_original_vertex() {
    let layout = Layout::new(VertexInputs::ALL);
    assert_eq!(layout, Layout::FULL);
    assert_eq!(layout.stride(), STRIDE as usize);
    assert_eq!(layout.colours, [16, 32]);
    assert_eq!(layout.coords, std::array::from_fn(|i| (48 + 12 * i) as u8));
    let attributes = layout.attributes();
    assert_eq!(attributes.len(), 11);
    for (location, attribute) in attributes.iter().enumerate() {
        assert_eq!(attribute.location, location as u32);
    }
}

#[test]
fn compact_layouts_keep_the_bytes_of_the_values_they_keep() {
    let mut decoder = setup(8);
    // Line and point sizes with texture offsets on coordinates 1 and 6.
    decoder.feed(&[0x61, 0x22, 0x24, 0x18, 0x18], &Null, &mut Null);
    decoder.feed(&[0x61, 0x32, 0x0c, 0, 0], &Null, &mut Null);
    decoder.feed(&[0x61, 0x3c, 0x0c, 0, 0], &Null, &mut Null);
    let offsets = decoder.state().clone();
    for primitive in [
        Primitive::Triangles,
        Primitive::Quads,
        Primitive::TriangleStrip,
        Primitive::TriangleFan,
        Primitive::Lines,
        Primitive::LineStrip,
        Primitive::Points,
    ] {
        for count in [0, 1, 2, 8] {
            let mut draw = scene(count, primitive, 3);
            if matches!(
                primitive,
                Primitive::Lines | Primitive::LineStrip | Primitive::Points
            ) {
                draw.state = offsets.clone();
            }
            let mut full = Vec::new();
            let mut full_indices = Vec::new();
            append(&draw, &mut full, &mut full_indices);
            assert!(!full.is_empty(), "{primitive:?} draws something");
            for (rasters, coords) in [(0, 0), (1, 1), (3, 0b0100_0010), (2, 0x80), (3, 0xff)] {
                let layout = Layout::new(VertexInputs { rasters, coords });
                let stride = layout.stride();
                // Start after a vertex of another layout, as a batch does.
                let mut compact = vec![7; 5];
                let first = align(&mut compact, stride);
                assert_eq!(compact.len(), first as usize * stride);
                let mut indices = Vec::new();
                append_mapped_cached(
                    &draw,
                    &mut TransformCache::default(),
                    &mut compact,
                    &mut indices,
                    None,
                    layout,
                    use_indices(&draw, false),
                );
                let compact = &compact[first as usize * stride..];
                let shifted = full_indices
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|index| (u32::from_le_bytes(*index) + first).to_le_bytes());
                assert!(shifted.eq(indices.as_chunks::<4>().0.iter().copied()));
                assert_eq!(compact.len() / stride, full.len() / STRIDE as usize);
                for (small, large) in compact
                    .chunks_exact(stride)
                    .zip(full.as_chunks::<{ STRIDE as usize }>().0)
                {
                    assert_eq!(small[..16], large[..16]);
                    for i in 0..2 {
                        if rasters & (1 << i) != 0 {
                            let at = usize::from(layout.colours[i]);
                            assert_eq!(small[at..at + 16], large[16 + 16 * i..32 + 16 * i]);
                        }
                    }
                    for i in 0..8 {
                        if let Some(at) = layout.coord(i) {
                            assert_eq!(small[at..at + 12], large[48 + 12 * i..60 + 12 * i]);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn touched_area_holds_every_visible_triangle() {
    let rect = |x, y, width, height| alchemii_gfx::Rect {
        x,
        y,
        width,
        height,
    };
    let all = rect(0, 0, 640, 480);
    let touched =
        |scissor, at: &[[f32; 3]]| super::touched(scissor, [640, 480], at.iter().copied());
    // The upper left quarter, with a pixel of margin, whatever the perspective.
    let quarter = [[-1.0, 1.0, 1.0], [0.0, 1.0, 1.0], [-2.0, 0.0, 2.0]];
    assert_eq!(touched(all, &quarter), rect(0, 0, 321, 241));
    assert_eq!(
        touched(rect(100, 200, 400, 200), &quarter),
        rect(100, 200, 221, 41)
    );
    // Larger than the target.
    let large = [[-9.0, 9.0, 1.0], [9.0, 9.0, 1.0], [-9.0, -9.0, 1.0]];
    assert_eq!(touched(all, &large), all);
    // A vertex behind the eye, or without a number, says nothing about the area.
    for bad in [[0.0, 0.0, -1.0], [0.0, 0.0, 0.0], [f32::NAN, 0.0, 1.0]] {
        assert_eq!(touched(all, &[quarter[0], quarter[1], bad]), all);
    }
    // Off screen: one pixel, because an empty area would mean the whole target.
    let outside = [[2.0, 0.0, 1.0], [3.0, 0.0, 1.0], [2.0, 1.0, 1.0]];
    assert_eq!(touched(all, &outside), rect(0, 0, 1, 1));
}
