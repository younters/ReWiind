use alchemii_pixel::{Registers, StageInput};

mod common;

use common::{
    Bp, alpha_stage, colour_stage, combiner, input_registers, run_one, set_colour, set_constant,
};

const RASTER: [u8; 4] = [0xA5, 0x3C, 0x6F, 0xD2];
const TEXEL: [u8; 4] = [0x39, 0x8E, 0xC7, 0x56];

fn basic_bp(colour: u32, alpha: u32) -> Bp {
    let mut bp = Bp::new();
    bp.set(0xC0, colour);
    bp.set(0xC1, alpha);
    bp.set(0xF6, 4 | (12 << 4) | (28 << 9));
    bp.set(0xF7, 14);
    for table in 1..4u8 {
        bp.set(0xF6 + 2 * table, 4);
        bp.set(0xF7 + 2 * table, 14);
    }
    bp
}

#[test]
fn stage_count_and_raster_selections_are_decoded() {
    let registers = Registers::new();
    for ntev in 0..16 {
        let mut bp = Bp::new();
        bp.set(0x00, ntev << 10);
        bp.set(
            0x28,
            3 | (5 << 3) | (1 << 6) | (6 << 7) | (7 << 12) | (2 << 15) | (1 << 19),
        );
        let combiner = combiner(&registers, &bp);
        assert_eq!(combiner.stages(), ntev as usize + 1);
        assert_eq!(
            combiner.stage_input(0),
            StageInput {
                map: 3,
                coordinate: 5,
                enabled: true,
                channel: 6,
            }
        );
        if ntev >= 1 {
            assert_eq!(
                combiner.stage_input(1),
                StageInput {
                    map: 7,
                    coordinate: 2,
                    enabled: false,
                    channel: 1,
                }
            );
        }
        assert_eq!(
            combiner.stage_input(usize::MAX),
            StageInput {
                map: 0,
                coordinate: 0,
                enabled: false,
                channel: 0,
            }
        );
    }
}

const COLOUR_INPUTS: [[u8; 4]; 16] = [
    [0, 0, 0, 0],
    [0, 0, 0, 0],
    [1, 18, 35, 86],
    [86, 86, 86, 86],
    [241, 226, 211, 180],
    [180, 180, 180, 180],
    [85, 170, 85, 86],
    [86, 86, 86, 86],
    TEXEL,
    [86, 86, 86, 86],
    RASTER,
    [210, 210, 210, 210],
    [255, 255, 255, 255],
    [128, 128, 128, 128],
    [0x42, 0x97, 0xE8, 0x1B],
    [0, 0, 0, 0],
];

const COLOUR_D_CLAMPED: [[u8; 4]; 16] = [
    [0, 0, 0, 0],
    [0, 0, 0, 0],
    [255, 255, 255, 0],
    [0, 0, 0, 0],
    [241, 255, 255, 0],
    [0, 0, 0, 0],
    [85, 170, 255, 0],
    [0, 0, 0, 0],
    TEXEL,
    [86, 86, 86, 86],
    RASTER,
    [210, 210, 210, 210],
    [255, 255, 255, 255],
    [128, 128, 128, 128],
    [0x42, 0x97, 0xE8, 0x1B],
    [0, 0, 0, 0],
];

#[test]
fn every_colour_input_code_works_in_each_position() {
    let registers = input_registers();
    for code in 0usize..16 {
        let code_byte = code as u8;
        let a = colour_stage([code_byte, 15, 15, 15], 0, false, false, 0, 0);
        assert_eq!(
            &run_one(&registers, &basic_bp(a, 0), RASTER, TEXEL)[..3],
            &COLOUR_INPUTS[code][..3]
        );

        let b = colour_stage([15, code_byte, 12, 15], 0, false, false, 0, 0);
        assert_eq!(
            &run_one(&registers, &basic_bp(b, 0), RASTER, TEXEL)[..3],
            &COLOUR_INPUTS[code][..3]
        );

        let c = colour_stage([15, 15, code_byte, 15], 3, true, true, 0, 0);
        assert_eq!(
            &run_one(&registers, &basic_bp(c, 0), RASTER, TEXEL)[..3],
            &COLOUR_INPUTS[code][..3]
        );

        let d = colour_stage([15, 15, 15, code_byte], 0, false, true, 0, 0);
        assert_eq!(
            &run_one(&registers, &basic_bp(d, 0), RASTER, TEXEL)[..3],
            &COLOUR_D_CLAMPED[code][..3],
            "code={code}"
        );
    }
}

const ALPHA_INPUTS: [u8; 8] = [0, 86, 180, 86, 86, 210, 27, 0];
const ALPHA_B_INPUTS: [u8; 8] = [0, 86, 180, 86, 86, 210, 255, 0];
const ALPHA_A_HALF: [u8; 8] = [0, 43, 89, 43, 43, 104, 64, 0];
const ALPHA_D_CLAMPED: [u8; 8] = [0, 0, 0, 0, 86, 210, 27, 0];

#[test]
fn every_alpha_input_code_works_in_each_position() {
    let registers = input_registers();
    for code in 0usize..8 {
        let code_byte = code as u8;
        let a = alpha_stage([code_byte, 7, 6, 7], 0, false, false, 0, 0);
        let mut bp = basic_bp(0, a);
        bp.set(0xF6, 4 | (12 << 4) | (4 << 9));
        assert_eq!(
            run_one(&registers, &bp, RASTER, TEXEL)[3],
            ALPHA_A_HALF[code],
            "code={code}"
        );

        let b = alpha_stage([7, code_byte, 6, 7], 0, false, false, 0, 0);
        let mut bp = basic_bp(0, b);
        bp.set(0xF6, 4 | (12 << 4));
        assert_eq!(
            run_one(&registers, &bp, RASTER, TEXEL)[3],
            ALPHA_B_INPUTS[code],
            "code={code}"
        );

        let c = alpha_stage([7, 7, code_byte, 7], 3, true, true, 0, 0);
        assert_eq!(
            run_one(&registers, &basic_bp(0, c), RASTER, TEXEL)[3],
            ALPHA_INPUTS[code]
        );

        let d = alpha_stage([7, 7, 7, code_byte], 0, false, true, 0, 0);
        assert_eq!(
            run_one(&registers, &basic_bp(0, d), RASTER, TEXEL)[3],
            ALPHA_D_CLAMPED[code]
        );
    }
}

// For each bias and shift: D = -1024, 0, 1023, each as [clamped, unclamped].
const ARITHMETIC: [[[[u8; 2]; 3]; 4]; 3] = [
    [
        [[0, 0], [0, 0], [255, 255]],
        [[0, 0], [0, 0], [255, 255]],
        [[0, 0], [0, 0], [255, 255]],
        [[0, 0], [0, 0], [255, 255]],
    ],
    [
        [[0, 128], [128, 128], [255, 255]],
        [[0, 0], [255, 0], [255, 255]],
        [[0, 0], [255, 0], [255, 255]],
        [[0, 64], [64, 64], [255, 63]],
    ],
    [
        [[0, 0], [0, 128], [255, 127]],
        [[0, 0], [0, 0], [255, 255]],
        [[0, 0], [0, 0], [255, 255]],
        [[0, 192], [0, 192], [255, 191]],
    ],
];

#[test]
fn every_arithmetic_bias_shift_subtract_and_clamp_combination_is_covered() {
    for (bias, bias_cases) in ARITHMETIC.iter().enumerate() {
        for (shift, shift_cases) in bias_cases.iter().enumerate() {
            for subtract in [false, true] {
                for clamp in [false, true] {
                    for (column, d) in [-1024, 0, 1023].into_iter().enumerate() {
                        let mut registers = Registers::new();
                        set_colour(&mut registers, 1, [d; 4]);
                        let stage = colour_stage(
                            [15, 15, 15, 2],
                            bias as u8,
                            subtract,
                            clamp,
                            shift as u8,
                            0,
                        );
                        let expected = shift_cases[column][if clamp { 0 } else { 1 }];
                        assert_eq!(
                            run_one(&registers, &basic_bp(stage, 0), RASTER, TEXEL),
                            [expected, expected, expected, 0],
                            "bias={bias} shift={shift} subtract={subtract} clamp={clamp} d={d}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn arithmetic_reaches_the_exact_unclamped_boundaries() {
    for (bias, shift, d, clamped, unclamped) in [
        (0, 0, -1024, 0, 0),
        (0, 1, -512, 0, 0),
        (0, 2, -256, 0, 0),
        (2, 0, -896, 0, 0),
        (1, 0, 896, 255, 255),
        (0, 1, 512, 255, 255),
        (0, 2, 256, 255, 255),
    ] {
        for subtract in [false, true] {
            for clamp in [false, true] {
                let mut registers = Registers::new();
                set_colour(&mut registers, 1, [d; 4]);
                let stage = colour_stage([15, 15, 15, 2], bias, subtract, clamp, shift, 0);
                let expected = if clamp { clamped } else { unclamped };
                assert_eq!(
                    run_one(&registers, &basic_bp(stage, 0), RASTER, TEXEL),
                    [expected, expected, expected, 0]
                );
            }
        }
    }
}

#[test]
fn interpolation_rounding_subtract_and_divide_by_two_are_exact() {
    let mut registers = Registers::new();
    set_colour(&mut registers, 1, [200; 4]);
    set_colour(&mut registers, 2, [100; 4]);
    let c256 = colour_stage([2, 4, 12, 15], 0, false, true, 0, 0);
    assert_eq!(
        run_one(&registers, &basic_bp(c256, 0), RASTER, TEXEL),
        [100, 100, 100, 0]
    );

    set_colour(&mut registers, 1, [128; 4]);
    let rounded = colour_stage([12, 15, 13, 2], 0, false, true, 0, 0);
    let subtracted = colour_stage([12, 15, 13, 2], 0, true, true, 0, 0);
    assert_eq!(
        run_one(&registers, &basic_bp(rounded, 0), RASTER, TEXEL),
        [255, 255, 255, 0]
    );
    assert_eq!(
        run_one(&registers, &basic_bp(subtracted, 0), RASTER, TEXEL),
        [1, 1, 1, 0]
    );

    set_colour(&mut registers, 1, [201; 4]);
    set_colour(&mut registers, 2, [100; 4]);
    set_colour(&mut registers, 3, [200; 4]);
    for (shift, subtract, clamp, d, expected) in [
        (0, false, true, 200, 255),
        (0, true, true, 200, 50),
        (1, false, false, 0, 44),
        (1, true, false, 0, 212),
        (2, false, false, 0, 88),
        (2, true, false, 0, 168),
        (3, false, true, 200, 175),
        (3, true, true, 200, 25),
    ] {
        set_colour(&mut registers, 3, [d; 4]);
        let stage = colour_stage([2, 4, 13, 6], 0, subtract, clamp, shift, 0);
        assert_eq!(
            run_one(&registers, &basic_bp(stage, 0), RASTER, TEXEL),
            [expected, expected, expected, 0],
            "shift={shift} subtract={subtract} clamp={clamp}"
        );
    }
}

fn compare_registers(left: [i32; 4], right: [i32; 4]) -> Registers {
    let mut registers = Registers::new();
    set_colour(&mut registers, 1, left);
    set_colour(&mut registers, 2, right);
    set_constant(&mut registers, 0, [10, 20, 30, 40]);
    registers
}

const COMPARE_VARIANTS: [([i32; 4], [i32; 4]); 4] = [
    ([15, 32, 49, 77], [14, 32, 49, 77]),
    ([15, 32, 49, 77], [15, 31, 49, 77]),
    ([15, 32, 49, 77], [15, 32, 48, 77]),
    ([15, 32, 49, 77], [15, 32, 49, 77]),
];

#[test]
fn every_colour_compare_mode_and_operator_checks_each_channel() {
    let constant = [10, 20, 30, 0];
    let greater = [
        [constant, [0; 4], [0; 4], [0; 4]],
        [constant, constant, [0; 4], [0; 4]],
        [constant, constant, constant, [0; 4]],
        [[10, 0, 0, 0], [0, 20, 0, 0], [0, 0, 30, 0], [0; 4]],
    ];
    let equal_expected = [
        [[0; 4], constant, constant, constant],
        [[0; 4], [0; 4], constant, constant],
        [[0; 4], [0; 4], [0; 4], constant],
        [[0, 20, 30, 0], [10, 0, 30, 0], [10, 20, 0, 0], constant],
    ];
    for (variant, (left, right)) in COMPARE_VARIANTS.into_iter().enumerate() {
        let registers = compare_registers(left, right);
        for shift in 0usize..4 {
            let stage = colour_stage([2, 4, 14, 15], 3, false, true, shift as u8, 0);
            assert_eq!(
                run_one(&registers, &basic_bp(stage, 0), RASTER, TEXEL),
                greater[shift][variant]
            );
            let equal = colour_stage([2, 4, 14, 15], 3, true, true, shift as u8, 0);
            let expected = equal_expected[shift][variant];
            assert_eq!(
                run_one(&registers, &basic_bp(equal, 0), RASTER, TEXEL),
                expected,
                "variant={variant} shift={shift}"
            );
        }
    }
}

#[test]
fn alpha_compare_uses_colour_operands_for_modes_zero_to_two() {
    let greater_alpha = [
        [true, false, false, false],
        [true, true, false, false],
        [true, true, true, false],
    ];
    let equal_alpha = [
        [false, true, true, true],
        [false, false, true, true],
        [false, false, false, true],
    ];
    for (variant, (left, right)) in COMPARE_VARIANTS.into_iter().enumerate() {
        let registers = compare_registers(left, right);
        for shift in 0usize..3 {
            let stage = alpha_stage([7, 7, 6, 7], 3, false, true, shift as u8, 0);
            let bp = basic_bp(colour_stage([2, 4, 15, 15], 0, false, true, 0, 0), stage);
            assert_eq!(
                run_one(&registers, &bp, RASTER, TEXEL)[3],
                if greater_alpha[shift][variant] { 40 } else { 0 },
                "variant={variant} shift={shift}"
            );
            let equal = alpha_stage([7, 7, 6, 7], 3, true, true, shift as u8, 0);
            let bp = basic_bp(colour_stage([2, 4, 15, 15], 0, false, true, 0, 0), equal);
            assert_eq!(
                run_one(&registers, &bp, RASTER, TEXEL)[3],
                if equal_alpha[shift][variant] { 40 } else { 0 },
                "variant={variant} shift={shift}"
            );
        }
    }
    let registers = compare_registers([0; 4], [0; 4]);
    let stage = alpha_stage([5, 4, 6, 7], 3, false, true, 3, 0);
    assert_eq!(
        run_one(&registers, &basic_bp(0, stage), RASTER, TEXEL)[3],
        40
    );
    let equal = alpha_stage([5, 4, 6, 7], 3, true, true, 3, 0);
    let mut equal_texel = TEXEL;
    equal_texel[3] = RASTER[3];
    assert_eq!(
        run_one(&registers, &basic_bp(0, equal), RASTER, equal_texel)[3],
        40
    );
}

#[test]
fn destinations_chain_and_the_last_destination_need_not_be_previous() {
    let mut registers = Registers::new();
    set_colour(&mut registers, 1, [33; 4]);
    set_colour(&mut registers, 2, [44; 4]);
    set_colour(&mut registers, 3, [55; 4]);
    let mut bp = Bp::new();
    bp.set(0x00, 2 << 10);
    bp.set(0xC0, colour_stage([13, 15, 15, 15], 0, false, true, 0, 2));
    bp.set(0xC2, colour_stage([4, 15, 15, 15], 0, false, true, 0, 3));
    bp.set(0xC4, colour_stage([6, 15, 15, 15], 0, false, true, 0, 0));
    assert_eq!(run_one(&registers, &bp, RASTER, TEXEL), [128, 128, 128, 0]);

    let last = colour_stage([10, 15, 15, 15], 0, false, true, 0, 3);
    assert_eq!(
        &run_one(&registers, &basic_bp(last, 0), RASTER, TEXEL)[..3],
        &RASTER[..3]
    );
}

#[test]
fn colour_and_alpha_read_the_same_pre_stage_registers() {
    let mut registers = Registers::new();
    set_colour(&mut registers, 1, [33, 44, 55, 99]);
    let before = registers.clone();
    let colour = colour_stage([2, 15, 15, 15], 0, false, true, 0, 0);
    let alpha = alpha_stage([1, 7, 7, 7], 0, false, true, 0, 1);
    assert_eq!(
        run_one(&registers, &basic_bp(colour, alpha), RASTER, TEXEL),
        [33, 44, 55, 99]
    );
    assert_eq!(registers, before);
}

#[test]
fn colour_writes_preserve_destination_alpha_for_later_stages() {
    let mut registers = Registers::new();
    set_colour(&mut registers, 1, [10, 20, 30, 99]);
    assert_eq!(registers.colour(1), [10, 20, 30, 99]);
    let mut bp = basic_bp(
        colour_stage([10, 15, 15, 15], 0, false, true, 0, 1),
        alpha_stage([7; 4], 0, false, true, 0, 2),
    );
    bp.set(0x00, 1 << 10);
    bp.set(0xC2, colour_stage([15; 4], 0, false, true, 0, 3));
    bp.set(0xC3, alpha_stage([1, 7, 7, 7], 0, false, true, 0, 0));
    assert_eq!(run_one(&registers, &bp, RASTER, TEXEL), [0, 0, 0, 99]);
}

#[test]
fn all_four_swap_tables_apply_to_raster_and_texture() {
    let permutations = [[3, 0, 2, 1], [1, 3, 0, 2], [2, 1, 3, 0], [0, 2, 1, 3]];
    let raster = [0x11, 0x4D, 0x93, 0xE7];
    let texture = [0x26, 0x5A, 0xBE, 0xF2];
    let expected_raster = [
        [0xE7, 0x11, 0x93, 0x4D],
        [0x4D, 0xE7, 0x11, 0x93],
        [0x93, 0x4D, 0xE7, 0x11],
        [0x11, 0x93, 0x4D, 0xE7],
    ];
    let expected_texture = [
        [0xF2, 0x26, 0xBE, 0x5A],
        [0x5A, 0xF2, 0x26, 0xBE],
        [0xBE, 0x5A, 0xF2, 0x26],
        [0x26, 0xBE, 0x5A, 0xF2],
    ];
    for table in 0usize..4 {
        let table_byte = table as u8;
        let selection = permutations[table];
        let mut bp = basic_bp(
            colour_stage([10, 15, 15, 15], 0, false, true, 0, 0),
            alpha_stage([7; 4], 0, false, true, 0, 0) | u32::from(table_byte),
        );
        bp.set(0xF6 + 2 * table_byte, selection[0] | (selection[1] << 2));
        bp.set(0xF7 + 2 * table_byte, selection[2] | (selection[3] << 2));
        assert_eq!(
            &run_one(&Registers::new(), &bp, raster, texture)[..3],
            &expected_raster[table][..3]
        );

        bp.set(0xC0, colour_stage([8, 15, 15, 15], 0, false, true, 0, 0));
        bp.set(
            0xC1,
            alpha_stage([7; 4], 0, false, true, 0, 0) | (u32::from(table_byte) << 2),
        );
        assert_eq!(
            &run_one(&Registers::new(), &bp, raster, texture)[..3],
            &expected_texture[table][..3]
        );

        bp.set(0xC0, colour_stage([9, 15, 15, 15], 0, false, true, 0, 0));
        assert_eq!(
            run_one(&Registers::new(), &bp, raster, texture),
            [
                expected_texture[table][3],
                expected_texture[table][3],
                expected_texture[table][3],
                0,
            ]
        );
        bp.set(0xC0, colour_stage([11, 15, 15, 15], 0, false, true, 0, 0));
        bp.set(
            0xC1,
            alpha_stage([7; 4], 0, false, true, 0, 0) | u32::from(table_byte),
        );
        assert_eq!(
            run_one(&Registers::new(), &bp, raster, texture),
            [
                expected_raster[table][3],
                expected_raster[table][3],
                expected_raster[table][3],
                0,
            ]
        );
    }
}

#[test]
fn raster_channels_include_bump_alpha_and_normalised_bump_alpha() {
    for (channel, expected) in [
        (0, [RASTER[0], RASTER[1], RASTER[2], 0]),
        (1, [0; 4]),
        (2, [0; 4]),
        (3, [0; 4]),
        (4, [0; 4]),
        (5, [241, 241, 241, 0]),
        (6, [247, 247, 247, 0]),
        (7, [0; 4]),
    ] {
        let mut bp = basic_bp(colour_stage([10, 15, 15, 15], 0, false, true, 0, 0), 0);
        bp.set(0x28, channel << 7);
        let mut bumps = [0; 16];
        bumps[0] = 241;
        let mut texels = [[0; 4]; 16];
        texels[0] = TEXEL;
        assert_eq!(
            combiner(&Registers::new(), &bp).run([RASTER, [0; 4]], &texels, &bumps),
            expected
        );
    }
}

const K_COLOURS: [[u8; 4]; 32] = [
    [255; 4],
    [223; 4],
    [191; 4],
    [159; 4],
    [128; 4],
    [96; 4],
    [64; 4],
    [32; 4],
    [0; 4],
    [0; 4],
    [0; 4],
    [0; 4],
    [0x12, 0x47, 0x9C, 0xE1],
    [0x35, 0x68, 0xAB, 0xD4],
    [0x59, 0x7E, 0xB3, 0xF6],
    [0x6A, 0x8D, 0xC2, 0x05],
    [0x12; 4],
    [0x35; 4],
    [0x59; 4],
    [0x6A; 4],
    [0x47; 4],
    [0x68; 4],
    [0x7E; 4],
    [0x8D; 4],
    [0x9C; 4],
    [0xAB; 4],
    [0xB3; 4],
    [0xC2; 4],
    [0xE1; 4],
    [0xD4; 4],
    [0xF6; 4],
    [0x05; 4],
];

const K_ALPHAS: [u8; 32] = [
    255, 223, 191, 159, 128, 96, 64, 32, 0, 0, 0, 0, 0, 0, 0, 0, 0x12, 0x35, 0x59, 0x6A, 0x47,
    0x68, 0x7E, 0x8D, 0x9C, 0xAB, 0xB3, 0xC2, 0xE1, 0xD4, 0xF6, 0x05,
];

#[test]
fn both_ksel_halves_select_every_constant_and_component() {
    let mut registers = Registers::new();
    set_constant(&mut registers, 0, [0x12, 0x47, 0x9C, 0xE1]);
    set_constant(&mut registers, 1, [0x35, 0x68, 0xAB, 0xD4]);
    set_constant(&mut registers, 2, [0x59, 0x7E, 0xB3, 0xF6]);
    set_constant(&mut registers, 3, [0x6A, 0x8D, 0xC2, 0x05]);
    for pair in 0usize..4 {
        for parity in 0usize..2 {
            let stage_index = 2 * pair + parity;
            for select in 0usize..32 {
                let mut bp = Bp::new();
                bp.set(0x00, (stage_index as u32) << 10);
                let shift = if parity == 0 { 4 } else { 14 };
                bp.set(
                    (0xF6 + pair) as u8,
                    ((select as u32) << shift) | ((select as u32) << (shift + 5)),
                );
                bp.set(
                    (0xC0 + 2 * stage_index) as u8,
                    colour_stage([15, 15, 14, 15], 3, true, true, 0, 0),
                );
                bp.set(
                    (0xC1 + 2 * stage_index) as u8,
                    alpha_stage([7, 7, 6, 7], 3, true, true, 0, 0),
                );
                let result = run_one(&registers, &bp, RASTER, TEXEL);
                assert_eq!(
                    result,
                    [
                        K_COLOURS[select][0],
                        K_COLOURS[select][1],
                        K_COLOURS[select][2],
                        K_ALPHAS[select]
                    ]
                );
            }
        }
    }
}

#[test]
fn invalid_stage_is_disabled_when_all_sixteen_stages_are_active() {
    let mut bp = Bp::new();
    bp.set(0, 15 << 10);
    bp.set(0x2f, 64 << 12);
    let combiner = combiner(&Registers::new(), &bp);
    assert!(combiner.stage_input(15).enabled);
    assert_eq!(combiner.stage_input(16), StageInput::default());
}
