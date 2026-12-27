//! Metal Shading Language templates and entry-point scaffolding for the shader generator.
//!
//! MSL shares the typed expression layer and fragment body in `emit.rs` with WGSL; this module
//! holds the Metal-specific preamble, integer helpers and sample helpers that the sibling
//! `*.metal` files complete.

use crate::emit::ModuleOptions;
use crate::emit::{TextDialect, TextEmitter, emit_fragment_body, interface_text};
use crate::{EfbOutput, Key, NativeFeatures, VertexInputs};

// The browser's WGSL division produced the same depth bits as multiplication by
// the rounded f32 reciprocal of 0xffffff. Keep that operation explicit on Metal while
// keeping safe math for the rest of the shader.
pub(crate) const MSL_DEPTH: &str = "static float normalize_depth(int z) {
    return float(z) * 0x1.000002p-24f;
}
";

pub(crate) const MSL_INTEGER_HELPERS: &str = "static int shl(int x, uint amount) {
    return as_type<int>(as_type<uint>(x) << (amount & 31u));
}
static uint shl(uint x, uint amount) {
    return x << (amount & 31u);
}
static int2 shl(int2 x, uint2 amount) {
    return as_type<int2>(as_type<uint2>(x) << (amount & uint2(31u)));
}
static int3 shl(int3 x, uint3 amount) {
    return as_type<int3>(as_type<uint3>(x) << (amount & uint3(31u)));
}
static int4 shl(int4 x, uint4 amount) {
    return as_type<int4>(as_type<uint4>(x) << (amount & uint4(31u)));
}
static uint2 shl(uint2 x, uint2 amount) {
    return x << (amount & uint2(31u));
}
static int shr(int x, uint amount) {
    uint a = amount & 31u;
    uint sign = x < 0 ? 0xffffffffu : 0u;
    uint nonzero = a != 0u ? 0xffffffffu : 0u;
    uint fill = (sign & nonzero) << ((32u - a) & 31u);
    return as_type<int>((as_type<uint>(x) >> a) | fill);
}
static uint shr(uint x, uint amount) {
    return x >> (amount & 31u);
}
static int2 shr(int2 x, uint2 amount) {
    uint2 a = amount & uint2(31u);
    uint2 sign = select(uint2(0u), uint2(0xffffffffu), x < int2(0));
    uint2 nonzero = select(uint2(0u), uint2(0xffffffffu), a != uint2(0u));
    uint2 fill = (sign & nonzero) << ((uint2(32u) - a) & uint2(31u));
    return as_type<int2>((as_type<uint2>(x) >> a) | fill);
}
static int3 shr(int3 x, uint3 amount) {
    uint3 a = amount & uint3(31u);
    uint3 sign = select(uint3(0u), uint3(0xffffffffu), x < int3(0));
    uint3 nonzero = select(uint3(0u), uint3(0xffffffffu), a != uint3(0u));
    uint3 fill = (sign & nonzero) << ((uint3(32u) - a) & uint3(31u));
    return as_type<int3>((as_type<uint3>(x) >> a) | fill);
}
static int4 shr(int4 x, uint4 amount) {
    uint4 a = amount & uint4(31u);
    uint4 sign = select(uint4(0u), uint4(0xffffffffu), x < int4(0));
    uint4 nonzero = select(uint4(0u), uint4(0xffffffffu), a != uint4(0u));
    uint4 fill = (sign & nonzero) << ((uint4(32u) - a) & uint4(31u));
    return as_type<int4>((as_type<uint4>(x) >> a) | fill);
}
static uint2 shr(uint2 x, uint2 amount) {
    return x >> (amount & uint2(31u));
}
static int2 iadd(int2 a, int2 b) {
    return as_type<int2>(as_type<uint2>(a) + as_type<uint2>(b));
}
static int2 imul(int2 a, int b) {
    return as_type<int2>(as_type<uint2>(a) * uint2(uint(b)));
}
static int idot(int3 a, int3 b) {
    return a.x * b.x + a.y * b.y + a.z * b.z;
}
static int float_to_int(float value) {
    uint bits = as_type<uint>(value) & 0x7fffffffu;
    if (bits > 0x7f800000u) { return 0; }
    if (value >= 2147483648.0f) { return 2147483647; }
    if (value <= -2147483648.0f) { return -2147483647 - 1; }
    return int(value);
}
static int2 float_to_int2(float2 value) {
    return int2(float_to_int(value.x), float_to_int(value.y));
}
static int4 float_to_int4(float4 value) {
    return int4(float_to_int(value.x), float_to_int(value.y), float_to_int(value.z), float_to_int(value.w));
}
";

pub(crate) fn write_uniforms_msl(out: &mut String, general: bool) {
    out.push_str("#include <metal_stdlib>\nusing namespace metal;\n\nstruct Uniforms {\n    int4 colours[4];\n    int4 constants[4];\n    int4 matrices[6];\n    float4 coord_sizes[8];\n    float4 map_sizes[8];\n    int4 alpha_refs;\n    float4 fog_params;\n    int4 fog_z;\n    int4 fog_colour;\n    int4 z_offset;\n");
    if general {
        out.push_str("    uint4 control;\n    uint4 indirect;\n    uint4 stages[16];\n");
    }
    let size_bytes = if general {
        crate::GENERAL_SIZE
    } else {
        crate::UNIFORM_SIZE
    };
    out.push_str(&format!(
        "}};\nstatic_assert(sizeof(Uniforms) == {size_bytes}, \"uniform block size\");\n"
    ));
    out.push_str("static_assert(__builtin_offsetof(Uniforms, colours) == 0, \"colours\");\nstatic_assert(__builtin_offsetof(Uniforms, constants) == 64, \"constants\");\nstatic_assert(__builtin_offsetof(Uniforms, matrices) == 128, \"matrices\");\nstatic_assert(__builtin_offsetof(Uniforms, coord_sizes) == 224, \"coord_sizes\");\nstatic_assert(__builtin_offsetof(Uniforms, map_sizes) == 352, \"map_sizes\");\nstatic_assert(__builtin_offsetof(Uniforms, alpha_refs) == 480, \"alpha_refs\");\nstatic_assert(__builtin_offsetof(Uniforms, fog_params) == 496, \"fog_params\");\nstatic_assert(__builtin_offsetof(Uniforms, fog_z) == 512, \"fog_z\");\nstatic_assert(__builtin_offsetof(Uniforms, fog_colour) == 528, \"fog_colour\");\nstatic_assert(__builtin_offsetof(Uniforms, z_offset) == 544, \"z_offset\");\n");
    if general {
        out.push_str("static_assert(__builtin_offsetof(Uniforms, control) == 560, \"control\");\nstatic_assert(__builtin_offsetof(Uniforms, indirect) == 576, \"indirect\");\nstatic_assert(__builtin_offsetof(Uniforms, stages) == 592, \"stages\");\n");
    }
    out.push('\n');
}

pub(crate) const MSL_COORD_HELPERS: &str = "static int2 coord24(int2 coord) {
    return shr(shl(coord, uint2(8u)), uint2(8u));
}

static float2 regular_texels(float3 stq, float2 size) {
    auto st = stq.xy;
    if (stq.z != 0.0) {
        st /= stq.z;
    }
    return st * size;
}

";

pub(crate) const MSL_ZERO_NAN: &str = "static float zero_nan(float value) {
    uint magnitude = as_type<uint>(value) & 0x7fffffffu;
    return magnitude > 0x7f800000u ? 0.0 : value;
}

";

fn write_msl_sample_direct(out: &mut String, map: usize, anisotropic: bool, anisotropy: u8) {
    let args = if anisotropic {
        "float2 dx, float2 dy"
    } else {
        "int lod, uint mode"
    };
    out.push_str(&format!(
        "static float4 sample_direct{map}(float2 uv, {args}, constant Uniforms& u, texture2d<float> map{map}, sampler sampler{map}, sampler min{map}, texture2d<float> replacement{map}) {{\n"
    ));
    out.push_str(&format!(
        "    if ((u.z_offset.w & {}) != 0) {{\n",
        1u32 << map
    ));
    if anisotropic {
        out.push_str(&format!(
            "        return anisotropic(replacement{map}, sampler{map}, uv, dx, dy, {anisotropy}.0, u.map_sizes[{map}].xy);\n"
        ));
    } else {
        out.push_str(&format!(
            "        return sample_lod(replacement{map}, sampler{map}, min{map}, uv, lod, mode);\n"
        ));
    }
    out.push_str("    }\n    return ");
    if anisotropic {
        out.push_str(&format!(
            "anisotropic(map{map}, sampler{map}, uv, dx, dy, {anisotropy}.0, float2(map{map}.get_width(), map{map}.get_height()))"
        ));
    } else {
        out.push_str(&format!(
            "sample_lod(map{map}, sampler{map}, min{map}, uv, lod, mode)"
        ));
    }
    out.push_str(";\n}\n");
}

pub(crate) fn emit_module_msl(
    key: &Key,
    options: ModuleOptions,
    features: NativeFeatures,
) -> String {
    let efb = options.efb;
    let used = crate::emit::used_maps_and_coords(key);
    let mut out = String::new();
    write_uniforms_msl(&mut out, false);
    out.push_str(MSL_INTEGER_HELPERS);
    if crate::writes_frag_depth(key, efb) {
        out.push_str(MSL_DEPTH);
    }
    interface_text(
        &mut out,
        TextDialect::Msl,
        options.multisampled,
        options.inputs,
    );
    if used.maps != 0 {
        out.push_str(include_str!("lod.metal"));
    }
    if options.anisotropic_maps != 0 {
        out.push_str(include_str!("anisotropy.metal"));
    }
    let direct_maps: u8 = if options.replacements {
        key.direct_colour_maps()
    } else {
        0
    };
    for map in 0..8u8 {
        if direct_maps & (1 << map) == 0 {
            continue;
        }
        let anisotropic = options.anisotropy > 1 && options.anisotropic_maps & (1 << map) != 0;
        write_msl_sample_direct(&mut out, usize::from(map), anisotropic, options.anisotropy);
    }
    let any_stage_coord = key.stages.iter().any(|stage| stage.coord.is_some());
    if any_stage_coord || used.coords != 0 {
        out.push_str(MSL_COORD_HELPERS);
    }
    if key.fog.is_some() {
        out.push_str(MSL_ZERO_NAN);
    }
    let writes_depth = crate::writes_frag_depth(key, efb);
    if features.dual_source {
        out.push_str("struct FragmentOut { float4 colour [[color(0), index(0)]]; float4 secondary [[color(0), index(1)]];");
        if writes_depth {
            out.push_str(" float depth [[depth(any)]];");
        }
        out.push_str(" };\n");
    } else if features.ordered_fetch {
        out.push_str("struct FragmentOut { float4 colour [[color(0), raster_order_group(0)]];");
        if writes_depth {
            out.push_str(" float depth [[depth(any)]];");
        }
        out.push_str(" };\n");
    } else if writes_depth {
        out.push_str("struct FragmentOut {\n    float4 colour [[color(0)]];\n    float depth [[depth(any)]];\n};\n\n");
    }
    if features.early_tests {
        out.push_str("[[early_fragment_tests]] ");
    }
    let return_type = if writes_depth || features.dual_source || features.ordered_fetch {
        "FragmentOut"
    } else {
        "float4"
    };
    out.push_str(&format!(
        "fragment {return_type} fs_main(VertexOut in [[stage_in]], constant Uniforms& u [[buffer(0)]]"
    ));
    for index in 0..8u8 {
        if used.maps & (1 << index) == 0 {
            continue;
        }
        out.push_str(&format!(
            ", texture2d<float> map{index} [[texture({index})]], sampler sampler{index} [[sampler({index})]], sampler min{index} [[sampler({})]]",
            index + 8
        ));
    }
    for map in 0..8u8 {
        if direct_maps & (1 << map) == 0 {
            continue;
        }
        out.push_str(&format!(
            ", texture2d<float> replacement{map} [[texture({})]]",
            8 + map
        ));
    }
    if features.logic_op != 0 {
        out.push_str(if features.ordered_fetch {
            ", float4 destination [[color(0), raster_order_group(0)]]"
        } else {
            ", float4 destination [[color(0)]]"
        });
        if options.multisampled {
            out.push_str(", uint sample_index [[sample_id]]");
        }
    }
    out.push_str(") {\n");
    let mut text = TextEmitter::new(TextDialect::Msl, 4);
    text.dual_source = features.dual_source;
    text.logic_op = features.logic_op;
    text.ordered_fetch = features.ordered_fetch;
    emit_fragment_body(&mut text, key, options);
    out.push_str(&text.finish());
    out.push_str("}\n");
    out
}

pub(crate) fn emit_general_msl(multisampled: bool) -> String {
    let mut out = String::new();
    write_uniforms_msl(&mut out, true);
    out.push_str(MSL_INTEGER_HELPERS);
    out.push_str(MSL_DEPTH);
    interface_text(&mut out, TextDialect::Msl, multisampled, VertexInputs::ALL);
    out.push_str(MSL_COORD_HELPERS);
    out.push_str(MSL_ZERO_NAN);
    out.push_str(include_str!("lod.metal"));
    let source = include_str!("general.metal");
    let cases_at = source.find("// MAP_CASES").expect("map cases");
    let coords_at = source.find("// COORDS").expect("coords");
    let depth_at = source
        .find("fragment FragmentOut fs_depth")
        .expect("depth entry points");
    assert!(cases_at < coords_at && coords_at < depth_at);
    out.push_str(&source[..cases_at]);
    for i in 0..8 {
        out.push_str(&format!(
            "case {i}u: {{\n            texel = sample_lod(map{i}, sampler{i}, min{i}, uv, lod, mode);\n            break;\n        }}\n"
        ));
    }
    out.push_str(&source[cases_at + "// MAP_CASES".len()..coords_at]);
    for i in 0..8 {
        out.push_str(&format!(
            "coords[{i}] = coordinate(in.stq{i},u.coord_sizes[{i}].xy);\n"
        ));
    }
    out.push_str(&source[coords_at + "// COORDS".len()..depth_at]);
    let rest = &source[depth_at..];
    if !multisampled {
        out.push_str(rest);
    } else {
        out.push_str(&rest.replace("in.position.z", "in.sample_depth"));
    }
    out
}

/// Generates a complete Metal Shading Language module with `vs_main` and `fs_main` entry
/// points, semantically equivalent to [`wgsl`].
pub fn msl(key: &Key) -> String {
    efb_msl(key, EfbOutput::default())
}

pub fn efb_msl(key: &Key, efb: EfbOutput) -> String {
    enhanced_efb_msl(key, efb, 1, 0, false, false)
}

/// Metal Shading Language version of [`enhanced_efb_wgsl`].
pub fn enhanced_efb_msl(
    key: &Key,
    efb: EfbOutput,
    anisotropy: u8,
    anisotropic_maps: u8,
    multisampled: bool,
    replacements: bool,
) -> String {
    module_msl(
        key,
        efb,
        anisotropy,
        anisotropic_maps,
        multisampled,
        replacements,
        VertexInputs::ALL,
    )
}

/// Metal Shading Language version of [`trimmed_efb_wgsl`].
pub fn trimmed_efb_msl(
    key: &Key,
    efb: EfbOutput,
    anisotropy: u8,
    anisotropic_maps: u8,
    multisampled: bool,
    replacements: bool,
) -> String {
    module_msl(
        key,
        efb,
        anisotropy,
        anisotropic_maps,
        multisampled,
        replacements,
        crate::emit::vertex_inputs(key),
    )
}

fn module_msl(
    key: &Key,
    efb: EfbOutput,
    anisotropy: u8,
    anisotropic_maps: u8,
    multisampled: bool,
    replacements: bool,
    inputs: VertexInputs,
) -> String {
    let options = ModuleOptions {
        efb,
        anisotropy,
        anisotropic_maps,
        multisampled,
        replacements,
        inputs,
    };
    let features = NativeFeatures {
        logic_op: efb.logic,
        ..NativeFeatures::default()
    };
    emit_module_msl(key, options, features)
}

/// Metal Shading Language version of [`general_wgsl`].
pub fn general_msl(multisampled: bool) -> String {
    emit_general_msl(multisampled)
}
