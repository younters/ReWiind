mod common;

use common::{Setup, close, draw, point, rgba, vertex};
use alchemii_gx::{Primitive, State, Vertex};
use alchemii_transform::Shape;

fn coordinate0(state: &State, input: Vertex) -> [f32; 3] {
    point(state, input).textures[0]
}

fn colour_setup() -> Setup {
    let mut setup = Setup::new();
    setup.raw_xf(0x1009, &[2]);
    setup.raw_xf(0x100C, &[rgba(30, 60, 90, 120), rgba(51, 102, 153, 204)]);
    setup.raw_xf(0x103F, &[1]);
    setup
}

#[test]
fn regular_texgen_supports_both_input_forms_and_row_counts() {
    let mut setup = colour_setup();
    setup.raw_xf(0x1040, &[0]);
    assert_eq!(
        coordinate0(&setup.state(), vertex(0.25, 0.5, -0.5)),
        [0.25, 0.5, 1.0]
    );

    setup.raw_xf(0x1040, &[2 | 4]);
    assert_eq!(
        coordinate0(&setup.state(), vertex(0.25, 0.5, -0.5)),
        [0.25, 0.5, -0.5]
    );
}

#[test]
fn regular_texgen_uses_the_selected_texture_matrix() {
    let mut setup = colour_setup();
    setup.xf(
        4,
        &[2.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0],
    );
    setup.raw_xf(0x1040, &[2 | 4]);
    setup.xf(
        16,
        &[1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
    );
    let mut input = vertex(0.25, 0.25, -0.5);
    input.position_matrix = 4;
    input.texture_matrices[0] = 1;
    assert_eq!(coordinate0(&setup.state(), input), [0.5, 0.5, -1.0]);
}

#[test]
fn vertex_matrix_indices_take_precedence_over_draw_layout() {
    let mut setup = colour_setup();
    setup.xf(
        16,
        &[2.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
    );
    setup.raw_xf(0x103f, &[2]);
    setup.raw_xf(0x1040, &[5 << 7, 6 << 7]);
    let mut first = vertex(0.25, 0.25, -0.5);
    first.textures[..2].copy_from_slice(&[[1.0, 2.0], [3.0, 4.0]]);
    first.texture_matrices[1] = 4;
    let mut second = first;
    second.position_matrix = 4;
    second.texture_matrices[0] = 4;
    for layout in [0, 3] {
        setup.cp(0x50, layout);
        let state = setup.state();
        assert_eq!(
            draw(&state, Primitive::Points, &[first, second, first]),
            [first, second, first].map(|vertex| Shape::Point(point(&state, vertex))),
        );
    }
}

#[test]
fn every_regular_source_row_is_selected() {
    let mut setup = colour_setup();
    let mut input = vertex(0.25, 0.5, -0.5);
    input.normals = [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]];
    for (index, texture) in input.textures.iter_mut().enumerate() {
        *texture = [10.0 + index as f32, 20.0 + index as f32];
    }
    for row in 0..=12 {
        setup.raw_xf(0x1040, &[2 | 4 | (row << 7)]);
        let expected = match row {
            0 => [0.25, 0.5, -0.5],
            1 => [1.0, 2.0, 3.0],
            2 => [30.0, 60.0, 90.0],
            3 => [4.0, 5.0, 6.0],
            4 => [7.0, 8.0, 9.0],
            _ => {
                let index = row - 5;
                [10.0 + index as f32, 20.0 + index as f32, 1.0]
            }
        };
        assert_eq!(coordinate0(&setup.state(), input), expected, "row {row}");
    }
}

#[test]
fn colour_texgen_uses_output_colour_zero_or_one() {
    let mut setup = colour_setup();
    setup.raw_xf(0x1040, &[2 << 4]);
    let actual = coordinate0(&setup.state(), vertex(0.0, 0.0, -0.5));
    close(actual[0], 30.0 / 255.0);
    close(actual[1], 60.0 / 255.0);
    close(actual[2], 1.0);

    setup.raw_xf(0x1040, &[3 << 4]);
    let actual = coordinate0(&setup.state(), vertex(0.0, 0.0, -0.5));
    close(actual[0], 51.0 / 255.0);
    close(actual[1], 102.0 / 255.0);
    close(actual[2], 1.0);
}

#[test]
fn emboss_uses_selected_source_light_and_normal_triples() {
    let mut setup = colour_setup();
    setup.xf(0x1020, &[1.0, 0.5, 1.0, 0.0, 1.0, 0.0]);
    setup.xf(0x400, &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
    setup.raw_xf(0x103F, &[2]);
    setup.raw_xf(0x1040, &[5 << 7, 1 << 4 | (3 << 15)]);
    setup.xf(0x600 + 16 * 3 + 10, &[1.0, 1.0, -0.5]);
    let mut input = vertex(0.0, 0.0, -0.5);
    input.normals[1] = [1.0, 0.0, 0.0];
    input.normals[2] = [0.0, 1.0, 0.0];
    input.textures[0] = [2.0, 4.0];
    let actual = point(&setup.state(), input).textures[1];
    close(actual[0], 2.0 + 0.5 * 2.0_f32.sqrt());
    close(actual[1], 4.0 + 0.5 * 2.0_f32.sqrt());
    close(actual[2], 1.0);
}

#[test]
fn emboss_source_not_yet_computed_is_default() {
    let mut setup = colour_setup();
    setup.raw_xf(0x1040, &[1 << 4 | (1 << 12)]);
    assert_eq!(
        coordinate0(&setup.state(), vertex(0.0, 0.0, -0.5)),
        [0.0, 0.0, 1.0]
    );
}

#[test]
fn emboss_reads_its_source_before_dual_transform() {
    let mut setup = colour_setup();
    setup.raw_xf(0x103F, &[2]);
    setup.raw_xf(0x1040, &[5 << 7, 1 << 4]);
    setup.raw_xf(0x1012, &[1]);
    setup.raw_xf(0x1050, &[0, 0]);
    setup.xf(
        0x500,
        &[2.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
    );
    let mut input = vertex(0.0, 0.0, -0.5);
    input.textures[0] = [2.0, 4.0];
    let textures = point(&setup.state(), input).textures;
    assert_eq!(textures[0], [4.0, 8.0, 1.0]);
    assert_eq!(textures[1], [4.0, 8.0, 1.0]);
}

#[test]
fn dual_transform_works_with_and_without_normalisation() {
    let mut setup = colour_setup();
    setup.raw_xf(0x1012, &[1]);
    setup.raw_xf(0x1040, &[2 | 4 | (1 << 7)]);
    setup.xf(
        0x500,
        &[1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
    );
    let mut input = vertex(0.0, 0.0, -0.5);
    input.normals[0] = [3.0, 4.0, 0.0];
    assert_eq!(coordinate0(&setup.state(), input), [3.0, 4.0, 0.0]);

    setup.raw_xf(0x1050, &[1 << 8]);
    let actual = coordinate0(&setup.state(), input);
    close(actual[0], 0.6);
    close(actual[1], 0.8);
    close(actual[2], 0.0);
}

#[test]
fn dual_transform_selects_its_matrix() {
    let mut setup = colour_setup();
    setup.raw_xf(0x1012, &[1]);
    setup.raw_xf(0x1040, &[2 | 4 | (1 << 7)]);
    setup.raw_xf(0x1050, &[1]);
    setup.xf(
        0x504,
        &[2.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0],
    );
    let mut input = vertex(0.0, 0.0, -0.5);
    input.normals[0] = [3.0, 4.0, 0.0];
    assert_eq!(coordinate0(&setup.state(), input), [6.0, 8.0, 0.0]);
}

#[test]
fn numtex_is_limited_to_eight_coordinates() {
    let mut setup = colour_setup();
    setup.raw_xf(0x103F, &[15]);
    setup.raw_xf(0x1040, &[2 << 4; 8]);
    let textures = point(&setup.state(), vertex(0.0, 0.0, -0.5)).textures;
    for texture in textures {
        close(texture[0], 30.0 / 255.0);
        close(texture[1], 60.0 / 255.0);
        close(texture[2], 1.0);
    }

    setup.raw_xf(0x103F, &[7]);
    let textures = point(&setup.state(), vertex(0.0, 0.0, -0.5)).textures;
    assert_eq!(textures[7], [0.0; 3]);
}

#[test]
fn repeated_texture_coordinates_require_matching_matrices() {
    let mut setup = colour_setup();
    setup.raw_xf(0x103f, &[4]);
    setup.raw_xf(0x1040, &[5 << 7, 5 << 7 | 4, 5 << 7, 5 << 7]);
    setup.raw_xf(0x1012, &[1]);
    setup.raw_xf(0x1050, &[0, 0, 1 << 8, 0]);
    setup.xf(
        0x500,
        &[2.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
    );
    setup.xf(
        16,
        &[3.0, 0.0, 0.0, 0.0, 0.0, 3.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
    );
    let mut first = vertex(0.25, 0.25, -0.5);
    first.textures[0] = [2.0, 4.0];
    let mut second = first;
    second.texture_matrices[3] = 4;
    let state = setup.state();
    let shapes = draw(&state, Primitive::Points, &[first, second]);
    for (i, shape) in shapes.into_iter().enumerate() {
        let Shape::Point(point) = shape else {
            unreachable!()
        };
        let textures = point.textures;
        assert_eq!(textures[0], [4.0, 8.0, 1.0]);
        assert_eq!(textures[1], textures[0]);
        assert_ne!(textures[2], textures[0]);
        assert_eq!(
            textures[3],
            if i == 0 {
                [4.0, 8.0, 1.0]
            } else {
                [12.0, 24.0, 1.0]
            }
        );
    }
}
