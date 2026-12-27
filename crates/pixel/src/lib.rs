//! Pure software implementations of the drawing pipeline's combiner and pixel output.
use core::cmp::Ordering;
use serde::{Deserialize, Serialize};

/// The combiner's colour registers and constants: they share BP addresses, so writes are followed here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registers {
    colours: [[i32; 4]; 4],
    constants: [[u8; 4]; 4],
    pending: [u32; 4],
}
impl Registers {
    /// Creates zeroed colour registers, constants, and pending low halves.
    pub fn new() -> Self {
        Self::default()
    }
    /// Follows BP 0xE0..=0xE7; other addresses are ignored.
    pub fn write(&mut self, register: u8, value: u32) {
        let Some(offset) = register.checked_sub(0xE0) else {
            return;
        };
        if offset >= 8 {
            return;
        }
        let index = (offset / 2) as usize;
        if offset & 1 == 0 {
            self.pending[index] = value;
            return;
        }
        let (low, high) = (self.pending[index], value & 0x00FF_FFFF);
        if value & 0x0080_0000 != 0 {
            self.constants[index] = [low as u8, (high >> 12) as u8, high as u8, (low >> 12) as u8];
        } else {
            self.colours[index] = [
                sign_extend(low),
                sign_extend(high >> 12),
                sign_extend(high),
                sign_extend(low >> 12),
            ];
        }
    }
    /// Returns previous (0) or colour register 0..=2 (1..=3), as signed RGBA.
    pub fn colour(&self, index: usize) -> [i32; 4] {
        self.colours.get(index).copied().unwrap_or([0; 4])
    }
    /// Returns K0..=K3 as RGBA bytes.
    pub fn constant(&self, index: usize) -> [u8; 4] {
        self.constants.get(index).copied().unwrap_or([0; 4])
    }
}
fn sign_extend(value: u32) -> i32 {
    ((value & 0x7FF) as i32) << 21 >> 21
}
/// One stage's raster input selection, from RAS1_TREF.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StageInput {
    pub map: u8,
    pub coordinate: u8,
    pub enabled: bool,
    pub channel: u8,
}
#[derive(Clone, Copy, Debug, Default)]
struct Operation {
    sources: [u8; 4],
    bias: usize,
    subtract: bool,
    shift: u8,
    clamp: bool,
    destination: usize,
}

impl Operation {
    fn new(register: u32, shifts: [u8; 4], mask: u32) -> Self {
        Self {
            sources: shifts.map(|shift| ((register >> shift) & mask) as u8),
            bias: ((register >> 16) & 3) as usize,
            subtract: register & 0x0004_0000 != 0,
            shift: ((register >> 20) & 3) as u8,
            clamp: register & 0x0008_0000 != 0,
            destination: ((register >> 22) & 3) as usize,
        }
    }
}
#[derive(Clone, Copy, Debug, Default)]
struct Stage {
    input: StageInput,
    colour: Operation,
    alpha: Operation,
    raster_swap: [u8; 4],
    texture_swap: [u8; 4],
    colour_constant: [u8; 4],
    alpha_constant: u8,
}

/// One draw's combiner, prepared from BP registers.
#[derive(Clone, Debug)]
pub struct Combiner {
    count: usize,
    initial: [[i32; 4]; 4],
    stages: [Stage; 16],
}
impl Combiner {
    /// Captures the stage count, stage settings, swaps, and selected constants.
    pub fn new(bp: &dyn Fn(u8) -> u32, registers: &Registers) -> Self {
        let count = (((bp(0) >> 10) & 15) + 1) as usize;
        let mut result = Self {
            count,
            initial: registers.colours,
            stages: [Stage::default(); 16],
        };
        for (index, stage) in result.stages.iter_mut().enumerate().take(count) {
            let tref = bp(0x28 + (index / 2) as u8);
            let shift = 12 * (index % 2);
            let alpha_register = bp(0xC1 + 2 * index as u8);
            let ksel = bp(0xF6 + (index / 2) as u8);
            let select_shift = if index % 2 == 0 { 4 } else { 14 };
            *stage = Stage {
                input: StageInput {
                    map: ((tref >> shift) & 7) as u8,
                    coordinate: ((tref >> (shift + 3)) & 7) as u8,
                    enabled: (tref >> (shift + 6)) & 1 != 0,
                    channel: ((tref >> (shift + 7)) & 7) as u8,
                },
                colour: Operation::new(bp(0xC0 + 2 * index as u8), [12, 8, 4, 0], 15),
                alpha: Operation::new(alpha_register, [13, 10, 7, 4], 7),
                raster_swap: swap_table(bp, (alpha_register & 3) as u8),
                texture_swap: swap_table(bp, ((alpha_register >> 2) & 3) as u8),
                colour_constant: constant_colour(
                    ((ksel >> select_shift) & 31) as u8,
                    &registers.constants,
                ),
                alpha_constant: constant_component(
                    ((ksel >> (select_shift + 5)) & 31) as u8,
                    &registers.constants,
                ),
            };
        }
        result
    }
    /// Returns the number of stages, from 1 through 16.
    pub fn stages(&self) -> usize {
        self.count
    }
    /// Returns a stage's raster input selection; inactive or invalid stages are disabled.
    pub fn stage_input(&self, stage: usize) -> StageInput {
        if stage < self.count {
            self.stages[stage].input
        } else {
            StageInput::default()
        }
    }
    /// Runs the captured combiner without changing the source registers.
    pub fn run(&self, raster: [[u8; 4]; 2], texels: &[[u8; 4]; 16], bumps: &[u8; 16]) -> [u8; 4] {
        let mut registers = self.initial;
        let (mut colour_destination, mut alpha_destination) = (0, 0);
        for index in 0..self.count {
            let stage = &self.stages[index];
            let texture = swap(stage.texture_swap, texels[index]);
            let raster = swap(
                stage.raster_swap,
                raster_input(stage.input.channel, raster, bumps[index]),
            );
            let colour = stage.colour.sources.map(|code| match code {
                0..=7 => {
                    let [r, g, b, a] = registers[usize::from(code / 2)];
                    if code & 1 == 0 { [r, g, b] } else { [a; 3] }
                }
                8 => rgb(texture),
                9 => [i32::from(texture[3]); 3],
                10 => rgb(raster),
                11 => [i32::from(raster[3]); 3],
                12 => [255; 3],
                13 => [128; 3],
                14 => rgb(stage.colour_constant),
                _ => [0; 3],
            });
            let alpha = stage.alpha.sources.map(|code| {
                [match code {
                    0..=3 => registers[usize::from(code)][3],
                    4 => i32::from(texture[3]),
                    5 => i32::from(raster[3]),
                    6 => i32::from(stage.alpha_constant),
                    _ => 0,
                }]
            });
            let colour = low_bytes(colour);
            let alpha = low_bytes(alpha);
            let compare = [colour[0], colour[1]];
            let colour_result = evaluate(stage.colour, colour, compare);
            let [alpha_result] = evaluate(stage.alpha, alpha, compare);
            colour_destination = stage.colour.destination;
            alpha_destination = stage.alpha.destination;
            registers[colour_destination][..3].copy_from_slice(&colour_result);
            registers[alpha_destination][3] = alpha_result;
        }
        [
            registers[colour_destination][0] as u8,
            registers[colour_destination][1] as u8,
            registers[colour_destination][2] as u8,
            registers[alpha_destination][3] as u8,
        ]
    }
}
fn swap_table(bp: &dyn Fn(u8) -> u32, table: u8) -> [u8; 4] {
    let (low, high) = (bp(0xF6 + 2 * table), bp(0xF7 + 2 * table));
    let words = [low, high];
    core::array::from_fn(|index| ((words[index / 2] >> (2 * (index % 2))) & 3) as u8)
}
fn swap(table: [u8; 4], value: [u8; 4]) -> [u8; 4] {
    table.map(|channel| value[channel as usize])
}
fn constant_colour(select: u8, constants: &[[u8; 4]; 4]) -> [u8; 4] {
    if (12..=15).contains(&select) {
        constants[(select - 12) as usize]
    } else {
        [constant_component(select, constants); 4]
    }
}
fn constant_component(select: u8, constants: &[[u8; 4]; 4]) -> u8 {
    if select < 8 {
        return [255, 223, 191, 159, 128, 96, 64, 32][select as usize];
    }
    if (16..=31).contains(&select) {
        constants[((select - 16) % 4) as usize][((select - 16) / 4) as usize]
    } else {
        0
    }
}
fn raster_input(channel: u8, raster: [[u8; 4]; 2], bump: u8) -> [u8; 4] {
    match channel {
        0 => raster[0],
        1 => raster[1],
        5 => [bump; 4],
        6 => [bump | (bump >> 5); 4],
        _ => [0; 4],
    }
}
fn rgb([r, g, b, _]: [u8; 4]) -> [i32; 3] {
    [i32::from(r), i32::from(g), i32::from(b)]
}

fn low_bytes<const N: usize>(mut inputs: [[i32; N]; 4]) -> [[i32; N]; 4] {
    for input in &mut inputs[..3] {
        for channel in input {
            *channel &= 255;
        }
    }
    inputs
}

fn packed([r, g, b]: [i32; 3], shift: u8) -> u32 {
    match shift {
        0 => r as u32,
        1 => (g << 8 | r) as u32,
        _ => (b << 16 | g << 8 | r) as u32,
    }
}

fn evaluate<const N: usize>(
    operation: Operation,
    [a, b, c, d]: [[i32; N]; 4],
    [compare_a, compare_b]: [[i32; 3]; 2],
) -> [i32; N] {
    let (low, high) = if operation.clamp {
        (0, 255)
    } else {
        (-1024, 1023)
    };
    let result = if operation.bias == 3 {
        let wanted = if operation.subtract {
            Ordering::Equal
        } else {
            Ordering::Greater
        };
        let shift = operation.shift;
        if shift == 3 {
            core::array::from_fn(|i| d[i] + if a[i].cmp(&b[i]) == wanted { c[i] } else { 0 })
        } else if packed(compare_a, shift).cmp(&packed(compare_b, shift)) == wanted {
            core::array::from_fn(|i| d[i] + c[i])
        } else {
            d
        }
    } else {
        let bias = [0, 128, -128][operation.bias];
        let sign = if operation.subtract { -1 } else { 1 };
        let round = if operation.subtract { 127 } else { 128 };
        let shift = operation.shift;
        core::array::from_fn(|i| {
            let blend = c[i] + (c[i] >> 7);
            let t = a[i] * (256 - blend) + b[i] * blend;
            if shift == 3 {
                (d[i] + bias + (t >> 8) * sign) >> 1
            } else {
                ((d[i] + bias) << shift) + (((t << shift) + round) >> 8) * sign
            }
        })
    };
    result.map(|value| value.clamp(low, high))
}
/// Evaluates BP 0xF3's two alpha comparisons and their logic operation.
pub fn alpha_test(alpha_function: u32, alpha: u8) -> bool {
    let compare = |shift: u32, reference_shift: u32| {
        compare_alpha(
            ((alpha_function >> shift) & 7) as u8,
            alpha,
            (alpha_function >> reference_shift) as u8,
        )
    };
    let (first, second) = (compare(16, 0), compare(19, 8));
    match (alpha_function >> 22) & 3 {
        0 => first && second,
        1 => first || second,
        2 => first ^ second,
        _ => !(first ^ second),
    }
}
fn compare_alpha(operator: u8, alpha: u8, reference: u8) -> bool {
    match operator {
        0 => false,
        1 => alpha < reference,
        2 => alpha == reference,
        3 => alpha <= reference,
        4 => alpha > reference,
        5 => alpha != reference,
        6 => alpha >= reference,
        _ => true,
    }
}
fn fog_float(bits: u32) -> f64 {
    let word = (((bits >> 19) & 1) << 31) | (((bits >> 11) & 0xFF) << 23) | ((bits & 0x7FF) << 12);
    let value = f32::from_bits(word);
    if value.is_nan() {
        0.0
    } else {
        f64::from(value)
    }
}
/// Fog settings prepared once per draw from BP 0xEE through 0xF2.
pub struct Fog {
    kind: u32,
    orthographic: bool,
    a: f64,
    c: f64,
    magnitude: f64,
    shift: u32,
    rgb: [u8; 3],
}

impl Fog {
    pub fn new(parameters: [u32; 5]) -> Self {
        let [a, magnitude, shift, control, colour] = parameters;
        let [_, r, g, b] = colour.to_be_bytes();
        Self {
            kind: (control >> 21) & 7,
            orthographic: control & 0x0010_0000 != 0,
            a: fog_float(a),
            c: fog_float(control),
            magnitude: f64::from(magnitude & 0x00ff_ffff),
            shift: shift & 31,
            rgb: [r, g, b],
        }
    }

    pub fn apply(&self, z: u32, colour: [u8; 3]) -> [u8; 3] {
        if !matches!(self.kind, 2 | 4 | 5 | 6 | 7) {
            return colour;
        }
        let z = z & 0x00ff_ffff;
        let e = if self.orthographic {
            self.a * f64::from(z) / 16_777_215.0
        } else {
            let denominator = self.magnitude - f64::from(z >> self.shift);
            if denominator == 0.0 {
                1.0
            } else {
                self.a * 16_777_215.0 / denominator
            }
        };
        let f = e - self.c;
        let f = if f.is_nan() { 0.0 } else { f }.clamp(0.0, 1.0);
        let amount = match self.kind {
            2 => f,
            4 => 1.0 - 2.0_f64.powf(-8.0 * f),
            5 => 1.0 - 2.0_f64.powf(-8.0 * f * f),
            6 => 2.0_f64.powf(-8.0 * (1.0 - f)),
            _ => 2.0_f64.powf(-8.0 * (1.0 - f) * (1.0 - f)),
        };
        let factor = (256.0 * amount).trunc() as u32;
        core::array::from_fn(|channel| {
            ((u32::from(colour[channel]) * (256 - factor) + u32::from(self.rgb[channel]) * factor)
                >> 8) as u8
        })
    }
}

/// Applies fog from BP 0xEE, 0xEF, 0xF0, 0xF1, and 0xF2, in that order.
pub fn fog(parameters: [u32; 5], z: u32, colour: [u8; 3]) -> [u8; 3] {
    Fog::new(parameters).apply(z, colour)
}
/// Applies BP 0x41 and BP 0x42 blending, logic, masks, and constant alpha.
pub fn output(colour_mode: u32, alpha_mode: u32, source: [u8; 4], destination: [u8; 4]) -> [u8; 4] {
    let mut result = if colour_mode & 1 != 0 {
        if colour_mode & 0x0800 != 0 {
            core::array::from_fn(|channel| destination[channel].saturating_sub(source[channel]))
        } else {
            let sf = blend_factor((colour_mode >> 8) & 7, source, destination, true);
            let df = blend_factor((colour_mode >> 5) & 7, source, destination, false);
            core::array::from_fn(|channel| {
                ((scaled(sf[channel]) * u32::from(source[channel])
                    + scaled(df[channel]) * u32::from(destination[channel]))
                    >> 8)
                    .min(255) as u8
            })
        }
    } else if colour_mode & 2 != 0 {
        let operation = (colour_mode >> 12) & 15;
        core::array::from_fn(|channel| logic(operation, source[channel], destination[channel]))
    } else {
        source
    };
    if alpha_mode & 0x0100 != 0 {
        result[3] = alpha_mode as u8
    }
    if colour_mode & 8 == 0 {
        result[..3].copy_from_slice(&destination[..3])
    }
    if colour_mode & 16 == 0 {
        result[3] = destination[3]
    }
    result
}
fn scaled(factor: u8) -> u32 {
    u32::from(factor) + (u32::from(factor) >> 7)
}
fn blend_factor(select: u32, source: [u8; 4], destination: [u8; 4], for_source: bool) -> [u8; 4] {
    let other = if for_source { destination } else { source };
    match select {
        0 => [0; 4],
        1 => [255; 4],
        2 => other,
        3 => other.map(|value| 255 - value),
        4 => [source[3]; 4],
        5 => [255 - source[3]; 4],
        6 => [destination[3]; 4],
        _ => [255 - destination[3]; 4],
    }
}
fn logic(operation: u32, s: u8, d: u8) -> u8 {
    const TRUTH: [u8; 16] = [
        0x0, 0x8, 0x2, 0xA, 0x4, 0xC, 0x6, 0xE, 0x1, 0x9, 0x3, 0xB, 0x5, 0xD, 0x7, 0xF,
    ];
    let truth = TRUTH[(operation & 15) as usize];
    (0u8..8).fold(0, |result, bit| {
        let index = (((d >> bit) & 1) << 1) | ((s >> bit) & 1);
        result | (((truth >> index) & 1) << bit)
    })
}
