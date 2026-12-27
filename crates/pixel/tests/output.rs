use alchemii_pixel::{Combiner, Registers, alpha_test, fog, output};

mod common;

use common::Bp;

fn alpha_register(a0: u8, a1: u8, op0: u8, op1: u8, logic: u8) -> u32 {
    u32::from(a0)
        | (u32::from(a1) << 8)
        | (u32::from(op0) << 16)
        | (u32::from(op1) << 19)
        | (u32::from(logic) << 22)
}

#[test]
fn alpha_test_covers_all_operators_and_logic_operations() {
    let operator_truth = [false, false, true, true, false, false, true, true];
    for (op0, &first) in operator_truth.iter().enumerate() {
        for logic in 0usize..4 {
            let never = alpha_register(0x80, 0x40, op0 as u8, 0, logic as u8);
            let expected = match logic {
                0 => false,
                1 | 2 => first,
                _ => !first,
            };
            assert_eq!(alpha_test(never, 0x80), expected, "op0={op0} logic={logic}");

            let always = alpha_register(0x80, 0x40, op0 as u8, 7, logic as u8);
            let expected = match logic {
                0 => first,
                1 => true,
                2 => !first,
                _ => first,
            };
            assert_eq!(
                alpha_test(always, 0x80),
                expected,
                "op0={op0} logic={logic}"
            );
        }
    }
    assert!(!alpha_test(alpha_register(0x80, 0x40, 2, 0, 0), 0x7F));
    assert!(!alpha_test(alpha_register(0x80, 0x40, 2, 0, 0), 0x81));
}

fn fog_float(mantissa: u32, exponent: u8, negative: bool) -> u32 {
    mantissa | (u32::from(exponent) << 11) | (u32::from(negative) << 19)
}

const COLOUR: [u8; 3] = [0x13, 0x57, 0xC9];
const FOG_COLOUR: [u8; 3] = [0xE3, 0x6B, 0x2D];
const FOG_RESULTS: [[u8; 3]; 8] = [
    COLOUR,
    COLOUR,
    [71, 92, 162],
    COLOUR,
    [175, 102, 84],
    [79, 92, 155],
    [22, 87, 198],
    [27, 87, 194],
];
const ORTHOGRAPHIC_FOG_RESULTS: [[u8; 3]; 8] = [
    COLOUR,
    COLOUR,
    [70, 91, 162],
    COLOUR,
    [174, 101, 84],
    [79, 92, 155],
    [21, 87, 199],
    [27, 87, 194],
];

#[test]
fn every_fog_type_is_checked_in_both_projections() {
    for kind in 0..8 {
        let mut perspective = [
            fog_float(0, 126, false),
            0x00FF_FFFF,
            0,
            fog_float(0, 125, false) | ((kind as u32) << 21),
            (u32::from(FOG_COLOUR[0]) << 16)
                | (u32::from(FOG_COLOUR[1]) << 8)
                | u32::from(FOG_COLOUR[2]),
        ];
        assert_eq!(fog(perspective, 0, COLOUR), FOG_RESULTS[kind]);

        perspective[3] |= 1 << 20;
        perspective[0] = fog_float(0, 127, false);
        assert_eq!(
            fog(perspective, 0x007F_FFFF, COLOUR),
            ORTHOGRAPHIC_FOG_RESULTS[kind]
        );
    }
}

#[test]
fn fog_float_uses_the_implicit_one_and_top_fraction_bits() {
    let colour_register = (u32::from(FOG_COLOUR[0]) << 16)
        | (u32::from(FOG_COLOUR[1]) << 8)
        | u32::from(FOG_COLOUR[2]);
    // Exponent 126 and fraction 1/2 encode 0.75, so F = trunc(256 * 0.75) = 192.
    let parameters = [
        fog_float(0x400, 126, false),
        0x00FF_FFFF,
        0,
        2 << 21,
        colour_register,
    ];
    assert_eq!(fog(parameters, 0, COLOUR), [175, 102, 84]);
}

#[test]
fn fog_nan_counts_as_zero_before_clamping() {
    let colour_register = (u32::from(FOG_COLOUR[0]) << 16)
        | (u32::from(FOG_COLOUR[1]) << 8)
        | u32::from(FOG_COLOUR[2]);
    let nan = fog_float(0x400, 255, false);
    assert_eq!(
        fog(
            [
                nan,
                0x00FF_FFFF,
                0,
                fog_float(0, 125, true) | (4 << 21),
                colour_register
            ],
            0,
            COLOUR,
        ),
        [175, 102, 84]
    );

    // Orthographic infinity times zero is NaN; the pre-clamp result counts as zero.
    let infinity = fog_float(0, 255, false);
    assert_eq!(
        fog(
            [
                infinity,
                0,
                0,
                (1 << 20) | fog_float(0, 125, true) | (4 << 21),
                colour_register,
            ],
            0,
            COLOUR,
        ),
        COLOUR
    );
    assert_eq!(
        fog(
            [infinity, 0, 0, (1 << 20) | (2 << 21), colour_register],
            0x00FF_FFFF,
            COLOUR,
        ),
        FOG_COLOUR
    );
}

#[test]
fn fog_handles_zero_denominator_shifting_and_signed_parameters() {
    let colour_register = (u32::from(FOG_COLOUR[0]) << 16)
        | (u32::from(FOG_COLOUR[1]) << 8)
        | u32::from(FOG_COLOUR[2]);
    let zero_denominator = [
        fog_float(0, 127, false),
        0,
        0,
        fog_float(0, 125, false) | (2 << 21),
        colour_register,
    ];
    assert_eq!(fog(zero_denominator, 0, COLOUR), [175, 102, 84]);

    let shifted = [
        fog_float(0, 127, false),
        0x00FF_FFFF,
        1,
        2 << 21,
        colour_register,
    ];
    assert_eq!(fog(shifted, 0x00FF_FFFE, COLOUR), FOG_COLOUR);

    let negative = [
        fog_float(0, 126, true),
        0x00FF_FFFF,
        0,
        fog_float(0, 125, true) | (2 << 21),
        colour_register,
    ];
    assert_eq!(fog(negative, 0, COLOUR), COLOUR);
    let negative_to_half = [
        fog_float(0, 126, true),
        0x00FF_FFFF,
        0,
        fog_float(0, 127, true) | (2 << 21),
        colour_register,
    ];
    assert_eq!(fog(negative_to_half, 0, COLOUR), [123, 97, 123]);
}

const SOURCE: [u8; 4] = [0x35, 0x9A, 0xE7, 0x4C];
const DESTINATION: [u8; 4] = [0xC2, 0x1D, 0x68, 0xA6];
const MASKS: u32 = 0x18;

const SOURCE_FACTORS: [[u8; 4]; 8] = [
    [0; 4],
    SOURCE,
    [40, 17, 93, 49],
    [12, 136, 137, 26],
    [15, 45, 68, 22],
    [37, 108, 162, 53],
    [34, 100, 150, 49],
    [18, 53, 80, 26],
];

const DESTINATION_FACTORS: [[u8; 4]; 8] = [
    [0; 4],
    DESTINATION,
    [40, 17, 94, 49],
    [153, 11, 9, 116],
    [57, 8, 30, 49],
    [136, 20, 73, 116],
    [126, 18, 67, 108],
    [67, 10, 36, 57],
];

#[test]
fn every_blend_factor_is_checked_on_each_side() {
    for factor in 0usize..8 {
        let factor_bits = factor as u32;
        let mode = 1 | MASKS | (factor_bits << 8);
        assert_eq!(output(mode, 0, SOURCE, DESTINATION), SOURCE_FACTORS[factor]);
        let mode = 1 | MASKS | (factor_bits << 5);
        assert_eq!(
            output(mode, 0, SOURCE, DESTINATION),
            DESTINATION_FACTORS[factor]
        );
    }
    let sum = 1 | MASKS | (1 << 8) | (1 << 5);
    assert_eq!(output(sum, 0, SOURCE, DESTINATION), [247, 183, 255, 242]);
    let subtract = 1 | MASKS | (1 << 11) | (7 << 8) | (7 << 5);
    assert_eq!(output(subtract, 0, SOURCE, DESTINATION), [141, 0, 0, 90]);
}

#[test]
fn all_logic_operations_apply_to_all_four_channels() {
    let expected = [
        [0; 4],
        [0, 24, 96, 4],
        [53, 130, 135, 72],
        SOURCE,
        [194, 5, 8, 162],
        DESTINATION,
        [247, 135, 143, 234],
        [247, 159, 239, 238],
        [8, 96, 16, 17],
        [8, 120, 112, 21],
        [61, 226, 151, 89],
        [61, 250, 247, 93],
        [202, 101, 24, 179],
        [202, 125, 120, 183],
        [255, 231, 159, 251],
        [255; 4],
    ];
    for (operation, &expected_value) in expected.iter().enumerate() {
        let mode = 2 | MASKS | ((operation as u32) << 12);
        assert_eq!(output(mode, 0, SOURCE, DESTINATION), expected_value);
    }
    let blend_wins = 3 | MASKS | (1 << 8) | (15 << 12);
    assert_eq!(output(blend_wins, 0, SOURCE, DESTINATION), SOURCE);
}

#[test]
fn masks_and_constant_alpha_are_applied_after_the_pixel_operation() {
    assert_eq!(output(0, 0, SOURCE, DESTINATION), DESTINATION);
    assert_eq!(output(8, 0, SOURCE, DESTINATION), [0x35, 0x9A, 0xE7, 0xA6]);
    assert_eq!(output(16, 0, SOURCE, DESTINATION), [0xC2, 0x1D, 0x68, 0x4C]);
    assert_eq!(output(MASKS, 0, SOURCE, DESTINATION), SOURCE);
    assert_eq!(
        output(8, 0x01E1, SOURCE, DESTINATION),
        [0x35, 0x9A, 0xE7, 0xA6]
    );
    assert_eq!(
        output(16, 0x01E1, SOURCE, DESTINATION),
        [0xC2, 0x1D, 0x68, 0xE1]
    );
    assert_eq!(
        output(MASKS, 0x01E1, SOURCE, DESTINATION),
        [0x35, 0x9A, 0xE7, 0xE1]
    );
    assert_eq!(
        output(1 | 8 | (1 << 11), 0x01E1, SOURCE, DESTINATION),
        [141, 0, 0, 0xA6]
    );
    assert_eq!(
        output(2 | 8 | (3 << 12), 0x01E1, SOURCE, DESTINATION),
        [0x35, 0x9A, 0xE7, 0xA6]
    );
    assert_eq!(
        output(2 | MASKS | (3 << 12), 0x01E1, SOURCE, DESTINATION),
        [0x35, 0x9A, 0xE7, 0xE1]
    );
    assert_eq!(
        output(0, 0, SOURCE, [0xC2, 0x1D, 0x68, 255]),
        [0xC2, 0x1D, 0x68, 255]
    );
}

fn next_random(state: &mut u64) -> u32 {
    *state = state
        .wrapping_mul(0x4D595DF4D0F33173)
        .wrapping_add(0x9E3779B97F4A7C15);
    (*state >> 32) as u32
}

#[test]
fn deterministic_random_inputs_never_panic() {
    let mut state = 0x0123_4567_89AB_CDEF;
    let mut registers = Registers::new();
    for _ in 0..4096 {
        registers.write(next_random(&mut state) as u8, next_random(&mut state));
        let index = next_random(&mut state) as usize;
        let _ = registers.colour(index);
        let _ = registers.constant(index);
    }
    for _ in 0..1024 {
        let mut bp = Bp::new();
        for register in &mut bp.0 {
            *register = next_random(&mut state);
        }
        let combiner = Combiner::new(&|register| bp.0[register as usize], &registers);
        for stage in 0..20 {
            let _ = combiner.stage_input(stage);
        }
        let mut raster = [[0; 4]; 2];
        let mut texels = [[0; 4]; 16];
        let mut bumps = [0; 16];
        for channel in &mut raster {
            *channel = core::array::from_fn(|_| next_random(&mut state) as u8);
        }
        for texel in &mut texels {
            *texel = core::array::from_fn(|_| next_random(&mut state) as u8);
        }
        for bump in &mut bumps {
            *bump = next_random(&mut state) as u8;
        }
        let _ = combiner.run(raster, &texels, &bumps);
        let _ = alpha_test(next_random(&mut state), next_random(&mut state) as u8);
        let _ = fog(
            [
                next_random(&mut state),
                next_random(&mut state),
                next_random(&mut state),
                next_random(&mut state),
                next_random(&mut state),
            ],
            next_random(&mut state),
            core::array::from_fn(|_| next_random(&mut state) as u8),
        );
        let _ = output(
            next_random(&mut state),
            next_random(&mut state),
            core::array::from_fn(|_| next_random(&mut state) as u8),
            core::array::from_fn(|_| next_random(&mut state) as u8),
        );
    }
}
