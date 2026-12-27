//! Test-authored GX command streams and the drawing acceptance program.

use alchemii_runtime::hw::{CP, FIFO, PE, PI, VI};

pub const COPY_OUT: u32 = 0xa000;
pub const FILTER_CENTER: u32 = (32 << 12) | (32 << 18);
const WRITE: u32 = 0x90a4_0000;
const BRANCH: u32 = 0x4800_0000;

pub fn bp(register: u8, value: u32) -> [u8; 5] {
    [
        0x61,
        register,
        (value >> 16) as u8,
        (value >> 8) as u8,
        value as u8,
    ]
}

pub fn fifo_words(commands: &[u8]) -> Vec<u32> {
    let mut stream = commands.to_vec();
    stream.resize(stream.len().next_multiple_of(32), 0);
    stream
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(u32::from_be_bytes)
        .collect()
}

pub fn bp_commands(out: &mut Vec<u8>, registers: &[(u8, u32)]) {
    out.extend(registers.iter().flat_map(|&(reg, value)| bp(reg, value)));
}

pub fn cp_command(out: &mut Vec<u8>, reg: u8, value: u32) {
    out.extend([8, reg]);
    out.extend(value.to_be_bytes());
}

pub fn xf(out: &mut Vec<u8>, address: u16, words: &[u32]) {
    assert!((1..=16).contains(&words.len()));
    out.extend([0x10, 0, words.len() as u8 - 1]);
    out.extend(address.to_be_bytes());
    out.extend(words.iter().flat_map(|word| word.to_be_bytes()));
}

pub fn projection(width: u32, height: u32) -> Vec<u8> {
    let w = width as f32;
    let h = height as f32;
    let mut out = Vec::new();
    xf(
        &mut out,
        0,
        &[
            1.0f32, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0,
        ]
        .map(f32::to_bits),
    );
    xf(
        &mut out,
        0x101a,
        &[w / 2.0, h / 2.0, 512.0, w / 2.0, h / 2.0, 512.0].map(f32::to_bits),
    );
    xf(
        &mut out,
        0x1020,
        &[2.0 / w, -1.0, 2.0 / h, -1.0, 1.0, 0.0, f32::from_bits(1)].map(f32::to_bits),
    );
    cp_command(&mut out, 0x50, 1 << 9); // XYZ directly, format 0.
    cp_command(&mut out, 0x70, 9); // Three floats.
    bp_commands(
        &mut out,
        &[
            (0x21, (width - 1) << 12 | (height - 1)),
            (0x41, 8),
            (0xf3, 0x3f_0000),
            (0xf6, 4),
            (0xf7, 14), // Identity swap.
            (0xc0, 0x8_fff0),
            (0xc1, 0x8_ff80), // Output previous register.
            (0xe0, (255 << 12) | 1),
            (0xe1, (2 << 12) | 3),
        ],
    );
    out
}

pub fn rectangle(width: f32, height: f32, z: f32) -> [[f32; 3]; 4] {
    [
        [0.0, 0.0, z],
        [width, 0.0, z],
        [width, height, z],
        [0.0, height, z],
    ]
}

pub fn draw_command(
    out: &mut Vec<u8>,
    opcode: u8,
    vertices: &[[f32; 3]],
    tex: Option<&[[f32; 2]]>,
) {
    out.push(opcode);
    out.extend((vertices.len() as u16).to_be_bytes());
    for (i, vertex) in vertices.iter().enumerate() {
        out.extend(vertex.iter().flat_map(|value| value.to_be_bytes()));
        if let Some(uv) = tex {
            out.extend(uv[i].iter().flat_map(|value| value.to_be_bytes()));
        }
    }
}

pub fn texture_coordinates(commands: &mut Vec<u8>) {
    cp_command(commands, 0x60, 1);
    cp_command(commands, 0x70, 9 | (9 << 21));
    xf(commands, 0x103f, &[1]);
    xf(commands, 0x1040, &[5 << 7]);
    bp_commands(commands, &[(0x28, 64), (0xc0, 0x8_fff8), (0xc1, 0x8_ffc0)]);
}

pub fn program() -> (Vec<u32>, u64) {
    const PALETTE: u32 = 0x9800;
    let mut code = Vec::new();
    fn load(code: &mut Vec<u32>, reg: u32, value: u32) {
        code.push(15 << 26 | reg << 21 | value >> 16); // lis
        code.push(24 << 26 | reg << 21 | reg << 16 | (value & 65535)); // ori
    }
    let address = |physical| {
        if physical < 0x0800_0000 {
            physical | 0x8000_0000
        } else {
            physical | 0xc000_0000
        }
    };
    let store = |code: &mut Vec<u32>, physical, value, half| {
        load(code, 4, address(physical));
        load(code, 5, value);
        code.push(if half { 0xb0a4_0000 } else { WRITE });
    };
    let send = |code: &mut Vec<u32>, stream: &[u8]| {
        load(code, 4, address(FIFO));
        for word in fifo_words(stream) {
            load(code, 5, word);
            code.push(WRITE);
        }
    };
    for (offset, value) in [(12, 0x8000), (16, 0x8fe0), (20, 0x8000)] {
        store(&mut code, PI + offset, value, false);
    }
    for (offset, value) in [
        (0x20, 0x8000u32),
        (0x24, 0x8fe0),
        (0x34, 0x8000),
        (0x38, 0x8000),
    ] {
        store(&mut code, CP + offset, value.rotate_left(16), false);
    }
    store(&mut code, CP + 2, 0x11, true);
    store(&mut code, PE + 8, 2, true);
    store(&mut code, PALETTE, 0x0000_8080, false); // IA8 entry 1.
    for i in 0..8 {
        store(&mut code, PALETTE + 32 + 4 * i, 0x1111_1111, false);
    }

    let mut setup = projection(16, 2);
    texture_coordinates(&mut setup);
    // Channel 0 uses lit material 128 with one light contributing 255 to RGB.
    xf(&mut setup, 0x1009, &[1]);
    xf(&mut setup, 0x100c, &[0x8080_80ff]);
    xf(&mut setup, 0x100e, &[0x6]);
    xf(&mut setup, 0x603, &[0xffff_ffff]);
    bp_commands(
        &mut setup,
        &[
            (0x64, PALETTE >> 5),
            (0x65, 1 << 10),
            (0x94, (PALETTE + 32) >> 5),
            (0x88, 8 << 20),
            (0xc0, 0x8_f8af), // RGB = texel * lit raster colour
            (0x40, 0x13),
            (0x41, 0x4a9), // Z less, source alpha and inverse source alpha
            (0x4b, COPY_OUT >> 5),
            (0x4a, 15),
            (0x4d, 1),
            (0x53, FILTER_CENTER),
            (0x51, 0xffffff),
            (0x52, 1 << 11 | 1 << 14), // Clear colour and depth before drawing.
        ],
    );
    send(&mut code, &setup);
    let draw = |z| {
        let mut commands = Vec::new();
        let [a, b, c, d] = rectangle(8.0, 2.0, z);
        draw_command(
            &mut commands,
            0x90,
            &[a, b, c, a, c, d],
            Some(&[[0.0; 2]; 6]),
        );
        commands
    };
    send(&mut code, &draw(-0.5));
    let checkpoint = code.len() as u64;
    send(&mut code, &draw(-0.25));
    send(&mut code, &bp(0x52, 1 << 14));
    for (offset, value) in [
        (4, 10),
        (0x1c, COPY_OUT),
        (0x48, 0x0102_0000),
        (0, 0x0011_0005),
    ] {
        store(&mut code, VI + offset, value, false);
    }
    code.push(BRANCH);

    (code, checkpoint)
}

pub fn expected_rgb() -> Vec<u8> {
    // TEV rounds 128 * 129 / 256 to 65. Blending with black yields 32.
    // The XFB stores Y=44 and neutral chroma, which the VI expands to RGB 33.
    [[33; 3]; 8]
        .into_iter()
        .chain([[0; 3]; 8])
        .flatten()
        .collect()
}
