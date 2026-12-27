//! WGSL generation and draw-uniform packing for the pixel pipeline.

mod display;
mod emit;
mod fsr1;
mod general;
mod key;
mod msl;
mod spirv;
mod utility;
pub use general::{GENERAL_SIZE, general_program};

pub use emit::{
    EfbOutput, ModuleOptions, VertexInputs, efb_wgsl, enhanced_efb_wgsl, general_wgsl,
    trimmed_efb_wgsl, vertex_inputs, wgsl, writes_frag_depth,
};

/// Native graphics features a shader can use when the backend supports them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct NativeFeatures {
    pub early_tests: bool,
    pub dual_source: bool,
    pub logic_op: u8,
    pub ordered_fetch: bool,
}
pub use key::Key;
pub use msl::{efb_msl, enhanced_efb_msl, general_msl, msl, trimmed_efb_msl};
pub use spirv::{
    efb_spirv, enhanced_efb_spirv, general_spirv, spirv, trimmed_efb_spirv, utility_spirv,
};

/// Native feature validation shared by the feature-guarded module generators.
fn check_module_features(
    key: &Key,
    options: ModuleOptions,
    dialect: &str,
    features: NativeFeatures,
) {
    if features.dual_source && dialect == "wgsl" {
        panic!("dual source requires a native shader");
    }
    if features.early_tests && (dialect == "wgsl" || writes_frag_depth(key, options.efb)) {
        panic!("invalid early depth shader");
    }
}

/// Generates a WGSL module with native features requested. Panics for features WGSL cannot use,
/// matching the Zig generator.
pub fn wgsl_with_features(key: &Key, options: ModuleOptions, features: NativeFeatures) -> String {
    check_module_features(key, options, "wgsl", features);
    emit::emit_module_wgsl(key, options, features)
}

/// Generates an MSL module with native features enabled.
pub fn msl_with_features(key: &Key, options: ModuleOptions, features: NativeFeatures) -> String {
    check_module_features(key, options, "msl", features);
    msl::emit_module_msl(key, options, features)
}

/// Generates a SPIR-V module with native features enabled.
pub fn spirv_with_features(
    key: &Key,
    options: ModuleOptions,
    features: NativeFeatures,
) -> Vec<u32> {
    check_module_features(key, options, "spirv", features);
    spirv::emit_module_spirv(key, options, features)
}
pub use utility::{Utility, utility_msl, utility_wgsl};

/// Size in bytes of the shader's uniform block.
pub const UNIFORM_SIZE: usize = (4 + 4 + 6 + 8 + 8 + 5) * 16;

/// Packs the shader's uniform block in little-endian order.
pub fn uniforms(
    bp: &dyn Fn(u8) -> u32,
    colours: [[i32; 4]; 4],
    constants: [[u8; 4]; 4],
    texture_sizes: [[u32; 2]; 8],
    scale: f32,
    out: &mut [u8; UNIFORM_SIZE],
) {
    let mut slots = out.as_chunks_mut::<16>().0.iter_mut();
    let mut write = |words: [u32; 4]| {
        if let Some(slot) = slots.next() {
            for (bytes, word) in slot.as_chunks_mut::<4>().0.iter_mut().zip(words) {
                *bytes = word.to_le_bytes();
            }
        }
    };
    for colour in colours {
        write(colour.map(|value| value as u32));
    }
    for constant in constants {
        write(constant.map(u32::from));
    }
    for set in 0..3 {
        let [a, b, c] = [0, 1, 2].map(|offset| bp(6 + 3 * set + offset));
        let signed = |value: u32| ((value as i32) << 21 >> 21) as u32;
        let exponent = (((a >> 22) & 3) | ((b >> 20) & 12) | ((c >> 18) & 48)) as i32 - 17;
        write([signed(a), signed(b), signed(c), exponent as u32]);
        write([signed(a >> 11), signed(b >> 11), signed(c >> 11), 0]);
    }
    for coord in 0..8 {
        let size = |offset: u8| ((bp(0x30 + 2 * coord + offset) & 0xffff) + 1) as f32;
        // Each slot also carries the corresponding map's filter and LOD bounds.
        // The packed 24-bit word is exactly representable as a float.
        let unit = coord / 4 * 32 + coord % 4;
        let mode = bp(0x80 + unit) & 255;
        let lod = bp(0x84 + unit);
        let [width, height] = texture_sizes[coord as usize];
        let upper = ((lod >> 8) & 255).min(width.max(height).max(1).ilog2() * 16);
        let sampling = mode | ((lod & 255) << 8) | (upper << 16);
        write([
            size(0).to_bits(),
            size(1).to_bits(),
            (sampling as f32).to_bits(),
            0,
        ]);
    }
    for [width, height] in texture_sizes {
        let (width, height) = (width.max(1) as f32, height.max(1) as f32);
        write([width, height, 1.0 / width, 1.0 / height].map(f32::to_bits));
    }
    let alpha = bp(0xf3);
    write([alpha & 255, (alpha >> 8) & 255, 0, 0]);
    let fog_bits = |word: u32| (word & 0xfffff) << 12;
    write([fog_bits(bp(0xee)), fog_bits(bp(0xf1)), scale.to_bits(), 0]);
    write([bp(0xef) & 0xff_ffff, bp(0xf0) & 31, 0, 0]);
    let fog_colour = bp(0xf2);
    write([
        (fog_colour >> 16) & 255,
        (fog_colour >> 8) & 255,
        fog_colour & 255,
        0,
    ]);
    write([bp(0xf4) & 0xff_ffff, 0, 0, 0]);
}

/// Sets the optional destination-alpha replacement for EFB shader variants.
pub fn destination_alpha(out: &mut [u8; UNIFORM_SIZE], alpha: u8) {
    let offset = (4 + 4 + 6 + 8 + 8) * 16 + 8;
    out[offset..offset + 4].copy_from_slice(&u32::from(alpha).to_le_bytes());
}

/// Packs the signed per-map LOD biases in sixteenths of a level.
pub fn lod_biases(out: &mut [u8; UNIFORM_SIZE], biases: [i8; 8]) {
    let offset = UNIFORM_SIZE - 12;
    out[offset..offset + 8].copy_from_slice(&biases.map(|bias| bias as u8));
}

pub fn replacement_maps(out: &mut [u8; UNIFORM_SIZE], maps: u8) {
    out[UNIFORM_SIZE - 4..].copy_from_slice(&u32::from(maps).to_le_bytes());
}
