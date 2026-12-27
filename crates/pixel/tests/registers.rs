use alchemii_pixel::Registers;

mod common;

fn colour_bits(value: [i32; 4]) -> (u32, u32) {
    let bits = value.map(|channel| (channel as u32) & 0x7FF);
    (bits[0] | (bits[3] << 12), bits[2] | (bits[1] << 12))
}

#[test]
fn starts_zero_and_ignores_other_addresses() {
    let mut registers = Registers::default();
    assert_eq!(registers, Registers::new());
    for index in 0..4 {
        assert_eq!(registers.colour(index), [0; 4]);
        assert_eq!(registers.constant(index), [0; 4]);
    }
    registers.write(0xDF, 0xFFFFFF);
    registers.write(0xE8, 0xFFFFFF);
    registers.write(0xFF, 0xFFFFFF);
    assert_eq!(registers, Registers::new());
    assert_eq!(registers.colour(usize::MAX), [0; 4]);
    assert_eq!(registers.constant(usize::MAX), [0; 4]);
}

#[test]
fn low_halves_are_held_independently_and_high_halves_commit() {
    let mut registers = Registers::new();
    let first = colour_bits([291, -300, 973, 245]);
    let second = colour_bits([-1024, 1023, -1023, 1022]);
    registers.write(0xE0, first.0);
    registers.write(0xE2, second.0);
    assert_eq!(registers.colour(0), [0; 4]);
    assert_eq!(registers.colour(1), [0; 4]);

    registers.write(0xE1, first.1 | 0xFF000000);
    assert_eq!(registers.colour(0), [291, -300, 973, 245]);
    assert_eq!(registers.colour(1), [0; 4]);
    registers.write(0xE3, second.1);
    assert_eq!(registers.colour(1), [-1024, 1023, -1023, 1022]);
    assert_eq!(registers.colour(2), [0; 4]);
}

#[test]
fn low_type_bit_is_ignored_and_constants_share_the_same_addresses() {
    let mut registers = Registers::new();
    let (low, high) = colour_bits([513, 786, 291, -938]);
    registers.write(0xE0, low | 0x0080_0000);
    registers.write(0xE1, high);
    assert_eq!(registers.colour(0), [513, 786, 291, -938]);
    assert_eq!(registers.constant(0), [0; 4]);

    registers.write(0xE1, high | 0x0080_0000);
    assert_eq!(registers.colour(0), [513, 786, 291, -938]);
    assert_eq!(registers.constant(0), [1, 18, 35, 86]);

    registers.write(0xE0, 0x003F_F3FF);
    registers.write(0xE1, 0x00BF_F3FF);
    assert_eq!(registers.constant(0), [255, 255, 255, 255]);
    assert_eq!(registers.colour(0), [513, 786, 291, -938]);

    registers.write(0xE1, 0x003F_F3FF);
    assert_eq!(registers.colour(0), [1023, 1023, 1023, 1023]);
    assert_eq!(registers.constant(0), [255, 255, 255, 255]);
}

#[test]
fn sign_extension_and_field_positions_are_checked_in_every_channel() {
    let mut registers = Registers::new();
    common::set_colour(&mut registers, 0, [1023, -1, -1023, -1024]);
    assert_eq!(registers.colour(0), [1023, -1, -1023, -1024]);
    common::set_colour(&mut registers, 1, [-0x400, 0x400, -0x200, 0x200]);
    assert_eq!(registers.colour(1), [-1024, -1024, -512, 512]);
    common::set_colour(&mut registers, 2, [0x123, 0x312, 0x211, -597]);
    assert_eq!(registers.colour(2), [291, 786, 529, -597]);
}

#[test]
fn the_fourth_pair_commits_colour_three_and_k3() {
    let mut registers = Registers::new();
    registers.write(0xE6, 0x0012_3456);
    registers.write(0xE7, 0x0076_5432);
    assert_eq!(registers.colour(3), [-938, -155, -974, 291]);
    registers.write(0xE7, 0x00F6_5432);
    assert_eq!(registers.constant(3), [0x56, 0x65, 0x32, 0x23]);
    assert_eq!(registers.colour(3), [-938, -155, -974, 291]);
}

#[test]
fn a_high_write_without_a_new_low_uses_the_held_low_half() {
    let mut registers = Registers::new();
    let (low, high) = colour_bits([17, 34, 51, 68]);
    registers.write(0xE4, low);
    registers.write(0xE5, high);
    registers.write(0xE5, colour_bits([17, 35, 51, 68]).1);
    assert_eq!(registers.colour(2), [17, 35, 51, 68]);
}
