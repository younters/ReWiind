mod common;
use common::*;
use alchemii_dsp::Core;

fn setup(word: u16) -> Core {
    let mut core = program(&[word]);
    ax(&mut core, 0, 3, 0xFFFE);
    ax(&mut core, 1, 4, 3);
    core.set_accumulator(0, -0x2_0000);
    core.set_accumulator(1, 0x1234_0000);
    core.set_status(0x2000);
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
fn plain_multiplies_honour_am() {
    for (word, undoubled) in [
        (0x9000, -6),
        (0x8300, 9),
        (0xA000, -6),
        (0xA800, -8),
        (0xB000, 9),
        (0xB800, 12),
        (0xC000, -6),
        (0xC800, -8),
    ] {
        for am in [0, 1] {
            let mut core = setup(word);
            core.set_status(am << 13);
            core.step(&mut TestBus::new());
            let expected = if am == 0 { undoubled * 2 } else { undoubled };
            assert_eq!(core.product(), expected, "{word:04X} AM={am}");
            assert_eq!(core.register(23), 0);
            assert_eq!(flags(&core), 0, "{word:04X}");
        }
    }
}

#[test]
fn su_only_changes_low_halves_of_mulx_family() {
    for su in [0, 1] {
        let mut core = setup(0xA000);
        core.set_status(0x2000 | su << 15);
        core.step(&mut TestBus::new());
        assert_eq!(core.product(), if su == 0 { -6 } else { 0xFFFE * 3 });

        let mut core = setup(0xB800);
        core.set_status(0x2000 | su << 15);
        core.step(&mut TestBus::new());
        assert_eq!(core.product(), 12);

        let mut core = setup(0x9000);
        core.set_status(0x2000 | su << 15);
        core.step(&mut TestBus::new());
        assert_eq!(core.product(), -6);

        let mut core = setup(0xC000);
        core.set_status(0x2000 | su << 15);
        core.step(&mut TestBus::new());
        assert_eq!(core.product(), -6);
    }
}

#[test]
fn multiply_accumulate_and_subtract_forms() {
    for (word, signed_result) in [
        (0xF200, -6),
        (0xE000, -6),
        (0xE800, -6),
        (0xF600, 6),
        (0xE400, 6),
        (0xEC00, 6),
    ] {
        for am in [0, 1] {
            let mut core = setup(word);
            core.set_status(am << 13);
            product(&mut core, 5);
            core.step(&mut TestBus::new());
            let scaled = if am == 0 {
                signed_result * 2
            } else {
                signed_result
            };
            let expected = 5 + scaled;
            assert_eq!(core.product(), expected, "{word:04X} AM={am}");
            assert_eq!(flags(&core), 0);
        }
    }
}

#[test]
fn msubx_and_maddx_use_su() {
    for su in [0, 1] {
        let mut core = setup(0xE000);
        core.set_status(0x2000 | su << 15);
        product(&mut core, 5);
        core.step(&mut TestBus::new());
        assert_eq!(core.product(), if su == 0 { -1 } else { 5 + 0xFFFE * 3 });

        let mut core = setup(0xE400);
        core.set_status(0x2000 | su << 15);
        product(&mut core, 5);
        core.step(&mut TestBus::new());
        assert_eq!(core.product(), if su == 0 { 11 } else { 5 - 0xFFFE * 3 });
    }
}

#[test]
fn multiply_move_z_add_and_move_use_old_product() {
    for word in [
        0x9200, 0xA200, 0xC300, 0x9400, 0xA400, 0xC500, 0x9600, 0xA600, 0xC700,
    ] {
        let mut core = setup(word);
        product(&mut core, if (word >> 9) & 3 == 1 { 0x1_8000 } else { 5 });
        let destination = ((word >> 8) & 1) as usize;
        core.set_accumulator(destination, 7);
        core.step(&mut TestBus::new());
        let operation = (word >> 9) & 3;
        let expected = match operation {
            1 => 0x2_0000,
            2 => 12,
            _ => 5,
        };
        assert_eq!(core.accumulator(destination), expected, "{word:04X}");
        assert_eq!(flags(&core), 0x20, "{word:04X}");
        assert_eq!(core.product(), -6, "{word:04X}");
    }
}

#[test]
fn mulac_reports_accumulator_addition_overflow() {
    let mut core = setup(0x9400);
    core.set_accumulator(0, (1_i64 << 39) - 1);
    product(&mut core, 1);
    core.step(&mut TestBus::new());
    assert_eq!(core.accumulator(0), -(1_i64 << 39));
    assert_eq!(flags(&core), 0xBA);
}

#[test]
fn clrp_has_zero_numeric_product_and_documented_halves() {
    let mut core = setup(0x8400);
    product(&mut core, 123);
    core.step(&mut TestBus::new());
    assert_eq!(core.product(), 0);
    assert_eq!(core.register(20), 0);
    assert_eq!(core.register(21), 0xFFF0);
    assert_eq!(core.register(22), 0x00FF);
    assert_eq!(core.register(23), 0x0010);
    assert_eq!(flags(&core), 0);
}
