mod common;

use common::{Setup, draw, vertex};
use alchemii_gx::{Primitive, Vertex};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }

    fn float(&mut self, index: usize) -> f32 {
        match index % 17 {
            0 => f32::NAN,
            1 => f32::INFINITY,
            2 => f32::NEG_INFINITY,
            3 => -0.0,
            _ => f32::from_bits(self.next()),
        }
    }
}

#[test]
fn random_registers_and_vertices_never_panic() {
    let primitives = [
        Primitive::Quads,
        Primitive::Triangles,
        Primitive::TriangleStrip,
        Primitive::TriangleFan,
        Primitive::Lines,
        Primitive::LineStrip,
        Primitive::Points,
    ];
    let mut rng = Rng(0x4D59_5DF4_D0F3_3173);
    for case in 0..40 {
        let mut setup = Setup::new();
        let matrices: Vec<u32> = (0..16).map(|_| rng.next()).collect();
        setup.raw_xf(0, &matrices);
        let projection: Vec<u32> = (0..6).map(|_| rng.next()).collect();
        setup.raw_xf(0x1020, &projection);
        setup.raw_xf(0x1026, &[rng.next()]);
        let viewport: Vec<u32> = (0..6).map(|_| rng.next()).collect();
        setup.raw_xf(0x101A, &viewport);
        setup.raw_xf(0x1009, &[rng.next()]);
        setup.raw_xf(0x100A, &[rng.next(), rng.next(), rng.next(), rng.next()]);
        setup.raw_xf(0x100E, &[rng.next(), rng.next(), rng.next(), rng.next()]);
        setup.raw_xf(0x1012, &[rng.next()]);
        setup.raw_xf(0x103F, &[rng.next()]);
        setup.raw_xf(0x1040, &[rng.next(), rng.next(), rng.next(), rng.next()]);
        setup.raw_xf(0x1044, &[rng.next(), rng.next(), rng.next(), rng.next()]);
        setup.raw_xf(0x1050, &[rng.next(), rng.next(), rng.next(), rng.next()]);
        setup.raw_xf(0x1054, &[rng.next(), rng.next(), rng.next(), rng.next()]);
        setup.raw_xf(0x400, &matrices[..9]);
        setup.raw_xf(0x500, &matrices[..12]);
        setup.raw_xf(0x600, &matrices);
        setup.cp(0x50, rng.next());
        setup.bp(0, rng.next());
        setup.bp(0x59, rng.next());
        let state = setup.state();

        for (primitive_index, primitive) in primitives.into_iter().enumerate() {
            let mut vertices = Vec::new();
            for vertex_index in 0..8 {
                let index = case * 100 + primitive_index * 10 + vertex_index;
                let mut input =
                    vertex(rng.float(index), rng.float(index + 1), rng.float(index + 2));
                input.position_matrix = rng.next() as u8;
                for triple in &mut input.normals {
                    for value in triple {
                        *value = rng.float(index);
                    }
                }
                for texture in &mut input.textures {
                    *texture = [rng.float(index), rng.float(index + 1)];
                }
                input.texture_matrices = [rng.next() as u8; 8];
                input.colours = [[rng.next() as u8; 4]; 2];
                vertices.push(input);
            }
            let _ = draw(&state, primitive, &vertices);
        }
    }
}

#[test]
fn many_large_and_nearly_degenerate_triangles_clip_without_panicking() {
    let state = Setup::new().state();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for case in 0..5000 {
        let mut vertices = [Vertex::default(); 3];
        for (index, input) in vertices.iter_mut().enumerate() {
            for (component, position) in input.position.iter_mut().enumerate().take(3) {
                let unit = (rng.next() % 2_000_001) as f32 * 0.000_001 - 1.0;
                *position = match (case + index + component) % 5 {
                    0 => unit * 3.0e38,
                    1 => unit * 1.0e-30,
                    2 => 1.0 + unit * 1.0e-6,
                    3 => -1.0 + unit * 1.0e-6,
                    _ => unit,
                };
            }
        }
        if case & 1 == 0 {
            let base = vertices[0];
            vertices[1] = base;
            vertices[2] = base;
            vertices[1].position[0] += f32::from_bits((case % 127) as u32 + 1);
            vertices[2].position[1] -= f32::from_bits((case % 127) as u32 + 1);
        }
        let shapes = draw(&state, Primitive::Triangles, &vertices);
        for shape in shapes {
            let alchemii_transform::Shape::Triangle(points) = shape else {
                unreachable!()
            };
            for point in points {
                assert!(point.w >= 1e-6);
            }
        }
    }
}

#[test]
fn empty_and_tiny_draws_are_harmless() {
    let state = Setup::new().state();
    for primitive in [
        Primitive::Quads,
        Primitive::Triangles,
        Primitive::TriangleStrip,
        Primitive::TriangleFan,
        Primitive::Lines,
        Primitive::LineStrip,
        Primitive::Points,
    ] {
        assert!(draw(&state, primitive, &[]).is_empty());
        let tiny = draw(&state, primitive, &[Vertex::default()]);
        if primitive == Primitive::Points {
            assert_eq!(tiny.len(), 1);
        } else {
            assert!(tiny.is_empty());
        }
    }
}
