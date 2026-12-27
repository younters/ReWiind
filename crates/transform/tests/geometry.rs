mod common;

use common::{Setup, close, draw, line, point, rgba, textured_vertex, triangle, vertex};
use alchemii_gx::{Primitive, State, Vertex};
use alchemii_transform::Shape;

fn attribute_state() -> State {
    let mut setup = Setup::new();
    setup.raw_xf(0x1009, &[1]);
    setup.raw_xf(0x100E, &[1, 0, 1]);
    setup.cp(0x50, 1 << 13);
    setup.raw_xf(0x103F, &[1]);
    setup.raw_xf(0x1040, &[5 << 7]);
    setup.state()
}

fn attributed(x: f32, y: f32, z: f32) -> Vertex {
    textured_vertex(x, y, z, [100, 50, 0, 255], [2.0, 4.0])
}

fn attributed_other(x: f32, y: f32, z: f32) -> Vertex {
    textured_vertex(x, y, z, [200, 150, 100, 0], [6.0, 12.0])
}

#[test]
fn perspective_projection_viewport_and_scissor_offset() {
    let mut setup = Setup::new();
    setup.xf(0x1020, &[2.0, 0.5, 3.0, 0.25, -0.5, -1.0]);
    setup.raw_xf(0x1026, &[0]);
    setup.xf(0x101A, &[100.0, -50.0, 1000.0, 442.0, 442.0, 500.0]);
    setup.bp(0x59, 171 | (171 << 10));
    let point = point(&setup.state(), vertex(0.25, 0.25, -2.0));
    close(point.x, 75.0);
    close(point.y, 93.75);
    close(point.z, 500.0);
    close(point.w, 2.0);
}

#[test]
fn orthographic_projection() {
    let mut setup = Setup::new();
    setup.xf(0x1020, &[2.0, 0.5, 3.0, -0.5, 2.0, 0.0]);
    setup.xf(0x101A, &[2.0, 3.0, 10.0, 342.0, 342.0, 5.0]);
    setup.bp(0x59, 171 | (171 << 10));
    let point = point(&setup.state(), vertex(-0.25, 0.25, 0.0));
    close(point.x, 0.0);
    close(point.y, 0.75);
    close(point.z, 5.0);
    close(point.w, 1.0);
}

#[test]
fn position_matrix_selection_and_wrapping() {
    let mut setup = Setup::new();
    setup.xf(
        4,
        &[2.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
    );
    let mut selected = vertex(0.25, 0.25, -0.5);
    selected.position_matrix = 1;
    let selected_point = point(&setup.state(), selected);
    close(selected_point.x, 0.5);
    close(selected_point.y, 0.5);

    setup.xf(0xFC, &[1.0, 0.0, 0.0, 0.0]);
    setup.xf(0, &[0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let mut wrapped = vertex(0.25, -0.25, -0.5);
    wrapped.position_matrix = 63;
    let point = point(&setup.state(), wrapped);
    close(point.x, 0.25);
    close(point.y, -0.25);
    close(point.z, 0.0);
}

#[test]
fn inside_shape_preserves_attributes_exactly() {
    let state = attribute_state();
    let input = attributed(0.25, -0.25, -0.5);
    let point = point(&state, input);
    assert_eq!(point.colours[0], [100.0, 50.0, 0.0, 255.0]);
    assert_eq!(point.textures[0], [2.0, 4.0, 1.0]);
}

#[test]
fn clips_each_axis_plane_and_interpolates_all_attributes() {
    let state = attribute_state();
    let cases = [
        ([0.0, 0.0, -0.5], [-2.0, 0.0, -0.5], [-1.0, 0.0, -0.5], 0.5),
        ([0.0, 0.0, -0.5], [2.0, 0.0, -0.5], [1.0, 0.0, -0.5], 0.5),
        ([0.0, 0.0, -0.5], [0.0, -2.0, -0.5], [0.0, -1.0, -0.5], 0.5),
        ([0.0, 0.0, -0.5], [0.0, 2.0, -0.5], [0.0, 1.0, -0.5], 0.5),
        (
            [0.0, 0.0, -0.5],
            [0.0, 0.0, -2.0],
            [0.0, 0.0, -1.0],
            1.0 / 3.0,
        ),
        (
            [0.0, 0.0, -0.5],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0],
            1.0 / 3.0,
        ),
    ];
    for (a, b, expected, t) in cases {
        let a = textured_vertex(a[0], a[1], a[2], [100, 50, 0, 255], [2.0, 4.0]);
        let b = textured_vertex(b[0], b[1], b[2], [200, 150, 100, 0], [6.0, 12.0]);
        let points = line(&state, &[a, b]);
        close(points[0].x, a.position[0]);
        close(points[1].x, expected[0]);
        close(points[1].y, expected[1]);
        close(points[1].w, 1.0);
        let expected_colour = [
            100.0 + t * 100.0,
            50.0 + t * 100.0,
            t * 100.0,
            255.0 * (1.0 - t),
        ];
        for (component, expected) in expected_colour.into_iter().enumerate() {
            close(points[1].colours[0][component], expected);
        }
        close(points[1].textures[0][0], 2.0 + 4.0 * t);
        close(points[1].textures[0][1], 4.0 + 8.0 * t);
        close(points[1].textures[0][2], 1.0);
    }
}

#[test]
fn clips_positive_w_plane() {
    let mut setup = Setup::new();
    setup.raw_xf(0x1009, &[1]);
    setup.raw_xf(0x100E, &[1, 0, 1]);
    setup.cp(0x50, 1 << 13);
    setup.raw_xf(0x103F, &[1]);
    setup.raw_xf(0x1040, &[5 << 7]);
    setup.raw_xf(0x1026, &[0]);
    let a = attributed(0.0, 0.0, -0.5);
    let b = attributed_other(0.0, 0.0, 0.5);
    let points = line(&setup.state(), &[a, b]);
    let t = 0.5 - 1e-6;
    close(points[1].w, 1e-6);
    close(points[1].colours[0][0], 100.0 + 100.0 * t);
    close(points[1].textures[0][0], 2.0 + 4.0 * t);
}

#[test]
fn rejects_shapes_entirely_outside_each_plane() {
    let state = attribute_state();
    let cases = [
        ([-2.0, 0.0, -0.5], [-3.0, 0.0, -0.5]),
        ([2.0, 0.0, -0.5], [3.0, 0.0, -0.5]),
        ([0.0, -2.0, -0.5], [0.0, -3.0, -0.5]),
        ([0.0, 2.0, -0.5], [0.0, 3.0, -0.5]),
        ([0.0, 0.0, -2.0], [0.0, 0.0, -3.0]),
        ([0.0, 0.0, 1.0], [0.0, 0.0, 2.0]),
    ];
    for (a, b) in cases {
        let a = vertex(a[0], a[1], a[2]);
        let b = vertex(b[0], b[1], b[2]);
        assert!(draw(&state, Primitive::Lines, &[a, b]).is_empty());
    }

    let mut setup = Setup::new();
    setup.raw_xf(0x1026, &[0]);
    let a = vertex(0.0, 0.0, 0.0);
    let b = vertex(0.0, 0.0, 1.0);
    assert!(draw(&setup.state(), Primitive::Lines, &[a, b]).is_empty());
}

#[test]
fn triangle_clipped_by_two_planes_becomes_a_fan() {
    let state = attribute_state();
    let a = textured_vertex(0.0, 0.0, -0.5, [0, 0, 0, 0], [0.0, 0.0]);
    let b = textured_vertex(2.0, 0.0, -0.5, [100, 100, 100, 100], [2.0, 0.0]);
    let c = textured_vertex(0.0, 2.0, -0.5, [200, 200, 200, 200], [0.0, 2.0]);
    let shapes = draw(&state, Primitive::Triangles, &[a, b, c]);
    assert_eq!(shapes.len(), 2, "{shapes:?}");
    let expected = [
        [[0.0, 1.0], [0.0, 0.0], [1.0, 0.0]],
        [[0.0, 1.0], [1.0, 0.0], [1.0, 1.0]],
    ];
    for (shape, expected) in shapes.iter().zip(expected) {
        let Shape::Triangle(points) = shape else {
            unreachable!()
        };
        for (point, expected) in points.iter().zip(expected) {
            close(point.x, expected[0]);
            close(point.y, expected[1]);
        }
    }
    let Shape::Triangle(second) = shapes[1] else {
        unreachable!()
    };
    close(second[2].colours[0][0], 150.0);
    close(second[2].textures[0][0], 1.0);
    close(second[2].textures[0][1], 1.0);
}

#[test]
fn triangle_crossing_zero_w_is_clipped_then_culled() {
    let mut setup = Setup::new();
    setup.raw_xf(0x1026, &[0]);
    let a = vertex(0.0, 0.0, -1.0);
    let b = vertex(2.0, 0.0, 0.5);
    let c = vertex(0.0, 2.0, 0.5);
    let shapes = draw(&setup.state(), Primitive::Triangles, &[a, b, c]);
    assert_eq!(shapes.len(), 2, "{shapes:?}");
    for shape in shapes {
        let Shape::Triangle(points) = shape else {
            unreachable!()
        };
        for point in points {
            assert!(point.w >= 1e-6);
        }
    }
}

#[test]
fn culls_both_windings_for_all_triangle_primitives() {
    let cases = [
        (
            Primitive::Triangles,
            vec![
                vertex(0.0, 0.0, -0.5),
                vertex(0.0, 1.0, -0.5),
                vertex(1.0, 0.0, -0.5),
            ],
            1,
        ),
        (
            Primitive::Quads,
            vec![
                vertex(0.0, 0.0, -0.5),
                vertex(0.0, 1.0, -0.5),
                vertex(1.0, 1.0, -0.5),
                vertex(1.0, 0.0, -0.5),
            ],
            2,
        ),
        (
            Primitive::TriangleStrip,
            vec![
                vertex(0.0, 0.0, -0.5),
                vertex(0.0, 1.0, -0.5),
                vertex(1.0, 0.0, -0.5),
                vertex(1.0, 1.0, -0.5),
            ],
            2,
        ),
        (
            Primitive::TriangleFan,
            vec![
                vertex(0.0, 0.0, -0.5),
                vertex(0.0, 1.0, -0.5),
                vertex(1.0, 1.0, -0.5),
                vertex(1.0, 0.0, -0.5),
            ],
            2,
        ),
    ];
    for (primitive, vertices, count) in cases {
        let opposite: Vec<Vertex> = vertices
            .iter()
            .map(|vertex| {
                let mut opposite = *vertex;
                opposite.position[0] = -opposite.position[0];
                opposite
            })
            .collect();
        for (mode, expected, expected_reversed) in [(1, 0, count), (2, count, 0), (3, 0, 0)] {
            let mut setup = Setup::new();
            setup.bp(0, mode << 14);
            let state = setup.state();
            assert_eq!(draw(&state, primitive, &vertices).len(), expected);
            assert_eq!(draw(&state, primitive, &opposite).len(), expected_reversed);
        }
    }
}

#[test]
fn zig_zag_strip_has_consistent_winding_with_every_cull_mode() {
    let vertices = [
        vertex(0.0, 0.0, -0.5),
        vertex(0.0, 1.0, -0.5),
        vertex(0.25, 0.0, -0.5),
        vertex(0.25, 1.0, -0.5),
        vertex(0.5, 0.0, -0.5),
        vertex(0.5, 1.0, -0.5),
    ];
    let orders = [(0, 1, 2), (1, 3, 2), (2, 3, 4), (3, 5, 4)];
    for (a, b, c) in orders {
        let a = vertices[a].position;
        let b = vertices[b].position;
        let c = vertices[c].position;
        let signed_area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        assert_eq!(signed_area, -0.25, "triangle ({a:?}, {b:?}, {c:?})");
    }
    for (mode, expected) in [(0, 4), (1, 0), (2, 4), (3, 0)] {
        let mut setup = Setup::new();
        setup.bp(0, mode << 14);
        let shapes = draw(&setup.state(), Primitive::TriangleStrip, &vertices);
        assert_eq!(shapes.len(), expected, "cull mode {mode}: {shapes:?}");
    }
}

#[test]
fn lines_and_points_are_never_culled() {
    let mut setup = Setup::new();
    setup.bp(0, 3 << 14);
    let state = setup.state();
    let a = vertex(0.0, 0.0, -0.5);
    let b = vertex(1.0, 0.0, -0.5);
    assert_eq!(draw(&state, Primitive::Lines, &[a, b]).len(), 1);
    assert_eq!(draw(&state, Primitive::LineStrip, &[a, b]).len(), 1);
    assert_eq!(draw(&state, Primitive::Points, &[a, b]).len(), 2);
}

#[test]
fn leftovers_are_ignored() {
    let state = Setup::new().state();
    let v = [
        vertex(0.0, 0.0, -0.5),
        vertex(0.0, 1.0, -0.5),
        vertex(1.0, 0.0, -0.5),
        vertex(1.0, 1.0, -0.5),
        vertex(2.0, 0.0, -0.5),
    ];
    assert_eq!(draw(&state, Primitive::Triangles, &v[..4]).len(), 1);
    assert_eq!(draw(&state, Primitive::Quads, &v).len(), 2);
    assert_eq!(draw(&state, Primitive::Lines, &v[..3]).len(), 1);
    assert!(draw(&state, Primitive::TriangleStrip, &v[..2]).is_empty());
    assert!(draw(&state, Primitive::TriangleFan, &v[..2]).is_empty());
}

#[test]
fn non_finite_clip_coordinate_drops_its_shape() {
    let state = Setup::new().state();
    let good = vertex(0.0, 0.0, -0.5);
    let nan = vertex(f32::NAN, 0.0, -0.5);
    let infinite = vertex(f32::INFINITY, 0.0, -0.5);
    assert!(draw(&state, Primitive::Points, &[nan]).is_empty());
    assert!(draw(&state, Primitive::Lines, &[good, infinite]).is_empty());
    assert!(draw(&state, Primitive::Triangles, &[good, good, nan]).is_empty());
}

#[test]
fn z_is_clamped_but_not_truncated() {
    let mut setup = Setup::new();
    setup.xf(0x101C, &[2.0]);
    setup.xf(0x101F, &[5.25]);
    let state = setup.state();
    close(point(&state, vertex(0.0, 0.0, -0.5)).z, 4.25);
    close(point(&state, vertex(0.0, 0.0, -1.0)).z, 3.25);
}

#[test]
fn material_register_layout_used_by_attribute_fixture() {
    let mut setup = Setup::new();
    setup.raw_xf(0x1009, &[1]);
    setup.raw_xf(0x100C, &[rgba(100, 50, 0, 255)]);
    assert_eq!(
        point(&setup.state(), vertex(0.0, 0.0, -0.5)).colours[0],
        [100.0, 50.0, 0.0, 255.0]
    );
}

#[test]
fn triangle_helper_checks_a_visible_winding() {
    let state = Setup::new().state();
    let points = triangle(
        &state,
        &[
            vertex(0.0, 0.0, -0.5),
            vertex(0.0, 1.0, -0.5),
            vertex(1.0, 0.0, -0.5),
        ],
    );
    close(points[1].y, 1.0);
}
