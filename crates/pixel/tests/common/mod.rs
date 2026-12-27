#![allow(dead_code)]

use alchemii_pixel::{Combiner, Registers};

#[derive(Clone, Copy)]
pub struct Bp(pub [u32; 256]);

impl Bp {
    pub fn new() -> Self {
        Self([0; 256])
    }

    pub fn set(&mut self, register: u8, value: u32) {
        self.0[register as usize] = value;
    }
}

impl Default for Bp {
    fn default() -> Self {
        Self::new()
    }
}

pub fn combiner(registers: &Registers, bp: &Bp) -> Combiner {
    Combiner::new(&|register| bp.0[register as usize], registers)
}

pub fn run_one(registers: &Registers, bp: &Bp, raster: [u8; 4], texel: [u8; 4]) -> [u8; 4] {
    let mut texels = [[0; 4]; 16];
    texels[0] = texel;
    combiner(registers, bp).run([raster, [0; 4]], &texels, &[0; 16])
}

pub fn colour_stage(
    sources: [u8; 4],
    bias: u8,
    subtract: bool,
    clamp: bool,
    shift: u8,
    destination: u8,
) -> u32 {
    u32::from(sources[3])
        | (u32::from(sources[2]) << 4)
        | (u32::from(sources[1]) << 8)
        | (u32::from(sources[0]) << 12)
        | (u32::from(bias) << 16)
        | (u32::from(subtract) << 18)
        | (u32::from(clamp) << 19)
        | (u32::from(shift) << 20)
        | (u32::from(destination) << 22)
}

pub fn alpha_stage(
    sources: [u8; 4],
    bias: u8,
    subtract: bool,
    clamp: bool,
    shift: u8,
    destination: u8,
) -> u32 {
    u32::from(sources[3]) << 4
        | (u32::from(sources[2]) << 7)
        | (u32::from(sources[1]) << 10)
        | (u32::from(sources[0]) << 13)
        | (u32::from(bias) << 16)
        | (u32::from(subtract) << 18)
        | (u32::from(clamp) << 19)
        | (u32::from(shift) << 20)
        | (u32::from(destination) << 22)
}

pub fn set_colour(registers: &mut Registers, index: u8, value: [i32; 4]) {
    let bits = value.map(|channel| (channel as u32) & 0x7FF);
    registers.write(0xE0 + 2 * index, bits[0] | (bits[3] << 12));
    registers.write(0xE1 + 2 * index, bits[2] | (bits[1] << 12));
}

pub fn set_constant(registers: &mut Registers, index: u8, value: [u8; 4]) {
    registers.write(
        0xE0 + 2 * index,
        u32::from(value[0]) | (u32::from(value[3]) << 12),
    );
    registers.write(
        0xE1 + 2 * index,
        0x0080_0000 | u32::from(value[2]) | (u32::from(value[1]) << 12),
    );
}

pub fn input_registers() -> Registers {
    let mut registers = Registers::new();
    set_colour(&mut registers, 1, [513, 786, 291, -938]);
    set_colour(&mut registers, 2, [241, 482, 723, -844]);
    set_colour(&mut registers, 3, [85, 170, 341, -682]);
    set_constant(&mut registers, 0, [0x42, 0x97, 0xE8, 0x1B]);
    registers
}
