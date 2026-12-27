mod common;

use common::{Setup, close, point, rgba, vertex};
use alchemii_gx::{State, Vertex};

#[allow(clippy::too_many_arguments)]
fn light(
    setup: &mut Setup,
    index: u16,
    colour: [u8; 4],
    a: [f32; 3],
    k: [f32; 3],
    position: [f32; 3],
    direction: [f32; 3],
) {
    let mut words = [0; 16];
    words[3] = rgba(colour[0], colour[1], colour[2], colour[3]);
    for i in 0..3 {
        words[4 + i] = a[i].to_bits();
        words[7 + i] = k[i].to_bits();
        words[10 + i] = position[i].to_bits();
        words[13 + i] = direction[i].to_bits();
    }
    setup.raw_xf(0x600 + 16 * index, &words);
}

fn lighting_state(diffuse: u32, attenuation: u32, enabled: u32) -> Setup {
    let mut setup = Setup::new();
    setup.xf(0x400, &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
    setup.cp(0x50, (1 << 11) | (1 << 13));
    setup.raw_xf(0x1009, &[1]);
    setup.raw_xf(0x100C, &[u32::MAX]);
    let control = 2 | (diffuse << 7) | attenuation | enabled;
    setup.raw_xf(0x100E, &[control, 0, control]);
    setup
}

fn normal_vertex(normal: [f32; 3]) -> Vertex {
    let mut vertex = vertex(0.0, 0.0, -0.5);
    vertex.normals[0] = normal;
    vertex
}

fn colour0(state: &State, vertex: Vertex) -> [f32; 4] {
    point(state, vertex).colours[0]
}

#[test]
fn without_lighting_material_register_and_vertex_sources_are_used() {
    let mut setup = Setup::new();
    setup.raw_xf(0x1009, &[1]);
    setup.raw_xf(0x100C, &[rgba(10, 20, 30, 40)]);
    assert_eq!(
        colour0(&setup.state(), vertex(0.0, 0.0, -0.5)),
        [10.0, 20.0, 30.0, 40.0]
    );

    setup.raw_xf(0x100E, &[1, 0, 1]);
    setup.cp(0x50, 1 << 13);
    let mut input = vertex(0.0, 0.0, -0.5);
    input.colours[0] = [50, 60, 70, 80];
    assert_eq!(colour0(&setup.state(), input), [50.0, 60.0, 70.0, 80.0]);
}

#[test]
fn absent_vertex_colour_is_white() {
    let mut setup = Setup::new();
    setup.raw_xf(0x1009, &[1]);
    setup.raw_xf(0x100E, &[1, 0, 1]);
    assert_eq!(colour0(&setup.state(), vertex(0.0, 0.0, -0.5)), [255.0; 4]);
}

#[test]
fn ambient_register_and_vertex_sources_are_independent() {
    let mut setup = lighting_state(0, 0, 0);
    setup.raw_xf(0x100A, &[rgba(128, 64, 32, 16)]);
    assert_eq!(
        colour0(&setup.state(), normal_vertex([0.0, 0.0, 1.0])),
        [128.0, 63.0, 31.0, 15.0]
    );

    let control = 2 | (1 << 6);
    setup.raw_xf(0x100E, &[control, 0, control]);
    let mut input = normal_vertex([0.0, 0.0, 1.0]);
    input.colours[0] = [100, 90, 80, 70];
    assert_eq!(colour0(&setup.state(), input), [99.0, 89.0, 79.0, 69.0]);
}

#[test]
fn diffuse_modes_cover_unsigned_signed_and_clamped() {
    for (diffuse, light_z, expected) in [
        (0, 0.0, 200.0),
        (1, 0.0, 200.0),
        (1, -1.0, 0.0),
        (2, 0.0, 200.0),
        (2, -1.0, 0.0),
    ] {
        let mut setup = lighting_state(diffuse, 0, 1 << 2);
        setup.xf(0x1020, &[1.0, 0.5, 1.0, 0.0, 1.0, 0.0]);
        light(
            &mut setup,
            0,
            [200, 200, 200, 200],
            [0.0; 3],
            [0.0; 3],
            [0.0, 0.0, light_z],
            [0.0, 0.0, 1.0],
        );
        let actual = colour0(&setup.state(), normal_vertex([0.0, 0.0, 1.0]));
        assert_eq!(actual, [expected; 4]);
    }
}

#[test]
fn spotlight_attenuation_uses_direction_and_distance() {
    let mut setup = lighting_state(0, (1 << 9) | (1 << 10), 1 << 2);
    light(
        &mut setup,
        0,
        [200; 4],
        [0.0, 1.0, 0.0],
        [0.0, 2.0, 0.0],
        [0.0, 0.0, 0.0],
        [0.0, 0.0, 1.0],
    );
    assert_eq!(
        colour0(&setup.state(), normal_vertex([0.0, 0.0, 1.0])),
        [200.0; 4]
    );
}

#[test]
fn specular_attenuation_uses_normal_direction_and_light_position() {
    let mut setup = lighting_state(0, 1 << 9, 1 << 2);
    light(
        &mut setup,
        0,
        [200; 4],
        [0.0, 1.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, 1.0],
    );
    assert_eq!(
        colour0(&setup.state(), normal_vertex([0.0, 0.0, 1.0])),
        [200.0; 4]
    );

    light(
        &mut setup,
        0,
        [200; 4],
        [0.0, 1.0, 0.0],
        [1.0, 1.0, 0.0],
        [0.0, 0.0, -1.0],
        [0.0, 0.0, 1.0],
    );
    assert_eq!(
        colour0(&setup.state(), normal_vertex([0.0, 0.0, 1.0])),
        [0.0; 4]
    );
}

#[test]
fn specular_mode_uses_light_position_for_diffuse_too() {
    let mut setup = lighting_state(2, 1 << 9, 1 << 2);
    light(
        &mut setup,
        0,
        [200; 4],
        [0.0, 1.0, 0.0],
        [0.0, 1.0, 0.0],
        [1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
    );
    let mut input = normal_vertex([1.0, 0.0, 0.0]);
    input.position = [1.0, 0.0, -0.5];
    assert_eq!(colour0(&setup.state(), input), [200.0; 4]);
}

#[test]
fn zero_attenuation_denominator_gives_zero() {
    let mut setup = lighting_state(0, (1 << 9) | (1 << 10), 1 << 2);
    light(
        &mut setup,
        0,
        [200; 4],
        [1.0, 0.0, 0.0],
        [0.0; 3],
        [0.0; 3],
        [0.0, 0.0, 1.0],
    );
    assert_eq!(
        colour0(&setup.state(), normal_vertex([0.0, 0.0, 1.0])),
        [0.0; 4]
    );
}

#[test]
fn two_lights_sum_and_clamp_at_255() {
    let mut setup = lighting_state(0, 0, (1 << 2) | (1 << 3));
    light(
        &mut setup,
        0,
        [100, 20, 0, 30],
        [0.0; 3],
        [0.0; 3],
        [0.0; 3],
        [0.0; 3],
    );
    light(
        &mut setup,
        1,
        [200, 30, 255, 40],
        [0.0; 3],
        [0.0; 3],
        [0.0; 3],
        [0.0; 3],
    );
    assert_eq!(
        colour0(&setup.state(), normal_vertex([0.0, 0.0, 1.0])),
        [255.0, 49.0, 255.0, 69.0]
    );
}

#[test]
fn colour_and_alpha_controls_are_separate() {
    let mut setup = Setup::new();
    setup.raw_xf(0x1009, &[1]);
    setup.raw_xf(0x100C, &[rgba(10, 20, 30, 255)]);
    setup.raw_xf(0x100A, &[0]);
    setup.raw_xf(0x100E, &[0, 0, 2 | (1 << 2)]);
    light(
        &mut setup,
        0,
        [1, 2, 3, 77],
        [0.0; 3],
        [0.0; 3],
        [0.0; 3],
        [0.0; 3],
    );
    assert_eq!(
        colour0(&setup.state(), vertex(0.0, 0.0, -0.5)),
        [10.0, 20.0, 30.0, 76.0]
    );
}

#[test]
fn second_channel_uses_its_own_registers_and_limits() {
    let mut setup = Setup::new();
    setup.raw_xf(0x1009, &[3]);
    setup.raw_xf(0x100C, &[rgba(1, 2, 3, 4), rgba(5, 6, 7, 8)]);
    let result = point(&setup.state(), vertex(0.0, 0.0, -0.5)).colours;
    assert_eq!(result[0], [1.0, 2.0, 3.0, 4.0]);
    assert_eq!(result[1], [5.0, 6.0, 7.0, 8.0]);

    setup.raw_xf(0x1009, &[1]);
    let result = point(&setup.state(), vertex(0.0, 0.0, -0.5)).colours;
    assert_eq!(result[1], [0.0; 4]);
}

#[test]
fn material_multiplication_is_integer_and_clamps_at_zero() {
    let mut setup = lighting_state(1, 0, 1 << 2);
    setup.raw_xf(0x100C, &[rgba(100, 100, 100, 100)]);
    setup.raw_xf(0x100A, &[rgba(128, 128, 128, 128)]);
    light(
        &mut setup,
        0,
        [255; 4],
        [0.0; 3],
        [0.0; 3],
        [0.0, 0.0, -1.0],
        [0.0; 3],
    );
    assert_eq!(
        colour0(&setup.state(), normal_vertex([0.0, 0.0, 1.0])),
        [0.0; 4]
    );
}

#[test]
fn nan_in_illumination_becomes_zero() {
    let mut setup = lighting_state(0, 1 << 9, 1 << 2);
    light(
        &mut setup,
        0,
        [200; 4],
        [f32::NAN, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, 1.0],
    );
    assert_eq!(
        colour0(&setup.state(), normal_vertex([0.0, 0.0, 1.0])),
        [0.0; 4]
    );
}

#[test]
fn normal_matrix_index_is_modulo_32() {
    let identity = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let mut setup = lighting_state(1, 0, 1 << 2);
    setup.xf(132, &identity);
    setup.xf(0x403, &[0.0; 9]);
    light(
        &mut setup,
        0,
        [200; 4],
        [0.0; 3],
        [0.0; 3],
        [1.0, 0.0, -0.5],
        [0.0; 3],
    );
    let mut input = normal_vertex([1.0, 0.0, 0.0]);
    close(colour0(&setup.state(), input)[0], 200.0);
    input.position_matrix = 33;
    close(colour0(&setup.state(), input)[0], 0.0);
    setup.xf(0x403, &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
    close(colour0(&setup.state(), input)[0], 200.0);
}
