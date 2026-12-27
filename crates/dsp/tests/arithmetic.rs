mod common;
use common::*;
use alchemii_dsp::{Core, Event};

fn arithmetic(word: u16) -> Core {
    let mut core = program(&[word]);
    core.set_accumulator(0, 0x2_0000);
    core.set_accumulator(1, 0x1_0000);
    ax(&mut core, 0, 3, 2);
    ax(&mut core, 1, 0xFFFD, 4);
    core
}

fn product(core: &mut Core, value: i64) {
    let value = sign40(value);
    core.set_register(20, value as u16);
    core.set_register(21, (value >> 16) as u16);
    core.set_register(22, (value >> 32) as u16);
    core.set_register(23, 0);
}

#[test]
fn accumulator_add_subtract_move_instructions() {
    let cases = [
        (0x4000, 0x4_0000, 0x20),  // ADDR ac0, ax0.l
        (0x4800, 0x5_0002, 0x20),  // ADDAX ac0, ax0
        (0x4C00, 0x3_0000, 0x20),  // ADD ac0, ac1
        (0x4E00, 0x2_0000, 0x20),  // ADDP with a cleared product
        (0x5000, 0x0_0000, 0x25),  // SUBR: zero and subtraction carry
        (0x5800, -0x1_0002, 0x28), // SUBAX
        (0x5C00, 0x1_0000, 0x21),  // SUB
        (0x5E00, 0x2_0000, 0x21),  // SUBP
        (0x6000, 0x2_0000, 0x20),  // MOVR ac0, ax0.l
        (0x6800, 0x3_0002, 0x20),  // MOVAX
        (0x6C00, 0x1_0000, 0x20),  // MOV
        (0x6E00, 0x0_0000, 0x24),  // MOVP
        (0x7000, 0x2_0002, 0x20),  // ADDAXL
        (0x7400, 0x3_0000, 0x20),  // INCM
        (0x7600, 0x2_0001, 0x20),  // INC
        (0x7800, 0x1_0000, 0x21),  // DECM
        (0x7A00, 0x1_FFFF, 0x21),  // DEC
        (0x7C00, -0x2_0000, 0x28), // NEG
        (0x7E00, 0x0_0000, 0x24),  // MOVNP
    ];
    for (word, expected, expected_flags) in cases {
        let mut core = arithmetic(word);
        assert_eq!(core.step(&mut TestBus::new()), Event::None, "{word:04X}");
        assert_eq!(core.accumulator(0), expected, "{word:04X}");
        assert_eq!(flags(&core), expected_flags, "{word:04X}");
        assert_eq!(core.accumulator(1), 0x1_0000, "{word:04X}");
    }
}

#[test]
fn immediate_arithmetic_and_comparisons() {
    for (word, immediate, expected, expected_flags) in [
        (0x0200, 3_u16, 0x5_0000, 0x20),
        (0x0403, 0, 0x5_0000, 0x20),
        (0x04FF, 0, 0x1_0000, 0x21),
    ] {
        let mut core = arithmetic(word);
        if word == 0x0200 {
            core.instruction_memory_mut()[1] = immediate;
        }
        core.step(&mut TestBus::new());
        assert_eq!(core.accumulator(0), expected, "{word:04X}");
        assert_eq!(flags(&core), expected_flags);
    }
    for (word, immediate, expected_flags) in
        [(0x0280, 1_u16, 0x21), (0x0601, 0, 0x21), (0x06FF, 0, 0x20)]
    {
        let mut core = arithmetic(word);
        core.instruction_memory_mut()[1] = immediate;
        core.step(&mut TestBus::new());
        assert_eq!(core.accumulator(0), 0x2_0000);
        assert_eq!(flags(&core), expected_flags, "{word:04X}");
    }
}

#[test]
fn addition_overflow_carry_and_neg_special_cases() {
    let mut core = arithmetic(0x4C00);
    core.set_accumulator(0, (1_i64 << 39) - 1);
    core.set_accumulator(1, 1);
    core.step(&mut TestBus::new());
    assert_eq!(core.accumulator(0), -(1_i64 << 39));
    assert_eq!(flags(&core), 0xBA);

    let mut core = arithmetic(0x4C00);
    core.set_accumulator(0, -1);
    core.set_accumulator(1, -1);
    core.step(&mut TestBus::new());
    assert_eq!(core.accumulator(0), -2);
    assert_eq!(flags(&core), 0x29);

    let mut core = arithmetic(0x7C00);
    core.set_accumulator(0, 0);
    core.step(&mut TestBus::new());
    assert_eq!(flags(&core), 0x25);

    let mut core = arithmetic(0x7C00);
    core.set_accumulator(0, -(1_i64 << 39));
    core.step(&mut TestBus::new());
    assert_eq!(core.accumulator(0), -(1_i64 << 39));
    assert_eq!(flags(&core), 0xBA);
}

#[test]
fn abs_and_mov_compute_above_s32() {
    let mut core = arithmetic(0xA100);
    core.set_accumulator(0, -5);
    core.step(&mut TestBus::new());
    assert_eq!(core.accumulator(0), 5);
    assert_eq!(flags(&core), 0x20);

    let mut core = arithmetic(0xA100);
    core.set_accumulator(0, -(1_i64 << 39));
    core.step(&mut TestBus::new());
    assert_eq!(core.accumulator(0), -(1_i64 << 39));
    assert_eq!(flags(&core), 0x38);

    let mut core = arithmetic(0x6C00);
    core.set_accumulator(1, 0x1_0000_0000);
    core.step(&mut TestBus::new());
    assert_eq!(core.accumulator(0), 0x1_0000_0000);
    assert_eq!(flags(&core), 0x30);
}

#[test]
fn logical_immediate_register_and_complement_forms() {
    let cases = [
        (0x0220, 0x00FF, 0x12CB, 0x20),
        (0x0240, 0x00FF, 0x0034, 0x20),
        (0x0260, 0x00FF, 0x12FF, 0x20),
        (0x3000, 0, 0x12CB, 0x20),
        (0x3400, 0, 0x0034, 0x20),
        (0x3800, 0, 0x12FF, 0x20),
        (0x3080, 0, 0x1D3B, 0x20),
        (0x3C00, 0, 0x0204, 0x20),
        (0x3E00, 0, 0x1F3F, 0x20),
        (0x3280, 0, 0xEDCB, 0x38),
    ];
    for (word, immediate, middle, expected_flags) in cases {
        let mut core = program(&[word, immediate]);
        core.set_accumulator(0, 0x1234_0000);
        core.set_accumulator(1, 0x0F0F_0000);
        ax(&mut core, 0, 0x00FF, 0x5555);
        core.set_status(3);
        core.step(&mut TestBus::new());
        assert_eq!(core.register(30), middle, "{word:04X}");
        assert_eq!(flags(&core), expected_flags, "{word:04X}");
    }
}

#[test]
fn logic_uses_whole_accumulator_for_as() {
    let mut core = program(&[0x0240, 0]);
    core.set_accumulator(0, 0x1_0000_0000);
    core.step(&mut TestBus::new());
    assert_eq!(flags(&core), 0x34);
}

#[test]
fn andf_and_andcf_only_change_lz() {
    for (word, initial, expected) in [(0x02A0, 0x81, 0xC1), (0x02C0, 0xC1, 0x81)] {
        let mut core = program(&[word, 0x00F0]);
        core.set_accumulator(0, 0x1200_0000);
        core.set_status(initial);
        core.step(&mut TestBus::new());
        assert_eq!(flags(&core), expected);
    }
    let mut core = program(&[0x02C0, 0x00F0]);
    core.set_accumulator(0, 0x1200_0000);
    core.set_status(0xFF);
    core.step(&mut TestBus::new());
    assert_eq!(flags(&core), 0xBF);
}

#[test]
fn cmpaxh_compares_against_shifted_signed_high_half() {
    let mut core = arithmetic(0xC100);
    core.step(&mut TestBus::new());
    assert_eq!(core.accumulator(0), 0x2_0000);
    assert_eq!(flags(&core), 0x28);
}

#[test]
fn tests_clear_and_product_moves() {
    let mut core = arithmetic(0x8200);
    core.set_accumulator(0, 7);
    core.set_accumulator(1, 3);
    core.step(&mut TestBus::new());
    assert_eq!(core.accumulator(0), 7);
    assert_eq!(flags(&core), 0x21);

    let mut core = arithmetic(0x8100);
    core.set_status(0xFF);
    core.step(&mut TestBus::new());
    assert_eq!(core.accumulator(0), 0);
    assert_eq!(flags(&core), 0xE4);

    let mut core = arithmetic(0xB100);
    core.set_accumulator(0, 0x1_0000_0000);
    core.step(&mut TestBus::new());
    assert_eq!(flags(&core), 0x30);

    let mut core = arithmetic(0x8600);
    ax(&mut core, 0, 0x8000, 0x1234);
    core.step(&mut TestBus::new());
    assert_eq!(flags(&core), 0x08);

    let mut core = arithmetic(0x8500);
    product(&mut core, 0);
    core.step(&mut TestBus::new());
    assert_eq!(flags(&core), 0x24);
}

#[test]
fn product_composition_includes_m1_plus_m2_carry() {
    let mut core = arithmetic(0x6E00);
    core.set_register(20, 0xFFFF);
    core.set_register(21, 0xFFFF);
    core.set_register(22, 0);
    core.set_register(23, 1);
    assert_eq!(core.product(), 0x1_0000_FFFF);
    core.step(&mut TestBus::new());
    assert_eq!(core.accumulator(0), 0x1_0000_FFFF);
    assert_eq!(flags(&core), 0x30);
}

#[test]
fn product_add_subtract_and_rounding_moves() {
    for (word, expected, expected_flags) in [
        (0x4E00, 0x3_8000, 0x20),
        (0x5E00, 0x8000, 0x21),
        (0x6E00, 0x1_8000, 0x20),
        (0x7E00, -0x1_8000, 0x28),
        (0xFE00, 0x2_0000, 0x20),
    ] {
        let mut core = arithmetic(word);
        product(&mut core, 0x1_8000);
        core.step(&mut TestBus::new());
        assert_eq!(core.accumulator(0), expected, "{word:04X}");
        assert_eq!(flags(&core), expected_flags);
    }
    let mut core = arithmetic(0xF800);
    product(&mut core, 0x1_8000);
    core.step(&mut TestBus::new());
    assert_eq!(core.accumulator(0), 0x5_0000);
    assert_eq!(flags(&core), 0x20);
}

#[test]
fn clrl_rounds_half_to_even() {
    for (initial, expected) in [
        (0x1_7FFF, 0x1_0000),
        (0x1_8000, 0x2_0000),
        (0x1_8001, 0x2_0000),
        (0x2_8000, 0x2_0000),
        (-0x8000, 0),
        (-0x8001, -0x1_0000),
    ] {
        let mut core = arithmetic(0xFC00);
        core.set_accumulator(0, initial);
        core.step(&mut TestBus::new());
        assert_eq!(core.accumulator(0), expected, "{initial:X}");
        assert_eq!(
            flags(&core),
            if expected == 0 {
                0x24
            } else if expected < 0 {
                0x28
            } else {
                0x20
            }
        );
    }
}

#[test]
fn immediate_and_dynamic_shifts() {
    for (word, initial, expected, expected_flags) in [
        (0x1401, 1, 2, 0x20),
        (0x1481, 1, 2, 0x20),
        (0x147F, 1, 0, 0x24),
        (0x14FF, -2, -1, 0x28),
        (0x1400, 7, 7, 0x20),
        (0x147F, 0x1_0000_0000, 0x8000_0000, 0x10),
        (0x1428, 1, 0, 0x24),
        (0x14FF, -2, -1, 0x28),
    ] {
        let mut core = arithmetic(word);
        core.set_accumulator(0, initial);
        core.step(&mut TestBus::new());
        assert_eq!(core.accumulator(0), expected, "{word:04X}");
        assert_eq!(flags(&core), expected_flags);
    }

    for (word, source, expected) in [
        (0x02CA, 1_u16, 2_i64),
        (0x02CB, 0x7F, 0),
        (0x3480, 1, 2),
        (0x3880, 0x7F, 0),
        (0x3C80, 1, 2),
        (0x3E80, 0x7F, 0),
    ] {
        let mut core = arithmetic(word);
        core.set_accumulator(0, 1);
        core.set_accumulator(1, (source as i64) << 16);
        ax(&mut core, 0, source, 0x2222);
        core.step(&mut TestBus::new());
        assert_eq!(core.accumulator(0), expected, "{word:04X}");
        assert_eq!(flags(&core), if expected == 0 { 0x24 } else { 0x20 });
    }
}

#[test]
fn sixteen_bit_shifts() {
    for (word, expected) in [(0x9100, 2), (0xF000, 0x2_0000_0000), (0xF400, 2)] {
        let mut core = arithmetic(word);
        core.set_accumulator(0, 0x2_0000);
        core.step(&mut TestBus::new());
        assert_eq!(core.accumulator(0), expected, "{word:04X}");
        assert_eq!(flags(&core), if word == 0xF000 { 0x30 } else { 0x20 });
    }
}
